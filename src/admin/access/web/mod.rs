mod api;
mod spec;
mod ui;

pub use spec::openapi;
pub(crate) use spec::{openapi_responses, openapi_schemas};

use super::super::contract::RoleKey;
use super::super::{list_audit, AdminState, AuditEntry, AuditFilter, PageSize};
use super::{members, CommandResult};
use crate::error::Result;
use crate::http::admin::{Actor, ApiProblem, Permission};
use crate::store::OrgScope;
use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use axum::Router;
use rusqlite::Connection;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub fn routes() -> Router<AdminState> {
    api::routes().merge(ui::routes())
}

#[derive(Clone, Copy)]
struct Id(i64);

impl FromRequestParts<AdminState> for Id {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> CommandResult<Self> {
        let Path(values) = Path::<std::collections::HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::not_found())?;
        values
            .get("id")
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id > 0)
            .map(Self)
            .ok_or_else(ApiProblem::not_found)
    }
}

struct RolePath(RoleKey);

impl FromRequestParts<AdminState> for RolePath {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> CommandResult<Self> {
        let Path(values) = Path::<std::collections::HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::not_found())?;
        values
            .get("role")
            .and_then(|key| key.parse().ok())
            .map(Self)
            .ok_or_else(ApiProblem::not_found)
    }
}

struct Parameters<T>(T);

impl<T: DeserializeOwned> FromRequestParts<AdminState> for Parameters<T> {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, _: &AdminState) -> CommandResult<Self> {
        serde_urlencoded::from_str(parts.uri.query().unwrap_or_default())
            .map(Self)
            .map_err(|_| ApiProblem::bad_request("invalid_parameters"))
    }
}

#[derive(Default, Deserialize)]
struct Pagination {
    limit: Option<u32>,
    cursor: Option<String>,
}

impl Pagination {
    fn decode(&self, state: &AdminState, scope: OrgScope, resource: &str) -> CommandResult<(PageSize, Option<i64>)> {
        let after = self
            .cursor
            .as_deref()
            .map(|cursor| state.cursor_codec()?.decode(scope, resource, b"", cursor))
            .transpose()?;
        Ok((PageSize::new(self.limit)?, after))
    }
}

#[derive(Serialize)]
struct Page<T> {
    items: Vec<T>,
    next_cursor: Option<String>,
}

async fn scoped_read<T: Send + 'static>(
    state: &AdminState,
    actor: &Actor,
    read: impl FnOnce(&Connection, OrgScope) -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    let scope = actor.scope();
    Ok(state.store.read(move |conn| read(conn, scope)).await?)
}

async fn page<T: Send + 'static>(
    state: &AdminState,
    actor: &Actor,
    resource: &str,
    permission: Permission,
    pagination: Pagination,
    read: impl FnOnce(&Connection, OrgScope, i64, PageSize) -> Result<Vec<T>> + Send + 'static,
    id: impl Fn(&T) -> i64,
) -> CommandResult<Page<T>> {
    let (size, after) = pagination.decode(state, actor.scope(), resource)?;
    actor.require(permission)?;
    let mut items = scoped_read(state, actor, move |conn, scope| {
        read(conn, scope, after.unwrap_or(0), size)
    })
    .await?;
    let next_cursor = if items.len() > size.get() as usize {
        items.pop();
        items
            .last()
            .map(|last| state.cursor_codec()?.encode(actor.scope(), resource, b"", &id(last)))
            .transpose()?
    } else {
        None
    };
    Ok(Page { items, next_cursor })
}

#[derive(Serialize)]
struct AuditItem {
    #[serde(flatten)]
    entry: AuditEntry,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor_name: Option<String>,
}

fn audit_author_permission(kind: &str) -> Option<Permission> {
    match kind {
        "account" => Some(Permission::ManageMembers),
        "token" => Some(Permission::ReadTokens),
        _ => None,
    }
}

async fn audit_page(
    state: &AdminState,
    actor: &Actor,
    pagination: Pagination,
    include_actor_names: bool,
) -> CommandResult<Page<AuditItem>> {
    let resource = "audit";
    let (size, before) = pagination.decode(state, actor.scope(), resource)?;
    actor.require(Permission::ReadAudit)?;
    let page = list_audit(&state.store, actor.scope(), AuditFilter::default(), before, size).await?;
    let visible_actors: HashSet<_> = page
        .entries
        .iter()
        .filter(|entry| {
            include_actor_names
                && audit_author_permission(&entry.actor_kind).is_some_and(|permission| actor.allows(permission))
        })
        .map(|entry| (entry.actor_kind.clone(), entry.actor_id))
        .collect();
    let authors = if visible_actors.is_empty() {
        HashMap::new()
    } else {
        scoped_read(state, actor, move |conn, scope| members::authors(conn, scope, visible_actors)).await?
    };
    let next_cursor = page
        .next_position
        .map(|position| state.cursor_codec()?.encode(actor.scope(), resource, b"", &position))
        .transpose()?;
    Ok(Page {
        items: page
            .entries
            .into_iter()
            .map(|entry| AuditItem {
                actor_name: authors.get(&(entry.actor_kind.clone(), entry.actor_id)).cloned(),
                entry,
            })
            .collect(),
        next_cursor,
    })
}

async fn delete_organisation(state: &AdminState, actor: Actor, confirm: String) -> CommandResult<()> {
    let state = state.clone();
    // Complete the post-commit work when the client goes away during deletion.
    tokio::spawn(async move {
        let scope = actor.scope();
        let monitors = super::organisations::delete(&state.store, actor, confirm, state.now()).await?;
        if !monitors.is_empty() && state.monitor_runtime.reconcile(scope, monitors).await.is_err() {
            tracing::warn!(event = "organisation_monitor_reconciliation_failed");
        }
        Ok(())
    })
    .await
    .map_err(|_| ApiProblem::internal())?
}
