use crate::clock::DAY;
use crate::crypto::Secret;
use crate::engine::stats::{Bucket, Stats};
use crate::error::{invalid, Error, Result};
use crate::monitor::wire::{HttpField, WireKind};
use crate::monitor::{timeout_limit, HttpSpec, Kind, Monitor, Timing};
use crate::store::OrgScope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum MonitorType {
    Http,
    Keyword,
    JsonQuery,
    Dns,
    Port,
    Ping,
    Push,
    Group,
}

impl MonitorType {
    pub(crate) const ALL: [Self; 8] = [
        Self::Http,
        Self::Keyword,
        Self::JsonQuery,
        Self::Dns,
        Self::Port,
        Self::Ping,
        Self::Push,
        Self::Group,
    ];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Keyword => "keyword",
            Self::JsonQuery => "json-query",
            Self::Dns => "dns",
            Self::Port => "port",
            Self::Ping => "ping",
            Self::Push => "push",
            Self::Group => "group",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.code() == text)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Health {
    Up,
    Down,
    Pending,
    Maintenance,
    Paused,
    Unknown,
}

impl Health {
    pub(crate) const ALL: [Self; 6] = [
        Self::Up,
        Self::Down,
        Self::Pending,
        Self::Maintenance,
        Self::Paused,
        Self::Unknown,
    ];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Pending => "pending",
            Self::Maintenance => "maintenance",
            Self::Paused => "paused",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn class(self) -> &'static str {
        match self {
            Self::Unknown => "paused",
            other => other.code(),
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.code() == text)
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Filters {
    pub search: String,
    pub status: String,
    pub kind: String,
    pub tag: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Period {
    Day,
    Week,
    Month,
    Year,
}

impl Period {
    pub(crate) const ALL: [Self; 4] = [Self::Day, Self::Week, Self::Month, Self::Year];
    pub(crate) const UPTIME: [Self; 3] = [Self::Day, Self::Month, Self::Year];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Year => "1y",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|period| period.code() == text)
    }

    pub(crate) fn bucket(self) -> Bucket {
        match self {
            Self::Day => Bucket::Minute,
            Self::Week | Self::Month => Bucket::Hour,
            Self::Year => Bucket::Day,
        }
    }

