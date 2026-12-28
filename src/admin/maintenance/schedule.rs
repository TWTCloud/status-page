use super::cron::Cron;
use crate::clock::DAY;
use crate::http::admin::{civil_pair, civil_seconds, parse_civil_date, utc_datetime, Zone, LAST_CIVIL_SECOND};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::ToSpan;
use serde::{Deserialize, Serialize};

pub(super) const MAX_DURATION: u32 = 7 * 24 * 60;
pub(super) const MAX_NOW_DURATION: u32 = 24 * 60;

/// Calendar inputs are civil values in the organisation's zone. Resolved
/// occurrences and manual transitions use UTC Unix seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Schedule {
    #[default]
    Manual,
    Single {
        starts: String,
        duration_minutes: u32,
    },
    Interval {
        starts: String,
        every_days: u32,
        duration_minutes: u32,
    },
    Weekdays {
        days: Vec<u8>,
        time: String,
        duration_minutes: u32,
    },
    Monthdays {
        days: Vec<u8>,
        time: String,
        duration_minutes: u32,
    },
    Cron {
        expression: String,
        duration_minutes: u32,
    },
}

impl Schedule {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Single { .. } => "single",
            Self::Interval { .. } => "interval",
            Self::Weekdays { .. } => "weekdays",
            Self::Monthdays { .. } => "monthdays",
            Self::Cron { .. } => "cron",
        }
    }

    pub fn same_single_start(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Single { starts: first, .. }, Self::Single { starts: second, .. }) => {
                local_datetime(first) == local_datetime(second)
            }
            _ => false,
        }
    }

    pub fn compile(&self, zone: Zone, started_at: Option<i64>, ended_at: Option<i64>) -> Result<Timing, &'static str> {
        let (starts, duration) = match self {
            Self::Manual => {
                return Ok(Timing {
                    zone,
                    starts: Starts::Manual(started_at, ended_at),
                    duration: 0,
                })
            }
            Self::Single {
                starts,
                duration_minutes,
            } => {
                let local = local_datetime(starts).ok_or("invalid_start")?;
                (
                    Starts::Single(started_at.or_else(|| resolve(&zone.bundled(), local))),
                    *duration_minutes,
                )
            }
            Self::Interval {
                starts,
                every_days,
                duration_minutes,
            } => {
                let local = local_datetime(starts).ok_or("invalid_start")?;
                if *every_days == 0 {
                    return Err("invalid_interval");
                }
                (
                    Starts::Interval(resolve(&zone.bundled(), local), i64::from(*every_days) * DAY),
                    *duration_minutes,
                )
            }
            Self::Weekdays {
                days,
                time,
                duration_minutes,
            } => (
                Starts::Weekdays(day_mask(days, 7)?, local_time(time).ok_or("invalid_time")?),
                *duration_minutes,
            ),
            Self::Monthdays {
                days,
                time,
                duration_minutes,
            } => (
                Starts::Monthdays(day_mask(days, 31)?, local_time(time).ok_or("invalid_time")?),
                *duration_minutes,
            ),
            Self::Cron {
                expression,
                duration_minutes,
            } => (
                Starts::Cron(Cron::parse(expression).ok_or("invalid_cron")?),
                *duration_minutes,
            ),
        };
        if !(1..=MAX_DURATION).contains(&duration) {
            return Err("invalid_duration");
        }
        Ok(Timing {
            zone,
            starts,
            duration: i64::from(duration) * 60,
        })
    }
}

fn local_datetime(value: &str) -> Option<DateTime> {
    let (date, time) = value.split_once('T')?;
    Some(parse_civil_date(date)?.to_datetime(local_time(time)?))
}

fn local_time(value: &str) -> Option<Time> {
    let (hour, rest) = value.split_once(':')?;
    let (minute, second) = rest.split_once(':').unwrap_or((rest, "0"));
    // Time::new rejects second 60. Jiff's text parser would constrain it to 59.
    Time::new(civil_pair(hour)?, civil_pair(minute)?, civil_pair(second)?, 0).ok()
}

fn day_mask(days: &[u8], max: u8) -> Result<u32, &'static str> {
    if days.is_empty() || days.len() > usize::from(max) || days.iter().any(|day| !(1..=max).contains(day)) {
        return Err("invalid_days");
    }
    let mask = days.iter().fold(0_u32, |mask, day| mask | (1 << day));
    if mask.count_ones() as usize != days.len() {
        return Err("invalid_days");
    }
    Ok(mask)
}

pub(super) fn resolve(zone: &TimeZone, local: DateTime) -> Option<i64> {
    // Rules skip nonexistent civil times and use the earlier instant in a fold.
    let offset = match zone.to_ambiguous_timestamp(local).offset() {
        AmbiguousOffset::Gap { .. } => return None,
        AmbiguousOffset::Fold { before, .. } => before,
        AmbiguousOffset::Unambiguous { offset } => offset,
    };
    Some(civil_seconds(local) - i64::from(offset.seconds()))
}

enum Starts {
    Manual(Option<i64>, Option<i64>),
    Single(Option<i64>),
    Interval(Option<i64>, i64),
    Weekdays(u32, Time),
    Monthdays(u32, Time),
    Cron(Cron),
}

pub(super) struct Timing {
    zone: Zone,
    starts: Starts,
    duration: i64,
}

