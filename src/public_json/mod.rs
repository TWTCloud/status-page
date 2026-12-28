//! Public read ports and wire types shared by JSON, feeds, badges and snapshots.

mod dto;
pub(crate) mod history;
mod http;
pub(crate) mod policy;

pub use dto::*;
pub use http::{error_response, representation, router, CachePolicy, IngressError, PublicIngress, PublicRequest};
pub(crate) use http::{method_not_allowed, page_error, request_host, router_with_html, secure_page};

use crate::error::Result;
use async_trait::async_trait;

/// Public metadata from a successful publication gate. The production capability
/// keeps its binding and internal scope private to the store.
pub trait PagePublication: Send + Sync {
    fn public_id(&self) -> &str;
    fn slug(&self) -> &str;
    fn canonical_url(&self) -> &str;
    fn publication_revision(&self) -> i64;
    fn is_unlisted(&self) -> bool;
}

/// The application uses an opaque store capability. A consumer's test double
/// can supply its own page type by implementing `PagePublication`.
#[async_trait]
pub trait PublicProjection: Send + Sync {
    type Page: PagePublication;

    /// Resolve a request authority and optional path slug. Each subsequent read
    /// rechecks the binding and publication revision before returning anything.
    async fn resolve_page(&self, host: &str, slug: Option<&str>) -> Result<Self::Page>;

    /// Projection times are Unix seconds UTC. Missing, foreign and revoked
    /// pages and resources all return `Error::NotFound`.
    async fn summary(&self, page: &Self::Page, now: i64) -> Result<Summary>;
    async fn history(&self, page: &Self::Page, now: i64) -> Result<History>;
    async fn response_times(&self, page: &Self::Page, now: i64) -> Result<ResponseTimes>;
    async fn incident_list(
        &self,
        page: &Self::Page,
        now: i64,
        month: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<IncidentList>;
    async fn incident_detail(&self, page: &Self::Page, now: i64, event_id: &str) -> Result<IncidentDetail>;
    async fn embed_state(&self, page: &Self::Page, now: i64, component_id: &str) -> Result<EmbedState>;

    /// Recent public timeline entries, newest first. At most 100 are returned.
    async fn published_updates(&self, page: &Self::Page, now: i64, limit: u16) -> Result<Vec<FeedUpdate>>;

    /// Read the skeleton's three documents from one database and clock snapshot.
    /// Serialize each field as its own response.
    async fn snapshot_documents(&self, page: &Self::Page, now: i64) -> Result<SnapshotDocuments>;
}
