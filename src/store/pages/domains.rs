//! Host names an organisation claims for a page, and the ones it has proved.

use super::repo::{page_in, require_changed};
use super::{AuditActor, PageRepo};
use crate::error::{Error, FieldError, Result};
use crate::store::public_status::{HostBinding, HostBindings};
use crate::store::{OrgScope, Store};
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, Transaction};
use serde::Serialize;
use url::Url;
use uuid::Uuid;

/// Bounds the DNS work one page can ask for. Not a plan quota.
pub const DOMAINS_PER_PAGE: i64 = 10;
/// How long an active domain survives the removal of its TXT record.
pub const RELEASE_AFTER: i64 = 48 * 3600;
const PENDING_EVERY: i64 = 300;
const PENDING_FOR: i64 = 7 * 86_400;
const ACTIVE_EVERY: i64 = 3600;

const DOMAIN_SELECT: &str =
    "SELECT id, hostname, token, active, problem, cname_ok, created_at, checked_at, activated_at
                             FROM page_domain WHERE org_id = ?1 AND page_id = ?2";
/// The one condition for answering a host name, shared by the pages and the certificate question.
const SERVED: &str = "SELECT p.public_id FROM page_domain AS d
    JOIN status_page AS p ON p.org_id = d.org_id AND p.id = d.page_id
    JOIN organization AS o ON o.id = d.org_id
    WHERE d.hostname = ?1 AND d.active = 1 AND p.lifecycle = 'published' AND o.suspended_at IS NULL";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainProblem {
    RecordMissing,
    DnsUnavailable,
    HostnameTaken,
}

