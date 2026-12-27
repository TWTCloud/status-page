//! Organisations seen from the platform: what each may hold, what it holds, and its suspension.
//! Also the sign-up settings, which decide the quota of the organisations to come, and the target
//! policy, which decides what all of them may contact.

mod api;
mod web;

use super::permissions::{self, Rights};
use crate::error::{Error, Result};
use crate::http::admin::identity::SignUp;
use crate::http::admin::{AdminState, ApiProblem, OpenApiOperation, PageSize, SessionRequest};
use crate::store::quotas::{Quota, Usage};
use crate::store::OrgScope;
use crate::target_policy::TargetPolicy;
use axum::extract::DefaultBodyLimit;
use axum::Router;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

type CommandResult<T> = std::result::Result<T, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    api::routes()
        .merge(web::routes())
        .layer(DefaultBodyLimit::max(16 * 1024))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    api::openapi()
}

#[derive(Serialize)]
struct Organisation {
    id: i64,
    slug: String,
    name: String,
    suspended: bool,
    quota: Quota,
    usage: Usage,
}

struct Organisations {
    items: Vec<Organisation>,
    next_after: Option<i64>,
    sign_up: SignUp,
    target_policy: TargetPolicy,
}

async fn list(
    state: &AdminState,
    session: &SessionRequest,
    after: Option<i64>,
    size: PageSize,
) -> CommandResult<Organisations> {
    let now = state.now();
    read(state, session, move |conn| {
        let limit = size.get() as usize;
        let mut query = conn.prepare("SELECT id FROM organization WHERE id > ?1 ORDER BY id LIMIT ?2")?;
        let mut ids = query
            .query_map(params![after.unwrap_or(0), size.get() + 1], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        let more = ids.len() > limit;
        ids.truncate(limit);
        Ok(Organisations {
            next_after: ids.last().copied().filter(|_| more),
            items: ids
                .into_iter()
                .map(|id| organisation(conn, id, now))
                .collect::<Result<_>>()?,
            sign_up: SignUp::load(conn)?,
            target_policy: TargetPolicy::load(conn)?,
        })
    })
    .await
}

async fn detail(state: &AdminState, session: &SessionRequest, id: i64) -> CommandResult<Organisation> {
    let now = state.now();
    read(state, session, move |conn| organisation(conn, id, now)).await
}

async fn sign_up(state: &AdminState, session: &SessionRequest) -> CommandResult<SignUp> {
    read(state, session, SignUp::load).await
}

async fn target_policy(state: &AdminState, session: &SessionRequest) -> CommandResult<TargetPolicy> {
    read(state, session, TargetPolicy::load).await
}

/// Reads one snapshot after checking the current rights in it.
async fn read<T: Send + 'static>(
    state: &AdminState,
    session: &SessionRequest,
    load: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            if let Err(problem) = permissions::current(&snapshot, &session, now).and_then(Rights::require_admin) {
                return Ok(Err(problem));
            }
            Ok(Ok(load(&snapshot)?))
        })
        .await?
}

fn organisation(conn: &Connection, id: i64, now: i64) -> Result<Organisation> {
    let (slug, name, suspended) = conn
        .query_row(
            "SELECT slug, name, suspended_at IS NOT NULL FROM organization WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let scope = OrgScope { org_id: id };
    Ok(Organisation {
        id,
        slug,
        name,
        suspended,
        quota: Quota::load(conn, scope)?,
        usage: Usage::load(conn, scope, now)?,
    })
}

async fn set_quota(state: &AdminState, session: &SessionRequest, id: i64, quota: Quota) -> CommandResult<Organisation> {
    command(state, session, move |tx, admin, now| {
        let before = organisation(tx, id, now)?;
        if before.quota != quota.validate()? {
            quota.save(tx, OrgScope { org_id: id })?;
            audit(tx, admin, "organisation", id, "quota_changed", now)?;
        }
        organisation(tx, id, now)
    })
    .await
}

async fn set_suspended(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    suspended: bool,
) -> CommandResult<Organisation> {
    let state = state.clone();
    let session = session.clone();
    // Stop or start the checks even if the client goes away after the write.
    tokio::spawn(async move {
        let (organisation, monitors) = command(&state, &session, move |tx, admin, now| {
            let changed = tx.execute(
                "UPDATE organization SET suspended_at = ?2 WHERE id = ?1 AND (suspended_at IS NOT NULL) <> ?3",
                params![id, suspended.then_some(now), suspended],
            )?;
            let mut monitors = Vec::new();
            if changed == 1 {
                let action = if suspended { "suspended" } else { "resumed" };
                audit(tx, admin, "organisation", id, action, now)?;
                let mut query = tx.prepare("SELECT id FROM monitor WHERE org_id = ?1")?;
                monitors = query
                    .query_map([id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
            }
            Ok((organisation(tx, id, now)?, monitors))
        })
        .await?;
        if state
            .monitor_runtime
            .reconcile(OrgScope { org_id: id }, monitors)
            .await
            .is_err()
        {
            tracing::warn!(event = "organisation_monitor_reconciliation_failed");
        }
        Ok(organisation)
    })
    .await
    .map_err(|_| ApiProblem::internal())?
}

/// Refuses to open what could not work or would give away unlimited organisations.
async fn set_sign_up(state: &AdminState, session: &SessionRequest, settings: SignUp) -> CommandResult<SignUp> {
    if settings.open && !state.smtp_configured {
        return Err(ApiProblem::conflict("sign_up_needs_mail"));
    }
    if settings.open && !state.identity.local_sign_in() {
        return Err(ApiProblem::conflict("sign_up_needs_local_sign_in"));
    }
    command(state, session, move |tx, admin, now| {
        settings.quota.validate()?;
        if settings.open {
            settings.quota.require_every_limit()?;
        }
        let before = SignUp::load(tx)?;
        if before != settings {
            settings.save(tx)?;
            let action = match (before.open, settings.open) {
                (false, true) => "opened",
                (true, false) => "closed",
                _ => "quota_changed",
            };
            audit(tx, admin, "sign_up", 1, action, now)?;
        }
        Ok(settings)
    })
    .await
}

async fn set_target_policy(
    state: &AdminState,
    session: &SessionRequest,
    policy: TargetPolicy,
) -> CommandResult<TargetPolicy> {
    let saved = command(state, session, move |tx, admin, now| {
        let before = TargetPolicy::load(tx)?;
        if before != policy {
            policy.save(tx)?;
            let action = match (before.enabled, policy.enabled) {
                (false, true) => "enabled",
                (true, false) => "disabled",
                _ => "networks_changed",
            };
            audit(tx, admin, "target_policy", 1, action, now)?;
        }
        Ok(policy)
    })
    .await?;
    state.targets.refresh(&state.store).await?;
    Ok(saved)
}

async fn command<T: Send + 'static>(
    state: &AdminState,
    session: &SessionRequest,
    write: impl FnOnce(&Transaction<'_>, i64, i64) -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .write_with(move |tx| {
            permissions::current(tx, &session, now)?.require_admin()?;
            session.identity.require_recent_reauthentication(now)?;
            Ok(write(tx, session.identity.account_id, now)?)
        })
        .await
}

fn audit(tx: &Transaction<'_>, actor_id: i64, resource: &str, id: i64, action: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO platform_audit_event (actor_id, resource, resource_id, action, occurred_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_id, resource, id, action, now],
    )?;
    Ok(())
}
