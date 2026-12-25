use super::web::{pairing_commands, pairing_origin, pairing_progress};
use super::{credential_request, repo, Caller, Resource, StateCode, PLATFORM_API};
use crate::collector_contract::{CollectorChange, CollectorCommand, CollectorSummary, LocationKind};
use crate::crypto::Secret;
use crate::http::admin::{single_header, AdminState, ApiJson, ApiProblem, OpenApiOperation};
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const API: &str = "/api/v1/collectors";

macro_rules! collector_paths {
    ($prefix:literal) => {
        [
            $prefix,
            concat!($prefix, "/{id}"),
            concat!($prefix, "/{id}/{action}"),
            concat!($prefix, "/pairing-code"),
        ]
    };
}

const ORG_PATHS: [&str; 4] = collector_paths!("/api/v1/collectors");
const PLATFORM_PATHS: [&str; 4] = collector_paths!("/api/v1/platform/collectors");

pub(super) fn routes() -> Router<AdminState> {
    [ORG_PATHS, PLATFORM_PATHS]
        .into_iter()
        .fold(Router::new(), |router, [root, resource, action, pairing]| {
            router
                .route(root, get(list).post(create))
                .route(pairing, post(create_and_pair))
                .route(resource, get(detail).delete(remove))
                .route(action, get(pairing_status).post(change))
        })
}

fn projection(caller: &Caller, summary: &CollectorSummary, now: i64) -> Value {
    let (kind, region) = match &summary.location.kind {
        LocationKind::Shared { region } => ("shared", Some(region.as_str())),
        LocationKind::Private { .. } => ("private", None),
        LocationKind::Local => ("local", None),
    };
    if !caller.can_see_telemetry(summary) {
        return json!({
            "id": summary.location.id, "kind": kind, "region": region, "assignment_count": summary.assignment_count
        });
    }
    json!({
        "id": summary.location.id, "name": summary.name, "kind": kind, "region": region,
        "state": StateCode::remote(summary, now).code(), "assignment_count": summary.assignment_count,
        "last_contact_at": summary.last_contact_at, "binary_version": summary.binary_version, "queue": summary.queue
    })
}

async fn list(State(state): State<AdminState>, caller: Caller) -> Result<Json<Value>, ApiProblem> {
    let summaries = caller.list(&state).await?;
    let now = state.now();
    let mut locations = Vec::new();
    if let Some(scope) = caller.scope() {
        let (id, count) = repo::local(&state.store, scope).await?;
        locations.push(json!({"id": id, "kind": "local", "state": "available", "assignment_count": count}));
    }
    locations.extend(summaries.iter().map(|summary| projection(&caller, summary, now)));
    if let Some(scope) = caller.scope() {
        let mut unavailable = repo::unavailable(&state.store, scope).await?;
        for location in &mut locations {
            let id = location["id"].as_i64().unwrap_or_default();
            location["unavailable"] = json!(unavailable.remove(&id).unwrap_or_default());
        }
    }
    // The page that shows them needs a session: an API token sees no more than before.
    let events = match caller.identity() {
        Ok(_) => repo::recent_events(&state.store, caller.scope()).await?,
        Err(_) => Vec::new(),
    };
    // Said before a form is filled in: why no pairing code could be issued from it.
    let pairing_blocker = pairing_origin(&state).err().map(|problem| problem.code());
    Ok(Json(json!({
        "locations": locations,
        "events": events,
        "pairing_blocker": pairing_blocker
    })))
}

async fn detail(
    State(state): State<AdminState>,
    caller: Caller,
    resource: Resource,
) -> Result<Json<Value>, ApiProblem> {
    let summary = caller.get(&state, resource.id).await?;
    let mut view = projection(&caller, &summary, state.now());
    if caller.can_see_telemetry(&summary) {
        let detail = repo::details(&state.store, caller.scope(), resource.id).await?;
        view["assignments"] = json!(detail.assignments);
        view["paired"] = detail.paired.into();
        view["pairing_pending"] = detail.pairing_pending.into();
    }
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    region: Option<String>,
}

async fn create(
    State(state): State<AdminState>,
    caller: Caller,
    ApiJson(body): ApiJson<Create>,
) -> Result<Response, ApiProblem> {
    let command = CollectorCommand::Create {
        name: body.name,
        region: body.region,
    };
    match caller.apply(&state, command, None).await? {
        CollectorChange::Saved(summary) => {
            Ok((StatusCode::CREATED, Json(projection(&caller, &summary, state.now()))).into_response())
        }
        _ => Err(ApiProblem::internal()),
    }
}

async fn create_and_pair(
    State(state): State<AdminState>,
    caller: Caller,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Create>,
) -> Result<Response, ApiProblem> {
    if !caller.can_create_and_pair() {
        return Err(ApiProblem::forbidden());
    }
    let command = CollectorCommand::CreateAndPair {
        name: body.name,
        region: body.region,
    };
    issue_pairing_code(&state, &caller, uri.path(), &headers, command).await
}

