//! Authenticated administration of Phase 1 monitors and groups.

pub(crate) mod cause;
mod domain_settings;
mod getting_started;
pub(crate) mod model;
mod web;

use super::contract::TestProbe;
use crate::http::admin::{
    append_audit, embedded_asset, write_once, Actor, AdminState, ApiProblem, AuditAction, AuditResource,
    IdempotencyRequest, MutationResponse, OpenApiOperation, OrgRequest, PageSize, Permission,
};
use crate::error::{invalid, Error};
use crate::monitor::{validate, Kind};
use crate::store::monitor_administration::{self as repo, Command};
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, OriginalUri, Path, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use model::{configuration, CloneInput, Filters, Health, MonitorInput, MonitorType, Period};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{interval, timeout, MissedTickBehavior};

const MONITORS: &str = "/api/v1/monitors";
const STREAM_PERIOD: Duration = Duration::from_secs(2);

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(MONITORS, get(list).post(create))
        .route("/api/v1/monitors/events", get(api_events))
        .route("/api/v1/monitors/bulk/pause", post(bulk_pause))
        .route("/api/v1/monitors/bulk/resume", post(bulk_resume))
        .route("/api/v1/monitors/{id}", get(detail).put(update).delete(remove))
        .route("/api/v1/monitors/{id}/pause", post(pause))
        .route("/api/v1/monitors/{id}/resume", post(resume))
        .route("/api/v1/monitors/{id}/clone", post(clone_monitor))
        .route("/api/v1/monitors/{id}/test", post(test_now))
        .route("/api/v1/monitors/{id}/heartbeats", get(heartbeats))
        .route("/api/v1/monitors/{id}/stats", get(stats))
        .route("/assets/admin/monitors.js", get(asset))
        .merge(domain_settings::routes())
        .merge(getting_started::routes())
        .merge(web::routes())
}

