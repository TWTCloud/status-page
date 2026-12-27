use super::repo::{self, Changes};
use super::{ApiResult, ChannelPath, API, API_ITEM, API_TEST};
use crate::http::admin::{
    write_once, AdminState, ApiJson, ApiProblem, IdempotencyRequest, MutationResponse, OpenApiOperation, OrgRequest,
    PageSize, Permission,
};
use crate::notify::channel::{Field, Kind};
use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, OriginalUri, RawQuery, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

#[derive(Default, Deserialize)]
pub(super) struct ListQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub(super) async fn page(
    state: &AdminState, request: &OrgRequest, query: ListQuery,
) -> ApiResult<(Vec<repo::Channel>, Option<String>)> {
    let actor = request.actor();
    let scope = actor.scope();
    let key = state.instance_key()?;
    let codec = state.cursor_codec()?;
    let size = PageSize::new(query.limit)?;
    let position = query.cursor.as_deref().map(|cursor| codec.decode(scope, "notifications", b"", cursor)).transpose()?;
    actor.require(Permission::Read)?;
    let mut items = repo::list(&state.store, scope, key.clone(), position, size).await?;
    let next = if items.len() > size.get() as usize {
        items.pop();
        items.last().map(|last| codec.encode(scope, "notifications", b"", &last.id)).transpose()?
    } else {
        None
    };
    Ok((items, next))
}

pub(super) async fn list(
    request: OrgRequest, State(state): State<AdminState>, RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    let query = super::parse_query(query)?;
    let (items, next) = page(&state, &request, query).await?;
    Ok(Json(json!({"items": items, "next_cursor": next})))
}

pub(super) async fn detail(
    request: OrgRequest, State(state): State<AdminState>, path: ChannelPath,
) -> ApiResult<Json<repo::Channel>> {
    let id = super::channel_id(path)?;
    let actor = request.actor();
    repo::require(&state.store, actor.scope(), id).await?;
    actor.require(Permission::Read)?;
    Ok(Json(repo::get(&state.store, actor.scope(), state.instance_key()?.clone(), id).await?))
}

pub(super) async fn create(
    guard: OrgRequest, State(state): State<AdminState>, request: Request,
) -> ApiResult<Response> {
    save(guard, state, None, request).await
}

pub(super) async fn update(
    guard: OrgRequest, State(state): State<AdminState>, path: ChannelPath, request: Request,
) -> ApiResult<Response> {
    save(guard, state, Some(super::channel_id(path)?), request).await
}

async fn save(
    guard: OrgRequest, state: AdminState, id: Option<i64>, request: Request,
) -> ApiResult<Response> {
    let actor = guard.actor().clone();
    if let Some(id) = id {
        repo::require(&state.store, actor.scope(), id).await?;
    }
    let (request, idem) = mutation_request(&state, &guard, request).await?;
    let ApiJson(changes) = ApiJson::<Changes>::from_request(request, &state).await?;
    repo::require_monitors(&state.store, actor.scope(), &changes).await?;
    actor.require(Permission::ManageChannels)?;
    let key = state.instance_key()?.clone();
    let now = state.now();
    let reply = write_once(&state.store, idem, now, move |tx| {
        let channel = repo::save(tx, &actor, &key, id, changes, now)?;
        let status = if id.is_some() { StatusCode::OK } else { StatusCode::CREATED };
        Ok(MutationResponse::json(status, serde_json::to_value(channel).map_err(|_| ApiProblem::internal())?))
    }).await?;
    Ok(reply.response)
}

pub(super) async fn delete(
    guard: OrgRequest, State(state): State<AdminState>, path: ChannelPath, request: Request,
) -> ApiResult<Response> {
    let id = super::channel_id(path)?;
    let actor = guard.actor().clone();
    repo::require(&state.store, actor.scope(), id).await?;
    actor.require(Permission::ManageChannels)?;
    let (_, idem) = mutation_request(&state, &guard, request).await?;
    let now = state.now();
    let result = write_once(&state.store, idem, now, move |tx| {
        repo::delete(tx, &actor, id, now)?;
        Ok(MutationResponse::no_content())
    }).await?;
    Ok(result.response)
}

pub(super) async fn test(
    guard: OrgRequest, State(state): State<AdminState>, path: ChannelPath, request: Request,
) -> ApiResult<Response> {
    let id = super::channel_id(path)?;
    let actor = guard.actor().clone();
    repo::require(&state.store, actor.scope(), id).await?;
    actor.require(Permission::ManageChannels)?;
    let (_, idem) = mutation_request(&state, &guard, request).await?;
    let now = state.now();
    let delivery = state.channel_delivery.clone();
    let result = write_once(&state.store, idem, now, move |tx| {
        let job_id = repo::queue_test(tx, &actor, id, now, delivery.as_ref())?;
        Ok(MutationResponse::json(StatusCode::ACCEPTED, json!({"job_id": job_id})))
    }).await;
    match result {
        Ok(result) => Ok(result.response),
        Err(problem) if problem.code() == "channel_test_rate_limited" => {
            let mut response = problem.into_response();
            response.headers_mut().insert(header::RETRY_AFTER,
                HeaderValue::from(repo::TEST_INTERVAL as u64));
            Ok(response)
        }
        Err(problem) => Err(problem),
    }
}

