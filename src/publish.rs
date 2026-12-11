//! Public JSON documents, one pair per tenant, built only from that tenant's data.

use crate::clock::{self, DAY};
use crate::config::Tenant;
use crate::db::{History, HISTORY_DAYS};
use crate::error::{Context, Result};
use crate::files;
use crate::probe::State;
use crate::state::ServiceState;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const FORMAT_VERSION: u32 = 1;

pub fn current_name(slug: &str) -> String {
    format!("{slug}.json")
}

pub fn history_name(slug: &str) -> String {
    format!("{slug}-history.json")
}

fn fresh(checked_at: Option<i64>, now: i64, stale_after: i64) -> bool {
    checked_at.is_some_and(|t| (-30..=stale_after).contains(&(now - t)))
}

/// Current state of each configured service; an old reading is `unknown`.
pub fn current(
    tenant: &Tenant,
    services: &BTreeMap<String, ServiceState>,
    collected_at: i64,
    stale_after: i64,
) -> Value {
    let rows: Vec<Value> = tenant
        .services()
        .into_iter()
        .map(|service| {
            let entry = services.get(service.id);
            let checked_at = entry.and_then(|e| e.checked_at);
            let state = match entry {
                Some(e) if fresh(checked_at, collected_at, stale_after) => e.state,
                _ => State::Unknown,
            };
            json!({
                "id": service.id,
                "name": service.name,
                "source": service.source,
                "state": state,
                "checkedAt": checked_at.map(clock::stamp),
                "downSince": entry.and_then(|e| e.outage_started_at).map(clock::stamp),
            })
        })
        .collect();
    json!({
        "version": FORMAT_VERSION,
        "tenant": tenant.slug,
        "name": tenant.name,
        "collectedAt": clock::stamp(collected_at),
        "staleAfterSeconds": stale_after,
        "services": rows,
    })
}

fn uptime(checks: i32, up: i32, unknown: i32) -> Value {
    let known = checks - unknown;
    if known <= 0 {
        return Value::Null;
    }
    json!(((up as f64) * 10_000.0 / known as f64).round() / 100.0)
}

/// 90 daily bars per configured service and the published events.
pub fn history(tenant: &Tenant, data: &History, now: i64) -> Value {
    let rows: HashMap<(&str, &str), _> = data
        .daily
        .iter()
        .map(|r| ((r.service.as_str(), r.day.as_str()), r))
        .collect();
    let today = clock::day_start(now);
    let dates: Vec<String> = (0..HISTORY_DAYS).rev().map(|i| clock::date(today - i * DAY)).collect();
    let services: Vec<Value> = tenant
        .services()
        .into_iter()
        .map(|service| {
            let days: Vec<Value> = dates
                .iter()
                .map(|date| match rows.get(&(service.id, date.as_str())) {
                    Some(r) => json!({"date": date, "uptime": uptime(r.checks, r.up_checks, r.unknown_checks), "downSeconds": r.down_seconds}),
                    None => json!({"date": date, "uptime": null, "downSeconds": null}),
                })
                .collect();
            json!({"id": service.id, "name": service.name, "days": days})
        })
        .collect();
    json!({
        "version": FORMAT_VERSION,
        "tenant": tenant.slug,
        "generatedAt": clock::stamp(now),
        "days": HISTORY_DAYS,
        "services": services,
        "events": data.events,
    })
}

pub fn write(public_dir: &Path, name: &str, document: &Value) -> Result<()> {
    let data = serde_json::to_vec(document).or_code("encode public document")?;
    files::atomic_write(public_dir, name, &data, 0o644, ".tmp-").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DailyRow, Event};
    use crate::testutil;

    #[test]
    fn stale_reading_is_unknown_and_down_since_is_shown() {
        let config = testutil::config(&testutil::temp_dir());
        let tenant = &config.tenants[0];
        let now = 1_796_990_400;
        let entry = |state, checked: Option<i64>, outage| ServiceState {
            state,
            observed_at: now,
            checked_at: checked,
            outage_started_at: outage,
            day: clock::day_start(now),
            checks: 1,
            up_checks: 0,
            unknown_checks: 0,
            down_seconds: 0,
        };
        let ids: Vec<_> = tenant.services().into_iter().map(|s| s.id.to_owned()).collect();
        let mut services = BTreeMap::new();
        services.insert(ids[0].clone(), entry(State::Down, Some(now), Some(now - 60)));
        services.insert(ids[1].clone(), entry(State::Up, Some(now - 301), None));
        let doc = current(tenant, &services, now, 300);
        assert_eq!(doc["services"][0]["state"], "down");
        assert_eq!(doc["services"][0]["downSince"], clock::stamp(now - 60));
        assert_eq!(doc["services"][1]["state"], "unknown");
        assert_eq!(doc["services"][2]["state"], "unknown");
        assert_eq!(doc["services"][2]["checkedAt"], Value::Null);
        assert_eq!(doc["services"][2]["source"], "kuma");
    }

    #[test]
    fn history_has_ninety_days_and_ignores_unknown_checks() {
        let config = testutil::config(&testutil::temp_dir());
        let tenant = &config.tenants[0];
        let now = 1_796_990_400;
        let id = tenant.services()[0].id.to_owned();
        let data = History {
            daily: vec![DailyRow {
                service: id,
                day: clock::date(now),
                checks: 10,
                up_checks: 6,
                unknown_checks: 2,
                down_seconds: 120,
            }],
            events: vec![Event {
                id: "e".into(),
                kind: "incident".into(),
                title: "T".into(),
                state: "resolved".into(),
                starts_at: None,
                ends_at: None,
                created_at: clock::stamp(now),
                updated_at: clock::stamp(now),
                updates: vec![],
            }],
        };
        let doc = history(tenant, &data, now);
        let days = doc["services"][0]["days"].as_array().unwrap();
        assert_eq!(days.len(), 90);
        assert_eq!(days[89]["uptime"], 75.0);
        assert_eq!(days[0]["uptime"], Value::Null);
        assert_eq!(doc["events"][0]["kind"], "incident");
    }
}
