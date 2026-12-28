use super::{
    detail, list, set_quota, set_sign_up, set_suspended, set_target_policy, sign_up, target_policy, CommandResult,
    Organisation,
};
use crate::http::admin::identity::SignUp;
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, PageSize, SessionRequest};
use crate::store::quotas::Quota;
use crate::target_policy::TargetPolicy;
use axum::extract::{Path, State};
use axum::http::{Method, Uri};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const ORGANISATIONS: &str = "/api/v1/platform/organisations";
const ORGANISATION: &str = "/api/v1/platform/organisations/{id}";
const QUOTA: &str = "/api/v1/platform/organisations/{id}/quota";
const STATUS: &str = "/api/v1/platform/organisations/{id}/status";
const SIGN_UP: &str = "/api/v1/platform/sign-up";
const TARGET_POLICY: &str = "/api/v1/platform/target-policy";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(ORGANISATIONS, get(organisations))
        .route(ORGANISATION, get(organisation))
        .route(QUOTA, put(save_quota))
        .route(STATUS, put(save_status))
        .route(SIGN_UP, get(read_sign_up).put(save_sign_up))
        .route(TARGET_POLICY, get(read_target_policy).put(save_target_policy))
}

#[derive(Deserialize)]
struct Pagination {
    limit: Option<u32>,
    cursor: Option<i64>,
}

async fn organisations(
    State(state): State<AdminState>,
    session: SessionRequest,
    uri: Uri,
) -> CommandResult<Json<Value>> {
    let query: Pagination = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_parameters"))?;
    let page = list(&state, &session, query.cursor, PageSize::new(query.limit)?).await?;
    Ok(Json(json!({"items": page.items, "next_cursor": page.next_after})))
}

async fn organisation(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
) -> CommandResult<Json<Organisation>> {
    Ok(Json(detail(&state, &session, id).await?))
}

/// The whole quota: an absent limit is removed, and a misspelt one is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuotaInput {
    max_monitors: Option<u32>,
    max_pages: Option<u32>,
    max_collectors: Option<u32>,
    min_interval_s: Option<u32>,
    max_emails_per_day: Option<u32>,
}

impl From<QuotaInput> for Quota {
    fn from(input: QuotaInput) -> Self {
        Self {
            max_monitors: input.max_monitors,
            max_pages: input.max_pages,
            max_collectors: input.max_collectors,
            min_interval_s: input.min_interval_s,
            max_emails_per_day: input.max_emails_per_day,
        }
    }
}

