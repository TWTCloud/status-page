use super::repo::{rows, IncidentRepo};
use super::*;
use rusqlite::{params, OptionalExtension, Row};

const PUBLIC_EVENT_FIELDS: &str = "id, public_id, name, impact, status, created_at, updated_at, resolved_at";

impl IncidentRepo {
    pub fn published_incidents_in(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        query: IncidentQuery<'_>,
        limit: u16,
    ) -> Result<Vec<PublishedIncident>> {
        self.require_published_page(scope, conn, page_id)?;
        let (active, window, before, overlap) = match query {
            IncidentQuery::Active => (Some(true), None, None, false),
            IncidentQuery::Resolved { window, before } => (Some(false), window, before, false),
            IncidentQuery::Overlapping(window) => (None, Some(window), None, true),
        };
        let records = rows(conn, &format!(
            "SELECT {PUBLIC_EVENT_FIELDS} FROM incident
             WHERE org_id = ?1 AND page_id = ?2 AND published_at IS NOT NULL
               AND (?3 IS NULL OR (resolved_at IS NULL) = ?3)
               AND (?4 IS NULL OR (
                   created_at < ?5 AND (CASE WHEN ?6 THEN resolved_at IS NULL OR resolved_at > ?4 ELSE created_at >= ?4 END)
               ))
               AND (?7 IS NULL OR (created_at, public_id) < (?7, ?8))
             ORDER BY created_at DESC, public_id DESC LIMIT ?9"
        ), params![scope.org_id, page_id, active, window.map(|w| w.starts_at), window.map(|w| w.ends_at),
            overlap, before.as_ref().map(|b| b.created_at), before.map(|b| b.public_id), limit.clamp(1, 100)],
            read_public_incident)?;
        records
            .into_iter()
            .map(|(id, event)| enrich(scope, conn, page_id, id, event))
            .collect()
    }

    pub fn published_incident_in(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        public_id: &str,
    ) -> Result<PublishedIncident> {
        self.require_published_page(scope, conn, page_id)?;
        let (id, event) = conn
            .query_row(
                &format!(
                    "SELECT {PUBLIC_EVENT_FIELDS} FROM incident
             WHERE org_id = ?1 AND page_id = ?2 AND public_id = ?3 AND published_at IS NOT NULL"
                ),
                params![scope.org_id, page_id, public_id],
                read_public_incident,
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        enrich(scope, conn, page_id, id, event)
    }

    pub fn active_overrides_in(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
    ) -> Result<Vec<IncidentOverride>> {
        self.require_published_page(scope, conn, page_id)?;
        rows(
            conn,
            "SELECT link.incident_id, link.component_id, link.override_state
             FROM incident_component AS link
             JOIN incident AS i ON (i.org_id, i.page_id, i.id) = (link.org_id, link.page_id, link.incident_id)
             JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (link.org_id, link.page_id, link.component_id)
             WHERE link.org_id = ?1 AND link.page_id = ?2 AND i.published_at IS NOT NULL
               AND i.resolved_at IS NULL AND c.published = 1 AND link.override_state IS NOT NULL
             ORDER BY i.updated_at DESC, i.id DESC",
            params![scope.org_id, page_id],
            |r| {
                Ok(IncidentOverride {
                    incident_id: r.get(0)?,
                    component_id: r.get(1)?,
                    state: r.get(2)?,
                })
            },
        )
    }
}

fn read_public_incident(row: &Row<'_>) -> rusqlite::Result<(i64, PublishedIncident)> {
    Ok((
        row.get(0)?,
        PublishedIncident {
            public_id: row.get(1)?,
            name: row.get(2)?,
            impact: row.get(3)?,
            status: row.get(4)?,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
            resolved_at: row.get(7)?,
            component_ids: vec![],
            updates: vec![],
            report: None,
        },
    ))
}

fn enrich(
    scope: &OrgScope,
    conn: &Connection,
    page_id: i64,
    id: i64,
    mut event: PublishedIncident,
) -> Result<PublishedIncident> {
    event.component_ids = rows(
        conn,
        "SELECT c.public_id FROM incident_component AS link
         JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (link.org_id, link.page_id, link.component_id)
         WHERE link.org_id = ?1 AND link.page_id = ?2 AND link.incident_id = ?3 AND c.published = 1
         ORDER BY c.position, c.id",
        params![scope.org_id, page_id, id],
        |r| r.get(0),
    )?;
    event.updates = rows(
        conn,
        "SELECT public_id, status, body_text, display_at, automatic FROM incident_update
         WHERE org_id = ?1 AND incident_id = ?2 ORDER BY id DESC",
        params![scope.org_id, id],
        |r| {
            Ok(PublishedUpdate {
                public_id: r.get(0)?,
                status: r.get(1)?,
                body: r.get(2)?,
                display_at: r.get(3)?,
                automatic: r.get(4)?,
            })
        },
    )?;
    if event.resolved_at.is_some() {
        event.report = conn
            .query_row(
                "SELECT what_happened, impact, cause, follow_up, published_at, updated_at
                 FROM incident_report WHERE org_id = ?1 AND incident_id = ?2 AND published_at IS NOT NULL",
                params![scope.org_id, id],
                |row| {
                    Ok(IncidentReport {
                        fields: ReportFields {
                            what_happened: row.get(0)?,
                            impact: row.get(1)?,
                            cause: row.get(2)?,
                            follow_up: row.get(3)?,
                        },
                        published_at: row.get(4)?,
                        updated_at: row.get(5)?,
                    })
                },
            )
            .optional()?;
    }
    Ok(event)
}
