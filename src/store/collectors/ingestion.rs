use super::{
    authorization::{recheck, Authorized},
    episodes::{complete_replay, prune_receipts_in, prune_replays_in, record_contact_in},
    protocol_error, CollectorStore,
};
use crate::collector_contract::{
    eligibility, AckOutcome, AssignmentGeneration, BatchAck, BeatAck, BeatEnvelope, Capabilities, Diagnostic,
    HeartbeatIngestion, ProtocolResult, ReceivedBatch, ReplayAck, ScopedAssignment,
};
use crate::engine::{Beat, Notify, Status};
use crate::error::{Context, Result};
use crate::http::admin::maintenance::active_in;
use crate::probe::TlsInfo;
use crate::store::{
    engine::{record_in, BeatWrite},
    OrgScope,
};
use async_trait::async_trait;
use aws_lc_rs::digest::{digest, SHA256};
use rusqlite::{params, OptionalExtension, Transaction};

/// For one monitor. A check runs every 20 seconds at most, and again when its settings change.
const MAX_RESULTS_PER_MINUTE: i64 = 10;

#[async_trait]
impl HeartbeatIngestion for CollectorStore {
    async fn ingest(
        &self,
        grant: &crate::collector_contract::AgentGrant,
        batch: ReceivedBatch,
    ) -> ProtocolResult<BatchAck> {
        let grant = grant.clone();
        let key = self.key.clone();
        let clock = self.now.clone();
        let (now, batch) = batch.into_parts();
        self.store
            .write(move |tx| {
                let auth = recheck(tx, &grant, now.max(clock()))?;
                let collector = auth.location.id;
                record_contact_in(tx, &key, &auth.location, grant.digest(), now)?;
                if let crate::collector_contract::LocationKind::Private { owner } = auth.location.kind {
                    tx.execute(
                        "UPDATE api_token SET last_used_at = ?3
                     WHERE org_id = ?1 AND hash = ?2 AND (last_used_at IS NULL OR last_used_at <= ?4)",
                        params![owner.org_id, grant.digest().as_slice(), now, now.saturating_sub(60)],
                    )?;
                }
                tx.execute(
                    "UPDATE collector_contact SET queue_reported_at = ?2, pending = ?3, bytes = ?4,
                                              oldest_observed_at = ?5, dropped_total = ?6
                 WHERE collector_id = ?1 AND (queue_reported_at IS NULL OR queue_reported_at <= ?2)",
                    params![
                        collector,
                        now,
                        batch.queue.pending,
                        batch.queue.bytes,
                        batch.queue.oldest_observed_at,
                        batch.queue.dropped_total
                    ],
                )?;
                let replay = batch.replay_id.map(|id| id.to_string());
                let replay_closed = if let Some(replay) = &replay {
                    tx.execute(
                        "INSERT INTO collector_replay (collector_id, replay_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                        (collector, replay),
                    )?;
                    prune_replays_in(tx, collector)?;
                    tx.query_row(
                    "SELECT completed_at IS NOT NULL FROM collector_replay WHERE collector_id = ?1 AND replay_id = ?2",
                    (collector, replay), |r| r.get(0),
                )?
                } else {
                    false
                };
                let mut results = Vec::with_capacity(batch.beats.len());
                for item in batch.beats {
                    let outcome = ingest_beat(tx, &auth, now, replay.as_deref(), replay_closed, &item)?;
                    results.push(BeatAck {
                        uuid: item.uuid(),
                        outcome,
                    });
                }
                let replay = batch
                    .replay_complete
                    .map(|marker| {
                        Ok::<_, crate::error::Error>(ReplayAck {
                            id: marker.id,
                            outcome: complete_replay(tx, &key, &auth.location, &marker.id.to_string(), now)?,
                        })
                    })
                    .transpose()?;
                prune_receipts_in(tx, now)?;
                Ok(BatchAck { results, replay })
            })
            .await
            .map_err(protocol_error)
    }
}

