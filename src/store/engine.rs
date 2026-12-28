use super::{monitors, OrgScope, Store};
use crate::collector_contract::ScopedAssignment;
use crate::crypto::Key;
use crate::engine::push::{PushError, PushGrant};
use crate::engine::retention::{Cutoff, BATCH_SIZE};
use crate::engine::stats::{Bucket, Stats};
use crate::engine::{cert, Beat, Checkpoint, Notify, Sink, Status};
use crate::error::{Context, Error, Result};
use crate::monitor::Monitor;
use crate::probe::TlsInfo;
use async_trait::async_trait;
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone)]
pub struct StoreSink {
    store: Store,
}

/// Certificate metadata observed in an accepted heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedCertificate {
    pub info: TlsInfo,
    pub observed_at: i64,
}

pub struct EngineSettings {
    pub max_concurrent_checks: usize,
    pub keep_data_days: u16,
}

/// Durable handoff to the outbox worker. Channel secrets are loaded at delivery.
#[derive(Debug, Serialize, Deserialize)]
pub struct OutboxEvent {
    pub beat: Beat,
    pub notify: Notify,
}

impl Store {
    pub async fn latest_certificate(&self, scope: &OrgScope, id: i64) -> Result<Option<ObservedCertificate>> {
        let scope = *scope;
        self.read(move |conn| latest_certificate_in(&scope, conn, id)).await
    }

    pub async fn engine_settings(&self) -> Result<EngineSettings> {
        self.read(|conn| {
            let read = |key| -> Result<u16> {
                let value: String = conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0))?;
                value.parse().or_code("invalid engine setting")
            };
            let cap = read("max_concurrent_checks")?;
            let days = read("keep_data_days")?;
            if !(1..=512).contains(&cap) || days > 3650 {
                return Err(Error::Code("engine settings are out of range"));
            }
            Ok(EngineSettings {
                max_concurrent_checks: usize::from(cap),
                keep_data_days: days,
            })
        })
        .await
    }

    pub async fn local_monitors(&self, key: &Key) -> Result<Vec<Monitor>> {
        let key = key.clone();
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            let mut statement =
                snapshot.prepare("SELECT id FROM organization WHERE suspended_at IS NULL ORDER BY id")?;
            let scopes = statement.query_map([], |row| Ok(OrgScope { org_id: row.get(0)? }))?;
            let mut monitors = Vec::new();
            for scope in scopes {
                monitors.extend(monitors::list_active_local_in(&scope?, &snapshot, &key)?);
            }
            Ok(monitors)
        })
        .await
    }

    pub async fn has_encrypted_configuration(&self) -> Result<bool> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM monitor)
                     OR EXISTS(SELECT 1 FROM notification)
                     OR EXISTS(SELECT 1 FROM sms_gateway)
                     OR EXISTS(SELECT 1 FROM browser_push_key)
                     OR EXISTS(SELECT 1 FROM page_subscriber)
                     OR EXISTS(SELECT 1 FROM page_delivery WHERE request IS NOT NULL)
                     OR EXISTS(SELECT 1 FROM account WHERE totp_seed IS NOT NULL)
                     OR EXISTS(SELECT 1 FROM account_challenge WHERE sealed_payload IS NOT NULL)
                     OR EXISTS(SELECT 1 FROM mail_job WHERE payload IS NOT NULL)
                     OR EXISTS(SELECT 1 FROM platform_settings WHERE smtp IS NOT NULL OR oidc IS NOT NULL)",
                [],
                |r| r.get(0),
            )?)
        })
        .await
    }
}

impl StoreSink {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub async fn is_current_local(&self, assignment: ScopedAssignment) -> Result<bool> {
        self.store
            .read(move |conn| {
                Ok(local_placement(conn, &assignment.scope, assignment.monitor_id)?
                    == Some((assignment.location_id, assignment.generation.get())))
            })
            .await
    }

