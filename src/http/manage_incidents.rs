//! Management routes mounted by P3-I under the Phase 2 identity middleware.

use crate::error::{Error, Result};
use crate::store::incidents::{
    Actor, AddUpdate, AnnounceMaintenance, Command, CreateIncident, Cursor, EditIncident, IncidentPhase, IncidentRepo,
    PublishReport, ReportAction, SaveReport, TemplateFields, FORBIDDEN, KEY_CONFLICT,
};
use crate::store::OrgScope;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, RawQuery, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

/// Installed by Phase 2 after checking current membership or token binding,
/// role/scope ceilings, and CSRF proof for the session and origin.
#[derive(Clone)]
pub struct Identity {
    pub scope: OrgScope,
    pub actor: Actor,
    pub now: i64,
}

pub fn router(repo: IncidentRepo) -> Router {
    Router::new()
        .route("/api/v1/incidents", get(list).post(create))
        .route("/api/v1/incidents/{id}", get(show).patch(edit))
        .route("/api/v1/incidents/{id}/updates", get(updates).post(append))
        .route("/api/v1/incidents/{id}/publish", post(publish))
        .route("/api/v1/incidents/{id}/resolve", post(resolve))
        .route("/api/v1/incidents/{id}/take-over", post(take_over))
        .route("/api/v1/incidents/{id}/report", get(report).put(save_report))
        .route("/api/v1/incidents/{id}/report/publish", post(publish_report))
        .route("/api/v1/incidents/{id}/report/withdraw", post(withdraw_report))
        .route("/api/v1/incident-templates", get(templates).post(create_template))
        .route("/api/v1/incident-templates/{id}", put(edit_template))
        .route("/api/v1/maintenances/{id}/announcements", post(announce))
        .route(
            "/api/v1/maintenances/{rule}/announcements/{id}",
            get(announcement).delete(withdraw),
        )
        .route_layer(middleware::from_fn(authorized))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(repo)
}

async fn authorized(req: Request, next: Next) -> Response {
    let permit = req
        .extensions()
        .get::<Identity>()
        .ok_or(Problem::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        ))
        .and_then(|identity| {
            if matches!(*req.method(), Method::GET | Method::HEAD) {
                identity.actor.authority.require_read()
            } else {
                identity.actor.authority.require_write()
            }
            .map_err(Problem::from)
        });
    let mut res = match permit {
        Ok(()) => next.run(req).await,
        Err(problem) => problem.into_response(),
    };
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

struct Payload<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Payload<T> {
    type Rejection = Problem;

    async fn from_request(req: Request, state: &S) -> std::result::Result<Self, Self::Rejection> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error| Problem::new(error.status(), "invalid_json", "Invalid JSON request"))
    }
}

struct Resource<T>(T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for Resource<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> std::result::Result<Self, Self::Rejection> {
        Path::<T>::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|error| Problem::new(error.status(), "invalid_resource_id", "Invalid resource identifier"))
    }
}

type Api<T> = std::result::Result<T, Problem>;

struct Problem {
    status: StatusCode,
    code: &'static str,
    title: &'static str,
    fields: Vec<Value>,
}

impl Problem {
    fn new(status: StatusCode, code: &'static str, title: &'static str) -> Self {
        Self {
            status,
            code,
            title,
            fields: vec![],
        }
    }
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        match error {
            FORBIDDEN => Self::new(StatusCode::FORBIDDEN, "forbidden", "Permission denied"),
            KEY_CONFLICT => Self::new(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "Idempotency key already used with different data",
            ),
            Error::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found", "Not found"),
            Error::Validation(fields) => Self {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                code: "validation_failed",
                title: "Validation failed",
                fields: fields
                    .into_iter()
                    .map(|error| json!({"field": error.field, "code": error.code}))
                    .collect(),
            },
            Error::Code(_) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            ),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(json!({
                "type": "about:blank",
                "status": self.status.as_u16(),
                "title": self.title,
                "code": self.code,
                "errors": self.fields,
            })),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

#[derive(Default)]
struct Listing {
    page: Option<i64>,
    phase: Option<IncidentPhase>,
    cursor: Cursor,
}

fn query(raw: Option<String>, include_phase: bool) -> Api<Listing> {
    let mut listing = Listing::default();
    for (field, value) in url::form_urlencoded::parse(raw.as_deref().unwrap_or("").as_bytes()) {
        let invalid = || Problem::new(StatusCode::BAD_REQUEST, "invalid_page_query", "Invalid page query");
        match field.as_ref() {
            "page_id" if listing.page.is_none() => {
                listing.page = Some(value.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(invalid)?)
            }
            "phase" if include_phase && listing.phase.is_none() => {
                listing.phase = Some(match value.as_ref() {
                    "active" => IncidentPhase::Active,
                    "drafts" => IncidentPhase::Drafts,
                    "resolved" => IncidentPhase::Resolved,
                    _ => return Err(invalid()),
                })
            }
            "cursor" if listing.cursor.before.is_none() => {
                listing.cursor.before = Some(value.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(invalid)?)
            }
            "limit" if listing.cursor.limit.is_none() => {
                listing.cursor.limit = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(invalid)?,
                )
            }
            _ => return Err(invalid()),
        }
    }
    Ok(listing)
}

