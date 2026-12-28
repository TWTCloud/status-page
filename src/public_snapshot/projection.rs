use super::{MAX_DOCUMENTS, MAX_GENERATION_BYTES};
use crate::error::{Error, Result};
use crate::store::OrgScope;
use async_trait::async_trait;
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A scoped internal key for scheduling. Neither ID is written to snapshot storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageKey {
    pub scope: OrgScope,
    pub page_id: i64,
}

/// The public page identity and revision attested by the publication gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    page_id: String,
    revision: i64,
    unlisted: bool,
    storage_epoch: Option<String>,
}

impl Publication {
    pub fn new(page_id: &str, revision: i64, unlisted: bool) -> Result<Self> {
        if !public_id(page_id) || revision < 0 {
            return Err(Error::Code("invalid snapshot publication"));
        }
        Ok(Self {
            page_id: page_id.to_owned(),
            revision,
            unlisted,
            storage_epoch: None,
        })
    }

    pub(crate) fn with_storage_epoch(mut self, epoch: &str) -> Result<Self> {
        if !public_id(epoch) {
            return Err(Error::Code("invalid snapshot storage epoch"));
        }
        self.storage_epoch = Some(epoch.to_owned());
        Ok(self)
    }

    pub fn storage_epoch(&self) -> Option<&str> {
        self.storage_epoch.as_deref()
    }

    pub fn page_id(&self) -> &str {
        &self.page_id
    }

    pub fn revision(&self) -> i64 {
        self.revision
    }

    pub fn unlisted(&self) -> bool {
        self.unlisted
    }
}

#[async_trait]
pub trait PublicationGate: Send + Sync {
    /// Resolve a trusted authority and slug against the active binding on every call.
    /// The revision must fence all older publications, including across reactivation.
    async fn resolve_page(&self, host: &str, slug: &str) -> Result<Option<Publication>>;
}

#[async_trait]
pub trait SnapshotProjection: PublicationGate {
    /// Active public and unlisted pages, including pages due for a refresh after a restart.
    async fn published_pages(&self) -> Result<Vec<PageKey>>;

    /// Resolve membership and the revision and serialize every document in one committed read
    /// transaction. Use the same allow-listed serializers as the live routes.
    async fn capture(&self, key: PageKey, generated_at: i64) -> Result<Option<Projection>>;
}

pub struct Projection {
    pub publication: Publication,
    pub documents: PublicDocuments,
}

/// A bounded set of serialized P3-D payloads, with route names relative to the page.
/// Abort capture on insertion failure.
#[derive(Default)]
pub struct PublicDocuments {
    pub(super) entries: BTreeMap<String, Bytes>,
    pub(super) size: usize,
}

impl PublicDocuments {
    /// Insert the exact public response body. Archive queries may include a month and cursor.
    pub fn insert(&mut self, route: &str, body: Bytes) -> Result<()> {
        let (path, query) = route
            .split_once('?')
            .map_or((route, None), |(path, query)| (path, Some(query)));
        let name = document_key(path, query).ok_or(Error::Code("invalid public snapshot document route"))?;
        if self.entries.contains_key(&name) || body.is_empty() {
            return Err(Error::Code("duplicate or empty public snapshot document"));
        }
        if self.entries.len() >= MAX_DOCUMENTS || body.len() > MAX_GENERATION_BYTES - self.size {
            return Err(Error::Code("snapshot generation exceeds size limit"));
        }
        self.size += body.len();
        self.entries.insert(name, body);
        Ok(())
    }
}

pub(super) fn public_id(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && value.as_bytes()[0] != b'-'
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    month: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
}

fn valid_month(month: &str) -> bool {
    month.split_once('-').is_some_and(|(year, month)| {
        year.len() == 4
            && year.bytes().all(|b| b.is_ascii_digit())
            && month.len() == 2
            && ("01"..="12").contains(&month)
            && month.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(super) fn document_key(path: &str, query: Option<&str>) -> Option<String> {
    if path == "incidents.json" {
        let Some(query) = query.filter(|query| !query.is_empty()) else {
            return Some(path.to_owned());
        };
        if query.len() > 2048 {
            return None;
        }
        let archive: ArchiveQuery = serde_urlencoded::from_str(query).ok()?;
        if archive.month.as_deref().is_some_and(|month| !valid_month(month))
            || archive
                .cursor
                .as_deref()
                .is_some_and(|cursor| cursor.is_empty() || cursor.len() > 512 || cursor.chars().any(char::is_control))
        {
            return None;
        }
        let canonical = serde_urlencoded::to_string(archive).ok()?;
        return if canonical.is_empty() {
            Some(path.to_owned())
        } else {
            Some(format!("{path}?{canonical}"))
        };
    }

    if query.is_some() {
        return None;
    }
    let nested_id = path
        .strip_prefix("incidents/")
        .or_else(|| path.strip_prefix("components/"))
        .and_then(|path| path.strip_suffix(".json"));
    (matches!(path, "summary.json" | "history.json" | "response-times.json") || nested_id.is_some_and(public_id))
        .then(|| path.to_owned())
}
