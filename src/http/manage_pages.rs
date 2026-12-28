//! Page management routes. Phase 2 middleware supplies the request's page grant.

use crate::error::{invalid, Error, FieldError};
use crate::store::incidents::{AutomationSettings, AutomationView};
use crate::store::pages::{
    page_address, AuditActor, Component, ComponentFields, ComponentOverride, GroupFields, Page, PageFields, PageGroup,
    PageRepo, SupplierSelection,
};
use crate::store::OrgScope;
use crate::supplier_status::{self, SupplierRead, SupplierStatus};
use crate::target_policy::Targets;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request, State};
use axum::http::{header, request::Parts, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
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

#[derive(Clone)]
pub(super) struct SupplierAccess {
    pub suppliers: Arc<SupplierStatus>,
    pub targets: Targets,
}

type Suppliers = Option<Extension<SupplierAccess>>;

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
        .route(
            "/api/v1/pages/{page}/supplier-preview",
            post(supplier_preview).layer(DefaultBodyLimit::max(4096)),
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplierAddress {
    url: String,
}

async fn supplier_preview(
    WriteAccess(scope, _): WriteAccess,
    State(repo): State<PageRepo>,
    suppliers: Suppliers,
    Path(page): Path<i64>,
    Input(body): Input<SupplierAddress>,
) -> ApiResult<Json<Value>> {
    repo.get(&scope, page).await?;
    let url = supplier_status::address(&body.url).ok_or_else(|| invalid("supplier.url"))?;
    let reading = read_supplier(suppliers, &scope, &url).await?;
    Ok(Json(
        json!({"url": url, "name": reading.name, "read_at": reading.read_at, "components": reading.components}),
    ))
}

async fn read_supplier(suppliers: Suppliers, scope: &OrgScope, url: &str) -> ApiResult<Arc<SupplierRead>> {
    if let Some(Extension(access)) = suppliers {
        if let Some(reading) = access.suppliers.preview(url, scope.org_id, &access.targets).await {
            return Ok(reading);
        }
    }
    Err(Error::Validation(vec![FieldError {
        field: "supplier.url",
        code: "unavailable",
    }])
    .into())
}

async fn check_selection(
    suppliers: Suppliers,
    scope: &OrgScope,
    selection: &mut SupplierSelection,
    previous: Option<SupplierSelection>,
) -> ApiResult<()> {
    selection.url = supplier_status::address(&selection.url).ok_or_else(|| invalid("supplier.url"))?;
    if previous.as_ref().is_some_and(|previous| previous == selection) {
        return Ok(());
    }
    if !supplier_status::valid_component_id(&selection.component_id) {
        return Err(invalid("supplier.component_id").into());
    }
    let reading = read_supplier(suppliers, scope, &selection.url).await?;
    if !reading
        .components
        .iter()
        .any(|entry| entry.id == selection.component_id)
    {
        return Err(Error::Validation(vec![FieldError {
            field: "supplier.component_id",
            code: "not_found",
        }])
        .into());
    }
    Ok(())
}

async fn create_component(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    suppliers: Suppliers,
    Path(page): Path<i64>,
    Input(mut fields): Input<ComponentFields>,
) -> ApiResult<(StatusCode, Json<Component>)> {
    if let Some(selection) = &mut fields.supplier {
        if fields.monitor_id.is_some() {
            return Err(invalid("supplier").into());
        }
        repo.get(&scope, page).await?;
        check_selection(suppliers, &scope, selection, None).await?;
    }
    Ok((
        StatusCode::CREATED,
        Json(repo.create_component(&scope, actor, page, fields).await?),
    ))
}

async fn update_component(
    WriteAccess(scope, actor): WriteAccess,
    State(repo): State<PageRepo>,
    suppliers: Suppliers,
    Path((page, component)): Path<(i64, i64)>,
    Input(mut fields): Input<ComponentFields>,
) -> ApiResult<Json<Component>> {
    if let Some(selection) = &mut fields.supplier {
        if fields.monitor_id.is_some() {
            return Err(invalid("supplier").into());
        }
        let previous = repo.get_component(&scope, page, component).await?.fields.supplier;
        check_selection(suppliers, &scope, selection, previous).await?;
    }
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

#[cfg(test)]
mod supplier_tests {
    use super::*;
    use crate::crypto::Key;
    use crate::phase3::Phase3;
    use crate::public_json::{ComponentStatus, PublicProjection};
    use crate::store::Store;
    use crate::supplier_status::SupplierComponent;
    use axum::body::{to_bytes, Body};
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn suppliers_are_scoped_and_follow_component_ids_across_pages() {
        const NOW: i64 = 1_800_000_000;
        const URL: &str = "https://status.example.org/api/v2/summary.json";
        const SOURCE: &str = "<strong>Supplier & status</strong>";
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1);
                 INSERT INTO status_page (id, org_id, public_id, slug, title, lifecycle, visibility, description, locale, footer_links) VALUES
                    (1, 1, 'p-first', 'first', 'First', 'published', 'public', '', 'en', '[]'),
                    (2, 1, 'p-second', 'second', 'Second', 'published', 'public', '', 'en', '[]'),
                    (3, 2, 'p-other', 'other', 'Other', 'published', 'public', '', 'en', '[]');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let phase = Phase3::new(
            store,
            &Key::from_bytes(&[0; 32]),
            "https://pages.example.org".parse().unwrap(),
            vec![],
            None,
            Arc::new(|| NOW),
        )
        .unwrap();
        let suppliers = &phase.public.suppliers;
        let reading = |name: &str, components: Vec<SupplierComponent>| SupplierRead {
            name: name.into(),
            read_at: NOW,
            components,
        };
        let service = |name: &str| SupplierComponent {
            id: "service-1".into(),
            name: name.into(),
            status: ComponentStatus::Operational,
        };
        suppliers.seed(URL, Some(reading(SOURCE, vec![service("Original name")])));
        let scope = OrgScope { org_id: 1 };
        let app = router(phase.pages.clone()).layer(Extension(SupplierAccess {
            suppliers: suppliers.clone(),
            targets: Targets::default(),
        }));
        let request = async |method, path: &str, actor, input: Value| {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .extension(actor)
                        .body(Body::from(input.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = to_bytes(response.into_body(), 262_144).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        let writer = PageActor::writer(scope, AuditActor::Account(1));
        let preview = json!({"url": "https://status.example.org/"});
        assert_eq!(
            request(
                Method::POST,
                "/api/v1/pages/3/supplier-preview",
                writer,
                preview.clone()
            )
            .await["status"],
            404
        );
        assert_eq!(
            request(
                Method::POST,
                "/api/v1/pages/1/supplier-preview",
                PageActor::reader(scope),
                preview.clone()
            )
            .await["status"],
            403
        );
        let result = request(Method::POST, "/api/v1/pages/1/supplier-preview", writer, preview).await;
        assert_eq!(result["url"], URL);
        assert_eq!(result["components"][0]["id"], "service-1");
        assert_eq!(result["read_at"], NOW);

        let fields =
            json!({"supplier": {"url": URL, "component_id": "service-1"}, "name": "Shown name", "published": true});
        let mut missing = fields.clone();
        missing["supplier"]["component_id"] = json!("missing");
        assert_eq!(
            request(Method::POST, "/api/v1/pages/1/components", writer, missing).await["errors"][0]["code"],
            "not_found"
        );
        let first = request(Method::POST, "/api/v1/pages/1/components", writer, fields.clone()).await;
        let second = request(Method::POST, "/api/v1/pages/2/components", writer, fields.clone()).await;
        assert_eq!(first["supplier"], second["supplier"]);
        assert_eq!(
            phase.public.supplier_urls().await.unwrap(),
            [(1, vec![URL.to_owned()])].into()
        );
        let first_page = phase
            .public
            .resolve_page("pages.example.org", Some("first"))
            .await
            .unwrap();
        let second_page = phase
            .public
            .resolve_page("pages.example.org", Some("second"))
            .await
            .unwrap();
        suppliers.seed(URL, Some(reading(SOURCE, vec![service("Renamed service")])));
        for page in [&first_page, &second_page] {
            let summary = phase.public.summary(page, NOW).await.unwrap();
            let component = &summary.components[0];
            assert_eq!(component.name, "Shown name");
            assert_eq!(component.status, ComponentStatus::Operational);
            let supplier = component.supplier.as_ref().unwrap();
            assert_eq!(supplier.name, SOURCE);
            assert_eq!(supplier.read_at, Some(crate::clock::stamp(NOW)));
            assert!(phase.public.history(page, NOW).await.unwrap().components.is_empty());
            assert!(phase.public.response_times(page, NOW).await.is_err());
        }

        for reading in [Some(reading(SOURCE, vec![])), None] {
            suppliers.seed(URL, reading);
            let summary = phase.public.summary(&first_page, NOW).await.unwrap();
            assert_eq!(summary.status.indicator, crate::public_json::Indicator::Unknown);
            assert_eq!(summary.components[0].status, ComponentStatus::Unknown);
            let id = first["public_id"].as_str().unwrap();
            assert_eq!(
                phase.public.embed_state(&first_page, NOW, id).await.unwrap().status,
                ComponentStatus::Unknown
            );
        }
        let path = format!("/api/v1/pages/1/components/{}", first["id"]);
        assert_eq!(
            request(Method::PUT, &path, writer, fields.clone()).await["id"],
            first["id"]
        );

        for index in 1..=supplier_status::MAX_ADDRESSES_PER_ORGANIZATION {
            let url = format!("https://status-{index}.example.org/api/v2/summary.json");
            suppliers.seed(&url, Some(reading("Supplier", vec![service("Service")])));
            let mut fields = fields.clone();
            fields["supplier"]["url"] = json!(url);
            let answer = request(Method::POST, "/api/v1/pages/1/components", writer, fields).await;
            if index < supplier_status::MAX_ADDRESSES_PER_ORGANIZATION {
                assert!(answer["id"].is_i64());
            } else {
                assert_eq!(
                    answer["errors"],
                    json!([{"field": "quota", "code": "suppliers_reached"}])
                );
            }
        }
        // An address that the organisation already shows needs no more room.
        suppliers.seed(URL, Some(reading(SOURCE, vec![service("Service")])));
        assert!(request(Method::POST, "/api/v1/pages/2/components", writer, fields).await["id"].is_i64());
    }
}
