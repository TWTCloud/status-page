use super::{repo, ApiBody, MonitorId};
use crate::crypto::Key;
use crate::error::invalid;
use crate::http::admin::access::require_current;
use crate::http::admin::identity::session_in;
use crate::http::admin::{
    append_audit, write_once, Actor, AdminState, ApiProblem, AuditAction, AuditResource, MutationResponse,
    OpenApiOperation, OrgRequest, Permission,
};
use crate::store::domain_settings::{self, Config};
use axum::extract::State;
use axum::http::Method;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

const SETTINGS: &str = "/api/v1/monitors/{id}/domain-settings";
const ACCEPT: &str = "/api/v1/monitors/{id}/domain-settings/accept";
const MAX_SELECTORS: usize = 10;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(SETTINGS, get(read).put(configure))
        .route(ACCEPT, post(accept))
}

pub(super) fn openapi() -> impl Iterator<Item = OpenApiOperation> {
    let selectors = json!({
        "type": "array", "maxItems": MAX_SELECTORS,
        "items": {"type": "string", "maxLength": 253, "description": "A DKIM selector, without the domain."}
    });
    let settings = json!({
        "type": "object",
        "required": ["selectors", "include_addresses"],
        "properties": {"selectors": selectors, "include_addresses": {"type": "boolean"}}
    });
    let records = json!({
        "type": "object",
        "additionalProperties": {"type": "array", "items": {"type": "string"}}
    });
    let status = json!({
        "type": "object",
        "required": ["settings", "can_configure"],
        "properties": {
            "settings": {
                "type": ["object", "null"],
                "required": ["config", "reference", "change", "last_checked_at", "dns_read"],
                "properties": {
                    "config": settings,
                    "reference": {"anyOf": [records, {"type": "null"}]},
                    "change": {
                        "type": ["object", "null"],
                        "required": ["id", "before", "after"],
                        "properties": {"id": {"type": "integer"}, "before": records, "after": records}
                    },
                    "last_checked_at": {"type": ["integer", "null"]},
                    "dns_read": {"type": ["boolean", "null"]}
                }
            },
            "can_configure": {"type": "boolean"}
        }
    });
    [
        (
            Method::GET,
            SETTINGS,
            "getDomainSettings",
            "Read the DNS reference and any confirmed change",
            None,
        ),
        (
            Method::PUT,
            SETTINGS,
            "configureDomainSettings",
            "Configure DNS settings monitoring",
            Some(json!({
                "type": "object",
                "required": ["enabled", "selectors", "include_addresses"],
                "properties": {
                    "enabled": {"type": "boolean"}, "selectors": selectors, "include_addresses": {"type": "boolean"}
                }
            })),
        ),
        (
            Method::POST,
            ACCEPT,
            "acceptDomainSettings",
            "Accept the specified confirmed DNS change as a signed-in user",
            Some(json!({
                "type": "object",
                "required": ["change_id"],
                "properties": {"change_id": {"type": "integer", "minimum": 1}}
            })),
        ),
    ]
    .into_iter()
    .map(move |(method, path, operation_id, summary, request)| {
        let mut parameters = vec![
            json!({"$ref": "#/components/parameters/Organisation"}),
            json!({"name": "id", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}),
        ];
        if request.is_some() {
            parameters.extend([
                json!({"$ref": "#/components/parameters/CsrfToken"}),
                json!({"$ref": "#/components/parameters/IdempotencyKey"}),
            ]);
        }
        let mut operation = json!({
            "operationId": operation_id,
            "summary": summary,
            "tags": ["Monitors"],
            "parameters": parameters,
            "responses": {
                "400": {"description": "Invalid request"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Insufficient permission"},
                "404": {"description": "Unknown domain monitor"},
                "429": {"description": "Rate limit exceeded"}
            }
        });
        if method == Method::POST {
            operation["security"] = json!([{"sessionAuth": []}]);
        }
        if let Some(schema) = request {
            operation["requestBody"] = json!({
                "required": true, "content": {"application/json": {"schema": schema}}
            });
            operation["responses"]["204"] = json!({"description": "Saved"});
            operation["responses"]["409"] = json!({"description": "Idempotency conflict or superseded DNS change"});
            operation["responses"]["422"] = json!({"description": "Invalid fields"});
        } else {
            operation["responses"]["200"] = json!({
                "description": "DNS monitoring configuration and status",
                "content": {"application/json": {"schema": status}}
            });
        }
        OpenApiOperation {
            method,
            path,
            operation,
        }
    })
}

async fn read(
    State(state): State<AdminState>,
    org: OrgRequest,
    MonitorId(id): MonitorId,
) -> Result<Json<Value>, ApiProblem> {
    let actor = org.actor();
    let scope = actor.scope();
    let key = state.instance_key()?.clone();
    let settings = state
        .store
        .read(move |conn| {
            domain_settings::host_in(&scope, conn, &key, id)?;
            domain_settings::settings_in(&scope, conn, id)
        })
        .await?;
    actor.require(Permission::Read)?;
    Ok(Json(
        json!({"settings": settings, "can_configure": actor.allows(Permission::ManageMonitors)}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configure {
    enabled: bool,
    selectors: Vec<String>,
    include_addresses: bool,
}

impl Configure {
    fn config(self, host: &str) -> Result<Option<Config>, ApiProblem> {
        if self.selectors.len() > MAX_SELECTORS {
            return Err(invalid("selectors").into());
        }
        let mut selectors = Vec::with_capacity(self.selectors.len());
        for selector in self.selectors {
            let selector = selector.trim();
            if selector.len() + "._domainkey.".len() + host.len() > 253
                || !selector.split('.').all(|label| {
                    let label = label.as_bytes();
                    label.len() <= 63
                        && label.first().is_some_and(u8::is_ascii_alphanumeric)
                        && label.last().is_some_and(u8::is_ascii_alphanumeric)
                        && label.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
                })
            {
                return Err(invalid("selectors").into());
            }
            selectors.push(selector.to_ascii_lowercase());
        }
        selectors.sort_unstable();
        selectors.dedup();
        Ok(self.enabled.then_some(Config {
            selectors,
            include_addresses: self.include_addresses,
        }))
    }
}

fn writable_domain_in(conn: &Connection, actor: &Actor, key: &Key, id: i64, now: i64) -> Result<String, ApiProblem> {
    let host = domain_settings::host_in(&actor.scope(), conn, key, id)?;
    require_current(conn, actor, Permission::ManageMonitors, now)?;
    if let Some(digest) = actor.session_digest() {
        session_in(conn, digest, now)?
            .filter(|identity| Some(identity.account_id) == actor.session().map(|session| session.account_id))
            .ok_or_else(ApiProblem::unauthorized)?;
    }
    Ok(host)
}

async fn configure(
    State(state): State<AdminState>,
    org: OrgRequest,
    MonitorId(id): MonitorId,
    input: ApiBody,
) -> Result<Response, ApiProblem> {
    let actor = org.actor().clone();
    let scope = actor.scope();
    repo::exists(&state.store, scope, id).await?;
    actor.require(Permission::ManageMonitors)?;
    let draft: Configure = input.decode()?;
    let idempotency = input.idempotency(&actor)?;
    let key = state.instance_key()?.clone();
    let now = state.now();
    let outcome = write_once(&state.store, idempotency, now, move |tx| {
        let host = writable_domain_in(tx, &actor, &key, id, now)?;
        if domain_settings::configure_in(&scope, tx, id, draft.config(&host)?)? {
            append_audit(tx, &actor, AuditResource::Monitor, Some(id), AuditAction::Updated, now)?;
        }
        Ok(MutationResponse::no_content())
    })
    .await?;
    Ok(outcome.response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    change_id: i64,
}

async fn accept(
    State(state): State<AdminState>,
    org: OrgRequest,
    MonitorId(id): MonitorId,
    input: ApiBody,
) -> Result<Response, ApiProblem> {
    let actor = org.actor().clone();
    let scope = actor.scope();
    repo::exists(&state.store, scope, id).await?;
    actor.require(Permission::ManageMonitors)?;
    actor.session().ok_or_else(ApiProblem::forbidden)?;
    let Accept { change_id } = input.decode()?;
    if change_id < 1 {
        return Err(invalid("change_id").into());
    }
    let idempotency = input.idempotency(&actor)?;
    let key = state.instance_key()?.clone();
    let now = state.now();
    let outcome = write_once(&state.store, idempotency, now, move |tx| {
        writable_domain_in(tx, &actor, &key, id, now)?;
        if !domain_settings::accept_in(&scope, tx, id, change_id)? {
            return Err(ApiProblem::conflict("settings_changed"));
        }
        append_audit(tx, &actor, AuditResource::Monitor, Some(id), AuditAction::Accepted, now)?;
        Ok(MutationResponse::no_content())
    })
    .await?;
    Ok(outcome.response)
}
