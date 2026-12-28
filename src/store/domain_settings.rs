use super::{domain, engine::enqueue_monitor, monitors, OrgScope, Store};
use crate::crypto::Key;
use crate::error::{Context, Error, Result};
use crate::monitor::Kind;
use crate::probe::domain_settings::{lookup, Snapshot};
use crate::target_policy::Targets;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::future::Future;
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Config {
    pub selectors: Vec<String>,
    pub include_addresses: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Settings {
    config: Config,
    reference: Option<Snapshot>,
    change: Option<Change>,
    last_checked_at: Option<i64>,
    dns_read: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Change {
    pub id: i64,
    pub before: Snapshot,
    pub after: Snapshot,
}

pub(super) struct Watch {
    generation: String,
    config: Config,
    reference: Option<Snapshot>,
    pending: Option<Snapshot>,
    pending_at: Option<i64>,
    last_checked_at: Option<i64>,
    dns_read: Option<bool>,
}

pub(crate) fn host_in(scope: &OrgScope, conn: &Connection, key: &Key, id: i64) -> Result<String> {
    match monitors::get_in(scope, conn, key, id)?.kind {
        Kind::Domain(spec) => Ok(spec.host),
        _ => Err(Error::NotFound),
    }
}

pub(super) fn watch_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Option<Watch>> {
    let watch = conn
        .query_row(
            "SELECT generation, config, reference, pending, pending_at, last_checked_at, dns_read
             FROM monitor_domain_settings WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    watch
        .map(
            |(generation, config, reference, pending, pending_at, last_checked_at, dns_read)| {
                let decode = |value: Option<String>| {
                    value
                        .as_deref()
                        .map(|value| serde_json::from_str(value).or_code("invalid DNS snapshot"))
                        .transpose()
                };
                Ok(Watch {
                    generation,
                    config: serde_json::from_str(&config).or_code("invalid DNS settings")?,
                    reference: decode(reference)?,
                    pending: decode(pending)?,
                    pending_at,
                    last_checked_at,
                    dns_read,
                })
            },
        )
        .transpose()
}

pub(crate) fn settings_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Option<Settings>> {
    Ok(watch_in(scope, conn, id)?.map(|watch| {
        let change = watch
            .reference
            .as_ref()
            .zip(watch.pending.as_ref())
            .zip(watch.pending_at)
            .map(|((before, after), id)| Change::new(id, before, after));
        Settings {
            config: watch.config,
            reference: watch.reference.map(visible_snapshot),
            change,
            last_checked_at: watch.last_checked_at,
            dns_read: watch.dns_read,
        }
    }))
}

pub(crate) fn configure_in(scope: &OrgScope, tx: &Transaction<'_>, id: i64, config: Option<Config>) -> Result<bool> {
    let config_enabled = config.is_some();
    let changed = match config {
        Some(config) => tx.execute(
            "INSERT INTO monitor_domain_settings (org_id, monitor_id, generation, config)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (org_id, monitor_id) DO UPDATE SET generation = excluded.generation, config = excluded.config,
                reference = NULL, pending = NULL, pending_at = NULL, last_checked_at = NULL, dns_read = NULL
             WHERE config <> excluded.config",
            params![
                scope.org_id,
                id,
                Uuid::new_v4().to_string(),
                serde_json::to_string(&config).or_code("cannot encode DNS settings")?
            ],
        )?,
        None => tx.execute(
            "DELETE FROM monitor_domain_settings WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, id],
        )?,
    };
    if changed > 0 {
        if config_enabled {
            tx.execute(
                "UPDATE monitor_domain_check SET refresh_pending = 1 WHERE org_id = ?1 AND monitor_id = ?2",
                params![scope.org_id, id],
            )?;
        }
        tx.execute(
            "DELETE FROM notification_outbox WHERE org_id = ?1 AND monitor_id = ?2
             AND json_type(payload, '$.domain_alert.settings_changed') IS NOT NULL",
            params![scope.org_id, id],
        )?;
    }
    Ok(changed > 0)
}

pub(crate) fn accept_in(scope: &OrgScope, tx: &Transaction<'_>, id: i64, change_id: i64) -> Result<bool> {
    // Invalidate reads that started before the reference was changed.
    Ok(tx.execute(
        "UPDATE monitor_domain_settings SET reference = pending, pending = NULL, pending_at = NULL, generation = ?4
         WHERE org_id = ?1 AND monitor_id = ?2 AND pending_at = ?3",
        params![scope.org_id, id, change_id, Uuid::new_v4().to_string()],
    )? > 0)
}

fn visible_values(key: &str, values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            // Reporting destinations can identify a person. Keep the DNS policy visible.
            let value = if key == "DMARC" {
                value
                    .split(';')
                    .map(|tag| match tag.split_once('=') {
                        Some((name, _))
                            if ["rua", "ruf"]
                                .iter()
                                .any(|field| name.trim().eq_ignore_ascii_case(field)) =>
                        {
                            format!("{name}=[…]")
                        }
                        _ => tag.to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join(";")
            } else {
                value.clone()
            };
            if value.contains('@') || value.contains("%40") {
                return "[…]".into();
            }
            value
                .chars()
                .map(|character| if character.is_control() { ' ' } else { character })
                .collect()
        })
        .collect()
}

fn visible_snapshot(snapshot: Snapshot) -> Snapshot {
    snapshot
        .into_iter()
        .map(|(key, values)| {
            let visible = visible_values(&key, &values);
            (key, visible)
        })
        .collect()
}

impl Change {
    fn new(id: i64, before: &Snapshot, after: &Snapshot) -> Self {
        let mut change = Self {
            id,
            before: Snapshot::new(),
            after: Snapshot::new(),
        };
        for key in before.keys().chain(after.keys()) {
            let previous = before.get(key).map_or(&[][..], Vec::as_slice);
            let current = after.get(key).map_or(&[][..], Vec::as_slice);
            if previous != current && !change.before.contains_key(key) {
                change.before.insert(key.clone(), visible_values(key, previous));
                change.after.insert(key.clone(), visible_values(key, current));
            }
        }
        change
    }
}

async fn confirm<F>(watch: &Watch, mut query: impl FnMut(bool) -> F) -> Option<Snapshot>
where
    F: Future<Output = Option<Snapshot>>,
{
    let first = query(false).await?;
    if watch.pending.is_none() && watch.reference.as_ref() == Some(&first) {
        return Some(first);
    }
    (query(true).await.as_ref() == Some(&first)).then_some(first)
}

fn record(
    tx: &Transaction<'_>,
    scope: OrgScope,
    id: i64,
    host: &str,
    now: i64,
    watch: Watch,
    snapshot: Option<Snapshot>,
) -> Result<()> {
    let checked = tx.execute(
        "UPDATE monitor_domain_settings SET last_checked_at = ?3, dns_read = ?5
         WHERE org_id = ?1 AND monitor_id = ?2 AND generation = ?4
           AND (last_checked_at IS NULL OR last_checked_at < ?3)
           AND EXISTS (
             SELECT 1 FROM monitor_domain_check AS c
             JOIN monitor AS m ON m.org_id = c.org_id AND m.id = c.monitor_id
             JOIN organization AS o ON o.id = c.org_id AND o.suspended_at IS NULL
             WHERE c.org_id = ?1 AND c.monitor_id = ?2 AND c.attempted_at = ?3 AND m.active = 1
           )",
        params![scope.org_id, id, now, watch.generation, snapshot.is_some()],
    )?;
    let Some(snapshot) = snapshot.filter(|_| checked > 0) else {
        return Ok(());
    };
    let encoded = || serde_json::to_string(&snapshot).or_code("cannot encode DNS snapshot");
    match watch.reference {
        None => {
            tx.execute(
                "UPDATE monitor_domain_settings SET reference = ?3 WHERE org_id = ?1 AND monitor_id = ?2",
                params![scope.org_id, id, encoded()?],
            )?;
        }
        Some(reference) if reference == snapshot => {
            if watch.pending.is_some() {
                tx.execute(
                    "UPDATE monitor_domain_settings SET pending = NULL, pending_at = NULL
                     WHERE org_id = ?1 AND monitor_id = ?2",
                    params![scope.org_id, id],
                )?;
            }
        }
        Some(reference) if watch.pending.as_ref() != Some(&snapshot) => {
            tx.execute(
                "UPDATE monitor_domain_settings SET pending = ?3, pending_at = ?4
                 WHERE org_id = ?1 AND monitor_id = ?2",
                params![scope.org_id, id, encoded()?, now],
            )?;
            let event = domain::Event {
                org_id: scope.org_id,
                monitor_id: id,
                time: now,
                host: host.into(),
                domain_alert: domain::Alert::SettingsChanged(Change::new(now, &reference, &snapshot)),
            };
            let payload = serde_json::to_string(&event).or_code("cannot encode DNS notification")?;
            enqueue_monitor(&scope, tx, id, &payload, now)?;
        }
        Some(_) => {}
    }
    Ok(())
}

pub(super) async fn check(
    store: &Store,
    targets: &Targets,
    scope: OrgScope,
    id: i64,
    host: &str,
    now: i64,
    watch: Watch,
) -> Result<()> {
    let snapshot = confirm(&watch, |secondary| {
        lookup(
            targets,
            host,
            &watch.config.selectors,
            watch.config.include_addresses,
            secondary,
        )
    })
    .await;
    let host = host.to_owned();
    store
        .write(move |tx| record(tx, scope, id, &host, now, watch, snapshot))
        .await
}
