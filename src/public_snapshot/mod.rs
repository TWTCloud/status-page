//! Frozen copies of the live public projection, addressed by publication revision.

mod projection;
mod read;
mod s3;
mod write;

pub use projection::{PageKey, Projection, PublicDocuments, Publication, PublicationGate, SnapshotProjection};
pub use read::{OriginOutcome, SnapshotReader, TrustedHost};
pub use s3::S3SnapshotStorage;
pub use write::SnapshotJob;

use crate::clock;
use crate::error::{Error, Result};
use async_trait::async_trait;
use aws_lc_rs::digest::{digest, SHA256};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use uuid::Uuid;

pub const MAX_AGE_SECONDS: i64 = clock::DAY;
const MAX_DOCUMENTS: usize = 2048;
const MAX_GENERATION_BYTES: usize = 8 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_TIMESTAMP: i64 = 253_402_300_799 - MAX_AGE_SECONDS; // Leave room for expiry in year 9999.
const REQUIRED_ROUTES: [&str; 3] = ["summary.json", "history.json", "incidents.json"];

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Private storage with atomic objects and read-after-write consistency. A publication is a
/// page ID and revision; stale writers may only affect that revision's objects.
#[async_trait]
pub trait SnapshotStorage: Send + Sync {
    async fn manifest(&self, publication: &Publication) -> Result<Option<Bytes>>;

    async fn generation_range(
        &self,
        publication: &Publication,
        generation: Uuid,
        range: Range<usize>,
    ) -> Result<Option<Bytes>>;

    /// Create an immutable object. Success means all bytes are available to subsequent readers.
    async fn stage_generation(&self, publication: &Publication, generation: Uuid, bytes: Bytes) -> Result<()>;

    /// Atomically replace one revision's manifest after the generation is fully staged.
    async fn commit_manifest(&self, publication: &Publication, bytes: Bytes) -> Result<()>;
}

/// UTC Unix timestamps and redacted diagnostics safe for service health.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SnapshotReport {
    pub last_success_at: Option<i64>,
    pub last_publish_failure_at: Option<i64>,
    pub last_publish_error: Option<&'static str>,
    pub last_read_error: Option<&'static str>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    page_id: String,
    revision: i64,
    generation: Uuid,
    generated_at: i64,
    documents: BTreeMap<String, DocumentRange>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentRange {
    offset: usize,
    length: usize,
    sha256: [u8; 32],
}

impl DocumentRange {
    fn range(&self) -> Option<Range<usize>> {
        let end = self.offset.checked_add(self.length)?;
        (self.length > 0 && end <= MAX_GENERATION_BYTES).then_some(self.offset..end)
    }

    fn verifies(&self, bytes: &[u8]) -> bool {
        bytes.len() == self.length && digest(&SHA256, bytes).as_ref() == self.sha256
    }
}

impl Manifest {
    fn build(publication: &Publication, documents: PublicDocuments, generated_at: i64) -> Result<(Self, Bytes)> {
        if !REQUIRED_ROUTES.iter().all(|path| documents.entries.contains_key(*path)) {
            return Err(Error::Code("snapshot projection is missing a required document"));
        }
        let mut bundle = Vec::with_capacity(documents.size);
        let mut index = BTreeMap::new();
        for (path, body) in documents.entries {
            let sha256 = digest(&SHA256, &body)
                .as_ref()
                .try_into()
                .expect("SHA256 has a 32-byte digest");
            index.insert(
                path,
                DocumentRange {
                    offset: bundle.len(),
                    length: body.len(),
                    sha256,
                },
            );
            bundle.extend_from_slice(&body);
        }
        Ok((
            Self {
                page_id: publication.page_id().to_owned(),
                revision: publication.revision(),
                generation: Uuid::new_v4(),
                generated_at,
                documents: index,
            },
            bundle.into(),
        ))
    }

    fn valid_for(&self, publication: &Publication) -> bool {
        self.page_id == publication.page_id()
            && self.revision == publication.revision()
            && (0..=MAX_TIMESTAMP).contains(&self.generated_at)
            && self.documents.len() <= MAX_DOCUMENTS
            && REQUIRED_ROUTES.iter().all(|path| self.documents.contains_key(*path))
    }

    fn visible_at(&self, now: i64) -> bool {
        self.generated_at <= now && now < self.generated_at + MAX_AGE_SECONDS
    }
}
