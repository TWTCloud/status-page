//! Page management routes. Phase 2 middleware supplies the request's page grant.

use crate::error::{Error, FieldError};
use crate::store::incidents::{AutomationSettings, AutomationView};
use crate::store::pages::{
    page_address, AuditActor, Component, ComponentFields, ComponentOverride, GroupFields, Page, PageFields, PageGroup,
    PageRepo,
};
use crate::store::OrgScope;
use axum::extract::{FromRequest, FromRequestParts, Path, Request, State};
use axum::http::{header, request::Parts, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

/// A server-side extension. Install a write grant after checking Phase 2 permission
/// and, for session requests, CSRF. The organisation must come from the credential.
#[derive(Clone, Copy)]
pub struct PageActor {
    scope: OrgScope,
    writer: Option<AuditActor>,
}

impl PageActor {
    pub fn reader(scope: OrgScope) -> Self {
        Self { scope, writer: None }
    }

    pub fn writer(scope: OrgScope, actor: AuditActor) -> Self {
        Self {
            scope,
            writer: Some(actor),
        }
    }
}

/// The origin that serves public pages. Without it, reads carry no address.
#[derive(Clone)]
pub struct PageOrigin(pub Url);

type Origin = Option<Extension<PageOrigin>>;

/// A page as this API answers it: its fields, and the address visitors open.
#[derive(Serialize)]
struct PageView {
    #[serde(flatten)]
    page: Page,
    #[serde(skip_serializing_if = "Option::is_none")]
    public_url: Option<String>,
}

fn view(origin: &Origin, page: Page) -> PageView {
    let public_url = origin
        .as_ref()
        .map(|Extension(PageOrigin(origin))| page_address(origin, &page.fields.slug).into());
    PageView { page, public_url }
}

/// The fields of a write. A client may send back what it read: the address is not a field.
fn page_fields(mut input: Value) -> ApiResult<PageFields> {
    if let Some(object) = input.as_object_mut() {
        object.remove("public_url");
    }
    serde_json::from_value(input).map_err(|_| Problem::status(StatusCode::UNPROCESSABLE_ENTITY))
}

pub fn router(repo: PageRepo) -> Router {
    Router::new()
        .route("/api/v1/pages", get(list_pages).post(create_page))
        .route(
            "/api/v1/pages/{page}",
            get(get_page).put(update_page).delete(delete_page),
        )
        .route("/api/v1/pages/{page}/publish", post(publish_page))
        .route("/api/v1/pages/{page}/unpublish", post(unpublish_page))
        .route("/api/v1/pages/{page}/automation", get(automation).put(set_automation))
        .route("/api/v1/pages/{page}/groups", get(list_groups).post(create_group))
        .route("/api/v1/pages/{page}/groups/reorder", put(reorder_groups))
        .route(
            "/api/v1/pages/{page}/groups/{group}",
            get(get_group).put(update_group).delete(delete_group),
        )
        .route(
            "/api/v1/pages/{page}/components",
            get(list_components).post(create_component),
        )
        .route("/api/v1/pages/{page}/components/reorder", put(reorder_components))
        .route("/api/v1/pages/{page}/components/overrides", put(override_components))
        .route(
            "/api/v1/pages/{page}/components/{component}",
            get(get_component).put(update_component).delete(delete_component),
        )
        .layer(middleware::from_fn(no_store))
        .with_state(repo)
}

pub(super) async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) struct ReadAccess(pub(super) OrgScope);
pub(super) struct WriteAccess(pub(super) OrgScope, pub(super) AuditActor);

fn page_actor(parts: &Parts) -> ApiResult<PageActor> {
    parts
        .extensions
        .get::<PageActor>()
        .copied()
        .ok_or(Problem::status(StatusCode::UNAUTHORIZED))
}

impl<S: Sync> FromRequestParts<S> for ReadAccess {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> ApiResult<Self> {
        Ok(Self(page_actor(parts)?.scope))
    }
}

impl<S: Sync> FromRequestParts<S> for WriteAccess {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> ApiResult<Self> {
        let PageActor { scope, writer } = page_actor(parts)?;
        Ok(Self(scope, writer.ok_or(Problem::status(StatusCode::FORBIDDEN))?))
    }
}