fn idempotency_key(headers: &HeaderMap) -> Result<&str, ApiProblem> {
    single_header(headers, "idempotency-key")?
        .ok_or_else(|| ApiProblem::bad_request("idempotency_key_required"))
}

/// Issues a one-time code and the commands that use it, as the pairing screen does. Nothing is
/// issued when the collector machine could not reach this server.
async fn issue_pairing_code(
    state: &AdminState,
    caller: &Caller,
    path: &str,
    headers: &HeaderMap,
    command: CollectorCommand,
) -> Result<Response, ApiProblem> {
    let origin = pairing_origin(state)?;
    let request = credential_request(path, idempotency_key(headers)?, &command)?;
    match caller.apply(state, command, Some(request)).await? {
        CollectorChange::PairingCodeIssued {
            collector_id,
            installation,
            secret,
        } => {
            let commands = pairing_commands(collector_id, &secret, &origin);
            let body = json!({
                "id": collector_id, "installation": installation, "code": secret.expose(), "server_url": origin,
                "command": commands.command.expose(), "updates_command": commands.updates_command.expose(),
                "package_command": commands.package_command.as_ref().map(Secret::expose),
                "port_command": commands.port_command
            });
            Ok((StatusCode::CREATED, Json(body)).into_response())
        }
        _ => Err(ApiProblem::internal()),
    }
}

