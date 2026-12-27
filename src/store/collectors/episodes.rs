use super::{decode_location, CollectorStore};
use crate::clock::{self, DAY};
use crate::collector_contract::{
    AckOutcome, AssignmentGeneration, CollectorContact, FreshnessView, LiveObservation, Location, LocationKind,
    MAX_CLOCK_SKEW_S, OFFLINE_AFTER_S, REPLAY_HORIZON_S,
};
use crate::crypto::{Key, Secret};
use crate::engine::Status;
use crate::error::{Context, Error, Result};
use crate::http::admin::contract::{AccountMail, MailKind, MailQueue};
use crate::http::admin::mail::AccountMailQueue;
use crate::http::admin::Locale;
use crate::store::OrgScope;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

/// Replays kept for a collector, and events for each organisation it serves.
const HISTORY: i64 = 1_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CollectorEventKind {
    CollectorOffline,
    CollectorReplay {
        count: u64,
        first_observed_at: i64,
        last_observed_at: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        dropped_total: Option<u32>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CollectorEvent {
    pub collector_id: i64,
    pub name: String,
    pub occurred_at: i64,
    #[serde(flatten)]
    pub kind: CollectorEventKind,
}

impl CollectorEvent {
    pub(crate) fn code(&self) -> &'static str {
        match self.kind {
            CollectorEventKind::CollectorOffline => "collector_offline",
            CollectorEventKind::CollectorReplay { .. } => "collector_replay",
        }
    }

    pub(crate) fn message(&self) -> String {
        match self.kind {
            CollectorEventKind::CollectorOffline => format!("[{}] Collector offline", self.name),
            CollectorEventKind::CollectorReplay {
                count,
                first_observed_at,
                last_observed_at,
                dropped_total,
            } => {
                let mut message = format!(
                    "[{}] {count} delayed results ({} to {})",
                    self.name,
                    clock::stamp(first_observed_at),
                    clock::stamp(last_observed_at),
                );
                if let Some(total) = dropped_total {
                    message.push_str(&format!(". Agent-reported queue losses: {total}"));
                }
                message
            }
        }
    }
}

impl CollectorStore {
    pub async fn contact(&self, collector_id: i64, now: i64) -> Result<CollectorContact> {
        self.store
            .read(move |conn| {
                let last = conn.query_row(
                "SELECT c.last_contact_at FROM location l LEFT JOIN collector_contact c ON c.collector_id = l.id
                 WHERE l.id = ?1 AND l.kind = 'agent'", [collector_id], |r| r.get(0),
            ).optional()?.ok_or(Error::NotFound)?;
                Ok(CollectorContact::at(last, now))
            })
            .await
    }

    pub async fn assignment_freshness(&self, scope: OrgScope, monitor_id: i64, now: i64) -> Result<FreshnessView> {
        self.store
            .read(move |conn| assignment_freshness_in(conn, scope, monitor_id, now))
            .await
    }

    /// Keep the operator-visible events even when no delivery channel is configured.
    /// The caller resolves the actor into a live scope before calling this method.
    pub async fn events(&self, scope: Option<OrgScope>, after: i64, limit: u16) -> Result<Vec<(i64, CollectorEvent)>> {
        self.store
            .read(move |conn| {
                let mut query = conn.prepare(
                    "SELECT id, payload FROM collector_event WHERE org_id IS ?1 AND id > ?2 ORDER BY id LIMIT ?3",
                )?;
                let rows = query.query_map(params![scope.map(|s| s.org_id), after, limit.min(250)], |r| {
                    Ok((r.get(0)?, r.get::<_, String>(1)?))
                })?;
                rows.map(|row| {
                    let (id, payload) = row?;
                    Ok((id, serde_json::from_str(&payload).or_code("invalid collector event")?))
                })
                .collect()
            })
            .await
    }

    /// C7 schedules this tick. Repeated ticks and process restarts reuse the
    /// persisted episode boundary.
    pub async fn scan_offline(&self, now: i64) -> Result<()> {
        let key = self.key.clone();
        self.store
            .write(move |tx| {
                let mut query = tx.prepare(
                    "SELECT l.id, l.kind, l.org_id, l.region, c.last_contact_at
                 FROM collector_contact c JOIN location l ON l.id = c.collector_id
                 LEFT JOIN organization o ON o.id = l.org_id
                 WHERE c.offline_since IS NULL AND c.last_contact_at <= ?1
                   AND l.suspended_at IS NULL AND o.suspended_at IS NULL
                 ORDER BY c.last_contact_at, l.id LIMIT 250",
                )?;
                let rows = query.query_map([now.saturating_sub(OFFLINE_AFTER_S)], |r| {
                    Ok((decode_location(r)?, r.get::<_, i64>(4)?))
                })?;
                for row in rows {
                    let (location, last) = row?;
                    offline_in(tx, &key, &location, last, now)?;
                }
                prune_receipts_in(tx, now)?;
                Ok(())
            })
            .await
    }
}

pub fn assignment_freshness_in(conn: &Connection, scope: OrgScope, monitor_id: i64, now: i64) -> Result<FreshnessView> {
    Ok(remote_observation_in(conn, scope, monitor_id)?.freshness_at(now))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteObservation {
    pub generation: AssignmentGeneration,
    pub last_contact_at: Option<i64>,
    pub sample: Option<LiveObservation>,
    pub interrupted_at: Option<i64>,
}

impl RemoteObservation {
    pub fn freshness_at(self, now: i64) -> FreshnessView {
        FreshnessView::remote(
            CollectorContact::at(self.last_contact_at, now),
            self.generation,
            self.sample,
            self.interrupted_at,
            now,
        )
    }
}

/// Read the persisted remote watermark and contact together, including when
/// composing a scoped scheduler or public snapshot in an existing transaction.
pub fn remote_observation_in(conn: &Connection, scope: OrgScope, monitor_id: i64) -> Result<RemoteObservation> {
    let (generation, last, observed, status, interrupted) = conn
        .query_row(
            "SELECT m.assignment_generation, c.last_contact_at, x.observed_at, x.status, x.interrupted_at
         FROM monitor m JOIN location l ON m.location_id = l.id AND l.kind = 'agent'
         JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL
         LEFT JOIN collector_contact c ON c.collector_id = l.id
         LEFT JOIN collector_observation x ON x.org_id = m.org_id AND x.monitor_id = m.id
             AND x.generation = m.assignment_generation
         WHERE m.org_id = ?1 AND m.id = ?2 AND m.active = 1 AND l.suspended_at IS NULL",
            params![scope.org_id, monitor_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<u8>>(3)?,
                    r.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let generation = AssignmentGeneration::try_from(generation).or_code("invalid stored generation")?;
    let observation = match observed.zip(status) {
        Some((observed_at, status)) => Some(LiveObservation {
            generation,
            observed_at,
            status: Status::try_from(status)?,
        }),
        None => None,
    };
    Ok(RemoteObservation {
        generation,
        last_contact_at: last,
        sample: observation,
        interrupted_at: interrupted,
    })
}

pub(super) fn prune_receipts_in(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM collector_receipt WHERE rowid IN (
             SELECT rowid FROM collector_receipt WHERE received_at < ?1 ORDER BY received_at LIMIT 1000
         )",
        [now.saturating_sub((REPLAY_HORIZON_S + MAX_CLOCK_SKEW_S) as i64)],
    )?;
    Ok(())
}

pub(super) fn prune_replays_in(tx: &Transaction<'_>, collector_id: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM collector_replay WHERE collector_id = ?1 AND rowid <= (
             SELECT rowid FROM collector_replay WHERE collector_id = ?1 ORDER BY rowid DESC LIMIT 1 OFFSET ?2
         )",
        [collector_id, HISTORY],
    )?;
    Ok(())
}

pub(super) fn record_contact_in(
    tx: &Transaction<'_>,
    key: &Key,
    location: &Location,
    digest: [u8; 32],
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE collector_pairing_code SET connected = 1
         WHERE collector_id = ?1 AND key_hash = ?2 AND connected = 0",
        (location.id, digest.as_slice()),
    )?;
    let last = tx
        .query_row(
            "SELECT last_contact_at, offline_since FROM collector_contact WHERE collector_id = ?1",
            [location.id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    if let Some((last, offline)) = last {
        if now < last || offline.is_some_and(|since| now < since) {
            return Ok(());
        }
        if offline.is_none() && now.saturating_sub(last) >= OFFLINE_AFTER_S {
            offline_in(tx, key, location, last, now)?;
        }
    }
    tx.execute(
        "INSERT INTO collector_contact (collector_id, last_contact_at) VALUES (?1, ?2)
         ON CONFLICT(collector_id) DO UPDATE SET last_contact_at = excluded.last_contact_at, offline_since = NULL",
        (location.id, now),
    )?;
    Ok(())
}

fn offline_in(tx: &Transaction<'_>, key: &Key, location: &Location, last: i64, now: i64) -> Result<()> {
    let since = last.saturating_add(OFFLINE_AFTER_S);
    tx.execute(
        "UPDATE collector_contact SET offline_since = ?2 WHERE collector_id = ?1",
        (location.id, since),
    )?;
    tx.execute(
        "INSERT INTO collector_observation(org_id, monitor_id, generation, interrupted_at)
         SELECT m.org_id, m.id, m.assignment_generation, ?2
         FROM monitor m JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL
         WHERE m.location_id = ?1 AND m.active = 1
         ON CONFLICT(monitor_id) DO UPDATE SET interrupted_at = coalesce(interrupted_at, excluded.interrupted_at)",
        (location.id, since),
    )?;
    let episode = last.to_string();
    let mut query = tx.prepare(
        "SELECT DISTINCT m.org_id FROM monitor m JOIN organization o ON o.id = m.org_id
         WHERE m.location_id = ?1 AND m.active = 1 AND o.suspended_at IS NULL ORDER BY m.org_id",
    )?;
    for org in query.query_map([location.id], |r| r.get(0))? {
        emit(
            tx,
            key,
            location.id,
            Some(org?),
            &episode,
            now,
            since,
            CollectorEventKind::CollectorOffline,
        )?;
    }
    if matches!(location.kind, LocationKind::Shared { .. }) {
        emit(
            tx,
            key,
            location.id,
            None,
            &episode,
            now,
            since,
            CollectorEventKind::CollectorOffline,
        )?;
    }
    Ok(())
}

pub(super) fn complete_replay(
    tx: &Transaction<'_>,
    key: &Key,
    location: &Location,
    id: &str,
    now: i64,
) -> Result<AckOutcome> {
    let changed = tx.execute(
        "INSERT INTO collector_replay (collector_id, replay_id, completed_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(collector_id, replay_id) DO UPDATE SET completed_at = excluded.completed_at
         WHERE collector_replay.completed_at IS NULL",
        params![location.id, id, now],
    )?;
    if changed == 0 {
        return Ok(AckOutcome::Duplicate);
    }
    let losses: Option<u32> = tx.query_row(
        "SELECT dropped_total FROM collector_contact WHERE collector_id = ?1",
        [location.id],
        |r| r.get(0),
    )?;
    let mut query = tx.prepare(
        "SELECT org_id, count, first_observed_at, last_observed_at FROM collector_replay_scope
         WHERE collector_id = ?1 AND replay_id = ?2 ORDER BY org_id",
    )?;
    let rows = query.query_map(params![location.id, id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let shared = matches!(location.kind, LocationKind::Shared { .. });
    let (mut total, mut first, mut last) = (0, i64::MAX, i64::MIN);
    for row in rows {
        let (org, count, first_observed_at, last_observed_at) = row?;
        total += count;
        first = first.min(first_observed_at);
        last = last.max(last_observed_at);
        emit(
            tx,
            key,
            location.id,
            Some(org),
            id,
            now,
            now,
            CollectorEventKind::CollectorReplay {
                count,
                first_observed_at,
                last_observed_at,
                dropped_total: if shared { None } else { losses },
            },
        )?;
    }
    if shared && total > 0 {
        emit(
            tx,
            key,
            location.id,
            None,
            id,
            now,
            now,
            CollectorEventKind::CollectorReplay {
                count: total,
                first_observed_at: first,
                last_observed_at: last,
                dropped_total: losses,
            },
        )?;
    }
    Ok(AckOutcome::Accepted)
}

#[allow(clippy::too_many_arguments)]
fn emit(
    tx: &Transaction<'_>,
    key: &Key,
    collector_id: i64,
    org: Option<i64>,
    episode: &str,
    now: i64,
    occurred_at: i64,
    kind: CollectorEventKind,
) -> Result<()> {
    let name = tx.query_row(
        "SELECT CASE WHEN org_id IS NULL AND ?2 IS NOT NULL THEN region ELSE name END
         FROM location WHERE id = ?1",
        (collector_id, org),
        |r| r.get(0),
    )?;
    let event = CollectorEvent {
        collector_id,
        name,
        occurred_at,
        kind,
    };
    let payload = serde_json::to_string(&event).or_code("cannot encode collector event")?;
    let id = tx
        .query_row(
            "INSERT INTO collector_event (collector_id, org_id, kind, episode, occurred_at, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING RETURNING id",
            params![collector_id, org, event.code(), episode, occurred_at, payload],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(()) };
    tx.execute(
        "DELETE FROM collector_event WHERE collector_id = ?1 AND org_id IS ?2 AND id <= (
             SELECT id FROM collector_event WHERE collector_id = ?1 AND org_id IS ?2 ORDER BY id DESC LIMIT 1 OFFSET ?3
         )",
        params![collector_id, org, HISTORY],
    )?;
    if let Some(org) = org {
        tx.execute(
            "INSERT INTO notification_outbox(org_id, notification_id, collector_event_id, payload, created_at, next_attempt_at)
             SELECT org_id, id, ?2, ?3, ?4, ?4 FROM notification
             WHERE org_id = ?1 AND is_default = 1 AND enabled = 1 ORDER BY id LIMIT 1",
            params![org, id, payload, now],
        )?;
    } else {
        let queue = AccountMailQueue::new(key.clone());
        let message = Secret::new(event.message());
        let mut query = tx.prepare(
            "SELECT id, email, locale FROM account
             WHERE platform_admin = 1 AND disabled_at IS NULL AND email_verified_at IS NOT NULL ORDER BY id",
        )?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        for row in rows {
            let (account_id, email, locale) = row?;
            queue.enqueue(
                tx,
                AccountMail {
                    scope: None,
                    account_id: Some(account_id),
                    kind: MailKind::CollectorNotice,
                    recipient: &Secret::new(email),
                    code: &message,
                    locale: Locale::from_language_tag(&locale),
                    created_at: now,
                    expires_at: now.saturating_add(DAY),
                },
            )?;
        }
    }
    Ok(())
}