fn ingest_beat(
    tx: &Transaction<'_>,
    auth: &Authorized,
    now: i64,
    replay: Option<&str>,
    replay_closed: bool,
    item: &BeatEnvelope,
) -> Result<AckOutcome> {
    let uuid = item.uuid().to_string();
    let content = serde_json::to_vec(item).or_code("cannot encode heartbeat receipt")?;
    let hash = digest(&SHA256, &content);
    let same_content = tx
        .query_row(
            "SELECT payload_digest = ?3 FROM collector_receipt WHERE uuid = ?1 AND collector_id = ?2",
            params![uuid, auth.location.id, hash.as_ref()],
            |r| r.get::<_, bool>(0),
        )
        .optional()?;
    if let Some(same) = same_content {
        return Ok(if same {
            AckOutcome::Duplicate
        } else {
            AckOutcome::Refused
        });
    }
    if replay_closed || !item.admissible_at(now) {
        return Ok(AckOutcome::Refused);
    }
    let assignment = tx
        .query_row(
            "SELECT m.org_id, m.assignment_generation, m.kind, m.resend_interval, m.spec, c.capabilities_json
         FROM monitor m JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL
         LEFT JOIN collector_contact c ON c.collector_id = m.location_id
         WHERE m.id = ?1 AND m.location_id = ?2 AND m.active = 1",
            params![item.monitor_id, auth.location.id],
            |r| {
                Ok((
                    OrgScope { org_id: r.get(0)? },
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, Vec<u8>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((scope, generation, kind, resend, spec, capabilities)) = assignment else {
        return Ok(AckOutcome::Refused);
    };
    let assignment = ScopedAssignment {
        scope,
        monitor_id: item.monitor_id,
        location_id: auth.location.id,
        generation: AssignmentGeneration::try_from(generation).or_code("invalid stored generation")?,
    };
    let caps = capabilities
        .as_deref()
        .map_or_else(|| Ok(Capabilities::compiled()), serde_json::from_str)
        .or_code("invalid stored collector capabilities")?;
    if !assignment.authorizes(auth.grant.principal, &auth.location, item.generation)
        || eligibility(
            &auth.location.kind,
            &caps,
            &kind,
            super::super::monitors::transport_from_sealed(&spec),
        )
        .is_err()
    {
        return Ok(AckOutcome::Refused);
    }
    let results: i64 = tx.query_row(
        "SELECT count(*) FROM (SELECT 1 FROM heartbeat
         WHERE org_id = ?1 AND monitor_id = ?2 AND time BETWEEN ?3 - 30 AND ?3 + 30 LIMIT ?4)",
        params![scope.org_id, item.monitor_id, item.observed_at, MAX_RESULTS_PER_MINUTE],
        |r| r.get(0),
    )?;
    if results >= MAX_RESULTS_PER_MINUTE {
        return Ok(AckOutcome::Refused);
    }
    // A UUID already used by another collector or by the local engine is
    // indistinguishable from any other refused item. The writer is exclusive.
    let inserted = tx.execute(
        "INSERT INTO collector_receipt (uuid, collector_id, org_id, payload_digest, received_at, observed_at, late, replay_id)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE NOT EXISTS (SELECT 1 FROM heartbeat WHERE uuid = ?1)
         ON CONFLICT(uuid) DO NOTHING",
        params![uuid, auth.location.id, scope.org_id, hash.as_ref(), now, item.observed_at, !item.is_live_at(now), replay],
    )?;
    if inserted == 0 {
        return Ok(AckOutcome::Refused);
    }

    let (observed, policy_status, important_at, down_count, interrupted) = tx
        .query_row(
            "SELECT observed_at, policy_status, important_at, down_count, interrupted_at FROM collector_observation
         WHERE org_id = ?1 AND monitor_id = ?2 AND generation = ?3",
            params![scope.org_id, item.monitor_id, generation],
            |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, Option<u8>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?
        .unwrap_or((None, None, None, 0, None));
    let maintenance = active_in(tx, scope, item.monitor_id, item.observed_at)?;
    let status = if maintenance { Status::Maintenance } else { item.status };
    // A marked replay is history even when it is recent and no interruption
    // has been recorded for the current assignment.
    let live = replay.is_none()
        && item.is_live_at(now)
        && observed.is_none_or(|old| item.observed_at > old)
        && interrupted.is_none_or(|since| item.observed_at >= since)
        && (maintenance || status != Status::Maintenance);
    let mut beat = Beat {
        uuid: item.uuid(),
        org_id: scope.org_id,
        monitor_id: item.monitor_id,
        time: item.observed_at,
        status,
        msg: if maintenance {
            Diagnostic::Maintenance
        } else {
            item.diagnostic
        }
        .message()
        .into(),
        ping_ms: if maintenance { None } else { item.ping_ms },
        important: item.important,
        duration_s: item.duration_s,
        retries: item.retries,
    };
    let notify = if live {
        let previous = policy_status.map(Status::try_from).transpose()?;
        beat.important = status != Status::Pending && previous != Some(status);
        beat.duration_s = important_at.map_or(0, |time| item.observed_at.saturating_sub(time).max(0));
        let next_status = if status == Status::Pending {
            previous
        } else {
            Some(status)
        };
        let next_at = if beat.important {
            Some(item.observed_at)
        } else {
            important_at
        };
        let count = if status == Status::Down {
            down_count.saturating_add(1)
        } else {
            0
        };
        tx.execute(
            "INSERT INTO collector_observation (org_id, monitor_id, generation, observed_at, status, policy_status,
                                                 important_at, down_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(monitor_id) DO UPDATE SET observed_at = excluded.observed_at, status = excluded.status,
                 policy_status = excluded.policy_status, important_at = excluded.important_at,
                 down_count = excluded.down_count, interrupted_at = NULL
             WHERE org_id = excluded.org_id AND generation = excluded.generation",
            params![
                scope.org_id,
                item.monitor_id,
                generation,
                item.observed_at,
                status as u8,
                next_status.map(|s| s as u8),
                next_at,
                count
            ],
        )?;
        match status {
            Status::Down if beat.important => Some(Notify::Down),
            Status::Up if beat.important && previous.is_some() => Some(Notify::Up),
            Status::Down if resend != 0 && count > 1 && (count - 1).is_multiple_of(resend) => {
                Some(Notify::Reminder { count })
            }
            _ => None,
        }
    } else {
        None
    };
    let tls = item.tls.as_ref().map(|tls| TlsInfo {
        subject: String::new(),
        issuer: String::new(),
        not_after: tls.not_after,
        fingerprint_sha256: tls.fingerprint_sha256.clone(),
    });
    let inserted = record_in(
        &scope,
        tx,
        beat,
        notify,
        tls.as_ref(),
        BeatWrite {
            generation,
            delivered_at: now,
            live,
        },
    )?;
    if !inserted {
        return Err(crate::error::Error::Code("heartbeat receipt has no result"));
    }
    Ok(AckOutcome::Accepted)
}
