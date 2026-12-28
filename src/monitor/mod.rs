use crate::crypto::Secret;
use crate::error::Error;
pub use crate::error::FieldError;
use crate::json_path::JsonPath;
use crate::probe::rdap::{registered_domain, DomainNameError};
use http::{HeaderName, HeaderValue, Method};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use url::{Host, Url};

pub mod phase5;
pub use phase5::*;
pub mod repo;
pub(crate) mod wire;

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub id: i64,
    pub org_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
    pub location_id: i64,
    pub kind: Kind,
    pub timing: Timing,
    pub parent: Option<i64>,
    pub upside_down: bool,
    pub expiry_notification: bool,
    pub notifications: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub interval: u32,
    pub retry_interval: u32,
    pub max_retries: u8,
    pub timeout: u32,
    pub resend_interval: u32,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            interval: 60,
            retry_interval: 60,
            max_retries: 0,
            timeout: 48,
            resend_interval: 0,
        }
    }
}

impl Timing {
    pub(crate) const DOMAIN: Self = Self {
        interval: 86_400,
        retry_interval: 86_400,
        max_retries: 0,
        timeout: 15,
        resend_interval: 0,
    };
}

pub(crate) fn timeout_limit(interval: u32) -> u32 {
    (u64::from(interval) * 4 / 5) as u32
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Http(HttpSpec),
    Keyword(HttpSpec, KeywordSpec),
    JsonQuery(HttpSpec, JsonSpec),
    Dns(DnsSpec),
    Port(PortSpec),
    Ping(PingSpec),
    Domain(DomainSpec),
    Push,
    Group,
    Snmp(SnmpSpec),
    Mysql(MysqlSpec),
    Postgres(PostgresSpec),
    SqlServer(SqlServerSpec),
    Mongodb(MongodbSpec),
    Redis(RedisSpec),
    Smtp(SmtpSpec),
    GrpcKeyword(GrpcKeywordSpec),
    Mqtt(MqttSpec),
    RabbitMq(RabbitMqSpec),
    KafkaProducer(KafkaProducerSpec),
    Radius(RadiusSpec),
    SipOptions(SipOptionsSpec),
    WebSocketUpgrade(WebSocketUpgradeSpec),
    Docker(DockerSpec),
    GameServer(GameServerSpec),
    TailscalePing(TailscalePingSpec),
    Globalping(GlobalpingSpec),
}

impl Kind {
    pub fn transport(&self) -> crate::collector_contract::Transport {
        use crate::collector_contract::Transport;
        match self {
            Self::Http(spec) | Self::Keyword(spec, _) | Self::JsonQuery(spec, _) if spec.proxy.is_some() => {
                Transport::Proxy
            }
            _ => Transport::Direct,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Http(_) => "http",
            Self::Keyword(..) => "keyword",
            Self::JsonQuery(..) => "json-query",
            Self::Dns(_) => "dns",
            Self::Port(_) => "port",
            Self::Ping(_) => "ping",
            Self::Domain(_) => "domain",
            Self::Push => "push",
            Self::Group => "group",
            Self::Snmp(_) => "snmp",
            Self::Mysql(_) => "mysql",
            Self::Postgres(_) => "postgres",
            Self::SqlServer(_) => "sqlserver",
            Self::Mongodb(_) => "mongodb",
            Self::Redis(_) => "redis",
            Self::Smtp(_) => "smtp",
            Self::GrpcKeyword(_) => "grpc-keyword",
            Self::Mqtt(_) => "mqtt",
            Self::RabbitMq(_) => "rabbitmq",
            Self::KafkaProducer(_) => "kafka-producer",
            Self::Radius(_) => "radius",
            Self::SipOptions(_) => "sip-options",
            Self::WebSocketUpgrade(_) => "websocket-upgrade",
            Self::Docker(_) => "docker",
            Self::GameServer(_) => "game-server",
            Self::TailscalePing(_) => "tailscale-ping",
            Self::Globalping(_) => "globalping",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "S: Deserialize<'de>"))]
