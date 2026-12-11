//! Local state: last state of each service, open outage and the counters of
//! the current UTC day. Each pass turns new observations into database
//! operations (outage transitions and daily summaries).

use crate::clock::{self, DAY};
use crate::probe::{Observation, State};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalState {
    pub version: u32,
    /// tenant slug -> service id -> state
    pub tenants: BTreeMap<String, BTreeMap<String, ServiceState>>,
    /// Last time the history files were rebuilt from the database.
    pub history_at: Option<i64>,
    /// Digest of the tenant/service catalog last written to the database.
    pub catalog_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceState {
    pub state: State,
    pub observed_at: i64,
    pub checked_at: Option<i64>,
    pub outage_started_at: Option<i64>,
    /// Start of the UTC day the counters belong to.
    pub day: i64,
    pub checks: u32,
    pub up_checks: u32,
    pub unknown_checks: u32,
    pub down_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    OutageOpen {
        service: String,
        started_at: i64,
    },
    OutageClose {
        service: String,
        started_at: i64,
        ended_at: i64,
    },
    Daily {
        service: String,
        day: i64,
        checks: u32,
        up_checks: u32,
        unknown_checks: u32,
        down_seconds: u32,
    },
}

impl Op {
    pub fn is_transition(&self) -> bool {
        !matches!(self, Op::Daily { .. })
    }
}

pub const STATE_VERSION: u32 = 1;

fn daily(service: &str, entry: &ServiceState) -> Op {
    Op::Daily {
        service: service.to_owned(),
        day: entry.day,
        checks: entry.checks,
        up_checks: entry.up_checks,
        unknown_checks: entry.unknown_checks,
        down_seconds: entry.down_seconds,
    }
}

fn add_down(entry: &mut ServiceState, seconds: i64) {
    let total = entry.down_seconds as i64 + seconds.max(0);
    entry.down_seconds = total.min(DAY) as u32;
}

/// Applies one pass of observations taken at `now` for one tenant.
///
/// An outage opens on the first `down` and closes on the next `up`;
/// `unknown` leaves it as it is. Time between two observations counts as
/// downtime only while an outage is open and when the gap is at most
/// `max_gap` seconds: a stopped collector does not invent downtime.
pub fn advance(state: &mut LocalState, tenant: &str, observations: &[Observation], now: i64, max_gap: i64) -> Vec<Op> {
    state.version = STATE_VERSION;
    let services = state.tenants.entry(tenant.to_owned()).or_default();
    services.retain(|id, _| observations.iter().any(|o| &o.id == id));
    let today = clock::day_start(now);
    let mut transitions = Vec::new();
    let mut days = Vec::new();
    for observation in observations {
        let entry = services.entry(observation.id.clone()).or_insert_with(|| ServiceState {
            state: State::Unknown,
            observed_at: now,
            checked_at: None,
            outage_started_at: None,
            day: today,
            checks: 0,
            up_checks: 0,
            unknown_checks: 0,
            down_seconds: 0,
        });
        if entry.checks > 0 && now <= entry.observed_at {
            // Clock moved back or same second: never count twice.
            continue;
        }
        let gap = now - entry.observed_at;
        let counted = entry.outage_started_at.is_some() && gap > 0 && gap <= max_gap;
        if today != entry.day {
            if counted {
                add_down(entry, today.min(now) - entry.observed_at.max(entry.day));
            }
            if entry.checks > 0 {
                days.push(daily(&observation.id, entry));
            }
            entry.day = today;
            entry.checks = 0;
            entry.up_checks = 0;
            entry.unknown_checks = 0;
            entry.down_seconds = 0;
            if counted {
                add_down(entry, now - today);
            }
        } else if counted {
            add_down(entry, gap);
        }
        entry.checks += 1;
        match observation.state {
            State::Up => entry.up_checks += 1,
            State::Unknown => entry.unknown_checks += 1,
            State::Down => {}
        }
        match (observation.state, entry.outage_started_at) {
            (State::Down, None) => {
                entry.outage_started_at = Some(now);
                transitions.push(Op::OutageOpen {
                    service: observation.id.clone(),
                    started_at: now,
                });
            }
            (State::Up, Some(started_at)) => {
                entry.outage_started_at = None;
                transitions.push(Op::OutageClose {
                    service: observation.id.clone(),
                    started_at,
                    ended_at: now,
                });
            }
            _ => {}
        }
        entry.state = observation.state;
        entry.observed_at = now;
        entry.checked_at = observation.checked_at;
        days.push(daily(&observation.id, entry));
    }
    transitions.extend(days);
    transitions
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_796_990_400; // 2026-12-11T12:00:00Z

    fn obs(state: State) -> Vec<Observation> {
        vec![Observation {
            id: "web".into(),
            state,
            checked_at: Some(0),
        }]
    }

    fn run(state: &mut LocalState, s: State, at: i64) -> Vec<Op> {
        advance(state, "acme", &obs(s), at, 300)
    }

    fn entry(state: &LocalState) -> &ServiceState {
        &state.tenants["acme"]["web"]
    }

    #[test]
    fn outage_opens_stays_open_and_closes() {
        assert_eq!(clock::stamp(T0), "2026-12-11T12:00:00Z");
        let mut state = LocalState::default();
        assert!(!run(&mut state, State::Up, T0).iter().any(Op::is_transition));
        let ops = run(&mut state, State::Down, T0 + 60);
        assert_eq!(
            ops[0],
            Op::OutageOpen {
                service: "web".into(),
                started_at: T0 + 60
            }
        );
        assert!(!run(&mut state, State::Down, T0 + 120).iter().any(Op::is_transition));
        assert!(!run(&mut state, State::Unknown, T0 + 180).iter().any(Op::is_transition));
        let ops = run(&mut state, State::Up, T0 + 240);
        assert_eq!(
            ops[0],
            Op::OutageClose {
                service: "web".into(),
                started_at: T0 + 60,
                ended_at: T0 + 240
            }
        );
        let e = entry(&state);
        assert_eq!(
            (e.checks, e.up_checks, e.unknown_checks, e.down_seconds),
            (5, 2, 1, 180)
        );
        assert_eq!(e.outage_started_at, None);
    }

    #[test]
    fn restart_with_existing_state_keeps_open_outage() {
        let mut state = LocalState::default();
        run(&mut state, State::Down, T0);
        let saved = serde_json::to_vec(&state).unwrap();
        let mut restored: LocalState = serde_json::from_slice(&saved).unwrap();
        // Collector stopped ten minutes: the gap is not counted as downtime.
        let ops = run(&mut restored, State::Down, T0 + 600);
        assert!(!ops.iter().any(Op::is_transition));
        assert_eq!(entry(&restored).down_seconds, 0);
        assert_eq!(entry(&restored).outage_started_at, Some(T0));
        let ops = run(&mut restored, State::Up, T0 + 660);
        assert_eq!(
            ops[0],
            Op::OutageClose {
                service: "web".into(),
                started_at: T0,
                ended_at: T0 + 660
            }
        );
        assert_eq!(entry(&restored).down_seconds, 60);
    }

    #[test]
    fn utc_day_change_finalizes_previous_day() {
        let midnight = clock::day_start(T0) + DAY;
        let mut state = LocalState::default();
        run(&mut state, State::Up, midnight - 120);
        run(&mut state, State::Down, midnight - 60);
        let ops = run(&mut state, State::Down, midnight + 30);
        assert_eq!(
            ops,
            vec![
                Op::Daily {
                    service: "web".into(),
                    day: midnight - DAY,
                    checks: 2,
                    up_checks: 1,
                    unknown_checks: 0,
                    down_seconds: 60
                },
                Op::Daily {
                    service: "web".into(),
                    day: midnight,
                    checks: 1,
                    up_checks: 0,
                    unknown_checks: 0,
                    down_seconds: 30
                },
            ]
        );
        assert_eq!(clock::date(midnight), "2026-12-12");
    }

    #[test]
    fn same_second_or_clock_going_back_is_ignored() {
        let mut state = LocalState::default();
        run(&mut state, State::Up, T0);
        assert!(run(&mut state, State::Down, T0).is_empty());
        assert!(run(&mut state, State::Down, T0 - 10).is_empty());
        assert_eq!(entry(&state).checks, 1);
    }

    #[test]
    fn removed_services_leave_the_state() {
        let mut state = LocalState::default();
        run(&mut state, State::Up, T0);
        advance(
            &mut state,
            "acme",
            &[Observation {
                id: "api".into(),
                state: State::Up,
                checked_at: None,
            }],
            T0 + 60,
            300,
        );
        assert!(!state.tenants["acme"].contains_key("web"));
    }
}
