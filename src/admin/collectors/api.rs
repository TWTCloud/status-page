use super::{credential_request, repo, Caller, Resource, StateCode, PLATFORM_API};
use crate::collector_contract::{CollectorChange, CollectorCommand, CollectorSummary, LocationKind};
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
        [$prefix, concat!($prefix, "/{id}"), concat!($prefix, "/{id}/{action}")]
    };
}

const ORG_PATHS: [&str; 3] = collector_paths!("/api/v1/collectors");
const PLATFORM_PATHS: [&str; 3] = collector_paths!("/api/v1/platform/collectors");

pub(super) fn routes() -> Router<AdminState> {
    [ORG_PATHS, PLATFORM_PATHS]
        .into_iter()
        .fold(Router::new(), |router, [root, resource, action]| {
            router
                .route(root, get(list).post(create))
                .route(resource, get(detail).delete(remove))
                .route(action, post(change))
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
    Ok(Json(json!({"locations": locations})))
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
    let key = single_header(&headers, "idempotency-key")?
        .ok_or_else(|| ApiProblem::bad_request("idempotency_key_required"))?;
    let request = credential_request(uri.path(), key, &command)?;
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
            ],
            "platform",
        ),
    ];
    paths.into_iter().flat_map(|(paths, authority)| {
        operations.iter().zip(paths).map(move |((method, id, summary, status), path)| {
            let platform = authority == "platform";
            let credential = matches!(*id, "PairCollector" | "RotateCollector");
            let session_only = platform || credential || *id == "RevokeCollector" || *id == "RemoveCollector";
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
            if credential {
                parameters.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":{"type":"string","maxLength":128}}));
            }
            let mut operation = json!({
                "operationId": format!("{authority}{id}"), "summary":summary,
                "parameters":parameters,
                "responses":{(*status):{"description": if credential {"Single delivery; never persisted as a response"} else {"Success"}},
                    "403":{"description":"Permission, CSRF or recent reauthentication required"},
                    "404":{"description":"No resource in scope"},
                    "409":{"description":"Conflicting state or exhausted issuance request"},
                    "422":{"description":"Invalid input"}}
            });
            if session_only {
                operation["security"] = json!([{"sessionAuth":[]}]);
            }
            if *id == "CreateCollector" {
                operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                    "type":"object", "required": if platform { vec!["name", "region"] } else { vec!["name"] },
                    "properties":{"name":{"type":"string"}, "region":{"type": if platform {"string"} else {"null"}}}
                }}}});
            } else if credential || *id == "RevokeCollector" {
                operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                    "type":"object", "properties": if credential { json!({"expires_at":{"type":["integer","null"],"description":"Optional UTC Unix timestamp"}}) } else { json!({}) }
                }}}});
            }
            if credential {
                operation["responses"][*status]["content"] = json!({"application/json":{"schema":{
                    "type":"object","required":["id","token"],"properties":{"id":{"type":"integer"},"token":{"type":"string","format":"password"}}
                }}});
            }
            OpenApiOperation { method: method.clone(), path, operation }
        }).collect::<Vec<_>>()
    }).collect()
}