pub struct HttpSpec<S = Secret> {
    /// Target without its optional query string.
    pub url: Url,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<S>,
    #[serde(default = "http_method")]
    pub method: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, S>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<S>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basic_auth: Option<BasicAuth<S>>,
    #[serde(default = "http_codes")]
    pub accepted_status_codes: Vec<String>,
    #[serde(default = "http_redirects")]
    pub max_redirects: u8,
    #[serde(default)]
    pub ignore_tls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxySpec<S>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BasicAuth<S = Secret> {
    pub username: S,
    pub password: S,
}

fn http_method() -> String {
    "GET".into()
}

fn http_codes() -> Vec<String> {
    vec!["200-299".into()]
}

fn http_redirects() -> u8 {
    10
}

impl HttpSpec {
    pub fn new(mut url: Url) -> Self {
        let query = url.query().map(Secret::new);
        url.set_query(None);
        Self {
            url,
            query,
            method: http_method(),
            headers: BTreeMap::new(),
            body: None,
            basic_auth: None,
            accepted_status_codes: http_codes(),
            max_redirects: http_redirects(),
            ignore_tls: false,
            proxy: None,
        }
    }

    pub fn request_url(&self) -> Url {
        let mut url = self.url.clone();
        url.set_query(self.query.as_ref().map(Secret::expose));
        url
    }

