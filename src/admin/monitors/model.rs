use crate::clock::DAY;
use crate::crypto::Secret;
use crate::engine::stats::{Bucket, Stats};
use crate::error::{invalid, Context, Error, Result};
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
    #[serde(rename = "snmp")]
    Snmp,
    #[serde(rename = "mysql")]
    Mysql,
    #[serde(rename = "postgres")]
    Postgres,
    #[serde(rename = "sqlserver")]
    SqlServer,
    #[serde(rename = "mongodb")]
    Mongodb,
    #[serde(rename = "redis")]
    Redis,
    #[serde(rename = "smtp")]
    Smtp,
    #[serde(rename = "grpc-keyword")]
    GrpcKeyword,
    #[serde(rename = "mqtt")]
    Mqtt,
    #[serde(rename = "rabbitmq")]
    RabbitMq,
    #[serde(rename = "kafka-producer")]
    KafkaProducer,
    #[serde(rename = "radius")]
    Radius,
    #[serde(rename = "sip-options")]
    SipOptions,
    #[serde(rename = "websocket-upgrade")]
    WebSocketUpgrade,
    #[serde(rename = "docker")]
    Docker,
    #[serde(rename = "game-server")]
    GameServer,
    #[serde(rename = "tailscale-ping")]
    TailscalePing,
    #[serde(rename = "globalping")]
    Globalping,
}

impl MonitorType {
    pub(crate) const ALL: [Self; 26] = [
        Self::Http,
        Self::Keyword,
        Self::JsonQuery,
        Self::Dns,
        Self::Port,
        Self::Ping,
        Self::Push,
        Self::Group,
        Self::Snmp,
        Self::Mysql,
        Self::Postgres,
        Self::SqlServer,
        Self::Mongodb,
        Self::Redis,
        Self::Smtp,
        Self::GrpcKeyword,
        Self::Mqtt,
        Self::RabbitMq,
        Self::KafkaProducer,
        Self::Radius,
        Self::SipOptions,
        Self::WebSocketUpgrade,
        Self::Docker,
        Self::GameServer,
        Self::TailscalePing,
        Self::Globalping,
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
            Self::Snmp => "snmp",
            Self::Mysql => "mysql",
            Self::Postgres => "postgres",
            Self::SqlServer => "sqlserver",
            Self::Mongodb => "mongodb",
            Self::Redis => "redis",
            Self::Smtp => "smtp",
            Self::GrpcKeyword => "grpc-keyword",
            Self::Mqtt => "mqtt",
            Self::RabbitMq => "rabbitmq",
            Self::KafkaProducer => "kafka-producer",
            Self::Radius => "radius",
            Self::SipOptions => "sip-options",
            Self::WebSocketUpgrade => "websocket-upgrade",
            Self::Docker => "docker",
            Self::GameServer => "game-server",
            Self::TailscalePing => "tailscale-ping",
            Self::Globalping => "globalping",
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
        mut self,
        scope: OrgScope,
        previous: Option<&Monitor>,
        local: i64,
    ) -> Result<Monitor> {
        self.kind.split_websocket_query(|query| SecretWrite::Plain(Secret::new(query)))?;
        let location_id = self.location_id.or_else(|| previous.map(|monitor| monitor.location_id)).unwrap_or(local);
        // Saved credentials belong to the location they were entered for.
        let prior_kind = previous
            .filter(|monitor| location_id == local || location_id == monitor.location_id)
            .map(|monitor| &monitor.kind);
        let prior_phase5 = prior_kind.filter(|kind| self.kind.is_same_phase5_target(kind));
        let kind = self.kind.map_secrets(
            |http| resolve_http(http, prior_kind.and_then(http_spec)),
            |field, input| input.resolve(prior_phase5.and_then(|kind| kind.phase5_secret(field)), field),
        )?.into();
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
            location_id,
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
    let route_matches = previous.is_some_and(|prior| input.same_route(prior) && same_host_header(&input, prior));
    let proxy_matches = previous.is_some_and(|prior| input.same_proxy(prior));
    input.map_secrets(|field, input| {
        let prior = previous.filter(|_| if field.is_proxy() { proxy_matches } else { route_matches });
        input.resolve(prior.and_then(|spec| spec.secret(field)), field.name())
    })
}

/// A shared front end picks the site by this header, whatever the address says.
fn same_host_header(input: &HttpSpec<SecretWrite>, prior: &HttpSpec) -> bool {
    let next = input.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("host")).map(|(_, value)| value);
    match (next, prior.secret(HttpField::Header("host"))) {
        (None, None) | (Some(SecretWrite::Keep(_)), Some(_)) => true,
        (Some(SecretWrite::Plain(next)), Some(prior)) => next == prior,
        _ => false,
    }
}