    pub async fn restore_local_assignment(&self, assignment: ScopedAssignment) -> Result<Checkpoint> {
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                if local_placement(&tx, &assignment.scope, assignment.monitor_id)?
                    != Some((assignment.location_id, assignment.generation.get()))
                {
                    return Err(Error::NotFound);
                }
                restore_in(&assignment.scope, &tx, assignment.monitor_id)
            })
            .await
    }

    /// The scheduler binds the assignment before probe I/O. Verify that same
    /// placement again when committing the result, including after a move back.
    pub async fn record_local_assignment(
        &self,
        assignment: ScopedAssignment,
        beat: Beat,
        notify: Option<Notify>,
        tls: Option<TlsInfo>,
    ) -> Result<()> {
        if assignment.scope.org_id != beat.org_id || assignment.monitor_id != beat.monitor_id {
            return Err(Error::NotFound);
        }
        self.write_local_beat(beat, notify, tls, Some(assignment)).await
    }

    async fn write_local_beat(
        &self,
        beat: Beat,
        notify: Option<Notify>,
        tls: Option<TlsInfo>,
        assignment: Option<ScopedAssignment>,
    ) -> Result<()> {
        if beat.uuid.is_nil() {
            return Err(Error::Code("heartbeat UUID is missing"));
        }
        let scope = OrgScope { org_id: beat.org_id };
        let id = beat.monitor_id;
        let result = self
            .store
            .write(move |tx| record_local(&scope, tx, beat, notify, tls.as_ref(), assignment))
            .await;
        self.track_write(&scope, id, !matches!(result, Ok(()) | Err(Error::NotFound)));
        result
    }

    fn track_write(&self, scope: &OrgScope, id: i64, failed: bool) {
        let mut errors = self.store.failed_heartbeats.lock().expect("heartbeat health mutex");
        if failed {
            errors.insert((scope.org_id, id));
        } else {
            errors.remove(&(scope.org_id, id));
        }
    }

    pub async fn stats(&self, scope: &OrgScope, id: i64, bucket: Bucket, time: i64) -> Result<Stats> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                let table = stat_table(bucket);
                conn.query_row(
                    &format!(
                        "SELECT up, down, maintenance, ping_avg, ping_min, ping_max FROM {table}
                     WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp = ?3"
                    ),
                    params![scope.org_id, id, bucket.start(time)],
                    |row| {
                        Ok(Stats {
                            up: row.get(0)?,
                            down: row.get(1)?,
                            maintenance: row.get(2)?,
                            ping_avg: row.get(3)?,
                            ping_min: row.get(4)?,
                            ping_max: row.get(5)?,
                        })
                    },
                )
                .optional()?
                .ok_or(Error::NotFound)
            })
            .await
    }
}

#[async_trait]
impl Sink for StoreSink {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        self.record_with_tls(beat, notify, None).await
    }

    async fn record_with_tls(&self, beat: Beat, notify: Option<Notify>, tls: Option<TlsInfo>) -> Result<()> {
        self.write_local_beat(beat, notify, tls, None).await
    }

    async fn record_push(
        &self,
        beat: Beat,
        notify: Option<Notify>,
        grant: PushGrant,
    ) -> std::result::Result<(), PushError> {
        let scope = OrgScope { org_id: grant.org_id };
        let id = grant.monitor_id;
        if beat.org_id != scope.org_id || beat.monitor_id != id {
            return Err(PushError::NotFound);
        }
        let recorded = self
            .store
            .write(move |tx| {
                // A revoked token or a paused monitor may have changed while the push was queued.
                match super::push::authorize(tx, grant.fingerprint, id)? {
                    Ok(current) if current.org_id == scope.org_id => {}
                    Ok(_) => return Ok(Err(PushError::NotFound)),
                    Err(error) => return Ok(Err(error)),
                }
                tx.execute(
                    "UPDATE api_token SET last_used_at = ?4 WHERE org_id = ?1 AND monitor_id = ?2 AND hash = ?3
                     AND (last_used_at IS NULL OR last_used_at <= ?4 - 60)",
                    params![scope.org_id, id, grant.fingerprint.as_slice(), beat.time],
                )?;
                record_local(&scope, tx, beat, notify, None, None)?;
                Ok(Ok(()))
            })
            .await;
        match recorded {
            Ok(Ok(())) => {
                self.track_write(&scope, id, false);
                Ok(())
            }
            Ok(Err(error)) => Err(error),
            Err(error) => {
                self.track_write(&scope, id, true);
                Err(PushError::Storage(error))
            }
        }
    }

    async fn last_beats(&self, monitor_ids: &[i64]) -> Result<Vec<Beat>> {
        // Registry IDs are global. Resolve each owner before querying its history.
        let ids = monitor_ids.to_vec();
        self.store
            .read(move |conn| {
                let snapshot = conn.unchecked_transaction()?;
                let mut owner = snapshot.prepare("SELECT org_id FROM monitor WHERE id = ?1")?;
                let mut beats = Vec::new();
                for id in ids {
                    if let Some(scope) = owner
                        .query_row([id], |r| Ok(OrgScope { org_id: r.get(0)? }))
                        .optional()?
                    {
                        if let Some(beat) = last_beat(&scope, &snapshot, id)? {
                            beats.push(beat);
                        }
                    }
                }
                Ok(beats)
            })
            .await
    }

    async fn restore(&self, monitor: &Monitor) -> Result<Checkpoint> {
        let scope = OrgScope { org_id: monitor.org_id };
        let id = monitor.id;
        self.store
            .read(move |conn| {
                let snapshot = conn.unchecked_transaction()?;
                restore_in(&scope, &snapshot, id)
            })
            .await
    }

    async fn prune_batch(&self, cutoff: Cutoff) -> Result<usize> {
        self.store
            .write(move |tx| {
                let (table, column, time) = match cutoff {
                    Cutoff::Heartbeats(time) => ("heartbeat", "time", time),
                    Cutoff::Stats(bucket, time) => (stat_table(bucket), "timestamp", time),
                };
                let mut orgs = tx.prepare("SELECT id FROM organization ORDER BY id")?;
                let scopes = orgs.query_map([], |r| Ok(OrgScope { org_id: r.get(0)? }))?;
                let mut delete = tx.prepare(&format!(
                    "DELETE FROM {table} WHERE org_id = ?1 AND rowid IN
                 (SELECT rowid FROM {table} WHERE org_id = ?1 AND {column} < ?2 ORDER BY {column} LIMIT ?3)"
                ))?;
                let mut total = 0;
                for scope in scopes {
                    total += delete.execute(params![scope?.org_id, time, (BATCH_SIZE - total) as i64])?;
                    if total == BATCH_SIZE {
                        break;
                    }
                }
                Ok(total)
            })
            .await
    }
}