async fn mutation_request(
    state: &AdminState, guard: &OrgRequest, request: Request,
) -> ApiResult<(Request, Option<IdempotencyRequest>)> {
    let method = request.method().clone();
    let uri = request.extensions().get::<OriginalUri>().map_or_else(|| request.uri(), |original| &original.0).clone();
    let headers = request.headers().clone();
    let bytes = Bytes::from_request(request, state).await
        .map_err(|err| ApiProblem::new(err.into_response().status(), "invalid_body"))?;
    let idem = IdempotencyRequest::from_request(guard.actor(), &method, &uri, &headers, &bytes)?;
    let mut request = Request::new(Body::from(bytes));
    *request.headers_mut() = headers;
    Ok((request, idem))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let operations = [
        (Method::GET, API, "listNotifications", "List notification channels", "200", Some(list_schema()), false),
        (Method::POST, API, "createNotification", "Create a notification channel", "201", Some(channel_schema(true)), true),
        (Method::GET, API_ITEM, "getNotification", "Read a notification channel", "200", Some(channel_schema(true)), false),
        (Method::PATCH, API_ITEM, "updateNotification", "Update a notification channel", "200", Some(channel_schema(true)), true),
        (Method::DELETE, API_ITEM, "deleteNotification", "Delete a notification channel and its queued deliveries", "204", None, false),
        (Method::POST, API_TEST, "testNotification", "Queue a test for an enabled channel", "202", Some(json!({
            "type": "object", "required": ["job_id"], "properties": {"job_id": {"type": "integer"}}
        })), false),
    ];
    operations.into_iter().map(|(method, path, operation_id, summary, status, schema, body)| {
        let mut parameters = vec![json!({"$ref":"#/components/parameters/Organisation"})];
        if path != API {
            parameters.push(json!({"name":"id", "in":"path", "required":true, "schema":{"type":"integer","minimum":1}}));
        }
        if !method.is_safe() {
            parameters.extend([
                json!({"$ref":"#/components/parameters/CsrfToken"}),
                json!({"$ref":"#/components/parameters/IdempotencyKey"}),
            ]);
        } else if path == API {
            parameters.extend([
                json!({"name":"limit","in":"query","schema":{"type":"integer","minimum":1,"maximum":100,"default":50}}),
                json!({"name":"cursor","in":"query","schema":{"type":"string"}}),
            ]);
        }
        let mut responses = json!({
            "400":{"description":"Invalid request"},
            "401":{"description":"Authentication required"},
            "403":{"description":"Insufficient permission or invalid CSRF"},
            "404":{"description":"Resource not found"},
            "429":{"description":"Rate limit reached"}
        });
        responses[status] = match schema {
            Some(schema) => json!({"description":summary, "content":{"application/json":{"schema":schema}}}),
            None => json!({"description":summary}),
        };
        let mut operation = json!({"operationId":operation_id, "summary":summary, "parameters":parameters, "responses":responses});
        if !method.is_safe() {
            operation["responses"]["409"] = json!({"description":"Conflicting request or channel state"});
        }
        if body {
            operation["responses"]["422"] = json!({"description":"Invalid channel configuration"});
            operation["requestBody"] = json!({"required":true, "content":{
                "application/json":{"schema":changes_schema(method == Method::POST)}
            }});
        }
        if path == API_TEST {
            operation["description"] = json!("One test per channel and ten per organisation in a rolling minute.");
        }
        OpenApiOperation { method, path, operation }
    }).collect()
}

fn channel_schema(detail: bool) -> Value {
    let mut schema = json!({
        "type":"object",
        "required":["id","name","type","default","enabled","last_delivery_at","last_delivery_outcome","monitor_count","secrets"],
        "properties":{
            "id":{"type":"integer"},
            "name":{"type":"string"},
            "type":type_schema(),
            "default":{"type":"boolean"},
            "enabled":{"type":"boolean"},
            "last_delivery_at":{"type":["integer","null"],"description":"UTC Unix seconds."},
            "last_delivery_outcome":{"type":["string","null"],"description":"An allow-listed outcome code."},
            "monitor_count":{"type":"integer","minimum":0},
            "secrets":{"type":"object","additionalProperties":{
                "type":"object","required":["set"],"properties":{"set":{"type":"boolean"}}
            }}
        }
    });
    if detail {
        schema["required"].as_array_mut().expect("required fields").push(json!("monitor_ids"));
        schema["properties"]["monitor_ids"] = json!({"type":"array","items":{"type":"integer"}});
    }
    schema
}

fn list_schema() -> Value {
    json!({
        "type":"object",
        "required":["items","next_cursor"],
        "properties":{"items":{"type":"array","items":channel_schema(false)},"next_cursor":{"type":["string","null"]}}
    })
}

fn type_schema() -> Value {
    json!({"type":"string","enum":Kind::ALL.map(Kind::code)})
}

fn changes_schema(create: bool) -> Value {
    let edit = json!({
        "writeOnly":true,
        "oneOf":[{"type":"string","maxLength":4096},{"type":"null"},
            {"type":"object","additionalProperties":false,"required":["set"],"properties":{"set":{"const":true}}}]
    });
    let properties: Map<String, Value> = Field::ALL.into_iter().map(|field| (field.code().into(), edit.clone())).collect();
    json!({
        "type":"object","additionalProperties":false,"required":if create {vec!["name","type"]} else {Vec::new()},
        "properties":{
            "name":{"type":"string","minLength":1,"maxLength":100},
            "type":type_schema(),
            "default":{"type":"boolean","description":"Attach to future monitors when they are created."},
            "enabled":{"type":"boolean"},
            "monitor_ids":{"type":"array","items":{"type":"integer"},"description":"Replace the channel's monitor assignments."},
            "secrets":{"type":"object","additionalProperties":false,"properties":properties,
                "description":"Omit a field or send a set marker to keep it. Send a string to replace it or null to clear it. A new `server` needs every other value again. Clearing a required secret disables the channel unless the request explicitly enables it, in which case validation fails."}
        }
    })
}
