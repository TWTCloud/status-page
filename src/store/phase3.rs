use super::{incidents, pages, OrgScope, Store};
use crate::clock;
use crate::error::{Error, Result};
use crate::http::admin::maintenance::{page_occurrence, PageTarget};
use crate::public_snapshot::SnapshotJob;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::{OnceLock, Weak};

#[derive(Default)]
pub(crate) struct Phase3Store {
    pub snapshot_job: OnceLock<Weak<SnapshotJob>>,
}

impl Phase3Store {
    pub async fn draft_targets(store: &Store) -> Result<Vec<(OrgScope, i64, i64)>> {
        store
            .read(|conn| {
                let mut query = conn.prepare(
                    "SELECT c.org_id, c.page_id, c.id
                 FROM organization AS o JOIN status_page AS p ON p.org_id = o.id
                 JOIN page_component AS c ON (c.org_id, c.page_id) = (p.org_id, p.id)
                 WHERE o.suspended_at IS NULL AND p.lifecycle = 'published' AND c.published = 1
                   AND EXISTS (SELECT 1 FROM incident_important_beat AS b
                     WHERE b.org_id = c.org_id AND b.monitor_id = c.monitor_id AND b.position > coalesce(
                       (SELECT d.position FROM incident_observer AS d
                        WHERE (d.org_id, d.page_id, d.component_id, d.monitor_id) =
                              (c.org_id, c.page_id, c.id, c.monitor_id)), 0
                     ))",
                )?;
                let targets = query.query_map([], |row| {
                    Ok((OrgScope { org_id: row.get(0)? }, row.get(1)?, row.get(2)?))
                })?;
                Ok(targets.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }
}

impl incidents::PageCatalog for Phase3Store {
    fn published(&self, scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool> {
        conn.query_row(
            "SELECT p.lifecycle = 'published' FROM status_page AS p
             JOIN organization AS o ON o.id = p.org_id
             WHERE p.org_id = ?1 AND p.id = ?2 AND o.suspended_at IS NULL",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)
    }

    fn component(&self, scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<incidents::Component> {
        conn.query_row(
            "SELECT monitor_id, public_id, published FROM page_component
             WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
            params![scope.org_id, page_id, id],
            |row| {
                Ok(incidents::Component {
                    monitor_id: row.get(0)?,
                    public_id: row.get(1)?,
                    published: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::NotFound)
    }
}

impl incidents::MaintenanceSource for Phase3Store {
    fn occurrence(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        target: incidents::MaintenanceTarget<'_>,
    ) -> Result<incidents::Window> {
        // IncidentRepo resolves the announcement's published components in
        // this same scoped transaction before supplying these monitor IDs.
        let window = page_occurrence(
            *scope,
            conn,
            PageTarget {
                maintenance_id: target.maintenance_id,
                occurrence: target.occurrence,
                published_monitor_ids: target.monitor_ids,
            },
        )?;
        Ok(incidents::Window {
            starts_at: window.starts_at,
            ends_at: window.ends_at.ok_or(Error::NotFound)?,
        })
    }
}

impl incidents::ImportantBeatSource for Phase3Store {
    fn read_after(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        monitor_id: i64,
        after: i64,
        limit: u16,
    ) -> Result<Vec<incidents::ImportantBeat>> {
        let mut query = conn.prepare(
            "SELECT b.position, h.uuid, h.time, h.status FROM incident_important_beat AS b
             JOIN heartbeat AS h ON (h.org_id, h.monitor_id, h.uuid) = (b.org_id, b.monitor_id, b.uuid)
             WHERE b.org_id = ?1 AND b.monitor_id = ?2 AND b.position > ?3 ORDER BY b.position LIMIT ?4",
        )?;
        let rows = query.query_map(params![scope.org_id, monitor_id, after, limit], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, u8>(3)?))
        })?;
        rows.map(|row| {
            let (position, identity, time, status) = row?;
            let status = match crate::engine::Status::try_from(status)? {
                crate::engine::Status::Down => incidents::BeatStatus::Down,
                crate::engine::Status::Up => incidents::BeatStatus::Up,
                crate::engine::Status::Pending => incidents::BeatStatus::Pending,
                crate::engine::Status::Maintenance => incidents::BeatStatus::Maintenance,
            };
            Ok(incidents::ImportantBeat {
                position,
                identity,
                time,
                status,
            })
        })
        .collect()
    }
}

impl incidents::SnapshotSink for Phase3Store {
    fn mark_dirty_in(&self, scope: &OrgScope, tx: &Transaction<'_>, page_id: i64) -> Result<i64> {
        Ok(tx.query_row(
            "UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
             WHERE org_id = ?1 AND id = ?2 RETURNING revision",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?)
    }

    fn refresh_after_commit(&self, scope: &OrgScope, page_id: i64, revision: i64) {
        if let Some(job) = self.snapshot_job.get().and_then(Weak::upgrade) {
            job.refresh_after_commit(*scope, page_id, revision);
        }
    }
}

impl pages::PageAudit for Phase3Store {
    fn record(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        actor: pages::AuditActor,
        event: pages::PageAuditEvent,
    ) -> Result<()> {
        let (kind, id) = match actor {
            pages::AuditActor::Account(id) => ("account", id),
            pages::AuditActor::Token(id) => ("token", id),
        };
        let resource = match event.action.split('.').next() {
            Some("component") => "component",
            Some("group") => "group",
            _ => "page",
        };
        record_audit(
            tx,
            scope,
            kind,
            id,
            resource,
            event.subject_id.unwrap_or(event.page_id),
            event.action,
            clock::now(),
        )
    }
}

impl incidents::AuditSink for Phase3Store {
    fn record(&self, scope: &OrgScope, tx: &Transaction<'_>, event: incidents::AuditEvent<'_>) -> Result<()> {
        if let Some(actor) = event.actor {
            let (kind, id) = actor
                .split_once(':')
                .ok_or(Error::Code("invalid incident audit actor"))?;
            let id = id.parse().map_err(|_| Error::Code("invalid incident audit actor"))?;
            record_audit(
                tx,
                scope,
                kind,
                id,
                "incident",
                event.resource_id,
                event.action,
                event.time,
            )?;
        } else {
            tx.execute(
                "INSERT INTO incident_automation_audit (org_id, incident_id, action, occurred_at) VALUES (?1, ?2, ?3, ?4)",
                params![scope.org_id, event.resource_id, event.action, event.time],
            )?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn record_audit(
    tx: &Transaction<'_>,
    scope: &OrgScope,
    kind: &str,
    actor: i64,
    resource: &str,
    id: i64,
    action: &str,
    time: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![scope.org_id, kind, actor, resource, id, action, time],
    )?;
    Ok(())
}
