use crate::store::pages::{shown, BarStyle, PageLayout, Theme};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct ResponseTimes {
    pub page_id: String,
    pub hourly_start: i64,
    pub daily_start: i64,
    pub components: BTreeMap<String, ResponseTimeSeries>,
}

#[derive(Debug, Serialize)]
pub struct ResponseTimeSeries {
    pub hourly: Vec<Option<u32>>,
    pub daily: Vec<Option<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    En,
    Fr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    Operational,
    DegradedPerformance,
    PartialOutage,
    MajorOutage,
    UnderMaintenance,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Indicator {
    None,
    Unknown,
    Maintenance,
    Minor,
    Major,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    None,
    Minor,
    Major,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
    Scheduled,
    InProgress,
    Verifying,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub id: String,
    pub name: String,
    pub url: String,
    pub description: String,
    pub updated_at: String,
    pub time_zone: String,
    pub locale: Locale,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer_links: Option<Vec<FooterLink>>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub bar_style: BarStyle,
    #[serde(default, skip_serializing_if = "is_default")]
    pub layout: PageLayout,
    #[serde(default, skip_serializing_if = "is_default")]
    pub theme: Theme,
    #[serde(default = "shown", skip_serializing_if = "Clone::clone")]
    pub powered_by: bool,
    #[serde(default = "shown", skip_serializing_if = "Clone::clone")]
    pub github_link: bool,
    /// The page has a form to follow its incidents by email.
    #[serde(default, skip_serializing_if = "is_default")]
    pub email_subscriptions: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub browser_subscriptions: bool,
    /// Whether `response-times.json` exists for this page.
    #[serde(default, skip_serializing_if = "is_default")]
    pub response_times: bool,
}

/// Default pages keep the documents they had before these settings existed.
fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FooterLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverallStatus {
    pub indicator: Indicator,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: ComponentStatus,
    pub group: bool,
    pub group_id: Option<String>,
    pub position: u32,
    pub updated_at: String,
    pub data_delayed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplier: Option<SupplierSource>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SupplierSource {
    pub name: String,
    pub read_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AffectedComponent {
    pub id: String,
    pub name: String,
    pub status: ComponentStatus,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventUpdate {
    pub id: String,
    pub body: String,
    pub status: EventStatus,
    pub display_at: String,
    /// Published by the monitoring itself, without a person.
    #[serde(default, skip_serializing_if = "is_default")]
    pub automatic: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IncidentReport {
    pub what_happened: String,
    pub impact: String,
    pub cause: String,
    pub follow_up: String,
    pub duration_seconds: i64,
    pub published_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub name: String,
    pub status: EventStatus,
    pub impact: Impact,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_until: Option<String>,
    pub components: Vec<AffectedComponent>,
    pub incident_updates: Vec<EventUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<IncidentReport>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub page: Page,
    pub status: OverallStatus,
    pub components: Vec<Component>,
    pub incidents: Vec<Event>,
    pub scheduled_maintenances: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEvent {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryDay {
    pub date: String,
    pub status: ComponentStatus,
    pub uptime_percent: Option<f64>,
    pub downtime_minutes: Option<u16>,
    pub incidents: Vec<HistoryEvent>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySeries {
    pub id: String,
    pub uptime_percent: Option<f64>,
    pub days: Vec<HistoryDay>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    pub page: Page,
    pub components: Vec<HistorySeries>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IncidentList {
    pub page: Page,
    pub incidents: Vec<Event>,
    pub scheduled_maintenances: Vec<Event>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IncidentDetail {
    pub page: Page,
    pub incident: Event,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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

#[derive(Debug, Clone, PartialEq)]
pub struct FeedUpdate {
    pub event_id: String,
    pub event_name: String,
    pub update: EventUpdate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotDocuments {
    pub summary: Summary,
    pub history: History,
    pub incident_list: IncidentList,
}