async fn pairing_status(
    State(state): State<AdminState>,
    caller: Caller,
    resource: Resource,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<Value>, ApiProblem> {
    let (summary, status) = pairing_progress(&state, &caller, &resource, &uri).await?;
    Ok(Json(json!({
        "state": status.map_or("invalid", StateCode::code),
        "last_contact_at": summary.last_contact_at,
        "binary_version": summary.binary_version
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    expires_at: Option<i64>,
}

async fn change(
    State(state): State<AdminState>,
    caller: Caller,
    resource: Resource,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ApiJson(input): ApiJson<Credential>,
) -> Result<Response, ApiProblem> {
    let id = resource.id;
    let command = match resource.action.as_deref() {
        Some("pairing-code") if input.expires_at.is_none() => CollectorCommand::IssuePairingCode { id },
        Some("pair") => CollectorCommand::Pair {
            id,
            expires_at: input.expires_at,
        },
        Some("rotate") => CollectorCommand::IssueCredential {
            id,
            expires_at: input.expires_at,
        },
        Some("revoke") if input.expires_at.is_none() => {
            caller
                .apply(&state, CollectorCommand::RevokeCredential { id }, None)
                .await?;
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        _ => return Err(ApiProblem::not_found()),
    };
    let summary = caller.get(&state, id).await?;
    if !caller.can_see_telemetry(&summary) {
        return Err(ApiProblem::not_found());
    }
    if matches!(command, CollectorCommand::IssuePairingCode { .. }) {
        return issue_pairing_code(&state, &caller, uri.path(), &headers, command).await;
    }
    let request = credential_request(uri.path(), idempotency_key(&headers)?, &command)?;
    match caller.apply(&state, command, Some(request)).await? {
        CollectorChange::Credential { id, secret } => {
            Ok((StatusCode::CREATED, Json(json!({"id": id, "token": secret.expose()}))).into_response())
        }
        _ => Err(ApiProblem::internal()),
    }
}

async fn remove(State(state): State<AdminState>, caller: Caller, resource: Resource) -> Result<StatusCode, ApiProblem> {
    caller
        .apply(&state, CollectorCommand::Remove { id: resource.id }, None)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn openapi() -> Vec<OpenApiOperation> {
    let operations = [
        (
            Method::GET,
            "ListCollectors",
            "List available collector locations",
            "200",
        ),
        (Method::POST, "CreateCollector", "Create a collector", "201"),
        (Method::GET, "GetCollector", "Read a collector", "200"),
        (
            Method::DELETE,
            "RemoveCollector",
            "Remove an unassigned collector",
            "204",
        ),
        (
            Method::POST,
            "PairCollector",
            "Issue the one-time pairing credential",
            "201",
        ),
        (
            Method::POST,
            "RotateCollector",
            "Replace the active credential atomically",
            "201",
        ),
        (Method::POST, "RevokeCollector", "Revoke the current credential", "204"),
        (
            Method::POST,
            "CreateAndPairCollector",
            "Create a collector and issue its one-time pairing code",
            "201",
        ),
        (
            Method::POST,
            "IssuePairingCode",
            "Issue a one-time pairing code and the commands that use it",
            "201",
        ),
        (
            Method::GET,
            "ReadPairingStatus",
            "Read whether an installation has made contact",
            "200",
        ),
    ];
    let paths = [
        (
            [
                API,
                API,
                ORG_PATHS[1],
                ORG_PATHS[1],
                "/api/v1/collectors/{id}/pair",
                "/api/v1/collectors/{id}/rotate",
                "/api/v1/collectors/{id}/revoke",
                ORG_PATHS[3],
                "/api/v1/collectors/{id}/pairing-code",
                "/api/v1/collectors/{id}/pairing-status",
            ],
            "organisation",
        ),
        (
            [
                PLATFORM_API,
                PLATFORM_API,
                PLATFORM_PATHS[1],
                PLATFORM_PATHS[1],
                "/api/v1/platform/collectors/{id}/pair",
                "/api/v1/platform/collectors/{id}/rotate",
                "/api/v1/platform/collectors/{id}/revoke",
                PLATFORM_PATHS[3],
                "/api/v1/platform/collectors/{id}/pairing-code",
                "/api/v1/platform/collectors/{id}/pairing-status",
            ],
            "platform",
        ),
    ];
    paths.into_iter().flat_map(|(paths, authority)| {
        operations.iter().zip(paths).map(move |((method, id, summary, status), path)| {
            let platform = authority == "platform";
            let credential = matches!(*id, "PairCollector" | "RotateCollector");
            let pairing = matches!(*id, "CreateAndPairCollector" | "IssuePairingCode");
            let single_delivery = credential || pairing;
            let status_read = *id == "ReadPairingStatus";
            let session_only =
                platform || single_delivery || status_read || matches!(*id, "RevokeCollector" | "RemoveCollector");
            let mut parameters = Vec::new();
            if !platform {
                parameters.push(json!({"$ref":"#/components/parameters/Organisation"}));
            }
            if !method.is_safe() {
                parameters.push(json!({"$ref":"#/components/parameters/CsrfToken"}));
            }
            if path.contains("{id}") {
                parameters.push(json!({"name":"id", "in":"path", "required":true,"schema":{"type":"integer","minimum":1}}));
            }
            if single_delivery {
                parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","maxLength":128}}));
            }
            if status_read {
                parameters.push(json!({"name":"installation","in":"query","required":false,"schema":{"type":"string","format":"uuid"}}));
            }
            let mut operation = json!({
                "operationId": format!("{authority}{id}"), "summary":summary,
                "parameters":parameters,
                "responses":{(*status):{"description": if single_delivery {"Single delivery; never persisted as a response"} else {"Success"}},
                    "403":{"description":"Permission, CSRF or recent reauthentication required"},
                    "404":{"description":"No resource in scope"},
                    "409":{"description":"Conflicting state or exhausted issuance request"},
                    "422":{"description":"Invalid input"}}
            });
            if session_only {
                operation["security"] = json!([{"sessionAuth":[]}]);
            }
            if matches!(*id, "CreateCollector" | "CreateAndPairCollector") {
                operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                    "type":"object", "required": if platform { vec!["name", "region"] } else { vec!["name"] },
                    "properties":{"name":{"type":"string"}, "region":{"type": if platform {"string"} else {"null"}}}
                }}}});
            } else if credential || matches!(*id, "RevokeCollector" | "IssuePairingCode") {
                operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                    "type":"object", "properties": if credential { json!({"expires_at":{"type":["integer","null"],"description":"Optional UTC Unix timestamp"}}) } else { json!({}) }
                }}}});
            }
            if credential {
                operation["responses"][*status]["content"] = json!({"application/json":{"schema":{
                    "type":"object","required":["id","token"],"properties":{"id":{"type":"integer"},"token":{"type":"string","format":"password"}}
                }}});
            } else if pairing {
                operation["responses"][*status]["content"] = json!({"application/json":{"schema":{
                    "type":"object",
                    "required":["id","installation","code","server_url","command","updates_command","package_command","port_command"],
                    "properties":{
                        "id":{"type":"integer"}, "installation":{"type":"string","format":"uuid"},
                        "code":{"type":"string","format":"password"}, "server_url":{"type":"string","format":"uri"},
                        "command":{"type":"string","format":"password"},
                        "updates_command":{"type":"string","format":"password"},
                        "package_command":{"type":["string","null"],"format":"password","description":"On a server installed from a Debian package."},
                        "port_command":{"type":"string"}
                    }
                }}});
            } else if status_read {
                operation["responses"][*status]["content"] = json!({"application/json":{"schema":{
                    "type":"object","required":["state","last_contact_at","binary_version"],
                    "properties":{
                        "state":{"enum":["waiting","online","offline","suspended","invalid"]},
                        "last_contact_at":{"type":["integer","null"]}, "binary_version":{"type":["string","null"]}
                    }
                }}});
            }
            OpenApiOperation { method: method.clone(), path, operation }
        }).collect::<Vec<_>>()
    }).collect()
}
