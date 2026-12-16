use super::projection::{document_key, public_id};
use super::{Clock, Manifest, PublicationGate, SnapshotReport, SnapshotStorage, MAX_AGE_SECONDS, MAX_MANIFEST_BYTES};
use crate::clock;
use axum::body::{Body, Bytes};
use axum::extract::{rejection::PathRejection, Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Extension, Router};
use http::{header, HeaderValue, StatusCode};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const GENERATED_AT: &str = "x-snapshot-generated-at";
const EXPIRES_AT: &str = "x-snapshot-expires-at";

pub enum OriginOutcome {
    NetworkFailure,
    Response(StatusCode),
}

impl OriginOutcome {
    /// A snapshot is an alternate read after an origin transport failure or 5xx.
    pub fn allows_snapshot(self) -> bool {
        match self {
            Self::NetworkFailure => true,
            Self::Response(status) => status.is_server_error(),
        }
    }
}

/// Insert this extension only after applying the public router's trusted authority policy.
#[derive(Clone)]
pub struct TrustedHost(String);

impl TrustedHost {
    pub fn new(host: impl Into<String>) -> Self {
        Self(host.into())
    }
}

/// A reader needs only the active publication gate and the private snapshot store.
pub struct SnapshotReader {
    gate: Arc<dyn PublicationGate>,
    pub(super) storage: Arc<dyn SnapshotStorage>,
    pub(super) clock: Clock,
    pub(super) report: Mutex<SnapshotReport>,
}

impl SnapshotReader {
    pub fn new(gate: Arc<dyn PublicationGate>, storage: Arc<dyn SnapshotStorage>, clock: Clock) -> Self {
        Self {
            gate,
            storage,
            clock,
            report: Mutex::default(),
        }
    }

    pub fn report(&self) -> SnapshotReport {
        self.report.lock().expect("snapshot report lock").clone()
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/p/{slug}/snapshot", any(missing))
            .route("/p/{slug}/snapshot/", any(missing))
            .route("/p/{slug}/snapshot/{*path}", get(snapshot).fallback(missing))
            .with_state(self)
    }

    async fn serve(&self, host: &TrustedHost, slug: &str, selection: Option<(Uuid, String)>) -> Response {
        if !public_id(slug) {
            return not_found();
        }
        match self.read(&host.0, slug, selection).await {
            Ok(Some(snapshot)) => snapshot.into_response(),
            Ok(None) => not_found(),
            Err(error) => {
                self.report.lock().expect("snapshot report lock").last_read_error = Some(error);
                tracing::warn!(error, "snapshot read failed");
                not_found()
            }
        }
    }

    async fn read(
        &self,
        host: &str,
        slug: &str,
        selection: Option<(Uuid, String)>,
    ) -> Result<Option<SnapshotResponse>, &'static str> {
        let Some(publication) = self
            .gate
            .resolve_page(host, slug)
            .await
            .map_err(|_| "snapshot publication gate unavailable")?
        else {
            return Ok(None);
        };
        let Some(bytes) = self
            .storage
            .manifest(&publication)
            .await
            .map_err(|_| "snapshot manifest read failed")?
        else {
            return Ok(None);
        };
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err("snapshot manifest exceeds size limit");
        }
        let stored: Manifest = serde_json::from_slice(&bytes).map_err(|_| "invalid snapshot manifest")?;
        if !stored.valid_for(&publication) {
            return Err("snapshot manifest publication mismatch");
        }
        if !stored.visible_at((self.clock)()) {
            return Ok(None);
        }
        let metadata = PublicManifest {
            generation: stored.generation,
            generated_at: clock::stamp(stored.generated_at),
            expires_at: clock::stamp(stored.generated_at + MAX_AGE_SECONDS),
        };
        let bytes = if let Some((generation, path)) = selection {
            if generation != stored.generation {
                return Ok(None);
            }
            let Some(document) = stored.documents.get(&path) else {
                return Ok(None);
            };
            let range = document.range().ok_or("invalid snapshot document range")?;
            let body = self
                .storage
                .generation_range(&publication, generation, range)
                .await
                .map_err(|_| "snapshot generation read failed")?
                .ok_or("snapshot generation missing")?;
            if !document.verifies(&body) {
                return Err("snapshot document digest mismatch");
            }
            body
        } else {
            serde_json::to_vec(&metadata)
                .map_err(|_| "cannot encode public snapshot manifest")?
                .into()
        };

        // Expiry and revocation also apply to bytes retrieved during a slow storage read.
        let current = self
            .gate
            .resolve_page(host, slug)
            .await
            .map_err(|_| "snapshot publication gate unavailable")?;
        if current.as_ref() != Some(&publication) || !stored.visible_at((self.clock)()) {
            return Ok(None);
        }
        Ok(Some(SnapshotResponse {
            bytes,
            metadata,
            unlisted: publication.unlisted(),
        }))
    }
}

async fn snapshot(
    State(reader): State<Arc<SnapshotReader>>,
    host: Option<Extension<TrustedHost>>,
    path: Result<Path<(String, String)>, PathRejection>,
    RawQuery(query): RawQuery,
) -> Response {
    let (Some(Extension(host)), Ok(Path((slug, path)))) = (host, path) else {
        return not_found();
    };
    if path == "manifest.json" && query.is_none() {
        return reader.serve(&host, &slug, None).await;
    }
    let Some((generation, path)) = path.split_once('/') else {
        return not_found();
    };
    let (Ok(generation), Some(document)) = (Uuid::parse_str(generation), document_key(path, query.as_deref())) else {
        return not_found();
    };
    reader.serve(&host, &slug, Some((generation, document))).await
}

#[derive(Serialize)]
struct PublicManifest {
    generation: Uuid,
    generated_at: String,
    expires_at: String,
}

struct SnapshotResponse {
    bytes: Bytes,
    metadata: PublicManifest,
    unlisted: bool,
}

impl IntoResponse for SnapshotResponse {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::from(self.bytes));
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("x-snapshot-generated-at, x-snapshot-expires-at, x-robots-tag"),
        );
        headers.insert(GENERATED_AT, utc_header(&self.metadata.generated_at));
        headers.insert(EXPIRES_AT, utc_header(&self.metadata.expires_at));
        if self.unlisted {
            headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
        }
        uncached(response)
    }
}

fn utc_header(stamp: &str) -> HeaderValue {
    HeaderValue::from_str(stamp).expect("UTC timestamp is a valid header value")
}

fn not_found() -> Response {
    uncached(StatusCode::NOT_FOUND.into_response())
}

async fn missing() -> Response {
    not_found()
}

fn uncached(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    response
}