pub(super) fn latest_certificate_in(
    scope: &OrgScope,
    conn: &Connection,
    id: i64,
) -> Result<Option<ObservedCertificate>> {
    Ok(conn
        .query_row(
            "SELECT subject, issuer, not_after, fingerprint_sha256, observed_at
             FROM monitor_tls WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, id],
            |row| {
                Ok(ObservedCertificate {
                    info: TlsInfo {
                        subject: row.get(0)?,
                        issuer: row.get(1)?,
                        not_after: row.get(2)?,
                        fingerprint_sha256: row.get(3)?,
                    },
                    observed_at: row.get(4)?,
                })
            },
        )
        .optional()?)
}

fn last_beat(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Option<Beat>> {
    // Insertion order survives wall-clock regressions and pushes in the same second.
    let row = conn
        .query_row(
            "SELECT uuid, time, status, msg, ping_ms, important, duration_s, retries
         FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND assignment_generation = (
             SELECT m.assignment_generation FROM monitor m JOIN location l ON l.id = m.location_id
             WHERE m.org_id = ?1 AND m.id = ?2 AND l.kind = 'local'
         ) ORDER BY rowid DESC LIMIT 1",
            params![scope.org_id, id],
            |r| decode_beat(scope, id, r),
        )
        .optional()?;
    row.transpose()
}

fn restore_in(scope: &OrgScope, snapshot: &Connection, id: i64) -> Result<Checkpoint> {
    let Some(beat) = last_beat(scope, snapshot, id)? else {
        return Ok(Checkpoint::default());
    };
    let mut checkpoint = Checkpoint::from_last(&beat);
    if !beat.important {
        let important = snapshot
            .query_row(
                "SELECT time, status FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND important = 1
         AND assignment_generation = (SELECT assignment_generation FROM monitor WHERE org_id = ?1 AND id = ?2)
         ORDER BY rowid DESC LIMIT 1",
                params![scope.org_id, id],
                |r| Ok((r.get(0)?, r.get::<_, u8>(1)?)),
            )
            .optional()?;
        if let Some((time, status)) = important {
            checkpoint.state.last_important_at = Some(time);
            checkpoint.state.status = Some(Status::try_from(status)?);
        }
    }
    if beat.status == Status::Down {
        let count: i64 = snapshot.query_row(
            "SELECT count(*) FROM heartbeat
         WHERE org_id = ?1 AND monitor_id = ?2
         AND assignment_generation = (SELECT assignment_generation FROM monitor WHERE org_id = ?1 AND id = ?2)
         AND rowid > coalesce(
           (SELECT rowid FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND status <> 0
            AND assignment_generation = (SELECT assignment_generation FROM monitor WHERE org_id = ?1 AND id = ?2)
            ORDER BY rowid DESC LIMIT 1), 0)",
            params![scope.org_id, id],
            |r| r.get(0),
        )?;
        checkpoint.state.down_count = u32::try_from(count).unwrap_or(u32::MAX);
    }
    Ok(checkpoint)
}

fn decode_beat(scope: &OrgScope, id: i64, row: &Row<'_>) -> rusqlite::Result<Result<Beat>> {
    let uuid: String = row.get(0)?;
    let status: u8 = row.get(2)?;
    let mut beat = Beat {
        uuid: Uuid::nil(),
        org_id: scope.org_id,
        monitor_id: id,
        time: row.get(1)?,
        status: Status::Down,
        msg: row.get(3)?,
        ping_ms: row.get(4)?,
        important: row.get(5)?,
        duration_s: row.get(6)?,
        retries: row.get(7)?,
    };
    Ok((|| {
        beat.uuid = Uuid::parse_str(&uuid).or_code("invalid heartbeat UUID")?;
        beat.status = Status::try_from(status)?;
        Ok(beat)
    })())
}

fn local_placement(conn: &Connection, scope: &OrgScope, id: i64) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .query_row(
            "SELECT m.location_id, m.assignment_generation FROM monitor m JOIN location l ON l.id = m.location_id
         JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL
         WHERE m.org_id = ?1 AND m.id = ?2 AND m.active = 1 AND l.kind = 'local'",
            (scope.org_id, id),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn record_local(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    beat: Beat,
    notify: Option<Notify>,
    tls: Option<&TlsInfo>,
    assignment: Option<ScopedAssignment>,
) -> Result<()> {
    let (location, generation) = local_placement(tx, scope, beat.monitor_id)?.ok_or(Error::NotFound)?;
    if assignment.is_some_and(|expected| expected.location_id != location || expected.generation.get() != generation) {
        return Err(Error::NotFound);
    }
    let policy = BeatWrite {
        generation,
        delivered_at: beat.time,
        live: true,
    };
    record_in(scope, tx, beat, notify, tls, policy)?;
    Ok(())
}

pub(super) struct BeatWrite {
    pub generation: i64,
    pub delivered_at: i64,
    pub live: bool,
}

pub(super) fn record_in(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    beat: Beat,
    notify: Option<Notify>,
    tls: Option<&TlsInfo>,
    policy: BeatWrite,
) -> Result<bool> {
    let inserted = tx.execute(
        "INSERT INTO heartbeat (uuid, org_id, monitor_id, time, status, msg, ping_ms, important, duration_s, retries,
                                assignment_generation, incident_eligible)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
         FROM monitor WHERE org_id = ?2 AND id = ?3 AND active = 1 AND assignment_generation = ?11
         ON CONFLICT(uuid) DO NOTHING",
        params![
            beat.uuid.to_string(),
            scope.org_id,
            beat.monitor_id,
            beat.time,
            beat.status as u8,
            beat.msg,
            beat.ping_ms,
            beat.important,
            beat.duration_s,
            beat.retries,
            policy.generation,
            policy.live,
        ],
    )?;
    if inserted == 0 {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND uuid = ?3)",
            params![scope.org_id, beat.monitor_id, beat.uuid.to_string()],
            |r| r.get(0),
        )?;
        return if exists { Ok(false) } else { Err(Error::NotFound) };
    }
    for bucket in Bucket::ALL {
        add_stats(scope, tx, bucket, &beat)?;
    }
    if !policy.live {
        return Ok(true);
    }
    if let Some(notify) = notify {
        enqueue(scope, tx, &beat, notify, policy.delivered_at)?;
    }
    if let Some(tls) = tls {
        tx.execute(
            "INSERT INTO monitor_tls (org_id, monitor_id, subject, issuer, not_after, fingerprint_sha256, observed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(monitor_id) DO UPDATE SET
                 subject = excluded.subject, issuer = excluded.issuer, not_after = excluded.not_after,
                 fingerprint_sha256 = excluded.fingerprint_sha256, observed_at = excluded.observed_at
             WHERE org_id = excluded.org_id",
            params![
                scope.org_id,
                beat.monitor_id,
                tls.subject,
                tls.issuer,
                tls.not_after,
                tls.fingerprint_sha256,
                beat.time
            ],
        )?;
        if beat.status != Status::Maintenance && tls.not_after > beat.time {
            enqueue_certificate_notices(scope, tx, &beat, tls, policy.delivered_at)?;
        }
    }
    Ok(true)
}

