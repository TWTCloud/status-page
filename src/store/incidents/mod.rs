//! Organisation-scoped incidents and announcements. Public reads require a
//! page already resolved by the public router and use its read transaction.

mod admin_queries;
mod automation;
mod maintenance;
mod observer;
mod plain_text;
mod projection;
mod repo;
mod report;

use crate::error::{Error, FieldError, Result};
use crate::store::OrgScope;
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub use admin_queries::{
    AdminPage, AdminPagination, AnnouncementFilter, AnnouncementSummary, IncidentPhase, IncidentSummary,
};
pub(crate) use automation::{notices, save_settings_in, settings_in, stop_following, IncidentNotice, NoticeState};
pub use automation::{
    Automation, AutomationSettings, AutomationView, ComponentRules, DefaultText, DefaultTexts, Hold, PageRule,
    ServiceRule,
};
pub use maintenance::{MaintenanceSource, MaintenanceStatus, MaintenanceTarget, PublishedMaintenance};
pub use observer::{BeatStatus, DraftObserver, ImportantBeat, ImportantBeatSource};
pub use plain_text::body as preview_text;
pub use repo::IncidentRepo;
pub use report::{IncidentReport, PublishReport, ReportAction, ReportFields, SaveReport};

/// Apply after the Phase 1 and page schemas.
pub const SCHEMA: &str = include_str!("../migrations/0006_incidents.sql");

pub const FORBIDDEN: Error = Error::Code("incident permission denied");
pub const KEY_CONFLICT: Error = Error::Code("incident idempotency key conflict");

#[derive(Clone, Debug)]
pub struct Actor {
    /// Stable Phase 2 audit subject. Never pass a cookie or token here.
    pub id: String,
    pub authority: Authority,
}

#[derive(Clone, Debug)]
pub enum Authority {
    Session { can_edit: bool, csrf_verified: bool },
    Bearer(Grant),
}

#[derive(Clone, Debug)]
pub enum Grant {
    Read,
    Write,
    Pages(Vec<i64>),
    Denied,
}

impl Authority {
    pub fn require_read(&self) -> Result<()> {
        match self {
            Self::Bearer(Grant::Denied) => Err(FORBIDDEN),
            _ => Ok(()),
        }
    }

    pub fn require_write(&self) -> Result<()> {
        match self {
            Self::Session {
                can_edit: true,
                csrf_verified: true,
            }
            | Self::Bearer(Grant::Write | Grant::Pages(_)) => Ok(()),
            _ => Err(FORBIDDEN),
        }
    }

    pub(crate) fn require_page(&self, page_id: i64) -> Result<()> {
        match self {
            Self::Bearer(Grant::Pages(pages)) if !pages.contains(&page_id) => Err(Error::NotFound),
            _ => self.require_read(),
        }
    }

    pub(crate) fn require_org_access(&self) -> Result<()> {
        match self {
            Self::Bearer(Grant::Pages(_)) => Err(FORBIDDEN),
            _ => self.require_read(),
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Session { .. } => "session",
            Self::Bearer(_) => "bearer",
        }
    }
}

pub struct Component {
    pub monitor_id: Option<i64>,
    pub public_id: String,
    pub published: bool,
}

pub trait PageCatalog: Send + Sync {
    /// Also checks that the organisation is active. A draft page returns false.
    fn published(&self, scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool>;

    /// Lookup uses the supplied transaction and the full organisation/page/component key.
    fn component(&self, scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<Component>;
}

pub struct AuditEvent<'a> {
    pub actor: Option<&'a str>,
    pub action: &'static str,
    pub resource_id: i64,
    pub time: i64,
}

pub trait AuditSink: Send + Sync {
    fn record(&self, scope: &OrgScope, tx: &Transaction<'_>, event: AuditEvent<'_>) -> Result<()>;
}

pub trait SnapshotSink: Send + Sync {
    /// Fence the previous public revision and durably mark the page for a refresh in this transaction.
    fn mark_dirty_in(&self, scope: &OrgScope, tx: &Transaction<'_>, page_id: i64) -> Result<i64>;

    /// Wake the refresh worker. It must build from committed data and coalesce obsolete revisions.
    fn refresh_after_commit(&self, scope: &OrgScope, page_id: i64, revision: i64);
}

#[derive(Clone)]
pub struct Ports {
    pub pages: Arc<dyn PageCatalog>,
    pub audit: Arc<dyn AuditSink>,
    pub snapshots: Arc<dyn SnapshotSink>,
    pub maintenance: Arc<dyn MaintenanceSource>,
}

macro_rules! sql_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),+
        }

        impl rusqlite::types::ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
                let value = match self { $(Self::$variant => $value),+ };
                Ok(rusqlite::types::ToSqlOutput::from(value))
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match value.as_str()? {
                    $($value => Ok(Self::$variant),)+
                    _ => Err(rusqlite::types::FromSqlError::InvalidType),
                }
            }
        }
    };
}

