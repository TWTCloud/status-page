use super::{OrgScope, Store};
use crate::crypto::{open_with_aad, Key, Secret};
use crate::error::{Error, Result};
use rusqlite::{params, OptionalExtension};

const BATCH_SIZE: i64 = 16;

pub(crate) struct PendingDelivery {
    pub id: i64,
    pub notification_id: i64,
    pub monitor_id: i64,
    pub monitor_name: String,
    pub payload: String,
    pub created_at: i64,
    pub attempts: u32,
    pub kind: String,
    pub config: Vec<u8>,
    pub enabled: bool,
}

impl PendingDelivery {
    pub(crate) fn open_url(&self, scope: &OrgScope, key: &Key) -> Result<Secret> {
        open_with_aad(key, &self.config, &scope.aad(b'n'))
    }
}

impl Store {
    pub(crate) async fn organizations_with_due_deliveries(&self, now: i64) -> Result<Vec<OrgScope>> {
        self.read(move |conn| {
            let mut query = conn.prepare(
                "SELECT id FROM organization WHERE EXISTS (
                     SELECT 1 FROM notification_outbox
                     WHERE org_id = organization.id AND next_attempt_at <= ?1 AND monitor_id IS NOT NULL
                 ) ORDER BY id",
            )?;
            let rows = query.query_map([now], |row| Ok(OrgScope { org_id: row.get(0)? }))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn due_delivery_ids(&self, scope: &OrgScope, now: i64) -> Result<Vec<i64>> {
        let scope = *scope;
        self.read(move |conn| {
            // Phase 1 handles webhook and Discord monitor events. Administration
            // can extend dispatch to test deliveries and further providers.
            let mut query = conn.prepare(
                "SELECT o.id FROM notification_outbox AS o
                 JOIN notification AS n ON n.org_id = o.org_id AND n.id = o.notification_id
                 WHERE o.org_id = ?1 AND o.next_attempt_at <= ?2 AND o.monitor_id IS NOT NULL
                   AND n.kind IN ('webhook', 'discord')
                 ORDER BY o.next_attempt_at, o.id LIMIT ?3",
            )?;
            let rows = query.query_map(params![scope.org_id, now, BATCH_SIZE], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn load_delivery(&self, scope: &OrgScope, id: i64, now: i64) -> Result<PendingDelivery> {
        let scope = *scope;
        self.read(move |conn| {
            conn.query_row(
                "SELECT o.notification_id, o.monitor_id, m.name, o.payload, o.created_at, o.attempts,
                        n.kind, n.config, n.enabled
                 FROM notification_outbox AS o
                 JOIN notification AS n ON n.org_id = o.org_id AND n.id = o.notification_id
                 JOIN monitor AS m ON m.org_id = o.org_id AND m.id = o.monitor_id
                 WHERE o.org_id = ?1 AND o.id = ?2 AND o.next_attempt_at <= ?3
                   AND n.kind IN ('webhook', 'discord')",
                params![scope.org_id, id, now],
                |r| {
                    Ok(PendingDelivery {
                        id,
                        notification_id: r.get(0)?,
                        monitor_id: r.get(1)?,
                        monitor_name: r.get(2)?,
                        payload: r.get(3)?,
                        created_at: r.get(4)?,
                        attempts: r.get(5)?,
                        kind: r.get(6)?,
                        config: r.get(7)?,
                        enabled: r.get(8)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::NotFound)
        })
        .await
    }

    pub(crate) async fn finish_delivery(
        &self,
        scope: &OrgScope,
        job: PendingDelivery,
        time: i64,
        outcome: String,
        next: Option<i64>,
    ) -> Result<()> {
        let scope = *scope;
        self.write(move |tx| {
            // The channel or monitor may have been deleted during the request.
            // Match the queued event as well as the row ID, which SQLite can reuse.
            const MATCH_JOB: &str =
                "org_id = ?1 AND id = ?2 AND notification_id = ?3 AND payload = ?4 AND attempts = ?5";
            let changed = match next {
                Some(at) => tx.execute(
                    &format!("UPDATE notification_outbox SET attempts = attempts + 1, next_attempt_at = ?6 WHERE {MATCH_JOB}"),
                    params![scope.org_id, job.id, job.notification_id, job.payload, job.attempts, at],
                )?,
                None => tx.execute(
                    &format!("DELETE FROM notification_outbox WHERE {MATCH_JOB}"),
                    params![scope.org_id, job.id, job.notification_id, job.payload, job.attempts],
                )?,
            };
            if changed != 0 {
                tx.execute(
                    "UPDATE notification SET last_delivery_at = ?3, last_delivery_outcome = ?4
                     WHERE org_id = ?1 AND id = ?2 AND config = ?5 AND kind = ?6",
                    params![scope.org_id, job.notification_id, time, outcome, job.config, job.kind],
                )?;
            }
            Ok(())
        })
        .await
    }
}