pub fn openapi() -> Vec<OpenApiOperation> {
    [
        (Method::GET, MONITORS, "listMonitors", "List monitors with search, status, type and tag filters", 200),
        (Method::POST, MONITORS, "createMonitor", "Create a validated monitor or group", 201),
        (Method::GET, "/api/v1/monitors/events", "monitorEvents", "Stream scoped monitor snapshots", 200),
        (Method::POST, "/api/v1/monitors/bulk/pause", "pauseMonitors", "Pause all specified monitors atomically", 200),
        (Method::POST, "/api/v1/monitors/bulk/resume", "resumeMonitors", "Resume all specified monitors atomically", 200),
        (Method::GET, "/api/v1/monitors/{id}", "getMonitor", "Get monitor settings, certificate and important events", 200),
        (Method::PUT, "/api/v1/monitors/{id}", "updateMonitor", "Save validated settings and group members", 200),
        (Method::DELETE, "/api/v1/monitors/{id}", "deleteMonitor", "Delete a monitor or group", 204),
        (Method::POST, "/api/v1/monitors/{id}/pause", "pauseMonitor", "Pause a monitor or group", 200),
        (Method::POST, "/api/v1/monitors/{id}/resume", "resumeMonitor", "Resume a monitor or group", 200),
        (Method::POST, "/api/v1/monitors/{id}/clone", "cloneMonitor", "Copy configuration into a paused monitor with empty credentials", 201),
        (Method::POST, "/api/v1/monitors/{id}/test", "testMonitor", "Test a saved local monitor at most once per 30 seconds and ten times per minute per organisation", 200),
        (Method::GET, "/api/v1/monitors/{id}/heartbeats", "monitorHeartbeats", "List recent or important heartbeats", 200),
        (Method::GET, "/api/v1/monitors/{id}/stats", "monitorStatistics", "Get uptime and response time for a period", 200),
    ]
    .into_iter()
    .map(|(method, path, operation_id, summary, status)| {
        let mut parameters = vec![json!({"$ref": "#/components/parameters/Organisation"})];
        if path.contains("{id}") {
            parameters.push(json!({"name": "id", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}));
        }
        if method != Method::GET {
            parameters.push(json!({"$ref": "#/components/parameters/CsrfToken"}));
            parameters.push(json!({"$ref": "#/components/parameters/IdempotencyKey"}));
        }
        let query = match operation_id {
            "listMonitors" | "monitorEvents" => &["search", "status", "kind", "tag", "cursor", "limit"][..],
            "monitorHeartbeats" => &["important", "cursor", "limit"],
            "monitorStatistics" => &["period", "chart"],
            _ => &[],
        };
        for name in query {
            let schema = match *name {
                "limit" => json!({"type": "integer", "minimum": 1, "maximum": 100}),
                "important" => json!({"type": "boolean"}),
                "period" => json!({"type": "string", "enum": Period::ALL.map(Period::code), "default": "24h"}),
                "chart" => json!({"type": "boolean", "default": false,
                    "description": "Use the periods allowed by the measurement history and include available_periods and short_history. An unavailable requested period falls back to 24h."}),
                "kind" => json!({"type": "string", "enum": MonitorType::ALL.map(MonitorType::code)}),
                "status" => json!({"type": "string", "enum": Health::ALL.map(Health::code)}),
                _ => json!({"type": "string"}),
            };
            parameters.push(json!({"name": name, "in": "query", "schema": schema}));
        }
        let mut success = match (status, operation_id) {
            (204, _) => json!({"description": "Deleted"}),
            (_, "monitorEvents") => json!({"description": "Monitor updates", "content": {"text/event-stream": {"schema": {"type": "string"}}}}),
            (_, "getMonitor" | "createMonitor" | "updateMonitor" | "cloneMonitor") => json!({
                "description": "Saved monitor configuration",
                "content": {"application/json": {"schema": {"type":"object", "required":["id", "kind", "unavailable_reason"], "properties":{
                    "id":{"type":"integer"}, "kind":{"$ref":"#/components/schemas/MonitorProbeView"},
                    "unavailable_reason":{"type":["string", "null"], "description":"Why the chosen collector cannot execute this monitor."}
                }}}}
            }),
            _ => json!({"description": "Success", "content": {"application/json": {"schema": {"type": "object"}}}}),
        };
        if operation_id == "monitorStatistics" {
            success["content"]["application/json"]["schema"]["properties"] = json!({
                "available_periods": {"type": "array", "items": {"type": "string", "enum": Period::ALL.map(Period::code)}},
                "short_history": {"type": ["object", "null"], "required": ["since_creation", "checks"], "properties": {
                    "since_creation": {"type": "boolean"},
                    "checks": {"type": "integer", "minimum": 0}
                }}
            });
        }
        if operation_id == "getMonitor" {
            success["content"]["application/json"]["schema"]["properties"]["domain"] = json!({
                "type": ["object", "null"],
                "description": "Latest registration check for a domain monitor, or null until checked.",
                "required": ["checked_at", "expires_on", "source", "registry_read", "statuses"],
                "properties": {
                    "checked_at": {"type": "integer"},
                    "expires_on": {"type": ["string", "null"], "format": "date"},
                    "source": {"enum": ["rdap", "manual", null]},
                    "registry_read": {"type": "boolean"},
                    "statuses": {"type": "array", "items": {"enum": ["on-hold", "redemption", "pending-delete"]}}
                }
            });
        }
        let mut operation = json!({
            "operationId": operation_id,
            "summary": summary,
            "tags": ["Monitors"],
            "parameters": parameters,
            "responses": {
                (status.to_string()): success,
                "400": {"description": "Invalid request"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Insufficient permission"},
                "404": {"description": "Unknown resource"},
                "409": {"description": "Idempotency conflict"},
                "422": {"description": "Invalid monitor fields"},
                "429": {"description": "Rate limit exceeded"}
            }
        });
        let input = match operation_id {
            "createMonitor" | "updateMonitor" => Some(json!({
                "type": "object",
                "required": ["name", "kind"],
                "properties": {
                    "name": {"type": "string"},
                    "description": {"type": ["string", "null"]},
                    "kind": {"$ref":"#/components/schemas/MonitorProbeWrite"},
                    "active": {"type": "boolean"},
                    "location_id": {"type": "integer", "minimum": 1, "description": "One organisation-visible location from GET /api/v1/collectors. Push, group and domain monitors require the built-in location."},
                    "interval": {"type": "integer"},
                    "retry_interval": {"type": "integer"},
                    "max_retries": {"type": "integer"},
                    "timeout": {"type": "integer"},
                    "resend_interval": {"type": "integer"},
                    "parent": {"type": ["integer", "null"]},
                    "upside_down": {"type": "boolean"},
                    "expiry_notification": {"type": "boolean"},
                    "notifications": {"type": "array", "items": {"type": "integer"}},
                    "children": {"type": "array", "items": {"type": "integer"}},
                    "tags": {"type": "array", "items": {"type": "string"}}
                }
            })),
            "cloneMonitor" => Some(json!({"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}})),
            "pauseMonitors" | "resumeMonitors" => Some(json!({
                "type": "object", "required": ["ids"], "properties": {
                    "ids": {"type": "array", "minItems": 1, "maxItems": repo::BATCH_LIMIT, "items": {"type": "integer"}}
                }
            })),
            _ => None,
        };
        if operation_id == "testMonitor" {
            operation["responses"]["422"] = json!({"description": "Immediate testing requires a supported local probe. Remote locations return remote_test_unavailable. Unsupported builds return location_probe_unavailable."});
        }
        if let Some(schema) = input {
            operation["requestBody"] = json!({
                "required": true, "content": {"application/json": {"schema": schema}}
            });
        }
        OpenApiOperation { method, path, operation }
    })
    .chain(domain_settings::openapi())
    .chain(getting_started::openapi())
    .collect()
}

async fn asset() -> Response {
    embedded_asset("text/javascript; charset=utf-8", include_bytes!("../../../assets/admin/monitors.js"))
}

fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T, ApiProblem> {
    serde_urlencoded::from_str(uri.query().unwrap_or_default()).map_err(|_| ApiProblem::bad_request("invalid_query"))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListQuery {
    search: String,
    status: String,
    kind: String,
    tag: String,
    cursor: Option<String>,
    limit: Option<u32>,
}

impl ListQuery {
    fn filters(&self) -> Result<Filters, ApiProblem> {
        if self.search.len() > 200
            || self.tag.len() > 100
            || (!self.status.is_empty() && Health::parse(&self.status).is_none())
            || (!self.kind.is_empty() && MonitorType::parse(&self.kind).is_none())
        {
            return Err(ApiProblem::bad_request("invalid_filter"));
        }
        Ok(Filters {
            search: self.search.trim().to_owned(),
            status: self.status.clone(),
            kind: self.kind.clone(),
            tag: self.tag.trim().to_owned(),
        })
    }

    fn cursor_position(&self, state: &AdminState, actor: &Actor, filters: &Filters) -> Result<Option<i64>, ApiProblem> {
        self.cursor.as_deref().map(|cursor| {
            let binding = serde_json::to_vec(filters).map_err(|_| ApiProblem::internal())?;
            state.cursor_codec()?.decode(actor.scope(), "monitors", &binding, cursor)
        }).transpose()
    }

    async fn listing(&self, state: &AdminState, actor: &Actor) -> Result<(repo::Listing, Option<String>), ApiProblem> {
        actor.require(Permission::Read)?;
        let scope = actor.scope();
        let filters = self.filters()?;
        let after = self.cursor_position(state, actor, &filters)?;
        let binding = serde_json::to_vec(&filters).map_err(|_| ApiProblem::internal())?;
        let listing = repo::listing(&state.store, scope, filters, after, PageSize::new(self.limit)?, state.now()).await?;
        let next = listing.next.map(|next| state.cursor_codec()?.encode(scope, "monitors", &binding, &next)).transpose()?;
        Ok((listing, next))
    }
}

async fn list(State(state): State<AdminState>, org: OrgRequest, OriginalUri(uri): OriginalUri) -> Result<Json<Value>, ApiProblem> {
    let (page, next) = query::<ListQuery>(&uri)?.listing(&state, org.actor()).await?;
    Ok(Json(list_body(&state, org.actor(), page, next).await?))
}

/// One snapshot of the list, for the route and for its event stream.
async fn list_body(state: &AdminState, actor: &Actor, page: repo::Listing, next: Option<String>) -> Result<Value, ApiProblem> {
    let ids = page.items.iter().map(|item| item.id).collect();
    let mut targets = repo::targets(&state.store, actor.scope(), state.instance_key()?, ids).await?;
    let mut items = Vec::with_capacity(page.items.len());
    for card in page.items {
        let target = targets.remove(&card.id).unwrap_or_default();
        let mut item = serde_json::to_value(card).map_err(|_| ApiProblem::internal())?;
        item["target"] = json!(target);
        items.push(item);
    }
    // Over the whole organisation, whatever the filters ask for.
    let counts: BTreeMap<_, _> = page.counts.into_iter().map(|(status, count)| (status.code(), count)).collect();
    Ok(json!({"items": items, "total": page.matching, "next_cursor": next, "counts": counts, "tags": page.tags}))
}

/// Someone who may only read learns that a check failed, not why: a script's own text can say anything.
fn hide_causes(actor: &Actor, beats: &mut [repo::BeatView]) {
    if !actor.allows(Permission::ManageMonitors) {
        for beat in beats {
            beat.cause = None;
        }
    }
}

async fn detail(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId) -> Result<Json<Value>, ApiProblem> {
    let actor = org.actor();
    repo::exists(&state.store, actor.scope(), id).await?;
    actor.require(Permission::Read)?;
    let mut detail = repo::detail(&state.store, actor.scope(), state.instance_key()?, id).await?;
    hide_causes(actor, &mut detail.events);
    let reason = detail.placement.check(detail.monitor.kind.name(), detail.monitor.kind.transport())?;
    let status = match detail.recent.first() {
        _ if !detail.monitor.active => Health::Paused,
        Some(latest) if reason.is_none() => latest.status,
        _ => Health::Unknown,
    };
    let target = model::target(detail.monitor.kind.clone())?;
    let changed_at = detail.events.first().map(|beat| beat.time);
    let collector = detail.placement.remote_name();
    let is_domain = matches!(detail.monitor.kind, Kind::Domain(_));
    let mut response = configuration(detail.monitor, detail.tags, detail.children);
    response["unavailable_reason"] = json!(reason);
    response["status"] = json!(status);
    response["changed_at"] = json!(changed_at);
    response["target"] = json!(target);
    response["collector"] = json!(collector);
    response["certificate"] = json!(detail.certificate.as_ref().map(repo::certificate_json));
    response["important_events"] = json!(detail.events);
    if is_domain {
        response["domain"] = json!(detail.domain);
    }
    Ok(Json(response))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HeartbeatQuery {
    cursor: Option<String>,
    limit: Option<u32>,
    important: bool,
}

async fn heartbeats(
    State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, OriginalUri(uri): OriginalUri,
) -> Result<Json<Value>, ApiProblem> {
    let actor = org.actor();
    let scope = actor.scope();
    repo::exists(&state.store, scope, id).await?;
    actor.require(Permission::Read)?;
    let input: HeartbeatQuery = query(&uri)?;
    let binding = format!("{id}:{}", input.important);
    let codec = state.cursor_codec()?;
    let before = input.cursor.as_deref().map(|cursor| codec.decode(scope, "heartbeats", binding.as_bytes(), cursor)).transpose()?;
    let size = PageSize::new(input.limit)?;
    let mut rows = repo::heartbeat_page(&state.store, scope, id, before, size, input.important).await?;
    let next = if rows.len() > size.get() as usize {
        rows.pop();
        rows.last().map(|beat| codec.encode(scope, "heartbeats", binding.as_bytes(), &beat.order)).transpose()?
    } else {
        None
    };
    hide_causes(actor, &mut rows);
    Ok(Json(json!({"items": rows, "next_cursor": next})))
}

#[derive(Default, Deserialize)]
struct StatsQuery {
    period: Option<String>,
    #[serde(default)]
    chart: bool,
}

impl StatsQuery {
    fn period(&self) -> Result<Period, ApiProblem> {
        self.period.as_deref().map_or(Ok(Period::Day), |period| {
            Period::parse(period).ok_or_else(|| ApiProblem::bad_request("invalid_period"))
        })
    }
}

#[derive(Serialize)]
struct ChartStats {
    #[serde(flatten)]
    report: repo::Report,
    available_periods: Vec<&'static str>,
    short_history: Option<repo::ShortHistory>,
}

async fn stats(
    State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiProblem> {
    let actor = org.actor();
    let scope = actor.scope();
    repo::exists(&state.store, scope, id).await?;
    actor.require(Permission::Read)?;
    let query = query::<StatsQuery>(&uri)?;
    let period = query.period()?;
    let now = state.now();
    if query.chart {
        let chart = repo::chart_report(&state.store, scope, id, period, now, false).await?;
        let stats = ChartStats {
            report: chart.report,
            available_periods: chart.periods.into_iter().map(Period::code).collect(),
            short_history: chart.short_history,
        };
        return Ok(Json(stats).into_response());
    }
    Ok(Json(repo::report(&state.store, scope, id, period, now).await?).into_response())
}

async fn api_events(
    State(state): State<AdminState>, org: OrgRequest, OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiProblem> {
    events(state, org.actor().clone(), query(&uri)?, None)
}

fn events(
    state: AdminState, actor: Actor, query: ListQuery, since: Option<(i64, i64)>,
) -> Result<Response, ApiProblem> {
    actor.require(Permission::Read)?;
    let filters = query.filters()?;
    query.cursor_position(&state, &actor, &filters)?;
    PageSize::new(query.limit)?;
    let place = state.live_updates.open(actor.id(), actor.scope().org_id)?;
    let mut timer = interval(STREAM_PERIOD);
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let updates = stream::unfold((state, actor, query, timer, place, since), |(state, actor, query, mut timer, place, previous)| async move {
        tokio::select! {
            biased;
            _ = state.shutting_down() => return None,
            _ = timer.tick() => {}
        }
        let current = actor.revalidate(&state).await.ok()?;
        current.require(Permission::Read).ok()?;
        let revision = repo::revision(&state.store, current.scope()).await.ok()?;
        let event = if previous == Some(revision) {
            Event::default().comment("keep-alive")
        } else {
            let (page, next) = query.listing(&state, &current).await.ok()?;
            let body = list_body(&state, &current, page, next).await.ok()?;
            // No queued snapshots survive revocation during a database read or slow consumption.
            actor.revalidate(&state).await.ok()?.require(Permission::Read).ok()?;
            Event::default().event("monitors").json_data(body).ok()?
        };
        Some((Ok::<_, Infallible>(event), (state, actor, query, timer, place, Some(revision))))
    });
    let mut response = Sse::new(updates).into_response();
    response.headers_mut().insert("x-accel-buffering", "no".parse().unwrap());
    Ok(response)
}

struct MonitorId(i64);

#[derive(Deserialize)]
struct MonitorPath {
    id: i64,
}

impl FromRequestParts<AdminState> for MonitorId {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        Path::<MonitorPath>::from_request_parts(parts, state)
            .await
            .map(|Path(path)| Self(path.id))
            .map_err(|_| ApiProblem::not_found())
    }
}

struct ApiBody {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
}

impl FromRequest<AdminState> for ApiBody {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, ApiProblem> {
        let (parts, body) = request.into_parts();
        let method = parts.method.clone();
        let uri = parts.uri.clone();
        let headers = parts.headers.clone();
        let bytes = Bytes::from_request(Request::from_parts(parts, body), state).await
            .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_body"))?;
        Ok(Self { method, uri, headers, bytes })
    }
}

impl ApiBody {
    fn decode<T: DeserializeOwned>(&self) -> Result<T, ApiProblem> {
        let media_type = self.headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next()).map(str::trim);
        if media_type.is_none_or(|value| !value.eq_ignore_ascii_case("application/json") && !value.ends_with("+json")) {
            return Err(ApiProblem::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected_json"));
        }
        serde_json::from_slice(&self.bytes).map_err(|_| ApiProblem::bad_request("invalid_json"))
    }

    fn idempotency(&self, actor: &Actor) -> Result<Option<IdempotencyRequest>, ApiProblem> {
        IdempotencyRequest::from_request(actor, &self.method, &self.uri, &self.headers, &self.bytes)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    ids: Vec<i64>,
}

fn active_command(mut ids: Vec<i64>, active: bool) -> Result<Command, ApiProblem> {
    if ids.is_empty() || ids.len() > repo::BATCH_LIMIT {
        return Err(invalid("ids").into());
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(Command::SetActive { ids, active })
}

struct CommandOutcome {
    response: Response,
    id: Option<i64>,
    completed: usize,
}

async fn command(
    state: &AdminState, actor: &Actor, command: Command, idempotency: Option<IdempotencyRequest>,
) -> Result<CommandOutcome, ApiProblem> {
    let scope = actor.scope();
    let permission = if matches!(command, Command::SetActive { .. }) { Permission::OperateMonitors } else { Permission::ManageMonitors };
    command.references().check(&state.store, scope).await?;
    actor.require(permission)?;
    let (send, receive) = oneshot::channel();
    let key = state.instance_key()?.clone();
    let actor = actor.clone();
    let state = state.clone();
    // Complete reconciliation even if the client disconnects after the write was submitted.
    tokio::spawn(async move {
        actor.revalidate(&state).await?.require(permission)?;
        let now = state.now();
        let outcome = write_once(&state.store, idempotency, now, move |tx| {
            let applied = repo::apply(tx, &actor, &key, command, now)?;
            let _ = send.send((applied.id, applied.completed, applied.affected));
            Ok(applied.reply)
        }).await?;
        let (id, completed) = if outcome.committed {
            let (id, completed, affected) = receive.await.map_err(|_| ApiProblem::internal())?;
            if state.monitor_runtime.reconcile(scope, affected).await.is_err() {
                tracing::warn!("monitor reconciliation failed");
            }
            (id, completed)
        } else {
            (None, 0)
        };
        Ok(CommandOutcome { response: outcome.response, id, completed })
    }).await.map_err(|_| ApiProblem::internal())?
}

async fn api_command(state: &AdminState, org: &OrgRequest, input: ApiBody, op: Command) -> Result<Response, ApiProblem> {
    let actor = org.actor();
    Ok(command(state, actor, op, input.idempotency(actor)?).await?.response)
}

async fn create(State(state): State<AdminState>, org: OrgRequest, input: ApiBody) -> Result<Response, ApiProblem> {
    let op = Command::Save { id: None, input: input.decode::<Box<MonitorInput>>()? };
    api_command(&state, &org, input, op).await
}

async fn update(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Response, ApiProblem> {
    let op = Command::Save { id: Some(id), input: input.decode::<Box<MonitorInput>>()? };
    api_command(&state, &org, input, op).await
}

async fn remove(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Response, ApiProblem> {
    api_command(&state, &org, input, Command::Delete { id }).await
}

async fn clone_monitor(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Response, ApiProblem> {
    let op = Command::Clone { id, input: input.decode::<CloneInput>()? };
    api_command(&state, &org, input, op).await
}

async fn pause(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Response, ApiProblem> {
    api_command(&state, &org, input, active_command(vec![id], false)?).await
}

async fn resume(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Response, ApiProblem> {
    api_command(&state, &org, input, active_command(vec![id], true)?).await
}

async fn bulk_pause(State(state): State<AdminState>, org: OrgRequest, input: ApiBody) -> Result<Response, ApiProblem> {
    let op = active_command(input.decode::<Batch>()?.ids, false)?;
    api_command(&state, &org, input, op).await
}

async fn bulk_resume(State(state): State<AdminState>, org: OrgRequest, input: ApiBody) -> Result<Response, ApiProblem> {
    let op = active_command(input.decode::<Batch>()?.ids, true)?;
    api_command(&state, &org, input, op).await
}

async fn run_test(
    state: &AdminState, actor: &Actor, id: i64, idempotency: Option<IdempotencyRequest>,
) -> Result<TestProbe, ApiProblem> {
    let scope = actor.scope();
    repo::exists(&state.store, scope, id).await?;
    actor.require(Permission::ManageMonitors)?;
    let key = state.instance_key()?.clone();
    let (send, receive) = oneshot::channel();
    let actor = actor.clone();
    let clock = state.clone();
    let still_authorised = actor.clone();
    write_once(&state.store, idempotency, state.now(), move |tx| {
        if !repo::test_is_local(tx, scope, id)? {
            return Err(ApiProblem::new(StatusCode::UNPROCESSABLE_ENTITY, "remote_test_unavailable"));
        }
        let monitor = repo::test_candidate(tx, scope, &key, id).map_err(|error| match error {
            Error::Code(crate::store::monitors::LOCAL_UNAVAILABLE) => {
                ApiProblem::new(StatusCode::UNPROCESSABLE_ENTITY, "location_probe_unavailable")
            }
            other => other.into(),
        })?;
        if matches!(monitor.kind, Kind::Push | Kind::Group | Kind::Domain(_)) {
            return Err(invalid("kind").into());
        }
        validate(&monitor).map_err(Error::Validation)?;
        let now = clock.now();
        if !repo::test_allowed(tx, scope, id, now)? {
            return Err(ApiProblem::new(StatusCode::TOO_MANY_REQUESTS, "monitor_test_rate_limited"));
        }
        append_audit(tx, &actor, AuditResource::Monitor, Some(id), AuditAction::Tested, now)?;
        let _ = send.send(monitor);
        // The network result cannot be part of the reservation transaction.
        Ok(MutationResponse::OneTime(StatusCode::ACCEPTED.into_response()))
    }).await?;
    let monitor = receive.await.map_err(|_| ApiProblem::internal())?;
    still_authorised.revalidate(state).await?.require(Permission::ManageMonitors)?;
    let limit = Duration::from_secs(u64::from(monitor.timing.timeout));
    let attempt = timeout(limit, state.monitor_runtime.test_now(scope, monitor)).await;
    Ok(match attempt {
        Ok(Ok(result)) => {
            let code = match (result.up, result.code) {
                (true, _) => "ok",
                (false, "timeout") => "timeout",
                (false, "maintenance") => "maintenance",
                (false, "target_not_allowed") => "target_not_allowed",
                (false, "target_busy") => "target_busy",
                _ => "failed",
            };
            TestProbe { code, ..result }
        }
        Ok(Err(_)) => TestProbe { up: false, code: "failed", ping_ms: None },
        Err(_) => TestProbe { up: false, code: "timeout", ping_ms: None },
    })
}

async fn test_now(State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, input: ApiBody) -> Result<Json<TestProbe>, ApiProblem> {
    let actor = org.actor();
    Ok(Json(run_test(&state, actor, id, input.idempotency(actor)?).await?))
}
