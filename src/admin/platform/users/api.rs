use super::{invite, list_page, set_enabled, update_rights, CommandResult, Rights, User};
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, PageSize, SessionRequest};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, Uri};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const USERS: &str = "/api/v1/platform/users";
const INVITATIONS: &str = "/api/v1/platform/users/invitations";
const RIGHTS: &str = "/api/v1/platform/users/{id}/rights";
const STATUS: &str = "/api/v1/platform/users/{id}/status";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(USERS, get(users))
        .route(INVITATIONS, post(create_invitation))
        .route(RIGHTS, put(save_rights))
        .route(STATUS, put(save_status))
}

#[derive(Deserialize)]
struct Pagination {
    limit: Option<u32>,
    cursor: Option<i64>,
}

async fn users(State(state): State<AdminState>, session: SessionRequest, uri: Uri) -> CommandResult<Json<Value>> {
    let query: Pagination = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_parameters"))?;
    let page = list_page(&state, &session, query.cursor, PageSize::new(query.limit)?).await?;
    Ok(Json(json!({"items": page.items, "next_cursor": page.next_after})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvitationInput {
    email: String,
}

async fn create_invitation(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(input): ApiJson<InvitationInput>,
) -> CommandResult<(StatusCode, Json<Value>)> {
    let delivery = invite(&state, &session, input.email).await?;
    let code = delivery.code.as_ref().map(|code| code.expose());
    Ok((
        StatusCode::CREATED,
        Json(json!({"email": delivery.email, "code": code})),
    ))
}

async fn save_rights(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
    ApiJson(rights): ApiJson<Rights>,
) -> CommandResult<Json<User>> {
    Ok(Json(update_rights(&state, &session, id, rights).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusInput {
    enabled: bool,
}

async fn save_status(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
    ApiJson(input): ApiJson<StatusInput>,
) -> CommandResult<Json<User>> {
    Ok(Json(set_enabled(&state, &session, id, input.enabled).await?))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let rights = json!({
        "type": "object",
        "required": ["platform_admin", "can_create_organisations"],
        "properties": {
            "platform_admin": {"type": "boolean"},
            "can_create_organisations": {
                "type": "boolean",
                "description": "Explicit grant. A platform administrator can always create organisations."
            }
        },
        "additionalProperties": false
    });
    let user = json!({
        "type": "object",
        "required": ["id", "email", "status", "rights", "organisations", "groups"],
        "properties": {
            "id": {"type": ["integer", "null"], "description": "Pending invitations have no account ID."},
            "email": {"type": "string", "format": "email"},
            "status": {"enum": ["active", "pending", "disabled"]},
            "rights": rights,
            "organisations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "name", "slug", "role"],
                    "properties": {
                        "id": {"type": "integer"},
                        "name": {"type": "string"},
                        "slug": {"type": "string"},
                        "role": {"$ref": "#/components/schemas/OrganisationRoleKey"},
                        "role_name": {"type": "string", "description": "Custom role name, when applicable."}
                    }
                }
            },
            "groups": {
                "type": "array",
                "description": "Groups the account belongs to; their roles add to the direct ones.",
                "items": {
                    "type": "object",
                    "required": ["id", "name"],
                    "properties": {"id": {"type": "integer"}, "name": {"type": "string"}}
                }
            }
        }
    });
    let invitation = json!({
        "type": "object",
        "required": ["email", "code"],
        "properties": {
            "email": {"type": "string", "format": "email"},
            "code": {"type": ["string", "null"], "description": "Returned once for manual delivery. Null when email is queued."}
        }
    });
    let id = json!({"in": "path", "name": "id", "required": true, "schema": {"type": "integer"}});
    vec![
        operation(
            Method::GET,
            USERS,
            "List platform users and pending invitations",
            vec![
                json!({"in": "query", "name": "limit", "schema": {"type": "integer", "minimum": 1, "maximum": 100}}),
                json!({"in": "query", "name": "cursor", "schema": {"type": "integer"}, "description": "Position from next_cursor."}),
            ],
            None,
            200,
            json!({
                "type": "object",
                "required": ["items", "next_cursor"],
                "properties": {
                    "items": {"type": "array", "items": user},
                    "next_cursor": {"type": ["integer", "null"]}
                }
            }),
        ),
        operation(
            Method::POST,
            INVITATIONS,
            "Invite a user without an organisation",
            vec![],
            Some(json!({
                "type": "object", "required": ["email"], "additionalProperties": false,
                "properties": {"email": {"type": "string", "format": "email"}}
            })),
            201,
            invitation,
        ),
        operation(
            Method::PUT,
            RIGHTS,
            "Set platform rights with recent reauthentication",
            vec![id.clone()],
            Some(rights),
            200,
            user.clone(),
        ),
        operation(
            Method::PUT,
            STATUS,
            "Disable or reactivate a user",
            vec![id],
            Some(json!({
                "type": "object", "required": ["enabled"], "additionalProperties": false,
                "properties": {"enabled": {"type": "boolean"}}
            })),
            200,
            user,
        ),
    ]
}

fn operation(
    method: Method,
    path: &'static str,
    summary: &str,
    mut parameters: Vec<Value>,
    request: Option<Value>,
    status: u16,
    schema: Value,
) -> OpenApiOperation {
    let mut operation = json!({
        "summary": summary,
        "description": "Requires a platform administrator.",
        "tags": ["Platform"],
        "security": [{"sessionAuth": []}],
        "responses": {
            status.to_string(): {"description": "Completed", "content": {"application/json": {"schema": schema}}},
            "400": {"description": "Malformed request"},
            "401": {"description": "Missing or expired account session"},
            "403": {"description": "Insufficient permission, invalid origin or CSRF token, or reauthentication required"},
            "404": {"description": "Account not found"},
            "409": {"description": "Conflicting account or invitation state"},
            "422": {"description": "Invalid input"}
        }
    });
    if let Some(schema) = request {
        parameters
            .push(json!({"in": "header", "name": "X-CSRF-Token", "required": true, "schema": {"type": "string"}}));
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
    }
    operation["parameters"] = json!(parameters);
    OpenApiOperation {
        method,
        path,
        operation,
    }
}
