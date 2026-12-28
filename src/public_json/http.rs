use super::{PagePublication, PublicProjection};
use crate::clock;
use crate::error::{Error, Result};
use crate::page_files::{CSP, NOT_FOUND};
use aws_lc_rs::digest::{Context, SHA256};
use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

const CDN_CACHE_CONTROL: &str = "cdn-cache-control";
const MAX_CLIENTS: usize = 16_384;
const MAX_PROXY_HOPS: usize = 32;

#[derive(Clone, Copy)]
pub enum CachePolicy {
    Standard,
    History,
}

#[derive(Clone)]
pub struct PublicIngress {
    trusted_proxies: Arc<[IpNet]>,
    requests_per_minute: NonZeroU16,
    limits: Arc<Mutex<ClientLimits>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Default)]
struct ClientLimits {
    minute: i64,
    counts: HashMap<IpAddr, u16>,
}

pub struct PublicRequest<'a> {
    pub host: &'a str,
    pub client: IpAddr,
    pub now: i64,
}

#[derive(Debug)]
pub enum IngressError {
    MissingPeer,
    InvalidHost,
    RateLimited { retry_after: i64 },
}

impl IntoResponse for IngressError {
    fn into_response(self) -> Response {
        match self {
            Self::MissingPeer => problem(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            Self::InvalidHost => error_response(Error::NotFound),
            Self::RateLimited { retry_after } => {
                let mut response = problem(StatusCode::TOO_MANY_REQUESTS, "rate limited");
                response.headers_mut().insert(header::RETRY_AFTER, retry_after.into());
                response
            }
        }
    }
}

impl PublicIngress {
    /// Share clones across the public JSON and derivative routers for one quota.
    /// The listener must supply `ConnectInfo<SocketAddr>`.
    pub fn new(trusted_proxies: Vec<IpNet>, requests_per_minute: NonZeroU16) -> Self {
        Self {
            trusted_proxies: trusted_proxies.into(),
            requests_per_minute,
            limits: Arc::default(),
            now: Arc::new(clock::now),
        }
    }

    pub fn with_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.now = Arc::new(now);
        self
    }

    pub fn admit<'a>(&self, request: &'a Request) -> std::result::Result<PublicRequest<'a>, IngressError> {
        let ConnectInfo(peer) = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .ok_or(IngressError::MissingPeer)?;
        let now = (self.now)();
        let client = self.client_address(peer.ip().to_canonical(), request.headers());
        self.consume(client, now)?;

        let host = request_host(request)?;
        Ok(PublicRequest { host, client, now })
    }

    fn client_address(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let trusted = |ip: &IpAddr| self.trusted_proxies.iter().any(|net| net.contains(ip));
        if !trusted(&peer) {
            return peer;
        }
        // A trusted proxy appends its peer. Walk back to the first address that
        // cannot vouch for the values to its left.
        let mut hops = 0;
        for value in headers.get_all("x-forwarded-for").iter().rev() {
            let Ok(value) = value.to_str() else { return peer };
            for hop in value.rsplit(',') {
                let Ok(ip) = hop.trim().parse::<IpAddr>() else {
                    return peer;
                };
                hops += 1;
                if hops > MAX_PROXY_HOPS {
                    return peer;
                }
                let ip = ip.to_canonical();
                if !trusted(&ip) {
                    return ip;
                }
            }
        }
        peer
    }

    fn consume(&self, client: IpAddr, now: i64) -> std::result::Result<(), IngressError> {
        let mut limits = self.limits.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let minute = now.div_euclid(60);
        if limits.minute != minute {
            limits.minute = minute;
            limits.counts.clear();
        }
        let full = limits.counts.len() >= MAX_CLIENTS;
        let denied = IngressError::RateLimited {
            retry_after: 60 - now.rem_euclid(60),
        };
        let count = match limits.counts.entry(client) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) if !full => entry.insert(0),
            _ => return Err(denied),
        };
        if *count >= self.requests_per_minute.get() {
            return Err(denied);
        }
        *count += 1;
        Ok(())
    }
}