    pub fn accepts_status(&self, status: u16) -> bool {
        self.accepted_status_codes
            .iter()
            .filter_map(|value| status_range(value))
            .any(|range| range.contains(&status))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeywordSpec {
    pub keyword: String,
    #[serde(default)]
    pub inverted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonSpec {
    pub path: String,
    pub operator: JsonOperator,
    pub expected: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JsonOperator {
    #[serde(rename = "==")]
    Eq,
    #[serde(rename = "!=")]
    Ne,
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "<=")]
    Le,
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Ge,
    #[serde(rename = "contains")]
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsSpec {
    pub host: String,
    pub record_type: DnsRecordType,
    #[serde(with = "dns_servers")]
    pub servers: Vec<IpAddr>,
    #[serde(default = "dns_port")]
    pub port: u16,
    #[serde(default)]
    pub conditions: Vec<DnsCondition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsRecordType {
    A,
    AAAA,
    CAA,
    CNAME,
    MX,
    NS,
    PTR,
    SOA,
    SRV,
    TXT,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsCondition {
    pub operator: DnsOperator,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsOperator {
    #[serde(rename = "==")]
    Eq,
    #[serde(rename = "contains")]
    Contains,
}

fn dns_port() -> u16 {
    53
}

mod dns_servers {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use std::net::IpAddr;

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<IpAddr>, D::Error> {
        String::deserialize(input)?
            .split(',')
            .map(|part| part.trim().parse().map_err(|_| de::Error::custom("invalid DNS server")))
            .collect()
    }

    pub fn serialize<S: Serializer>(servers: &[IpAddr], output: S) -> Result<S::Ok, S::Error> {
        output.serialize_str(&servers.iter().map(IpAddr::to_string).collect::<Vec<_>>().join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortSpec {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub tls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PingSpec {
    pub host: String,
    #[serde(default = "ping_packets")]
    pub packet_count: u8,
}

fn ping_packets() -> u8 {
    3
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainSpec {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_expiry: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm_registered_domain: bool,
}

impl DomainSpec {
    fn registered_host(&self) -> Result<String, FieldError> {
        registered_domain(&self.host, self.confirm_registered_domain).map_err(|error| FieldError {
            field: "host",
            code: match error {
                DomainNameError::Invalid => "invalid",
                DomainNameError::Ambiguous => "confirm_registered_domain",
            },
        })
    }

    pub(crate) fn normalize(&mut self) -> crate::error::Result<()> {
        self.host = self.registered_host().map_err(|error| Error::Validation(vec![error]))?;
        Ok(())
    }

    pub(crate) fn manual_date(&self) -> Option<jiff::civil::Date> {
        let text = self.manual_expiry.as_deref()?;
        let date = text.parse::<jiff::civil::Date>().ok()?;
        (text.len() == 10 && text == date.to_string()).then_some(date)
    }
}

pub fn validate(m: &Monitor) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut check = |valid: bool, field: &'static str| {
        if !valid {
            errors.push(FieldError::invalid(field));
        }
    };
    let timing = m.timing;
    check(!m.name.trim().is_empty(), "name");
    check((20..=86_400).contains(&timing.interval), "interval");
    check((20..=86_400).contains(&timing.retry_interval), "retry_interval");
    check(timing.max_retries <= 10, "max_retries");
    check(
        (1..=timeout_limit(timing.interval)).contains(&timing.timeout),
        "timeout",
    );
    check(timing.resend_interval <= 1000, "resend_interval");

    match &m.kind {
        Kind::Http(http) => validate_http(http, &mut check),
        Kind::Keyword(http, keyword) => {
            validate_http(http, &mut check);
            check(!keyword.keyword.is_empty(), "keyword");
        }
        Kind::JsonQuery(http, json) => {
            validate_http(http, &mut check);
            check(JsonPath::parse(&json.path).is_ok(), "json_path");
        }
        Kind::Dns(dns) => {
            check(valid_host(&dns.host), "host");
            check(!dns.servers.is_empty(), "servers");
            check(dns.port != 0, "port");
        }
        Kind::Port(port) => {
            check(valid_host(&port.host), "host");
            check(port.port != 0, "port");
        }
        Kind::Ping(ping) => {
            check(valid_host(&ping.host), "host");
            check(ping.packet_count != 0, "packet_count");
        }
        Kind::Domain(domain) => {
            check(
                domain.manual_expiry.is_none() || domain.manual_date().is_some(),
                "manual_expiry",
            );
            check(m.parent.is_none(), "parent");
            check(!m.upside_down, "upside_down");
            check(!m.expiry_notification, "expiry_notification");
            if let Err(error) = domain.registered_host() {
                errors.push(error);
            }
        }
        Kind::Push | Kind::Group => {}
        kind => phase5::validate(kind, &mut check),
    }
    if errors.is_empty() {
        crate::probe::validate_details(&m.kind)?;
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub(crate) fn valid_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn valid_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (!host.contains(char::is_whitespace) && !host.contains('%') && Host::parse(host).is_ok())
}

fn validate_http(spec: &HttpSpec, check: &mut impl FnMut(bool, &'static str)) {
    if let Some(proxy) = &spec.proxy {
        phase5::validate_proxy(proxy, check);
    }
    check(valid_web_url(&spec.url) && spec.url.query().is_none(), "url");
    // The answer to TRACE repeats the headers of the request. It says nothing about a service.
    check(
        Method::from_bytes(spec.method.as_bytes()).is_ok() && !spec.method.eq_ignore_ascii_case("TRACE"),
        "method",
    );
    let mut header_names = HashSet::new();
    check(
        spec.headers.iter().all(|(name, value)| {
            HeaderName::from_bytes(name.as_bytes()).is_ok_and(|name| header_names.insert(name))
                && HeaderValue::from_str(value.expose()).is_ok()
        }),
        "headers",
    );
    if let Some(auth) = &spec.basic_auth {
        check(!auth.username.expose().contains(':'), "basic_auth");
    }
    check(
        !spec.accepted_status_codes.is_empty()
            && spec
                .accepted_status_codes
                .iter()
                .all(|code| status_range(code).is_some()),
        "accepted_status_codes",
    );
}

fn status_range(text: &str) -> Option<std::ops::RangeInclusive<u16>> {
    fn code(text: &str) -> Option<u16> {
        if text.len() != 3 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse().ok().filter(|code| (100..=599).contains(code))
    }
    let (start, end) = match text.split_once('-') {
        Some((start, end)) => (code(start)?, code(end)?),
        None => {
            let code = code(text)?;
            (code, code)
        }
    };
    (start <= end).then_some(start..=end)
}
