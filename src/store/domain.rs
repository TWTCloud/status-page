use super::{domain_settings, engine::enqueue_monitor, monitors, OrgScope, Store};
use crate::clock::{self, DAY};
use crate::crypto::Key;
use crate::error::{Context, Result};
use crate::monitor::{DomainSpec, Kind};
use crate::probe::rdap::{DomainStatus, Rdap, Registration};
use crate::probe::ProbeCtx;
use crate::public_snapshot::Clock;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::{sync::watch, time};

#[cfg(test)]
mod tests;

const THRESHOLDS: [u16; 5] = [60, 30, 14, 7, 1];
// A stable UTC minute, spread across the day even for consecutive monitor IDs.
const SCHEDULE: &str = "?1 + ((m.id % 1440) * 557 % 1440) * 60";
const REFRESH_DUE: &str = "c.refresh_pending = 1 AND (c.refresh_attempted_at IS NULL OR c.refresh_attempted_at < ?1)";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Rdap,
    Manual,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Observation {
    checked_at: i64,
    expires_on: Option<String>,
    source: Option<Source>,
    registry_read: bool,
    statuses: Vec<DomainStatus>,
}

impl Observation {
    fn new(now: i64, spec: &DomainSpec, registry: Option<Registration>) -> Self {
        let registry_read = registry.is_some();
        let (expires_on, source) = match registry.as_ref().and_then(|registration| registration.expiry) {
            Some(date) => (Some(date.to_string()), Some(Source::Rdap)),
            None => {
                let date = spec.manual_expiry.clone();
                let source = date.as_ref().map(|_| Source::Manual);
                (date, source)
            }
        };
        Self {
            checked_at: now,
            expires_on,
            source,
            registry_read,
            statuses: registry.map_or_else(Vec::new, |registration| registration.statuses),
        }
    }