/// The one authority a request names. Two different ones are refused.
pub(crate) fn request_host(request: &Request) -> std::result::Result<&str, IngressError> {
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let from_header = hosts
        .next()
        .map(|value| value.to_str())
        .transpose()
        .map_err(|_| IngressError::InvalidHost)?;
    let from_uri = request.uri().authority().map(|authority| authority.as_str());
    if hosts.next().is_some()
        || matches!((from_header, from_uri), (Some(header), Some(uri)) if !header.eq_ignore_ascii_case(uri))
    {
        return Err(IngressError::InvalidHost);
    }
    from_header.or(from_uri).ok_or(IngressError::InvalidHost)
}

type HtmlDetail<P> = fn(&P, &HeaderMap, &Uri) -> Response;

struct JsonRouter<P: PublicProjection> {
    projection: P,
    ingress: PublicIngress,
    html_detail: Option<HtmlDetail<P::Page>>,
}

/// Mount at the root alongside the other public routers. Path and bound-host
/// routes pass through the same gate and response policy.
pub fn router<P: PublicProjection + 'static>(projection: P, ingress: PublicIngress) -> Router {
    router_with_html(projection, ingress, None)
}

pub(crate) fn router_with_html<P: PublicProjection + 'static>(
    projection: P,
    ingress: PublicIngress,
    html_detail: Option<HtmlDetail<P::Page>>,
) -> Router {
    let mut router = Router::new();
    for path in [
        "/summary.json",
        "/history.json",
        "/response-times.json",
        "/incidents.json",
        "/incidents/{event}",
        "/components/{component}",
        "/p/{slug}/summary.json",
        "/p/{slug}/history.json",
        "/p/{slug}/response-times.json",
        "/p/{slug}/incidents.json",
        "/p/{slug}/incidents/{event}",
        "/p/{slug}/components/{component}",
    ] {
        router = router.route(path, get(project::<P>));
    }
    router
        .method_not_allowed_fallback(|| async { method_not_allowed() })
        .with_state(Arc::new(JsonRouter {
            projection,
            ingress,
            html_detail,
        }))
}

#[derive(Deserialize)]
struct ArchiveQuery {
    month: Option<String>,
    cursor: Option<String>,
}

