//! Adapter boundary for the public JSON projection and HTTP response policy.

use crate::store::pages::{ComponentStatus, Locale};
use async_trait::async_trait;
use axum::http::request::Parts;
use axum::response::Response;
use serde::Serialize;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionError {
    NotFound,
    Unavailable,
    MethodNotAllowed,
}

/// Wire representation of the small state document, including null metrics.
#[derive(Debug, Clone, Serialize)]
pub struct EmbedState {
    pub id: String,
    pub name: String,
    pub status: ComponentStatus,
    pub label: String,
    pub color: String,
    pub uptime_percent: Option<f64>,
    pub response_time_ms: Option<u32>,
    pub data_delayed: bool,
}

#[derive(Debug, Clone)]
pub struct FeedPage {
    /// Canonical public page URL from the binding configuration, shared across aliases.
    pub url: Url,
    /// The page's URL on the origin that serves its feeds. It differs from
    /// `url` when the page files are hosted on another origin.
    pub data_url: Url,
    pub name: String,
    pub description: String,
    pub locale: Locale,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct PublishedUpdate {
    /// Public event ID, unique within the page across incidents and maintenance.
    pub event_id: String,
    pub event_name: String,
    /// Public plain text from the projected update.
    pub body: String,
    /// UTC Unix seconds.
    pub display_at: i64,
    pub automatic: bool,
}

pub struct Document {
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
}

#[async_trait]
pub trait Projection: Send + Sync + 'static {
    /// Opaque P3-D capability including the publication revision.
    type Page: Send + Sync;
    type Updates: IntoIterator<Item = PublishedUpdate> + Send;

    /// Use the same trusted host/path resolution as summary. A missing slug
    /// selects the dedicated-host route.
    async fn resolve_page(&self, request: &Parts, slug: Option<&str>) -> Result<Self::Page, ProjectionError>;

    /// Read a member of this page at the authorized revision. The projection
    /// supplies the localized label and color and leaves group metrics null.
    async fn embed_state(&self, page: &Self::Page, id: &str) -> Result<EmbedState, ProjectionError>;

    /// Locale from the same authorized page revision, used for badge metrics.
    fn locale(&self, page: &Self::Page) -> Locale;

    /// Read metadata and at most `limit` published incident and maintenance
    /// updates together at the authorized revision. Order by descending
    /// display time with a deterministic tie break.
    async fn published_updates(
        &self,
        page: &Self::Page,
        limit: u16,
    ) -> Result<(FeedPage, Self::Updates), ProjectionError>;

    /// Apply summary's response policy (cache directives, CORS, validators,
    /// unlisted robots and uniform errors) for the derivative. The handler
    /// supplies a page only for successful, freshly authorized projections.
    fn respond(
        &self,
        request: &Parts,
        page: Option<&Self::Page>,
        document: Result<Document, ProjectionError>,
    ) -> Response;
}