/// A half-open window. A running manual maintenance has no closing instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Window {
    pub starts_at: i64,
    pub ends_at: Option<i64>,
}

impl Timing {
    /// Find a window intersecting [from, to), with starts restricted to
    /// [min_start, max_start). Reviewing a week never expands a recurrence
    /// beyond the week plus its maximum elapsed duration.
    pub fn intersect(&self, from: i64, to: i64, min_start: i64, max_start: i64) -> Option<Window> {
        let upper = to.min(max_start);
        if from >= to || min_start >= upper {
            return None;
        }
        if let Starts::Manual(start, end) = self.starts {
            let starts_at = start.filter(|start| (min_start..upper).contains(start))?;
            return end.is_none_or(|end| end > from.max(starts_at)).then_some(Window {
                starts_at,
                ends_at: end,
            });
        }
        let lower = min_start.max(from.saturating_sub(self.duration - 1));
        let starts_at = self.first_start(lower, upper)?;
        Some(Window {
            starts_at,
            ends_at: Some(starts_at.checked_add(self.duration)?),
        })
    }

    pub fn active(&self, at: i64) -> Option<Window> {
        self.intersect(at, at.saturating_add(1), i64::MIN, i64::MAX)
    }

    pub fn occurrence(&self, start: i64) -> Option<Window> {
        self.intersect(start, start.checked_add(1)?, start, i64::MAX)
    }

    pub(super) fn moved_start(&self, previous: &Self, start: i64) -> Option<i64> {
        match (&previous.starts, &self.starts) {
            (Starts::Single(_), Starts::Single(next)) => return *next,
            (Starts::Interval(Some(anchor), step), Starts::Interval(Some(next), new_step)) => {
                return next.checked_add(((start - anchor) / step).checked_mul(*new_step)?);
            }
            _ => {}
        }
        if self.occurrence(start).is_some() {
            return Some(start);
        }
        // A recurring occurrence can follow an edit when its local day still identifies it.
        let day = previous.zone.local_at(start)?.0.date();
        let tomorrow = day.tomorrow().ok()?;
        let old_zone = previous.zone.bundled();
        let new_zone = self.zone.bundled();
        if previous.first_start(day_start(&old_zone, day)?, start).is_some()
            || previous
                .first_start(start + 1, day_start(&old_zone, tomorrow)?)
                .is_some()
        {
            return None;
        }
        let end = day_start(&new_zone, tomorrow)?;
        let next = self.first_start(day_start(&new_zone, day)?, end)?;
        self.first_start(next + 1, end).is_none().then_some(next)
    }

    fn first_start(&self, from: i64, to: i64) -> Option<i64> {
        if from >= to {
            return None;
        }
        let range = from..to;
        match &self.starts {
            Starts::Manual(..) => None,
            Starts::Single(start) => start.filter(|start| range.contains(start)),
            Starts::Interval(anchor, step) => {
                let anchor = (*anchor)?;
                let distance = from.checked_sub(anchor)?.max(0);
                let elapsed = distance.div_euclid(*step) + i64::from(distance.rem_euclid(*step) != 0);
                let start = anchor.checked_add(elapsed.checked_mul(*step)?)?;
                range.contains(&start).then_some(start)
            }
            Starts::Weekdays(days, time) => first_local(self.zone, from, to, |date| {
                (days & (1 << date.weekday().to_monday_one_offset()) != 0).then_some(*time)
            }),
            Starts::Monthdays(days, time) => first_local(self.zone, from, to, |date| {
                (days & (1 << date.day()) != 0).then_some(*time)
            }),
            Starts::Cron(cron) => first_local(self.zone, from, to, |date| cron.times(date)),
        }
    }
}

fn first_local<I>(zone: Zone, from: i64, to: i64, times: impl Fn(Date) -> I) -> Option<i64>
where
    I: IntoIterator<Item = Time>,
{
    // All IANA UTC offsets are shorter than a day in either direction.
    // Include the adjacent civil dates even across date-line transitions.
    let earliest = utc_datetime(from.checked_sub(DAY)?)?.date();
    let latest = utc_datetime(to.saturating_add(DAY - 1).min(LAST_CIVIL_SECOND))?.date();
    let range = from..to;
    let zone = zone.bundled();
    earliest
        .series(1.days())
        .take_while(|date| *date <= latest)
        .flat_map(|date| times(date).into_iter().map(move |time| date.to_datetime(time)))
        .filter_map(|local| resolve(&zone, local))
        .find(|start| range.contains(start))
}

pub(super) fn day_start(zone: &TimeZone, date: Date) -> Option<i64> {
    let midnight = date.to_datetime(Time::MIN);
    // A calendar cell starts at the first valid instant of the date even if
    // midnight falls inside a gap. The next transition gives the gap's end.
    let ambiguous = zone.to_ambiguous_timestamp(midnight);
    if let AmbiguousOffset::Gap { after, .. } = ambiguous.offset() {
        let before_gap = ambiguous.earlier().ok()?;
        return zone
            .following(before_gap)
            .find(|transition| transition.offset() == after)
            .map(|transition| transition.timestamp().as_second());
    }
    resolve(zone, midnight)
}

pub(super) fn monday(date: Date) -> Option<Date> {
    date.checked_sub(i64::from(date.weekday().to_monday_zero_offset()).days()).ok()
}