async fn project<P: PublicProjection>(
    State(state): State<Arc<JsonRouter<P>>>,
    path: std::result::Result<Path<HashMap<String, String>>, PathRejection>,
    request: Request,
) -> Response {
    let input = match state.ingress.admit(&request) {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    let Ok(Path(params)) = path else {
        return error_response(Error::NotFound);
    };
    let shows_page = state.html_detail.is_some() && params.get("event").is_some_and(|event| !event.ends_with(".json"));
    let failure = if shows_page { page_error } else { error_response };
    let page = match state
        .projection
        .resolve_page(input.host, params.get("slug").map(String::as_str))
        .await
    {
        Ok(page) => page,
        Err(error) => return failure(error),
    };
    let headers = request.headers();
    let now = input.now;
    if let Some(component) = params.get("component") {
        let Some(id) = component.strip_suffix(".json") else {
            return error_response(Error::NotFound);
        };
        return json(
            state.projection.embed_state(&page, now, id).await,
            &page,
            headers,
            CachePolicy::Standard,
        );
    }
    if let Some(event) = params.get("event") {
        let Some(id) = event.strip_suffix(".json") else {
            let Some(html_detail) = state.html_detail else {
                return error_response(Error::NotFound);
            };
            return match state.projection.incident_detail(&page, now, event).await {
                Ok(_) => html_detail(&page, headers, request.uri()),
                Err(error) => failure(error),
            };
        };
        return json(
            state.projection.incident_detail(&page, now, id).await,
            &page,
            headers,
            CachePolicy::Standard,
        );
    }
    match request.uri().path().rsplit('/').next() {
        Some("summary.json") => json(
            state.projection.summary(&page, now).await,
            &page,
            headers,
            CachePolicy::Standard,
        ),
        Some("history.json") => json(
            state.projection.history(&page, now).await,
            &page,
            headers,
            CachePolicy::History,
        ),
        Some("response-times.json") if request.uri().query().is_none() => json(
            state.projection.response_times(&page, now).await,
            &page,
            headers,
            CachePolicy::Standard,
        ),
        Some("incidents.json") => {
            let Ok(query) = serde_urlencoded::from_str::<ArchiveQuery>(request.uri().query().unwrap_or_default())
            else {
                return problem(StatusCode::BAD_REQUEST, "invalid query");
            };
            json(
                state
                    .projection
                    .incident_list(&page, now, query.month.as_deref(), query.cursor.as_deref())
                    .await,
                &page,
                headers,
                CachePolicy::Standard,
            )
        }
        _ => error_response(Error::NotFound),
    }
}

fn json(
    value: Result<impl Serialize>,
    page: &impl PagePublication,
    headers: &HeaderMap,
    policy: CachePolicy,
) -> Response {
    match value.and_then(|payload| serde_json::to_vec(&payload).map_err(|_| Error::Code("cannot encode public JSON"))) {
        Ok(bytes) => representation(page, headers, policy, "application/json", bytes),
        Err(error) => error_response(error),
    }
}

/// Apply public cache headers and a validator to a freshly authorized resource.
/// The caller must complete its scoped projection before calling this function.
/// A shared cache must enforce the current binding and revision on hits as well.
pub fn representation(
    page: &impl PagePublication,
    request_headers: &HeaderMap,
    policy: CachePolicy,
    content_type: &'static str,
    bytes: Vec<u8>,
) -> Response {
    let mut hash = Context::new(&SHA256);
    for field in [
        page.public_id().as_bytes(),
        page.canonical_url().as_bytes(),
        content_type.as_bytes(),
    ] {
        hash.update(&(field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hash.update(&page.publication_revision().to_be_bytes());
    hash.update(&bytes);
    let tag = format!("\"{}\"", URL_SAFE_NO_PAD.encode(hash.finish().as_ref()));
    let matches = request_headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(str::trim))
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == tag);

    let mut response = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let length = bytes.len();
        let mut response = Response::new(Body::from(bytes));
        response.headers_mut().insert(header::CONTENT_LENGTH, length.into());
        response
    };
    let headers = response.headers_mut();
    let (cache, cdn) = match policy {
        CachePolicy::Standard => ("public, max-age=0, s-maxage=60", "max-age=60"),
        CachePolicy::History => ("public, max-age=0, s-maxage=300", "max-age=300"),
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(CDN_CACHE_CONTROL, HeaderValue::from_static(cdn));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    // A page hosted on another origin reads the indexing policy from its data.
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("x-robots-tag"),
    );
    headers.insert(header::ETAG, HeaderValue::from_str(&tag).expect("base64 entity tag"));
    if page.is_unlisted() {
        headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    }
    response
}

pub fn error_response(error: Error) -> Response {
    match error {
        Error::NotFound => problem(StatusCode::NOT_FOUND, "not found"),
        Error::Validation(_) => problem(StatusCode::BAD_REQUEST, "invalid query"),
        Error::Code(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
}

/// Page routes give people the same page for a missing and an unpublished
/// address. Other failures keep the JSON response.
pub(crate) fn page_error(error: Error) -> Response {
    let mut response = error_response(error);
    if response.status() == StatusCode::NOT_FOUND {
        *response.body_mut() = Body::from(NOT_FOUND);
        let headers = response.headers_mut();
        headers.remove(header::CONTENT_LENGTH);
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        secure_page(headers);
    }
    response
}

pub(crate) fn secure_page(headers: &mut HeaderMap) {
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

pub(crate) fn method_not_allowed() -> Response {
    problem(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

fn problem(status: StatusCode, error: &'static str) -> Response {
    let mut response = (status, axum::Json(serde_json::json!({ "error": error }))).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(CDN_CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    response
}
