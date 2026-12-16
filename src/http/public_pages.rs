use crate::clock;
use crate::error::{Error, Result};
use crate::public_extras::{self, port};
use crate::public_json::{self, error_response, representation, CachePolicy, PublicIngress, PublicProjection};
use crate::public_snapshot::{SnapshotReader, TrustedHost};
use crate::store::pages::{ComponentStatus, Locale};
use crate::store::public_status::{PublicStatusRepo, PublishedPage};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{rejection::PathRejection, Path, Request, State};
use axum::http::{header, request::Parts, HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

const HTML: &[u8] = include_bytes!("../../web/public-status/index.html");
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub(crate) fn router(repo: PublicStatusRepo, ingress: PublicIngress, snapshot: Option<Arc<SnapshotReader>>) -> Router {
    let state = Arc::new(repo.clone());
    let mut html = Router::new();
    for path in ["/", "/history", "/p/{slug}", "/p/{slug}/", "/p/{slug}/history"] {
        html = html.route(path, get(page).fallback(method_not_allowed));
    }
    let html = html
        .route("/public-status/{file}", get(asset).fallback(method_not_allowed))
        .with_state(state.clone());
    let mut derivatives = html.merge(public_extras::derivatives(state));
    if let Some(snapshot) = snapshot {
        derivatives = derivatives.merge(snapshot.router());
    }
    public_json::router_with_html(repo, ingress.clone(), Some(html_response))
        .merge(derivatives.route_layer(middleware::from_fn_with_state(ingress, admit)))
}

pub(super) fn snapshot_gateway(snapshot: Arc<SnapshotReader>, ingress: PublicIngress) -> Router {
    snapshot
        .router()
        .route_layer(middleware::from_fn_with_state(ingress, admit))
}

#[derive(Clone)]
struct Admitted {
    host: String,
    now: i64,
}

async fn admit(State(ingress): State<PublicIngress>, mut request: Request, next: Next) -> Response {
    let input = match ingress.admit(&request) {
        Ok(input) => Admitted {
            host: input.host.into(),
            now: input.now,
        },
        Err(error) => return error.into_response(),
    };
    request.extensions_mut().insert(TrustedHost::new(input.host.clone()));
    request.extensions_mut().insert(input);
    next.run(request).await
}

async fn page(
    State(repo): State<Arc<PublicStatusRepo>>,
    params: std::result::Result<Path<HashMap<String, String>>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(Path(params)) = params else {
        return error_response(Error::NotFound);
    };
    let Some(input) = request.extensions().get::<Admitted>() else {
        return error_response(Error::NotFound);
    };
    let page = match repo
        .resolve_page(&input.host, params.get("slug").map(String::as_str))
        .await
    {
        Ok(page) => page,
        Err(error) => return error_response(error),
    };
    if let Err(error) = repo.ensure_current(&page, input.now).await {
        return error_response(error);
    }
    html_response(&page, request.headers(), request.uri())
}

fn html_response(page: &PublishedPage, headers: &header::HeaderMap, uri: &Uri) -> Response {
    if let Some(location) = page
        .shell_location(uri)
        .and_then(|url| HeaderValue::from_str(&url).ok())
    {
        return shell_redirect(location);
    }
    let mut response = representation(
        page,
        headers,
        CachePolicy::Standard,
        "text/html; charset=utf-8",
        HTML.to_vec(),
    );
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn shell_redirect(location: HeaderValue) -> Response {
    let mut response = StatusCode::PERMANENT_REDIRECT.into_response();
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, location);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
    response
}

async fn asset(path: std::result::Result<Path<String>, PathRejection>) -> Response {
    let Ok(Path(file)) = path else {
        return error_response(Error::NotFound);
    };
    let (content_type, bytes): (&str, &[u8]) = match file.as_str() {
        "status.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../../web/public-status/status.css"),
        ),
        "status.js" => (
            "application/javascript",
            include_bytes!("../../web/public-status/status.js"),
        ),
        "i18n.js" => (
            "application/javascript",
            include_bytes!("../../web/public-status/i18n.js"),
        ),
        "source.js" => (
            "application/javascript",
            include_bytes!("../../web/public-status/source.js"),
        ),
        "widget.js" => (
            "application/javascript",
            include_bytes!("../../web/public-status/widget.js"),
        ),
        _ => return error_response(Error::NotFound),
    };
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CONTENT_LENGTH, bytes.len().into());
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=0, s-maxage=60"),
    );
    headers.insert("cdn-cache-control", HeaderValue::from_static("max-age=60"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

async fn method_not_allowed() -> Response {
    public_json::method_not_allowed()
}

pub struct ExtraPage {
    page: PublishedPage,
    now: i64,
}

#[async_trait]
impl port::Projection for PublicStatusRepo {
    type Page = ExtraPage;
    type Updates = Vec<port::PublishedUpdate>;

    async fn resolve_page(
        &self,
        request: &Parts,
        slug: Option<&str>,
    ) -> std::result::Result<Self::Page, port::ProjectionError> {
        let input = request
            .extensions
            .get::<Admitted>()
            .ok_or(port::ProjectionError::Unavailable)?;
        let page = PublicProjection::resolve_page(self, &input.host, slug)
            .await
            .map_err(projection_error)?;
        Ok(ExtraPage { page, now: input.now })
    }

    async fn embed_state(
        &self,
        page: &Self::Page,
        id: &str,
    ) -> std::result::Result<port::EmbedState, port::ProjectionError> {
        let state = PublicProjection::embed_state(self, &page.page, page.now, id)
            .await
            .map_err(projection_error)?;
        use public_json::ComponentStatus as Wire;
        let status = match state.status {
            Wire::Operational => ComponentStatus::Operational,
            Wire::DegradedPerformance => ComponentStatus::DegradedPerformance,
            Wire::PartialOutage => ComponentStatus::PartialOutage,
            Wire::MajorOutage => ComponentStatus::MajorOutage,
            Wire::UnderMaintenance => ComponentStatus::UnderMaintenance,
            Wire::Unknown => ComponentStatus::Unknown,
        };
        Ok(port::EmbedState {
            id: state.id,
            name: state.name,
            status,
            label: state.label,
            color: state.color,
            uptime_percent: state.uptime_percent,
            response_time_ms: state.response_time_ms,
            data_delayed: state.data_delayed,
        })
    }

    fn locale(&self, page: &Self::Page) -> Locale {
        page.page.locale()
    }

    async fn published_updates(
        &self,
        page: &Self::Page,
        limit: u16,
    ) -> std::result::Result<(port::FeedPage, Self::Updates), port::ProjectionError> {
        let (metadata, updates) = self
            .feed_slice(&page.page, page.now, limit)
            .await
            .map_err(projection_error)?;
        let updates = updates
            .into_iter()
            .map(|event| {
                Ok(port::PublishedUpdate {
                    event_id: event.event_id,
                    event_name: event.event_name,
                    body: event.update.body,
                    display_at: timestamp(&event.update.display_at)?,
                })
            })
            .collect::<Result<Vec<_>>>()
            .map_err(projection_error)?;
        Ok((
            port::FeedPage {
                url: Url::parse(&metadata.url).map_err(|_| port::ProjectionError::Unavailable)?,
                data_url: Url::parse(page.page.data_url()).map_err(|_| port::ProjectionError::Unavailable)?,
                name: metadata.name,
                description: metadata.description,
                locale: page.page.locale(),
                updated_at: timestamp(&metadata.updated_at).map_err(projection_error)?,
            },
            updates,
        ))
    }

    fn respond(
        &self,
        request: &Parts,
        page: Option<&Self::Page>,
        document: std::result::Result<port::Document, port::ProjectionError>,
    ) -> Response {
        match (page, document) {
            (Some(page), Ok(document)) => representation(
                &page.page,
                &request.headers,
                CachePolicy::Standard,
                document.content_type,
                document.bytes,
            ),
            (_, Err(port::ProjectionError::MethodNotAllowed)) => public_json::method_not_allowed(),
            (_, Err(port::ProjectionError::NotFound)) => error_response(Error::NotFound),
            _ => error_response(Error::Code("public status unavailable")),
        }
    }
}

fn projection_error(error: Error) -> port::ProjectionError {
    match error {
        Error::NotFound => port::ProjectionError::NotFound,
        _ => port::ProjectionError::Unavailable,
    }
}

fn timestamp(value: &str) -> Result<i64> {
    clock::parse_stamp(value).ok_or(Error::Code("invalid public timestamp"))
}
