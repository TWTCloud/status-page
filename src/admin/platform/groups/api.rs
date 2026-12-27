use super::{create, delete, detail, list, rename, set_member, set_role, Account, CommandResult, Group};
use crate::http::admin::contract::RoleKey;
use crate::http::admin::{AdminState, ApiJson, OpenApiOperation, SessionRequest};
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const GROUPS: &str = "/api/v1/platform/groups";
const GROUP: &str = "/api/v1/platform/groups/{id}";
const MEMBER: &str = "/api/v1/platform/groups/{id}/members/{account_id}";
const ROLE: &str = "/api/v1/platform/groups/{id}/organisations/{organisation_id}";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(GROUPS, get(groups).post(create_group))
        .route(GROUP, get(group).patch(rename_group).delete(delete_group))
        .route(MEMBER, put(add_member).delete(remove_member))
        .route(ROLE, put(save_role).delete(remove_role))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameInput {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleInput {
    role: RoleKey,
}

async fn groups(State(state): State<AdminState>, session: SessionRequest) -> CommandResult<Json<Value>> {
    Ok(Json(json!(list(&state, &session).await?)))
}

async fn group(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
) -> CommandResult<Json<Group>> {
    Ok(Json(detail(&state, &session, id).await?))
}

async fn create_group(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(input): ApiJson<NameInput>,
) -> CommandResult<(StatusCode, Json<Group>)> {
    let id = create(&state, &session, input.name).await?;
    Ok((StatusCode::CREATED, Json(detail(&state, &session, id).await?)))
}

async fn rename_group(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
    ApiJson(input): ApiJson<NameInput>,
) -> CommandResult<Json<Group>> {
    rename(&state, &session, id, input.name).await?;
    Ok(Json(detail(&state, &session, id).await?))
}

async fn delete_group(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path(id): Path<i64>,
) -> CommandResult<StatusCode> {
    delete(&state, &session, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_member(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path((id, account)): Path<(i64, i64)>,
) -> CommandResult<StatusCode> {
    set_member(&state, &session, id, Account::Id(account), true).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path((id, account)): Path<(i64, i64)>,
) -> CommandResult<StatusCode> {
    set_member(&state, &session, id, Account::Id(account), false).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_role(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path((id, organisation)): Path<(i64, i64)>,
    ApiJson(input): ApiJson<RoleInput>,
) -> CommandResult<StatusCode> {
    set_role(&state, &session, id, organisation, Some(input.role)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_role(
    State(state): State<AdminState>,
    session: SessionRequest,
    Path((id, organisation)): Path<(i64, i64)>,
) -> CommandResult<StatusCode> {
    set_role(&state, &session, id, organisation, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let role = json!({"$ref": "#/components/schemas/OrganisationRoleKey"});
    let custom_name = json!({"type": "string", "description": "Custom role name, when applicable."});
    let summary = object(&[
        ("id", json!({"type": "integer"})),
        ("name", json!({"type": "string"})),
        ("members", json!({"type": "integer", "minimum": 0})),
        ("organisations", json!({"type": "integer", "minimum": 0})),
    ]);
    let member = object(&[
        ("account_id", json!({"type": "integer"})),
        ("email", json!({"type": "string", "format": "email"})),
        ("active", json!({"type": "boolean"})),
    ]);
    let mut grant = object(&[
        ("id", json!({"type": "integer"})),
        ("name", json!({"type": "string"})),
        ("role", role.clone()),
        ("removable", json!({"type": "boolean"})),
    ]);
    grant["properties"]["role_name"] = custom_name.clone();
    let mut choice = object(&[("role", role.clone())]);
    choice["properties"]["role_name"] = custom_name;
    let assignable = object(&[
        ("id", json!({"type": "integer"})),
        ("name", json!({"type": "string"})),
        ("roles", json!({"type": "array", "items": choice})),
    ]);
    let detail = object(&[
        ("id", json!({"type": "integer"})),
        ("name", json!({"type": "string"})),
        ("manageable", json!({"type": "boolean"})),
        ("members", json!({"type": "array", "items": member})),
        ("organisations", json!({"type": "array", "items": grant})),
        ("assignable", json!({"type": "array", "items": assignable})),
    ]);
    let name = object(&[("name", json!({"type": "string", "minLength": 1, "maxLength": 64}))]);
    let id = |name: &str| json!({"in": "path", "name": name, "required": true, "schema": {"type": "integer"}});
    let member_ids = vec![id("id"), id("account_id")];
    let role_ids = vec![id("id"), id("organisation_id")];
    vec![
        operation(
            Method::GET,
            GROUPS,
            "List user groups",
            vec![],
            None,
            200,
            Some(json!({"type": "array", "items": summary})),
        ),
        operation(
            Method::POST,
            GROUPS,
            "Create a user group",
            vec![],
            Some(name.clone()),
            201,
            Some(detail.clone()),
        ),
        operation(
            Method::GET,
            GROUP,
            "Get a user group and the roles you may give it",
            vec![id("id")],
            None,
            200,
            Some(detail.clone()),
        ),
        operation(
            Method::PATCH,
            GROUP,
            "Rename a user group",
            vec![id("id")],
            Some(name),
            200,
            Some(detail),
        ),
        operation(
            Method::DELETE,
            GROUP,
            "Delete a user group with recent reauthentication",
            vec![id("id")],
            None,
            204,
            None,
        ),
        operation(
            Method::PUT,
            MEMBER,
            "Add an account to a group with recent reauthentication",
            member_ids.clone(),
            None,
            204,
            None,
        ),
        operation(
            Method::DELETE,
            MEMBER,
            "Remove an account from a group with recent reauthentication",
            member_ids,
            None,
            204,
            None,
        ),
        operation(
            Method::PUT,
            ROLE,
            "Set the role of a group in an organisation with recent reauthentication",
            role_ids.clone(),
            Some(object(&[("role", role)])),
            204,
            None,
        ),
        operation(
            Method::DELETE,
            ROLE,
            "Withdraw the role of a group in an organisation with recent reauthentication",
            role_ids,
            None,
            204,
            None,
        ),
    ]
}

/// A closed object whose listed properties are all required.
fn object(properties: &[(&str, Value)]) -> Value {
    json!({
        "type": "object",
        "required": properties.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        "properties": properties.iter().map(|(name, schema)| ((*name).to_owned(), schema.clone()))
            .collect::<serde_json::Map<_, _>>(),
    })
}

fn operation(
    method: Method,
    path: &'static str,
    summary: &str,
    mut parameters: Vec<Value>,
    request: Option<Value>,
    status: u16,
    schema: Option<Value>,
) -> OpenApiOperation {
    let mut operation = json!({
        "summary": summary,
        "description": "Requires a platform administrator. Roles are limited to the rights held in each organisation.",
        "tags": ["Platform"],
        "security": [{"sessionAuth": []}],
        "responses": {
            status.to_string(): {"description": "Completed"},
            "400": {"description": "Malformed request"},
            "401": {"description": "Missing or expired account session"},
            "403": {"description": "Insufficient permission, invalid origin or CSRF token, or reauthentication required"},
            "404": {"description": "Group, account or organisation not found"},
            "409": {"description": "Group name already in use"},
            "422": {"description": "Invalid input"}
        }
    });
    if let Some(schema) = schema {
        operation["responses"][status.to_string()]["content"] = json!({"application/json": {"schema": schema}});
    }
    if method != Method::GET {
        parameters
            .push(json!({"in": "header", "name": "X-CSRF-Token", "required": true, "schema": {"type": "string"}}));
    }
    if let Some(schema) = request {
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
    }
    operation["parameters"] = json!(parameters);
    OpenApiOperation {
        method,
        path,
        operation,
    }
}