    fn days_left(&self) -> Option<u16> {
        let date = self.expires_on.as_deref()?;
        let deadline = clock::parse_stamp(&format!("{date}T00:00:00Z"))?;
        let days = (deadline - clock::day_start(self.checked_at)) / DAY;
        u16::try_from(days).ok().filter(|days| *days > 0)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Alert {
    Expiry { expires_on: String, days: u16 },
    Status(DomainStatus),
    SettingsChanged(domain_settings::Change),
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Event {
    pub org_id: i64,
    pub monitor_id: i64,
    pub time: i64,
    pub host: String,
    pub domain_alert: Alert,
}

pub(crate) fn observation_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Option<Observation>> {
    let value = conn
        .query_row(
            "SELECT observation FROM monitor_domain_check WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    value
        .map(|value| serde_json::from_str(&value).or_code("invalid domain observation"))
        .transpose()
}

pub(super) fn configuration_changed(scope: &OrgScope, tx: &Transaction<'_>, id: i64, host_changed: bool) -> Result<()> {
    tx.execute(
        "UPDATE monitor_domain_check SET observation = NULL, refresh_pending = 1,
                alerted_statuses = CASE WHEN ?3 THEN '[]' ELSE alerted_statuses END,
                rdap_expires_on = CASE WHEN ?3 THEN NULL ELSE rdap_expires_on END
         WHERE org_id = ?1 AND monitor_id = ?2",
        params![scope.org_id, id, host_changed],
    )?;
    tx.execute(
        "DELETE FROM notification_outbox WHERE org_id = ?1 AND monitor_id = ?2
         AND (?3 OR json_type(payload, '$.domain_alert.expiry') IS NOT NULL)",
        params![scope.org_id, id, host_changed],
    )?;
    if host_changed {
        domain_settings::configure_in(scope, tx, id, None)?;
        tx.execute(
            "DELETE FROM monitor_domain_notice WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, id],
        )?;
    }
    Ok(())
}

fn eligible_monitors() -> String {
    format!(
        "FROM monitor AS m
         JOIN organization AS o ON o.id = m.org_id AND o.suspended_at IS NULL
         LEFT JOIN monitor_domain_check AS c ON c.org_id = m.org_id AND c.monitor_id = m.id
         WHERE m.kind = 'domain' AND m.active = 1 AND m.created_at <= ?2
           AND (c.attempted_at IS NULL OR (c.attempted_at < ?2
             AND (({REFRESH_DUE}) OR (c.attempted_at < ?1 AND {SCHEDULE} <= ?2))))"
    )
}

async fn due(store: &Store, now: i64) -> Result<Vec<(OrgScope, i64)>> {
    store
        .read(move |conn| {
            let mut query = conn.prepare(&format!(
                "SELECT m.org_id, m.id {}
                 ORDER BY (c.attempted_at IS NOT NULL AND c.refresh_pending = 0), {SCHEDULE}, m.id LIMIT 16",
                eligible_monitors()
            ))?;
            let rows = query.query_map(params![clock::day_start(now), now], |row| {
                Ok((OrgScope { org_id: row.get(0)? }, row.get(1)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
}

fn claim(tx: &Transaction<'_>, scope: OrgScope, key: &Key, id: i64, now: i64) -> Result<Option<DomainSpec>> {
    // Reserve before I/O, including the one extra refresh allowed after an edit each UTC day.
    let claimed = tx.execute(
        &format!(
            "INSERT INTO monitor_domain_check (org_id, monitor_id, attempted_at, refresh_attempted_at)
             SELECT m.org_id, m.id, ?2, CASE WHEN {REFRESH_DUE} THEN ?2 END {}
               AND m.org_id = ?3 AND m.id = ?4
             ON CONFLICT (org_id, monitor_id) DO UPDATE SET attempted_at = excluded.attempted_at, refresh_pending = 0,
               refresh_attempted_at = coalesce(excluded.refresh_attempted_at, monitor_domain_check.refresh_attempted_at)",
            eligible_monitors()
        ),
        params![clock::day_start(now), now, scope.org_id, id],
    )?;
    if claimed == 0 {
        return Ok(None);
    }
    match monitors::get_in(&scope, tx, key, id)?.kind {
        Kind::Domain(spec) => Ok(Some(spec)),
        _ => Ok(None),
    }
}

fn record(
    tx: &Transaction<'_>,
    scope: OrgScope,
    key: &Key,
    id: i64,
    spec: &DomainSpec,
    mut observation: Observation,
) -> Result<()> {
    let now = observation.checked_at;
    let alerted = tx
        .query_row(
            "SELECT c.alerted_statuses, c.rdap_expires_on FROM monitor_domain_check AS c
             JOIN monitor AS m ON m.org_id = c.org_id AND m.id = c.monitor_id
             JOIN organization AS o ON o.id = c.org_id AND o.suspended_at IS NULL
             WHERE c.org_id = ?1 AND c.monitor_id = ?2 AND c.attempted_at = ?3 AND m.active = 1",
            params![scope.org_id, id, now],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let Some((alerted, mut rdap_expires_on)) = alerted else {
        return Ok(());
    };
    if !matches!(monitors::get_in(&scope, tx, key, id)?.kind, Kind::Domain(current) if current == *spec) {
        return Ok(());
    }

    match observation.source {
        Some(Source::Rdap) => rdap_expires_on.clone_from(&observation.expires_on),
        Some(Source::Manual) if observation.expires_on < rdap_expires_on => {
            // A failed read must not revive reminders for a date the registry superseded.
            observation.expires_on = None;
            observation.source = None;
        }
        _ => {}
    }

    let enqueue = |domain_alert| {
        let payload = serde_json::to_string(&Event {
            org_id: scope.org_id,
            monitor_id: id,
            time: now,
            host: spec.host.clone(),
            domain_alert,
        })
        .or_code("cannot encode domain notification")?;
        enqueue_monitor(&scope, tx, id, &payload, now)
    };

    let mut alerted: Vec<DomainStatus> = serde_json::from_str(&alerted).or_code("invalid domain alert state")?;
    if observation.registry_read {
        alerted.retain(|status| observation.statuses.contains(status));
        for &status in &observation.statuses {
            if !alerted.contains(&status) && enqueue(Alert::Status(status))? > 0 {
                alerted.push(status);
            }
        }
    }
    if let Some(expires_on) = &observation.expires_on {
        // A newly observed date supersedes reminders still waiting for delivery.
        tx.execute(
            "DELETE FROM notification_outbox WHERE org_id = ?1 AND monitor_id = ?2
             AND json_extract(payload, '$.domain_alert.expiry.expires_on') <> ?3",
            params![scope.org_id, id, expires_on],
        )?;
        // Report the closest milestone if several passed while checks were unavailable.
        let days = observation.days_left();
        let threshold = THRESHOLDS
            .into_iter()
            .rev()
            .find(|threshold| days.is_some_and(|days| days <= *threshold));
        if let Some((days, threshold)) = days.zip(threshold) {
            let already_sent: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM monitor_domain_notice
                 WHERE org_id = ?1 AND monitor_id = ?2 AND expires_on = ?3 AND days <= ?4)",
                params![scope.org_id, id, expires_on, threshold],
                |row| row.get(0),
            )?;
            if !already_sent
                && enqueue(Alert::Expiry {
                    expires_on: expires_on.clone(),
                    days,
                })? > 0
            {
                tx.execute(
                    "INSERT INTO monitor_domain_notice (org_id, monitor_id, expires_on, days) VALUES (?1, ?2, ?3, ?4)",
                    params![scope.org_id, id, expires_on, threshold],
                )?;
            }
        }
    }

    tx.execute(
        "UPDATE monitor_domain_check SET observation = ?3, alerted_statuses = ?4, rdap_expires_on = ?5
         WHERE org_id = ?1 AND monitor_id = ?2",
        params![
            scope.org_id,
            id,
            serde_json::to_string(&observation).or_code("cannot encode domain observation")?,
            serde_json::to_string(&alerted).or_code("cannot encode domain alert state")?,
            rdap_expires_on,
        ],
    )?;
    Ok(())
}

pub(crate) async fn run(store: &Store, key: &Key, ctx: &ProbeCtx, clock: &Clock, mut stop: watch::Receiver<bool>) {
    let rdap = Rdap::default();
    let mut ticks = time::interval(Duration::from_secs(30));
    ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    tokio::select! {
        biased;
        _ = stop.wait_for(|requested| *requested) => {}
        _ = async {
            loop {
                ticks.tick().await;
                let Ok(due) = due(store, clock()).await else {
                    tracing::warn!("cannot read domain check schedule");
                    continue;
                };
                for (scope, id) in due {
                    let now = clock();
                    let key_for_claim = key.clone();
                    let claimed = store.write(move |tx| {
                        let Some(spec) = claim(tx, scope, &key_for_claim, id, now)? else {
                            return Ok(None);
                        };
                        let watch = domain_settings::watch_in(&scope, tx, id)?;
                        Ok(Some((spec, watch)))
                    }).await;
                    let (spec, watch) = match claimed {
                        Ok(Some(claimed)) => claimed,
                        Ok(None) => continue,
                        Err(_) => {
                            tracing::warn!("cannot claim domain check");
                            continue;
                        }
                    };
                    let expiry = async {
                        let registry = rdap.lookup(scope.org_id, &spec.host, ctx, store, now).await;
                        let observation = Observation::new(now, &spec, registry);
                        let key = key.clone();
                        let spec = spec.clone();
                        if store.write(move |tx| record(tx, scope, &key, id, &spec, observation)).await.is_err() {
                            tracing::warn!("cannot save domain check");
                        }
                    };
                    let dns = async {
                        if let Some(watch) = watch {
                            if domain_settings::check(store, &ctx.targets, scope, id, &spec.host, now, watch).await.is_err() {
                                tracing::warn!("cannot save domain DNS settings");
                            }
                        }
                    };
                    tokio::join!(expiry, dns);
                }
            }
        } => {}
    }
}
