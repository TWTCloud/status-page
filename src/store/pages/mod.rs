//! Scoped page management and source rows for the public projection.

mod branding;
mod domains;
mod repo;
mod subscribers;

use super::OrgScope;
use crate::error::Result;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::Url;

pub use branding::{Branding, BrandingImage, BrandingKind};
pub use domains::{DomainProblem, PageDomain, DOMAINS_PER_PAGE, RELEASE_AFTER};
pub(crate) use domains::{Proof, ServedDomains};
pub use repo::PageRepo;
pub(crate) use repo::{decode_enum, is_asset_path, list_in};
pub(crate) use subscribers::{email_aad, email_enabled_in, subscription_enabled_in};
pub use subscribers::{Subscriber, SubscriberList, SubscriptionSettings, SubscriptionView};

/// Apply after the Phase 1 monitor schema.
pub const SCHEMA: &str = include_str!("../migrations/0005_status_pages.sql");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Draft,
    Published,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Public,
    Unlisted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    #[default]
    En,
    Fr,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarStyle {
    #[default]
    Solid,
    Rounded,
    Markers,
}

impl BarStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Rounded => "rounded",
            Self::Markers => "markers",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageLayout {
    #[default]
    Legend,
    List,
    Cards,
}

impl PageLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legend => "legend",
            Self::List => "list",
            Self::Cards => "cards",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Auto,
    Light,
    Dark,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    Operational,
    DegradedPerformance,
    PartialOutage,
    MajorOutage,
    UnderMaintenance,
    Unknown,
}

impl ComponentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operational => "operational",
            Self::DegradedPerformance => "degraded_performance",
            Self::PartialOutage => "partial_outage",
            Self::MajorOutage => "major_outage",
            Self::UnderMaintenance => "under_maintenance",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FooterLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageFields {
    pub slug: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub visibility: Visibility,
    #[serde(default)]
    pub locale: Locale,
    pub logo_url: Option<String>,
    pub favicon_url: Option<String>,
    pub accent_color: Option<String>,
    #[serde(default)]
    pub footer_links: Vec<FooterLink>,
    #[serde(default)]
    pub bar_style: BarStyle,
    #[serde(default)]
    pub layout: PageLayout,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default = "shown")]
    pub powered_by: bool,
    #[serde(default = "shown")]
    pub github_link: bool,
}

pub(crate) fn shown() -> bool {
    true
}

/// Management representation. Public serializers build their own DTOs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page {
    pub id: i64,
    pub public_id: String,
    pub lifecycle: Lifecycle,
    pub revision: i64,
    pub updated_at: i64,
    #[serde(skip)]
    pub branding: Branding,
    #[serde(flatten)]
    pub fields: PageFields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupFields {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub position: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageGroup {
    pub id: i64,
    pub public_id: String,
    pub updated_at: i64,
    #[serde(flatten)]
    pub fields: GroupFields,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentFields {
    pub monitor_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supplier: Option<SupplierSelection>,
    pub group_id: Option<i64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub position: u32,
    #[serde(default)]
    pub published: bool,
    pub latency_threshold_ms: Option<u32>,
    /// Omit when updating the same monitor to keep the current choice.
    pub public_response_times: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupplierSelection {
    pub url: String,
    pub component_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Component {
    pub id: i64,
    pub public_id: String,
    pub operator_override: Option<ComponentStatus>,
    pub updated_at: i64,
    #[serde(flatten)]
    pub fields: ComponentFields,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentOverride {
    pub component_id: i64,
    /// An explicit null clears the operator override.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub status: Option<ComponentStatus>,
    /// The private note beside a forced status. Every write replaces it: none means no note.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The path-based public address of a page, on the origin that serves public pages.
pub(crate) fn page_address(origin: &Url, slug: &str) -> Url {
    let mut url = origin.clone();
    url.set_path(&format!("/p/{slug}/"));
    url
}

/// Maximum length of a private operator reason in characters.
pub const OVERRIDE_REASON_MAX: usize = 240;

/// Browser administration reads. Never included in management or public DTOs.
pub struct AdminLayout {
    pub page: Page,
    pub groups: Vec<PageGroup>,
    pub components: Vec<Component>,
    pub sources: Vec<LayoutSource>,
    pub override_reasons: BTreeMap<i64, String>,
}

pub struct LayoutSource {
    pub id: i64,
    pub name: String,
    pub kind: String,
}

pub const STALE_LAYOUT: crate::error::Error = crate::error::Error::Code("page layout changed");

/// Internal input to P3-D. Only published components and their display groups occur here.
#[derive(Debug)]
pub struct PublishedLayout {
    pub page: Page,
    pub groups: Vec<PageGroup>,
    pub components: Vec<PublishedComponent>,
}

#[derive(Debug)]
pub struct PublishedComponent {
    pub component: Component,
    pub monitor_is_group: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditActor {
    Account(i64),
    Token(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageAuditEvent {
    pub action: &'static str,
    pub page_id: i64,
    pub subject_id: Option<i64>,
}

/// Phase 2's audit writer joins the page writer's transaction. Any failure rolls back the edit.
pub trait PageAudit: Send + Sync {
    fn record(&self, scope: &OrgScope, tx: &Transaction<'_>, actor: AuditActor, event: PageAuditEvent) -> Result<()>;
}