pub(super) fn enqueue(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    beat: &Beat,
    notify: Notify,
    delivered_at: i64,
) -> Result<()> {
    let payload = serde_json::to_string(&OutboxEvent {
        beat: beat.clone(),
        notify,
    })
    .or_code("cannot encode notification event")?;
    enqueue_monitor(scope, tx, beat.monitor_id, &payload, delivered_at)?;
    Ok(())
}

pub(super) fn enqueue_monitor(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    monitor_id: i64,
    payload: &str,
    delivered_at: i64,
) -> Result<usize> {
    Ok(tx.execute(
        "INSERT INTO notification_outbox(org_id, monitor_id, notification_id, payload, created_at, next_attempt_at)
         SELECT link.org_id, link.monitor_id, link.notification_id, ?3, ?4, ?4
         FROM monitor_notification AS link
         JOIN notification AS channel ON channel.org_id = link.org_id AND channel.id = link.notification_id
         WHERE link.org_id = ?1 AND link.monitor_id = ?2 AND channel.enabled = 1",
        params![scope.org_id, monitor_id, payload, delivered_at],
    )?)
}

fn enqueue_certificate_notices(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    beat: &Beat,
    tls: &TlsInfo,
    delivered_at: i64,
) -> Result<()> {
    let enabled: bool = tx.query_row(
        "SELECT expiry_notification AND EXISTS(
             SELECT 1 FROM monitor_notification AS link
             JOIN notification AS channel ON channel.org_id = link.org_id AND channel.id = link.notification_id
             WHERE link.org_id = ?1 AND link.monitor_id = ?2 AND channel.enabled = 1
         ) FROM monitor WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, beat.monitor_id],
        |row| row.get(0),
    )?;
    if !enabled {
        return Ok(());
    }

    let setting: String = tx.query_row(
        "SELECT value FROM setting WHERE key = 'tls_expiry_notify_days'",
        [],
        |row| row.get(0),
    )?;
    let thresholds = serde_json::from_str(&setting).or_code("invalid TLS expiry thresholds")?;
    for days in cert::due_thresholds(tls.not_after, beat.time, thresholds) {
        // Commit the marker with its outbox rows so a failed enqueue can be retried.
        let inserted = tx.execute(
            "INSERT INTO cert_notice (org_id, monitor_id, fingerprint, days)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT (monitor_id, fingerprint, days) DO NOTHING",
            params![scope.org_id, beat.monitor_id, tls.fingerprint_sha256, days],
        )?;
        if inserted != 0 {
            enqueue(
                scope,
                tx,
                beat,
                Notify::Certificate {
                    not_after: tls.not_after,
                },
                delivered_at,
            )?;
        }
    }
    Ok(())
}