impl SecretWrite {
    fn resolve(self, previous: Option<&Secret>, field: &'static str) -> Result<Secret> {
        match self {
            Self::Plain(secret) => Ok(secret),
            Self::Keep(marker) if marker.set => previous.cloned().ok_or_else(|| invalid(field)),
            Self::Keep(_) => Err(invalid(field)),
        }
    }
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
        if let Some(proxy) = &mut http.proxy { proxy.auth = None; }
    }
    match &mut source.kind {
        Kind::Snmp(spec) => { spec.community = None; spec.security_name = None; spec.auth_passphrase = None; spec.privacy_passphrase = None; }
        Kind::Mysql(spec) => { spec.username = None; spec.password = None; }
        Kind::Postgres(spec) => { spec.username = None; spec.password = None; }
        Kind::SqlServer(spec) => { spec.username = None; spec.password = None; }
        Kind::Mongodb(spec) => { spec.username = None; spec.password = None; }
        Kind::Redis(spec) => { spec.username = None; spec.password = None; }
        Kind::GrpcKeyword(spec) => { spec.request = None; spec.authorization = None; }
        Kind::Mqtt(spec) => { spec.username = None; spec.password = None; }
        Kind::RabbitMq(spec) => { spec.username = None; spec.password = None; }
        Kind::KafkaProducer(spec) => { spec.username = None; spec.password = None; }
        Kind::Radius(spec) => { spec.username = None; spec.password = None; spec.shared_secret = None; }
        Kind::WebSocketUpgrade(spec) => { spec.authorization = None; spec.query = None; }
        Kind::Globalping(spec) => spec.token = None,
        _ => {}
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

/// What a monitor watches, as one short line for lists: an address or a host, never a secret.
/// Push and group monitors watch nothing that fits on a line.
pub(crate) fn target(kind: Kind) -> Result<String> {
    let wire = serde_json::to_value(WireKind::from(kind)).or_code("cannot describe the monitor")?;
    let spec = &wire["spec"];
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let host_port = |value: &Value| {
        let host = value["host"].as_str()?;
        Some(match value["port"].as_u64() {
            Some(port) if wire["type"] != "dns" => format!("{host}:{port}"),
            _ => host.to_owned(),
        })
    };
    Ok(text(&spec["container"])
        .or_else(|| text(&spec["url"]))
        .or_else(|| text(&spec["http"]["url"]))
        .or_else(|| text(&spec["uri"]))
        .or_else(|| text(&spec["target"]))
        .or_else(|| host_port(spec))
        .or_else(|| host_port(&spec["address"]))
        .or_else(|| host_port(&spec["bootstrap"][0]))
        .unwrap_or_default())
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

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: i64 = 1;

    fn monitor(location: i64, kind: &Value, previous: Option<&Monitor>) -> Result<Monitor> {
        let input: MonitorInput =
            serde_json::from_value(json!({"name": "Website", "location_id": location, "kind": kind})).unwrap();
        input.into_monitor(OrgScope { org_id: 1 }, previous, LOCAL)
    }

    #[test]
    fn saved_values_do_not_follow_a_monitor_to_another_collector() {
        let http = |secret: Value| json!({"type": "http", "spec": {
            "url": "https://example.com/", "headers": {"authorization": secret}
        }});
        let proxied = |secret: Value| json!({"type": "http", "spec": {"url": "https://example.com/", "proxy": {
            "scheme": "http", "host": "proxy.example.com", "port": 3128,
            "auth": {"username": secret, "password": secret}
        }}});
        let redis = |secret: Value| json!({"type": "redis", "spec": {
            "host": "redis.example.com", "tls": {"mode": "plain"}, "password": secret
        }});
        let kinds: [&dyn Fn(Value) -> Value; 3] = [&http, &proxied, &redis];
        for kind in kinds {
            for (from, to, kept) in [
                (LOCAL, LOCAL, true), (10, 10, true), (10, LOCAL, true), (LOCAL, 10, false), (10, 11, false),
            ] {
                let previous = monitor(from, &kind(json!("fixture-secret")), None).unwrap();
                let moved = monitor(to, &kind(json!({"set": true})), Some(&previous));
                assert_eq!(moved.is_ok(), kept, "{from} -> {to}: {}", kind(json!(null)));
                assert!(monitor(to, &kind(json!("fixture-secret")), Some(&previous)).is_ok());
            }
        }
    }

    #[test]
    fn the_host_header_is_part_of_the_destination() {
        let kind = |host: Option<Value>| {
            let mut headers = json!({"authorization": {"set": true}});
            if let Some(host) = host {
                headers["Host"] = host;
            }
            json!({"type": "http", "spec": {"url": "https://example.com/", "headers": headers}})
        };
        let previous = |headers: Value| {
            let kind = json!({"type": "http", "spec": {"url": "https://example.com/", "headers": headers}});
            monitor(LOCAL, &kind, None).unwrap()
        };
        let plain = previous(json!({"authorization": "fixture-secret"}));
        let named = previous(json!({"authorization": "fixture-secret", "host": "site.example.com"}));
        for (previous, host, kept) in [
            (&plain, None, true),
            (&plain, Some(json!("other.example.com")), false),
            (&named, Some(json!({"set": true})), true),
            (&named, Some(json!("site.example.com")), true),
            (&named, Some(json!("other.example.com")), false),
            (&named, None, false),
        ] {
            assert_eq!(monitor(LOCAL, &kind(host.clone()), Some(previous)).is_ok(), kept, "{host:?}");
        }
    }
}
