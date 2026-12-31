//! Bounded, organisation-scoped read models for browser administration.

use super::repo::{read_incident, require_active_org, rows, template_in, INCIDENT_FIELDS};
use super::{Authority, Impact, Incident, IncidentRepo, IncidentStatus, Template, Window};
use crate::error::Error;
use crate::http::admin::status_admin::resource_problem;
use crate::http::admin::{ApiProblem, CursorCodec, PageSize};
use crate::store::OrgScope;
use rusqlite::{params, Row};
use serde::de::DeserializeOwned;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct IncidentSummary {
    pub id: i64,
    pub page_id: i64,
    pub name: String,
    pub impact: Impact,
    pub status: IncidentStatus,
    pub automatic: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub published_at: Option<i64>,
    pub resolved_at: Option<i64>,
}

impl From<Incident> for IncidentSummary {
    fn from(incident: Incident) -> Self {
        Self {
            id: incident.id,
            page_id: incident.page_id,
            name: incident.name,
            impact: incident.impact,
            status: incident.status,
            automatic: incident.automatic,
            created_at: incident.created_at,
            updated_at: incident.updated_at,
            published_at: incident.published_at,
            resolved_at: incident.resolved_at,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentPhase {
    Drafts,
    Active,
    Resolved,
}

impl IncidentPhase {
    pub(super) fn condition(self) -> &'static str {
        match self {
            Self::Drafts => "published_at IS NULL",
            Self::Active => "published_at IS NOT NULL AND resolved_at IS NULL",
            Self::Resolved => "resolved_at IS NOT NULL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnouncementFilter {
    All,
    Page(i64),
    Maintenance(i64),
}

#[derive(Debug)]
pub struct AnnouncementSummary {
    pub id: i64,
    pub page_id: i64,
    pub maintenance_id: i64,
    pub occurrence: String,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// The current scheduler window, when the announcement is still applicable.
    pub window: Option<Window>,
}

#[derive(Debug, Serialize)]
pub struct AdminPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// Pagination shared by the browser read models. The repo binds each cursor
/// to the organisation, screen and exact filters before using its position.
#[derive(Clone, Copy)]
pub struct AdminPagination<'a> {
    pub codec: &'a CursorCodec,
    pub size: PageSize,
    pub cursor: Option<&'a str>,
}

impl AdminPagination<'_> {
    fn position<T: DeserializeOwned>(
        self,
        scope: OrgScope,
        screen: &str,
        filters: &[u8],
    ) -> Result<Option<T>, ApiProblem> {
        self.cursor
            .map(|token| self.codec.decode(scope, screen, filters, token))
            .transpose()
    }

    fn finish<T, K: Serialize>(
        self,
        scope: OrgScope,
        screen: &str,
        filters: &[u8],
        mut items: Vec<T>,
        position: impl FnOnce(&T) -> K,
    ) -> Result<AdminPage<T>, ApiProblem> {
        let next_cursor = if items.len() > self.size.get() as usize {
            items.pop();
            let last = items.last().expect("nonempty page at a positive page size");
            Some(self.codec.encode(scope, screen, filters, &position(last))?)
        } else {
            None
        };
        Ok(AdminPage { items, next_cursor })
    }
}

impl IncidentRepo {
    /// At most one published incident per page in ascending page-ID order.
    /// Use the same creation-time and public-ID order as the public history.
    /// Resolve scope and select the summaries in one statement.
    pub async fn admin_latest_published(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        pagination: AdminPagination<'_>,
    ) -> Result<AdminPage<IncidentSummary>, ApiProblem> {
        const SCREEN: &str = "status_admin.pages.latest_incidents.v1";
        let scope = *scope;
        authority.require_org_access().map_err(resource_problem)?;
        let after: Option<i64> = pagination.position(scope, SCREEN, &[])?;
        let limit = pagination.size.get() + 1;
        let items = self
            .store
            .read(move |conn| {
                let records = rows(
                    conn,
                    &format!(
                        "WITH scoped_pages AS (
                         SELECT org_id AS page_org, id AS candidate_page FROM status_page
                         WHERE org_id = ?1 AND (?2 IS NULL OR id > ?2)
                     ), latest AS (
                         SELECT {INCIDENT_FIELDS} FROM scoped_pages AS p
                         JOIN incident ON incident.id = (
                             SELECT i.id FROM incident AS i
                             WHERE i.org_id = p.page_org AND i.page_id = p.candidate_page AND i.published_at IS NOT NULL
                             ORDER BY i.created_at DESC, i.public_id DESC LIMIT 1
                         ) AND incident.org_id = p.page_org
                         ORDER BY p.candidate_page LIMIT ?3
                     )
                     SELECT latest.* FROM (SELECT 1 FROM organization WHERE id = ?1 AND suspended_at IS NULL)
                     LEFT JOIN latest ON true ORDER BY page_id"
                    ),
                    params![scope.org_id, after, limit],
                    |row| {
                        if row.get::<_, Option<i64>>(0)?.is_none() {
                            return Ok(None);
                        }
                        read_incident(row).map(IncidentSummary::from).map(Some)
                    },
                )?;
                if records.is_empty() {
                    return Err(Error::NotFound);
                }
                Ok(records.into_iter().flatten().collect())
            })
            .await
            .map_err(resource_problem)?;
        pagination.finish(scope, SCREEN, &[], items, |incident| incident.page_id)
    }

    /// Lists summaries in descending creation order. Drafts include manually
    /// created and automatic drafts. A page filter must resolve in scope.
    pub async fn admin_incidents(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        phase: IncidentPhase,
        page: Option<i64>,
        pagination: AdminPagination<'_>,
    ) -> Result<AdminPage<IncidentSummary>, ApiProblem> {
        const SCREEN: &str = "status_admin.incidents.v1";
        let scope = *scope;
        let filters = serde_json::to_vec(&(phase, page)).map_err(|_| ApiProblem::internal())?;
        let before: Option<(i64, i64)> = pagination.position(scope, SCREEN, &filters)?;
        let limit = pagination.size.get() + 1;
        let authority = authority.clone();
        let repo = self.clone();
        let items = self
            .store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                if let Some(page) = page {
                    repo.authorize_page(&scope, &tx, &authority, page)?;
                } else {
                    authority.require_org_access()?;
                    require_active_org(&scope, &tx)?;
                }
                rows(
                    &tx,
                    &format!(
                        "SELECT {INCIDENT_FIELDS} FROM incident
                     WHERE org_id = ?1 AND (?2 IS NULL OR page_id = ?2)
                       AND {} AND (?3 IS NULL OR (created_at, id) < (?3, ?4))
                     ORDER BY created_at DESC, id DESC LIMIT ?5",
                        phase.condition()
                    ),
                    params![
                        scope.org_id,
                        page,
                        before.map(|key| key.0),
                        before.map(|key| key.1),
                        limit
                    ],
                    |row| read_incident(row).map(IncidentSummary::from),
                )
            })
            .await
            .map_err(resource_problem)?;
        pagination.finish(scope, SCREEN, &filters, items, |incident| {
            (incident.created_at, incident.id)
        })
    }

    pub async fn admin_template(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        id: i64,
    ) -> Result<Template, ApiProblem> {
        let scope = *scope;
        authority.require_org_access().map_err(resource_problem)?;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                require_active_org(&scope, &tx)?;
                template_in(&scope, &tx, id)
            })
            .await
            .map_err(resource_problem)
    }

    /// Lists unwithdrawn announcements of live rules in descending ID order.
    /// An announcement whose occurrence has changed has no current window.
    pub async fn admin_announcements(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        filter: AnnouncementFilter,
        pagination: AdminPagination<'_>,
        now: i64,
    ) -> Result<AdminPage<AnnouncementSummary>, ApiProblem> {
        const SCREEN: &str = "status_admin.maintenance_announcements.v1";
        let scope = *scope;
        let filters = serde_json::to_vec(&filter).map_err(|_| ApiProblem::internal())?;
        let before: Option<i64> = pagination.position(scope, SCREEN, &filters)?;
        let limit = pagination.size.get() + 1;
        let authority = authority.clone();
        let repo = self.clone();
        let items = self
            .store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let (page, rule) = match filter {
                    AnnouncementFilter::Page(page) => {
                        repo.authorize_page(&scope, &tx, &authority, page)?;
                        (Some(page), None)
                    }
                    AnnouncementFilter::Maintenance(rule) => {
                        authority.require_org_access()?;
                        require_active_org(&scope, &tx)?;
                        if !tx
                            .prepare("SELECT 1 FROM maintenance WHERE org_id = ?1 AND id = ?2")?
                            .exists(params![scope.org_id, rule])?
                        {
                            return Err(Error::NotFound);
                        }
                        (None, Some(rule))
                    }
                    AnnouncementFilter::All => {
                        authority.require_org_access()?;
                        require_active_org(&scope, &tx)?;
                        (None, None)
                    }
                };
                let records = rows(
                &tx,
                "SELECT a.id, a.page_id, a.maintenance_id, a.occurrence, a.name, a.created_at, a.updated_at, a.public_id
                 FROM maintenance_announcement AS a
                 JOIN maintenance AS m ON m.org_id = a.org_id AND m.id = a.maintenance_id
                 WHERE a.org_id = ?1 AND a.withdrawn = 0 AND (?2 IS NULL OR a.page_id = ?2)
                   AND (?3 IS NULL OR a.maintenance_id = ?3) AND (?4 IS NULL OR a.id < ?4)
                 ORDER BY a.id DESC LIMIT ?5",
                params![scope.org_id, page, rule, before, limit],
                read_announcement,
            )?;
                records
                    .into_iter()
                    .map(|(mut summary, public_id)| {
                        match repo.published_maintenance_in(&scope, &tx, summary.page_id, &public_id, now) {
                            Ok(maintenance) => summary.window = Some(maintenance.window),
                            Err(Error::NotFound) => {}
                            Err(error) => return Err(error),
                        }
                        Ok(summary)
                    })
                    .collect()
            })
            .await
            .map_err(resource_problem)?;
        pagination.finish(scope, SCREEN, &filters, items, |announcement| announcement.id)
    }
}

fn read_announcement(row: &Row<'_>) -> rusqlite::Result<(AnnouncementSummary, String)> {
    Ok((
        AnnouncementSummary {
            id: row.get(0)?,
            page_id: row.get(1)?,
            maintenance_id: row.get(2)?,
            occurrence: row.get(3)?,
            name: row.get(4)?,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
            window: None,
        },
        row.get(7)?,
    ))
}