    pub(crate) fn seconds(self) -> i64 {
        match self {
            Self::Week => 7 * DAY,
            other => other.bucket().retention_seconds(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum SecretWrite {
    Plain(Secret),
    Keep(SecretSet),
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretSet {
    pub set: bool,
}

impl SecretWrite {
    pub(crate) fn keep() -> Self {
        Self::Keep(SecretSet { set: true })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonitorInput {
    pub name: String,
    pub description: Option<String>,
    pub active: Option<bool>,
    pub location_id: Option<i64>,
    pub kind: WireKind<SecretWrite>,
    pub interval: Option<u32>,
    pub retry_interval: Option<u32>,
    pub max_retries: Option<u8>,
    pub timeout: Option<u32>,
    pub resend_interval: Option<u32>,
    pub parent: Option<i64>,
    pub upside_down: Option<bool>,
    pub expiry_notification: Option<bool>,
    pub notifications: Option<Vec<i64>>,
    pub tags: Option<Vec<String>>,
    pub children: Option<Vec<i64>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloneInput {
    pub name: String,
}

impl MonitorInput {
    pub(crate) fn into_monitor(
        self,
        scope: OrgScope,
        previous: Option<&Monitor>,
        local: i64,
    ) -> Result<Monitor> {
        let kind = self
            .kind
            .map_http(|http| {
                let prior = previous
                    .and_then(|monitor| http_spec(&monitor.kind))
                    .filter(|prior| prior.url.origin() == http.url.origin());
                resolve_http(http, prior)
            })?
            .into();
        let base = previous.map_or_else(Timing::default, |monitor| monitor.timing);
        let interval = self.interval.unwrap_or(base.interval);
        let retry_interval = self.retry_interval.unwrap_or(if previous.is_some() {
            base.retry_interval
        } else {
            interval
        });
        Ok(Monitor {
            org_id: scope.org_id,
            id: previous.map_or(0, |monitor| monitor.id),
            name: self.name,
            description: self.description,
            active: self.active.unwrap_or_else(|| previous.is_none_or(|monitor| monitor.active)),
            location_id: self.location_id.or_else(|| previous.map(|monitor| monitor.location_id)).unwrap_or(local),
            kind,
            timing: Timing {
                interval,
                retry_interval,
                max_retries: self.max_retries.unwrap_or(base.max_retries),
                timeout: self.timeout.unwrap_or_else(|| base.timeout.min(timeout_limit(interval))),
                resend_interval: self.resend_interval.unwrap_or(base.resend_interval),
            },
            parent: self.parent,
            upside_down: self.upside_down.unwrap_or_else(|| previous.is_some_and(|monitor| monitor.upside_down)),
            expiry_notification: self
                .expiry_notification
                .unwrap_or_else(|| previous.is_some_and(|monitor| monitor.expiry_notification)),
            notifications: self.notifications.unwrap_or_else(|| {
                previous.map_or_else(Vec::new, |monitor| monitor.notifications.clone())
            }),
        })
    }
}

fn resolve_http(mut input: HttpSpec<SecretWrite>, previous: Option<&HttpSpec>) -> Result<HttpSpec> {
    if let Some(query) = input.url.query() {
        if input.query.is_some() {
            return Err(invalid("query"));
        }
        input.query = Some(SecretWrite::Plain(Secret::new(query)));
        input.url.set_query(None);
    }
    input.map_secrets(|field, input| match input {
        SecretWrite::Plain(secret) => Ok(secret),
        SecretWrite::Keep(marker) => previous
            .filter(|_| marker.set)
            .and_then(|spec| spec.secret(field))
            .cloned()
            .ok_or_else(|| {
                invalid(match field {
                    HttpField::Query => "query",
                    HttpField::Body => "body",
                    HttpField::Header(_) => "headers",
                    HttpField::Username | HttpField::Password => "basic_auth",
                })
            }),
    })
}

pub(crate) fn http_spec(kind: &Kind) -> Option<&HttpSpec> {
    match kind {
        Kind::Http(spec) | Kind::Keyword(spec, _) | Kind::JsonQuery(spec, _) => Some(spec),
        _ => None,
    }
}

pub(crate) fn clone_configuration(mut source: Monitor) -> Monitor {
    let http = match &mut source.kind {
        Kind::Http(spec) | Kind::Keyword(spec, _) | Kind::JsonQuery(spec, _) => Some(spec),
        _ => None,
    };
    if let Some(http) = http {
        http.query = None;
        http.headers.clear();
        http.body = None;
        http.basic_auth = None;
    }
    source.id = 0;
    source.active = false;
    source
}

pub(crate) fn configuration(monitor: Monitor, tags: Vec<String>, children: Vec<i64>) -> Value {
    let kind = WireKind::from(monitor.kind);
    json!({
        "id": monitor.id,
        "name": monitor.name,
        "description": monitor.description,
        "active": monitor.active,
        "location_id": monitor.location_id,
        "kind": kind,
        "interval": monitor.timing.interval,
        "retry_interval": monitor.timing.retry_interval,
        "max_retries": monitor.timing.max_retries,
        "timeout": monitor.timing.timeout,
        "resend_interval": monitor.timing.resend_interval,
        "parent": monitor.parent,
        "upside_down": monitor.upside_down,
        "expiry_notification": monitor.expiry_notification,
        "notifications": monitor.notifications,
        "tags": tags,
        "children": children,
    })
}

pub(crate) fn normalize_tags(tags: Vec<String>) -> Result<Vec<String>> {
    let mut tags: Vec<_> = tags.into_iter().map(|tag| tag.trim().to_owned()).collect();
    tags.sort_unstable();
    tags.dedup();
    if tags.len() > 32 || tags.iter().any(|tag| tag.is_empty() || tag.len() > 100 || tag.chars().any(char::is_control)) {
        return Err(invalid("tags"));
    }
    Ok(tags)
}

#[derive(Serialize)]
pub(crate) struct Point {
    pub timestamp: i64,
    pub up: i64,
    pub down: i64,
    pub maintenance: i64,
    pub uptime: Option<f64>,
    pub ping_avg: Option<f64>,
    pub ping_min: Option<u32>,
    pub ping_max: Option<u32>,
}

impl Point {
    pub(crate) fn from_stats(timestamp: i64, stats: Stats) -> Self {
        Self {
            timestamp,
            up: stats.up,
            down: stats.down,
            maintenance: stats.maintenance,
            uptime: stats.uptime(),
            ping_avg: stats.ping_avg,
            ping_min: stats.ping_min,
            ping_max: stats.ping_max,
        }
    }
}

pub(crate) fn parse_kind(code: &str) -> Result<MonitorType> {
    MonitorType::parse(code).ok_or_else(|| Error::Validation(vec![crate::monitor::FieldError::invalid("kind")]))
}