async fn save_quota(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
    ApiJson(input): ApiJson<QuotaInput>,
) -> CommandResult<Json<Organisation>> {
    Ok(Json(set_quota(&state, &session, id, input.into()).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusInput {
    suspended: bool,
}

async fn save_status(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
    ApiJson(input): ApiJson<StatusInput>,
) -> CommandResult<Json<Organisation>> {
    Ok(Json(set_suspended(&state, &session, id, input.suspended).await?))
}

async fn read_sign_up(State(state): State<AdminState>, session: SessionRequest) -> CommandResult<Json<SignUp>> {
    Ok(Json(sign_up(&state, &session).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignUpInput {
    open: bool,
    quota: QuotaInput,
}

async fn save_sign_up(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(input): ApiJson<SignUpInput>,
) -> CommandResult<Json<SignUp>> {
    let settings = SignUp {
        open: input.open,
        quota: input.quota.into(),
    };
    Ok(Json(set_sign_up(&state, &session, settings).await?))
}

async fn read_target_policy(
    State(state): State<AdminState>,
    session: SessionRequest,
) -> CommandResult<Json<TargetPolicy>> {
    Ok(Json(target_policy(&state, &session).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetPolicyInput {
    enabled: bool,
    denied_networks: Vec<String>,
}

async fn save_target_policy(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(input): ApiJson<TargetPolicyInput>,
) -> CommandResult<Json<TargetPolicy>> {
    let policy = TargetPolicy::parse(input.enabled, input.denied_networks.iter().map(String::as_str))?;
    Ok(Json(set_target_policy(&state, &session, policy).await?))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let limit = |description: &str| json!({"type": ["integer", "null"], "minimum": 0, "description": description});
    let quota = json!({
        "type": "object",
        "description": "An absent or null limit is no limit.",
        "properties": {
            "max_monitors": limit("Groups and paused monitors count."),
            "max_pages": limit("Drafts count."),
            "max_collectors": limit("Private collectors only."),
            "min_interval_s": {
                "type": ["integer", "null"], "minimum": 20, "maximum": 86400,
                "description": "Applies to the interval and the retry interval."
            },
            "max_emails_per_day": limit("Invitations and email channels, from midnight UTC. The messages about incidents to the subscribers of status pages, then their confirmations, have the same limit, counted apart.")
        },
        "additionalProperties": false
    });
    let count = json!({"type": "integer", "minimum": 0});
    let organisation = json!({
        "type": "object",
        "required": ["id", "slug", "name", "suspended", "quota", "usage"],
        "properties": {
            "id": {"type": "integer"},
            "slug": {"type": "string"},
            "name": {"type": "string"},
            "suspended": {"type": "boolean"},
            "quota": quota,
            "usage": {
                "type": "object",
                "description": "May exceed a quota that was lowered later.",
                "required": ["monitors", "pages", "collectors", "fastest_interval_s", "emails_today"],
                "properties": {
                    "monitors": count,
                    "pages": count,
                    "collectors": count,
                    "fastest_interval_s": {"type": ["integer", "null"]},
                    "emails_today": count
                }
            }
        }
    });
    let sign_up = json!({
        "type": "object",
        "required": ["open", "quota"],
        "properties": {"open": {"type": "boolean"}, "quota": quota},
        "additionalProperties": false
    });
    let target_policy = json!({
        "type": "object",
        "description": "Applies to the built-in collector, the shared collectors and the notification channels.",
        "required": ["enabled", "denied_networks"],
        "properties": {
            "enabled": {"type": "boolean", "description": "Refuse private, local and reserved addresses."},
            "denied_networks": {
                "type": "array",
                "maxItems": 64,
                "items": {"type": "string"},
                "description": "Other networks or addresses to refuse, in CIDR notation."
            }
        },
        "additionalProperties": false
    });
    let status = json!({
        "type": "object",
        "required": ["suspended"],
        "properties": {"suspended": {"type": "boolean"}},
        "additionalProperties": false
    });
    let id = json!({"in": "path", "name": "id", "required": true, "schema": {"type": "integer"}});
    vec![
        operation(
            Method::GET,
            ORGANISATIONS,
            "List organisations with their quota and usage",
            vec![
                json!({"in": "query", "name": "limit", "schema": {"type": "integer", "minimum": 1, "maximum": 100}}),
                json!({"in": "query", "name": "cursor", "schema": {"type": "integer"}}),
            ],
            None,
            json!({
                "type": "object",
                "required": ["items", "next_cursor"],
                "properties": {
                    "items": {"type": "array", "items": organisation},
                    "next_cursor": {"type": ["integer", "null"]}
                }
            }),
        ),
        operation(
            Method::GET,
            ORGANISATION,
            "Get an organisation with its quota and usage",
            vec![id.clone()],
            None,
            organisation.clone(),
        ),
        operation(
            Method::PUT,
            QUOTA,
            "Replace the quota of an organisation with recent reauthentication",
            vec![id.clone()],
            Some(quota),
            organisation.clone(),
        ),
        operation(
            Method::PUT,
            STATUS,
            "Suspend or resume an organisation with recent reauthentication",
            vec![id],
            Some(status),
            organisation,
        ),
        operation(
            Method::GET,
            SIGN_UP,
            "Get the sign-up settings",
            vec![],
            None,
            sign_up.clone(),
        ),
        operation(
            Method::PUT,
            SIGN_UP,
            "Open or close sign-up with recent reauthentication",
            vec![],
            Some(sign_up.clone()),
            sign_up,
        ),
        operation(
            Method::GET,
            TARGET_POLICY,
            "Get the target policy",
            vec![],
            None,
            target_policy.clone(),
        ),
        operation(
            Method::PUT,
            TARGET_POLICY,
            "Replace the target policy with recent reauthentication",
            vec![],
            Some(target_policy.clone()),
            target_policy,
        ),
    ]
}

fn operation(
    method: Method,
    path: &'static str,
    summary: &str,
    mut parameters: Vec<Value>,
    request: Option<Value>,
    schema: Value,
) -> OpenApiOperation {
    if method != Method::GET {
        parameters
            .push(json!({"in": "header", "name": "X-CSRF-Token", "required": true, "schema": {"type": "string"}}));
    }
    let mut operation = json!({
        "summary": summary,
        "description": "Requires a platform administrator.",
        "tags": ["Platform"],
        "security": [{"sessionAuth": []}],
        "parameters": parameters,
        "responses": {
            "200": {"description": "Completed", "content": {"application/json": {"schema": schema}}},
            "400": {"description": "Malformed request"},
            "401": {"description": "Missing or expired account session"},
            "403": {"description": "Insufficient permission, invalid origin or CSRF token, or reauthentication required"},
            "404": {"description": "Organisation not found"},
            "409": {"description": "Sign-up needs a mail relay and local sign-in"},
            "422": {"description": "Invalid limit or network, or a limit missing to open sign-up"}
        }
    });
    if let Some(schema) = request {
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
    }
    OpenApiOperation {
        method,
        path,
        operation,
    }
}