pub(super) struct Input<T>(pub(super) T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Input<T> {
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> ApiResult<Self> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(fields)| Self(fields))
            .map_err(|error| Problem::status(error.status()))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reorder {
    ids: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overrides {
    overrides: Vec<ComponentOverride>,
}

async fn list_pages(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
) -> ApiResult<Json<Vec<PageView>>> {
    let pages = repo.list(&scope).await?;
    Ok(Json(pages.into_iter().map(|page| view(&origin, page)).collect()))
}

async fn get_page(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
    Path(page): Path<i64>,
) -> ApiResult<Json<PageView>> {
    Ok(Json(view(&origin, repo.get(&scope, page).await?)))
}

async fn create_page(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
    Input(input): Input<Value>,
) -> ApiResult<(StatusCode, Json<PageView>)> {
    let page = repo.create(&scope, actor, page_fields(input)?).await?;
    Ok((StatusCode::CREATED, Json(view(&origin, page))))
}

async fn update_page(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
    Path(page): Path<i64>,
    Input(input): Input<Value>,
) -> ApiResult<Json<PageView>> {
    let page = repo.update(&scope, actor, page, page_fields(input)?).await?;
    Ok(Json(view(&origin, page)))
}

async fn publish_page(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
    Path(page): Path<i64>,
) -> ApiResult<Json<PageView>> {
    Ok(Json(view(&origin, repo.publish(&scope, actor, page).await?)))
}

async fn unpublish_page(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    origin: Origin,
    Path(page): Path<i64>,
) -> ApiResult<Json<PageView>> {
    Ok(Json(view(&origin, repo.unpublish(&scope, actor, page).await?)))
}

async fn delete_page(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
) -> ApiResult<StatusCode> {
    repo.delete(&scope, actor, page).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn automation(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
) -> ApiResult<Json<AutomationView>> {
    Ok(Json(repo.automation(&scope, page).await?))
}

async fn set_automation(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(settings): Input<AutomationSettings>,
) -> ApiResult<Json<AutomationView>> {
    Ok(Json(repo.set_automation(&scope, actor, page, settings).await?))
}

async fn list_groups(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
) -> ApiResult<Json<Vec<PageGroup>>> {
    Ok(Json(repo.list_groups(&scope, page).await?))
}

async fn get_group(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    Path((page, group)): Path<(i64, i64)>,
) -> ApiResult<Json<PageGroup>> {
    Ok(Json(repo.get_group(&scope, page, group).await?))
}

async fn create_group(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(fields): Input<GroupFields>,
) -> ApiResult<(StatusCode, Json<PageGroup>)> {
    Ok((
        StatusCode::CREATED,
        Json(repo.create_group(&scope, actor, page, fields).await?),
    ))
}

async fn update_group(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path((page, group)): Path<(i64, i64)>,
    Input(fields): Input<GroupFields>,
) -> ApiResult<Json<PageGroup>> {
    Ok(Json(repo.update_group(&scope, actor, page, group, fields).await?))
}

async fn delete_group(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path((page, group)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    repo.delete_group(&scope, actor, page, group).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reorder_groups(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(body): Input<Reorder>,
) -> ApiResult<StatusCode> {
    repo.reorder_groups(&scope, actor, page, body.ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_components(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
) -> ApiResult<Json<Vec<Component>>> {
    Ok(Json(repo.list_components(&scope, page).await?))
}

async fn get_component(
    ReadAccess(scope): ReadAccess,
    State(repo): State<PageRepo>,
    Path((page, component)): Path<(i64, i64)>,
) -> ApiResult<Json<Component>> {
    Ok(Json(repo.get_component(&scope, page, component).await?))
}

async fn create_component(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(fields): Input<ComponentFields>,
) -> ApiResult<(StatusCode, Json<Component>)> {
    Ok((
        StatusCode::CREATED,
        Json(repo.create_component(&scope, actor, page, fields).await?),
    ))
}

async fn update_component(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path((page, component)): Path<(i64, i64)>,
    Input(fields): Input<ComponentFields>,
) -> ApiResult<Json<Component>> {
    Ok(Json(
        repo.update_component(&scope, actor, page, component, fields).await?,
    ))
}

async fn delete_component(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path((page, component)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    repo.delete_component(&scope, actor, page, component).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reorder_components(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(body): Input<Reorder>,
) -> ApiResult<StatusCode> {
    repo.reorder_components(&scope, actor, page, body.ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn override_components(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    Path(page): Path<i64>,
    Input(body): Input<Overrides>,
) -> ApiResult<StatusCode> {
    repo.override_components(&scope, actor, page, body.overrides).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) type ApiResult<T> = std::result::Result<T, Problem>;

pub(super) struct Problem {
    status: StatusCode,
    errors: Vec<FieldError>,
}

impl Problem {
    pub(super) fn status(status: StatusCode) -> Self {
        Self {
            status,
            errors: Vec::new(),
        }
    }
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::status(StatusCode::NOT_FOUND),
            Error::Validation(errors) => Self {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                errors,
            },
            Error::Code(_) => Self::status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let mut body = json!({
            "type": "about:blank",
            "title": self.status.canonical_reason().unwrap_or("Request failed"),
            "status": self.status.as_u16(),
        });
        if !self.errors.is_empty() {
            body["errors"] = self
                .errors
                .iter()
                .map(|error| json!({"field": error.field, "code": error.code}))
                .collect();
        }
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(body),
        )
            .into_response()
    }
}