sql_enum!(Impact { None => "none", Minor => "minor", Major => "major", Critical => "critical" });
sql_enum!(IncidentStatus {
    Investigating => "investigating", Identified => "identified", Monitoring => "monitoring", Resolved => "resolved",
});
sql_enum!(AutomationKind { Outage => "outage", Slowdown => "slowdown" });
sql_enum!(AutomationMode { Off => "off", Manual => "manual", Delayed => "delayed", Immediate => "immediate" });
sql_enum!(ComponentState {
    Operational => "operational", DegradedPerformance => "degraded_performance", PartialOutage => "partial_outage",
    MajorOutage => "major_outage", UnderMaintenance => "under_maintenance", Unknown => "unknown",
});

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AffectedComponent {
    pub id: i64,
    pub override_state: Option<ComponentState>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateIncident {
    pub page_id: i64,
    pub name: Option<String>,
    pub impact: Option<Impact>,
    pub body_markdown: Option<String>,
    pub template_id: Option<i64>,
    #[serde(default)]
    pub components: Vec<AffectedComponent>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditIncident {
    pub name: Option<String>,
    pub impact: Option<Impact>,
    pub components: Option<Vec<AffectedComponent>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddUpdate {
    pub status: IncidentStatus,
    pub body_markdown: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateFields {
    pub name: String,
    pub title: String,
    pub impact: Impact,
    pub body_markdown: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnounceMaintenance {
    pub page_id: i64,
    pub occurrence: String,
    pub name: String,
    pub body_markdown: String,
    #[serde(default)]
    pub component_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_subscribers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder_hours: Option<u32>,
}

#[derive(Debug, Serialize)]
pub enum Command {
    Create(CreateIncident),
    Edit(i64, EditIncident),
    PostUpdate(i64, AddUpdate),
    Publish(i64),
    Resolve(i64, String),
    /// Stop the automation of an incident without changing anything else.
    TakeOver(i64),
    Report(i64, ReportAction),
    CreateTemplate(TemplateFields),
    EditTemplate(i64, TemplateFields),
    Announce(i64, AnnounceMaintenance),
    Withdraw(i64, i64),
}

#[derive(Debug, Serialize)]
pub struct Incident {
    pub id: i64,
    pub page_id: i64,
    pub public_id: String,
    pub name: String,
    pub impact: Impact,
    pub status: IncidentStatus,
    pub automatic: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub published_at: Option<i64>,
    pub resolved_at: Option<i64>,
    pub components: Vec<AffectedComponent>,
    /// Read for one incident, never for a list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation: Option<Automation>,
}

#[derive(Debug, Serialize)]
pub struct AdminUpdate {
    pub id: i64,
    pub public_id: String,
    pub status: IncidentStatus,
    pub body_markdown: String,
    pub display_at: i64,
    pub automatic: bool,
}

#[derive(Debug, Serialize)]
pub struct Template {
    pub id: i64,
    #[serde(flatten)]
    pub fields: TemplateFields,
}

#[derive(Debug, Serialize)]
pub struct Announcement {
    pub id: i64,
    pub page_id: i64,
    pub occurrence: String,
    pub public_id: String,
    pub name: String,
    pub body_markdown: String,
    pub component_ids: Vec<i64>,
    pub notify_subscribers: bool,
    pub reminder_hours: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Cursor {
    pub before: Option<i64>,
    pub limit: Option<u16>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum IncidentPhase {
    Active,
    Draft,
    Resolved,
}

#[derive(Debug, Serialize)]
pub struct PageOf<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<i64>,
}

impl Cursor {
    fn limit(self) -> u16 {
        self.limit.unwrap_or(50).clamp(1, 100)
    }

    fn finish<T>(self, mut items: Vec<T>, id: impl Fn(&T) -> i64) -> PageOf<T> {
        let next_cursor = if items.len() > usize::from(self.limit()) {
            items.pop();
            items.last().map(id)
        } else {
            None
        };
        PageOf { items, next_cursor }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub starts_at: i64,
    pub ends_at: i64,
}

#[derive(Debug)]
pub struct EventCursor<'a> {
    pub created_at: i64,
    pub public_id: &'a str,
}

pub enum IncidentQuery<'a> {
    Active,
    Resolved {
        window: Option<Window>,
        before: Option<EventCursor<'a>>,
    },
    /// Incident lifetime overlaps the interval. Use for component history.
    Overlapping(Window),
}

// The projection receives public data and formats timestamps with clock::stamp.
#[derive(Debug)]
pub struct PublishedIncident {
    pub public_id: String,
    pub name: String,
    pub impact: Impact,
    pub status: IncidentStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub resolved_at: Option<i64>,
    pub component_ids: Vec<String>,
    pub updates: Vec<PublishedUpdate>,
    pub report: Option<IncidentReport>,
}

#[derive(Debug)]
pub struct PublishedUpdate {
    pub public_id: String,
    pub status: IncidentStatus,
    pub body: String,
    pub display_at: i64,
    pub automatic: bool,
}

#[derive(Debug)]
pub struct IncidentOverride {
    pub incident_id: i64,
    pub component_id: i64,
    pub state: ComponentState,
}

fn invalid(field: &'static str) -> Error {
    Error::Validation(vec![FieldError { field, code: "invalid" }])
}

pub(crate) const MAX_NAME_BYTES: usize = 200;

fn validate_name(value: &str, field: &'static str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_NAME_BYTES || value.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(())
}