impl DomainProblem {
    fn as_str(self) -> &'static str {
        match self {
            Self::RecordMissing => "record_missing",
            Self::DnsUnavailable => "dns_unavailable",
            Self::HostnameTaken => "hostname_taken",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageDomain {
    pub id: i64,
    pub hostname: String,
    pub token: String,
    pub active: bool,
    pub problem: Option<DomainProblem>,
    /// Whether the `CNAME` was seen on the instance's target. Unknown before a check.
    pub cname_ok: Option<bool>,
    pub created_at: i64,
    pub checked_at: Option<i64>,
    pub activated_at: Option<i64>,
}

/// What the DNS says of a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proof {
    Found,
    Missing,
    Unavailable,
}

pub(crate) struct DomainClaim {
    pub id: i64,
    pub hostname: String,
    pub token: String,
}

impl PageRepo {
    pub(crate) async fn domains(&self, scope: &OrgScope, page_id: i64) -> Result<Vec<PageDomain>> {
        let scope = *scope;
        self.store()
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                page_in(&scope, &tx, page_id)?;
                let mut query = tx.prepare(&format!("{DOMAIN_SELECT} ORDER BY hostname"))?;
                let domains = query.query_map(params![scope.org_id, page_id], decode)?;
                Ok(domains.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    pub(crate) async fn domain(&self, scope: &OrgScope, page_id: i64, id: i64) -> Result<PageDomain> {
        let scope = *scope;
        self.store()
            .read(move |conn| domain_in(&scope, conn, page_id, id))
            .await
    }

    /// `hostname` is already normalised.
    pub(crate) async fn add_domain(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        hostname: String,
        now: i64,
    ) -> Result<PageDomain> {
        self.write(scope, actor, "page.domain.create", move |_, scope, tx| {
            page_in(scope, tx, page_id)?;
            let refused = |code| {
                Err(Error::Validation(vec![FieldError {
                    field: "hostname",
                    code,
                }]))
            };
            let (count, claimed): (i64, bool) = tx.query_row(
                "SELECT (SELECT count(*) FROM page_domain WHERE org_id = ?1 AND page_id = ?2),
                        EXISTS (SELECT 1 FROM page_domain WHERE org_id = ?1 AND hostname = ?3)",
                params![scope.org_id, page_id, hostname],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if claimed {
                return refused("duplicate");
            }
            if count >= DOMAINS_PER_PAGE {
                return refused("limit_reached");
            }
            let id = tx.query_row(
                "INSERT INTO page_domain (org_id, page_id, hostname, token, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
                params![
                    scope.org_id,
                    page_id,
                    hostname,
                    Uuid::new_v4().simple().to_string(),
                    now
                ],
                |row| row.get(0),
            )?;
            Ok((domain_in(scope, tx, page_id, id)?, page_id, None))
        })
        .await
    }

    pub(crate) async fn remove_domain(&self, scope: &OrgScope, actor: AuditActor, page_id: i64, id: i64) -> Result<()> {
        self.write(scope, actor, "page.domain.delete", move |_, scope, tx| {
            require_changed(tx.execute(
                "DELETE FROM page_domain WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page_id, id],
            )?)?;
            Ok(((), page_id, None))
        })
        .await
    }

    /// The claims to look up now, over every organisation. Suspended ones stay in, so that a
    /// name whose owner changed is released all the same. The longest wait comes first: new claims
    /// must not keep an active domain from its check.
    pub(crate) async fn due_domains(&self, now: i64, limit: u32) -> Result<Vec<DomainClaim>> {
        self.store()
            .read(move |conn| {
                let mut query = conn.prepare(
                    "SELECT id, hostname, token FROM page_domain
                     WHERE CASE active
                        WHEN 1 THEN checked_at <= :now - :active_every
                        ELSE created_at > :now - :pending_for AND coalesce(checked_at, 0) <= :now - :pending_every
                     END
                     ORDER BY coalesce(checked_at, created_at), id LIMIT :limit",
                )?;
                let claims = query.query_map(
                    named_params! {
                        ":now": now,
                        ":active_every": ACTIVE_EVERY,
                        ":pending_for": PENDING_FOR,
                        ":pending_every": PENDING_EVERY,
                        ":limit": limit,
                    },
                    |row| {
                        Ok(DomainClaim {
                            id: row.get(0)?,
                            hostname: row.get(1)?,
                            token: row.get(2)?,
                        })
                    },
                )?;
                Ok(claims.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Takes the right to look a claim up now. Requests made at the same time get it once.
    pub(crate) async fn begin_domain_check(&self, id: i64, now: i64, interval: i64) -> Result<bool> {
        self.store()
            .write(move |tx| {
                let taken = tx.execute(
                    "UPDATE page_domain SET checked_at = ?2
                     WHERE id = ?1 AND (checked_at IS NULL OR checked_at <= ?2 - ?3)",
                    params![id, now, interval],
                )?;
                Ok(taken == 1)
            })
            .await
    }

    /// Apply a lookup. The claim may have been removed since: nothing is then written.
    pub(crate) async fn record_domain_check(
        &self,
        id: i64,
        proof: Proof,
        cname_ok: Option<bool>,
        now: i64,
    ) -> Result<()> {
        self.store()
            .write(move |tx| {
                let Some((active, taken, missing_since)) = tx
                    .query_row(
                        "SELECT d.active, EXISTS (SELECT 1 FROM page_domain AS other
                             WHERE other.hostname = d.hostname AND other.active = 1 AND other.id <> d.id),
                             d.missing_since
                         FROM page_domain AS d WHERE d.id = ?1",
                        [id],
                        |row| {
                            Ok((
                                row.get::<_, bool>(0)?,
                                row.get::<_, bool>(1)?,
                                row.get::<_, Option<i64>>(2)?,
                            ))
                        },
                    )
                    .optional()?
                else {
                    return Ok(());
                };
                let (active, problem, missing_since) = match proof {
                    Proof::Found if taken => (false, Some(DomainProblem::HostnameTaken), None),
                    Proof::Found => (true, None, None),
                    Proof::Missing => {
                        let since = missing_since.unwrap_or(now);
                        let kept = active && now - since < RELEASE_AFTER;
                        (kept, Some(DomainProblem::RecordMissing), kept.then_some(since))
                    }
                    Proof::Unavailable => (active, Some(DomainProblem::DnsUnavailable), missing_since),
                };
                tx.execute(
                    "UPDATE page_domain SET active = ?2, problem = ?3, missing_since = ?4,
                        cname_ok = coalesce(?5, cname_ok), checked_at = ?6,
                        activated_at = CASE WHEN ?2 THEN coalesce(activated_at, ?6) END
                     WHERE id = ?1",
                    params![
                        id,
                        active,
                        problem.map(DomainProblem::as_str),
                        missing_since,
                        cname_ok,
                        now
                    ],
                )?;
                Ok(())
            })
            .await
    }
}

/// Active custom domains, read with each public request.
pub(crate) struct ServedDomains;

impl ServedDomains {
    pub async fn contains(store: &Store, host: String) -> Result<bool> {
        store.read(move |conn| Ok(served_page(conn, &host)?.is_some())).await
    }
}

impl HostBindings for ServedDomains {
    fn active_binding(&self, tx: &Transaction<'_>, host: &str) -> Result<Option<HostBinding>> {
        served_page(tx, host)?
            .map(|page_public_id| {
                let origin = Url::parse(&format!("https://{host}/")).map_err(|_| Error::NotFound)?;
                Ok(HostBinding { origin, page_public_id })
            })
            .transpose()
    }
}

fn served_page(conn: &Connection, host: &str) -> Result<Option<String>> {
    Ok(conn.query_row(SERVED, [host], |row| row.get(0)).optional()?)
}

fn domain_in(scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<PageDomain> {
    conn.query_row(
        &format!("{DOMAIN_SELECT} AND id = ?3"),
        params![scope.org_id, page_id, id],
        decode,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn decode(row: &Row<'_>) -> rusqlite::Result<PageDomain> {
    Ok(PageDomain {
        id: row.get(0)?,
        hostname: row.get(1)?,
        token: row.get(2)?,
        active: row.get(3)?,
        problem: row
            .get::<_, Option<String>>(4)?
            .map(|problem| match problem.as_str() {
                "record_missing" => Ok(DomainProblem::RecordMissing),
                "dns_unavailable" => Ok(DomainProblem::DnsUnavailable),
                "hostname_taken" => Ok(DomainProblem::HostnameTaken),
                _ => Err(rusqlite::Error::InvalidQuery),
            })
            .transpose()?,
        cname_ok: row.get(5)?,
        created_at: row.get(6)?,
        checked_at: row.get(7)?,
        activated_at: row.get(8)?,
    })
}