fn read<T>(result: Result<T>) -> Api<Json<T>> {
    Ok(Json(result?))
}

async fn write(
    repo: IncidentRepo,
    identity: Identity,
    headers: HeaderMap,
    command: Command,
    status: StatusCode,
) -> Api<(StatusCode, Json<Value>)> {
    let invalid = || {
        Problem::new(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "Invalid idempotency key",
        )
    };
    let keys = headers.get_all("idempotency-key");
    let mut keys = keys.iter();
    let key = keys.next().map(|key| key.to_str().map_err(|_| invalid())).transpose()?;
    if keys.next().is_some() {
        return Err(invalid());
    }
    let body = repo
        .execute(&identity.scope, &identity.actor, command, key, identity.now)
        .await?;
    Ok((status, Json(body)))
}

async fn list(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    RawQuery(raw): RawQuery,
) -> Api<Json<impl serde::Serialize>> {
    let Listing { page, phase, cursor } = query(raw, true)?;
    read(
        repo.list_by_phase(&user.scope, &user.actor.authority, page, phase, cursor)
            .await,
    )
}

async fn show(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
) -> Api<Json<impl serde::Serialize>> {
    read(repo.get(&user.scope, &user.actor.authority, id, user.now).await)
}

async fn create(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    headers: HeaderMap,
    Payload(input): Payload<CreateIncident>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::Create(input), StatusCode::CREATED).await
}

async fn edit(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<EditIncident>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::Edit(id, input), StatusCode::OK).await
}

async fn updates(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    RawQuery(raw): RawQuery,
) -> Api<Json<impl serde::Serialize>> {
    let cursor = query(raw, false)?.cursor;
    read(repo.updates(&user.scope, &user.actor.authority, id, cursor).await)
}

async fn append(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<AddUpdate>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::PostUpdate(id, input), StatusCode::CREATED).await
}

async fn publish(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::Publish(id), StatusCode::OK).await
}

async fn take_over(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::TakeOver(id), StatusCode::OK).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolve {
    body_markdown: String,
}

async fn resolve(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<Resolve>,
) -> Api<impl IntoResponse> {
    write(
        repo,
        user,
        headers,
        Command::Resolve(id, input.body_markdown),
        StatusCode::OK,
    )
    .await
}

async fn report(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
) -> Api<Json<impl serde::Serialize>> {
    read(repo.incident_report(&user.scope, &user.actor.authority, id).await)
}

async fn save_report(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<SaveReport>,
) -> Api<impl IntoResponse> {
    write(
        repo,
        user,
        headers,
        Command::Report(id, ReportAction::Save(input)),
        StatusCode::OK,
    )
    .await
}

async fn publish_report(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Api<impl IntoResponse> {
    // Like the other publications, it may come without a body.
    let input = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Option<PublishReport>>(&body)
            .map_err(|_| Problem::new(StatusCode::BAD_REQUEST, "invalid_json", "Invalid JSON request"))?
    };
    write(
        repo,
        user,
        headers,
        Command::Report(id, ReportAction::Publish(input.unwrap_or_default())),
        StatusCode::OK,
    )
    .await
}

async fn withdraw_report(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
) -> Api<impl IntoResponse> {
    write(
        repo,
        user,
        headers,
        Command::Report(id, ReportAction::Withdraw),
        StatusCode::OK,
    )
    .await
}

async fn templates(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    RawQuery(raw): RawQuery,
) -> Api<Json<impl serde::Serialize>> {
    let cursor = query(raw, false)?.cursor;
    read(repo.templates(&user.scope, &user.actor.authority, cursor).await)
}

async fn create_template(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    headers: HeaderMap,
    Payload(input): Payload<TemplateFields>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::CreateTemplate(input), StatusCode::CREATED).await
}

async fn edit_template(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<TemplateFields>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::EditTemplate(id, input), StatusCode::OK).await
}

async fn announce(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource(id): Resource<i64>,
    headers: HeaderMap,
    Payload(input): Payload<AnnounceMaintenance>,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::Announce(id, input), StatusCode::OK).await
}

async fn announcement(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource((rule, id)): Resource<(i64, i64)>,
) -> Api<Json<impl serde::Serialize>> {
    read(repo.announcement(&user.scope, &user.actor.authority, rule, id).await)
}

async fn withdraw(
    State(repo): State<IncidentRepo>,
    Extension(user): Extension<Identity>,
    Resource((rule, id)): Resource<(i64, i64)>,
    headers: HeaderMap,
) -> Api<impl IntoResponse> {
    write(repo, user, headers, Command::Withdraw(rule, id), StatusCode::OK).await
}
