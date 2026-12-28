//! Organisation-scoped maintenance commands and calendar.

mod calendar;
mod cron;
mod openapi;
mod repo;
mod schedule;
mod web;

pub use openapi::openapi;
pub use repo::{page_occurrence, PageTarget, Resolver};
pub(crate) use repo::{active_in, execution_rules_in};
pub use schedule::Window;
pub(crate) use calendar::{announcement_calendar, AnnouncementCalendar};
pub(crate) use repo::{announcement_rule, reschedule_in_zone};

/// Use the same time zone as the scheduler when displaying its occurrences.
pub fn schedule_zone(conn: &rusqlite::Connection, scope: crate::store::OrgScope) -> crate::error::Result<crate::http::admin::Zone> {
    repo::zone(conn, scope)
}

/// An effective execution rule compiled with the administration calendar.
pub(crate) struct ExecutionMaintenance(schedule::Timing);

impl ExecutionMaintenance {
    pub(crate) fn compile(rule: &crate::collector_contract::MaintenanceRule) -> crate::error::Result<Self> {
        use crate::collector_contract::MaintenanceSchedule;
        use schedule::Schedule;

        let schedule = match &rule.schedule {
            MaintenanceSchedule::Manual => Schedule::Manual,
            MaintenanceSchedule::Single { starts, duration_minutes } => Schedule::Single {
                starts: starts.clone(),
                duration_minutes: *duration_minutes,
            },
            MaintenanceSchedule::Interval { starts, every_days, duration_minutes } => Schedule::Interval {
                starts: starts.clone(),
                every_days: *every_days,
                duration_minutes: *duration_minutes,
            },
            MaintenanceSchedule::Weekdays { days, time, duration_minutes } => Schedule::Weekdays {
                days: days.clone(),
                time: time.clone(),
                duration_minutes: *duration_minutes,
            },
            MaintenanceSchedule::Monthdays { days, time, duration_minutes } => Schedule::Monthdays {
                days: days.clone(),
                time: time.clone(),
                duration_minutes: *duration_minutes,
            },
            MaintenanceSchedule::Cron { expression, duration_minutes } => Schedule::Cron {
                expression: expression.clone(),
                duration_minutes: *duration_minutes,
            },
        };
        let invalid = |_| Error::Code("invalid execution maintenance rule");
        let zone = rule.time_zone.parse().map_err(|_| Error::Code("invalid execution maintenance zone"))?;
        schedule.compile(zone, rule.started_at, rule.ended_at).map(Self).map_err(invalid)
    }

    pub(crate) fn active(&self, at: i64) -> bool {
        self.0.active(at).is_some()
    }
}

use self::repo::{Command, Draft, Immediate};
use crate::error::Error;
use crate::http::admin::{
    embedded_asset, write_once, Actor, AdminState, ApiJson, ApiProblem, IdempotencyRequest, MutationResponse,
    OrgRequest, PageSize, Permission,
};
use crate::store::OrgScope;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, OriginalUri, Path, Request, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

type ApiResult<T> = Result<T, ApiProblem>;

const API: &str = "/api/v1/maintenances";
const DETAIL: &str = "/api/v1/maintenances/{id}";
const START: &str = "/api/v1/maintenances/{id}/start";
const END: &str = "/api/v1/maintenances/{id}/end";
const NOW: &str = "/api/v1/maintenances/now";
const CALENDAR: &str = "/api/v1/maintenances/calendar";
const IMMEDIATE_NAME: &str = "Immediate maintenance";

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(API, get(list).post(create))
        .route(DETAIL, get(detail).put(replace).delete(remove))
        .route(START, post(start))
        .route(END, post(end))
        .route(NOW, post(immediate))
        .route(CALENDAR, get(weekly))
        .route("/assets/admin/maintenance.js", get(asset))
        .merge(web::routes())
}

async fn asset() -> Response {
    embedded_asset(
        "text/javascript; charset=utf-8",
        include_bytes!("../../../assets/admin/maintenance.js"),
    )
}

#[derive(Default, Deserialize)]
struct Pagination {
    limit: Option<u32>,
    cursor: Option<String>,
}

impl Pagination {
    fn position(
        &self,
        state: &AdminState,
        scope: OrgScope,
        resource: &str,
        query: &[u8],
    ) -> ApiResult<(PageSize, Option<i64>)> {
        let size = PageSize::new(self.limit)?;
        let before = self
            .cursor
            .as_deref()
            .map(|cursor| state.cursor_codec()?.decode(scope, resource, query, cursor))
            .transpose()?;
        Ok((size, before))
    }
}

fn next_cursor(
    state: &AdminState,
    scope: OrgScope,
    resource: &str,
    query: &[u8],
    position: Option<i64>,
) -> ApiResult<Option<String>> {
    position
        .map(|before| state.cursor_codec()?.encode(scope, resource, query, &before))
        .transpose()
}

fn parse_query<T: DeserializeOwned>(uri: &Uri) -> ApiResult<T> {
    serde_urlencoded::from_str(uri.query().unwrap_or_default()).map_err(|_| ApiProblem::bad_request("invalid_query"))
}

fn rule_id(raw: &str) -> ApiResult<i64> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(ApiProblem::not_found)
}