fn stat_table(bucket: Bucket) -> &'static str {
    match bucket {
        Bucket::Minute => "stat_minutely",
        Bucket::Hour => "stat_hourly",
        Bucket::Day => "stat_daily",
    }
}

fn add_stats(scope: &OrgScope, tx: &Transaction<'_>, bucket: Bucket, beat: &Beat) -> Result<()> {
    let table = stat_table(bucket);
    let sample = Stats::for_beat(beat);
    tx.prepare(&format!(
        "INSERT INTO {table} (org_id, monitor_id, timestamp, up, down, maintenance, ping_avg, ping_min, ping_max)
         VALUES (:org, :monitor, :time, :up, :down, :maintenance, :avg, :min, :max)
         ON CONFLICT(monitor_id, timestamp) DO UPDATE SET
          up = up + excluded.up, down = down + excluded.down, maintenance = maintenance + excluded.maintenance,
          ping_avg = CASE WHEN excluded.up = 0 THEN ping_avg
                         WHEN up = 0 THEN excluded.ping_avg
                         ELSE (ping_avg * up + excluded.ping_avg) / (up + 1) END,
          ping_min = coalesce(min(ping_min, excluded.ping_min), ping_min, excluded.ping_min),
          ping_max = coalesce(max(ping_max, excluded.ping_max), ping_max, excluded.ping_max)
         WHERE org_id = excluded.org_id"
    ))?
    .execute(named_params! {
        ":org": scope.org_id, ":monitor": beat.monitor_id, ":time": bucket.start(beat.time),
        ":up": sample.up, ":down": sample.down, ":maintenance": sample.maintenance,
        ":avg": sample.ping_avg, ":min": sample.ping_min, ":max": sample.ping_max,
    })?;
    Ok(())
}