async fn list(
    State(state): State<AdminState>,
    guard: OrgRequest,
    OriginalUri(uri): OriginalUri,
) -> ApiResult<Response> {
    const RESOURCE: &str = "maintenances";
    let scope = guard.actor().scope();
    guard.actor().require(Permission::Read)?;
    let (size, before) = parse_query::<Pagination>(&uri)?.position(&state, scope, RESOURCE, &[])?;
    let (rules, next) = state
        .store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            repo::list(&tx, scope, before, size)
        })
        .await?;
    let next = next_cursor(&state, scope, RESOURCE, &[], next)?;
    Ok(Json(json!({"items": rules, "next_cursor": next})).into_response())
}

async fn weekly(
    State(state): State<AdminState>,
    guard: OrgRequest,
    OriginalUri(uri): OriginalUri,
) -> ApiResult<Json<calendar::Calendar>> {
    guard.actor().require(Permission::Read)?;
    Ok(Json(
        calendar::load(&state, guard.actor().scope(), parse_query(&uri)?).await?,
    ))
}

async fn detail(
    State(state): State<AdminState>,
    guard: OrgRequest,
    Path(id): Path<String>,
) -> ApiResult<Json<repo::Maintenance>> {
    let rule = repo::get(&state.store, guard.actor().scope(), rule_id(&id)?).await?;
    guard.actor().require(Permission::Read)?;
    Ok(Json(rule))
}

struct WriteRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
}

impl FromRequest<AdminState> for WriteRequest {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> ApiResult<Self> {
        let uri = request
            .extensions()
            .get::<OriginalUri>()
            .map_or_else(|| request.uri().clone(), |original| original.0.clone());
        let method = request.method().clone();
        let headers = request.headers().clone();
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_body"))?;
        Ok(Self {
            method,
            uri,
            headers,
            bytes,
        })
    }
}

impl WriteRequest {
    async fn json<T: DeserializeOwned>(&self, state: &AdminState) -> ApiResult<T> {
        let mut request = Request::new(Body::from(self.bytes.clone()));
        // Extract the typed payload with the same problem responses as the shared API.
        if let Some(content_type) = self.headers.get(axum::http::header::CONTENT_TYPE) {
            request
                .headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, content_type.clone());
        }
        let ApiJson(value) = ApiJson::<T>::from_request(request, state).await?;
        Ok(value)
    }

    fn key(&self, actor: &Actor) -> ApiResult<Option<IdempotencyRequest>> {
        IdempotencyRequest::from_request(actor, &self.method, &self.uri, &self.headers, &self.bytes)
    }
}

async fn preflight(state: &AdminState, actor: &Actor, command: Command, with_key: bool) -> ApiResult<Command> {
    let scope = actor.scope();
    let (command, references) = state
        .store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let references = command.check_references(&tx, scope);
            Ok((command, references))
        })
        .await?;
    match references {
        Ok(()) => {}
        // A successful keyed deletion has no row left. Only the same actor
        // and path can replay it. A fresh key still runs the scoped check.
        Err(Error::NotFound)
            if with_key && matches!(command, Command::Delete(_)) && actor.allows(Permission::ManageMaintenance) => {}
        Err(error) => return Err(error.into()),
    }
    actor.require(Permission::ManageMaintenance)?;
    Ok(command)
}

async fn execute(
    state: &AdminState,
    actor: &Actor,
    command: Command,
    request: Option<WriteRequest>,
) -> ApiResult<Response> {
    let command = preflight(
        state,
        actor,
        command,
        request
            .as_ref()
            .is_some_and(|r| r.headers.contains_key("idempotency-key")),
    )
    .await?;
    let key = request.as_ref().map(|r| r.key(actor)).transpose()?.flatten();
    let now = state.now();
    let actor = actor.clone();
    let status = command.status();
    let outcome = write_once(&state.store, key, now, move |tx| {
        match command.apply(tx, &actor, now)? {
            Some(rule) => Ok(MutationResponse::json(status, json!(rule))),
            None => Ok(MutationResponse::no_content()),
        }
    })
    .await?;
    Ok(outcome.response)
}

async fn create(State(state): State<AdminState>, guard: OrgRequest, req: WriteRequest) -> ApiResult<Response> {
    let draft: Draft = req.json(&state).await?;
    execute(&state, guard.actor(), Command::Create(draft), Some(req)).await
}

async fn replace(
    State(state): State<AdminState>,
    guard: OrgRequest,
    Path(id): Path<String>,
    req: WriteRequest,
) -> ApiResult<Response> {
    let id = rule_id(&id)?;
    let draft = req.json(&state).await?;
    execute(&state, guard.actor(), Command::Replace(id, draft), Some(req)).await
}

async fn remove(
    State(state): State<AdminState>,
    guard: OrgRequest,
    Path(id): Path<String>,
    req: WriteRequest,
) -> ApiResult<Response> {
    execute(&state, guard.actor(), Command::Delete(rule_id(&id)?), Some(req)).await
}

async fn start(
    State(state): State<AdminState>,
    guard: OrgRequest,
    Path(id): Path<String>,
    req: WriteRequest,
) -> ApiResult<Response> {
    execute(&state, guard.actor(), Command::Start(rule_id(&id)?), Some(req)).await
}

async fn end(
    State(state): State<AdminState>,
    guard: OrgRequest,
    Path(id): Path<String>,
    req: WriteRequest,
) -> ApiResult<Response> {
    execute(&state, guard.actor(), Command::End(rule_id(&id)?), Some(req)).await
}

async fn immediate(State(state): State<AdminState>, guard: OrgRequest, req: WriteRequest) -> ApiResult<Response> {
    let input: Immediate = req.json(&state).await?;
    execute(&state, guard.actor(), Command::Now(input), Some(req)).await
}
