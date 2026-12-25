use super::phase5_form;
use super::super::model::{http_spec, parse_kind, MonitorInput, MonitorType, SecretWrite};
use crate::crypto::Secret;
use crate::error::{invalid, Result};
use crate::monitor::wire::WireKind;
use crate::monitor::{
    BasicAuth, DnsCondition, DnsOperator, DnsRecordType, DnsSpec, HttpSpec, JsonOperator, JsonSpec, Kind, KeywordSpec,
    Monitor, PingSpec, PortSpec, ProxySpec, Timing,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::str::FromStr;
use url::{Host, ParseError, Url};

pub(super) type Form = BTreeMap<String, Secret>;

const COMMON: &[&str] = &[
    "name", "description", "location_id", "parent", "tags", "active", "interval", "timeout",
    "retry_interval", "max_retries", "resend_interval", "upside_down", "expiry_notification",
];
const PROBE_FIELDS: &[&str] = &[
    "url", "method", "accepted_status_codes", "max_redirects", "ignore_tls", "keyword", "inverted",
    "json_path", "operator", "expected", "host", "record_type", "servers", "port", "conditions", "tls",
    "ip_family", "packet_count", "proxy_scheme", "proxy_host", "proxy_port",
];

pub(super) struct Draft {
    pub kind: MonitorType,
    pub source_location: Option<i64>,
    pub source_testable: bool,
    pub fields: BTreeMap<&'static str, String>,
    pub children: Vec<i64>,
    pub notifications: Vec<i64>,
    pub credentials_set: bool,
    pub proxy_credentials_set: bool,
}

impl Draft {
    pub fn from_monitor(kind: MonitorType, previous: Option<&Monitor>, tags: &[String], children: Vec<i64>) -> Self {
        let timing = previous.map_or_else(Timing::default, |monitor| monitor.timing);
        let mut fields = BTreeMap::from([
            ("interval", timing.interval.to_string()),
            ("timeout", timing.timeout.to_string()),
            ("retry_interval", timing.retry_interval.to_string()),
            ("max_retries", timing.max_retries.to_string()),
            ("resend_interval", timing.resend_interval.to_string()),
            ("method", "GET".into()),
            ("accepted_status_codes", "200-299".into()),
            ("max_redirects", "10".into()),
            ("port", if kind == MonitorType::Dns { "53".into() } else { "443".into() }),
            ("record_type", "A".into()),
            ("operator", "==".into()),
            ("packet_count", "3".into()),
            ("ip_family", "auto".into()),
        ]);
        if previous.is_none_or(|monitor| monitor.active) {
            fields.insert("active", "on".into());
        }

        let mut draft = Self { kind, source_location: previous.map(|monitor| monitor.location_id),
            source_testable: previous.is_some_and(|monitor| !matches!(monitor.kind, Kind::Push | Kind::Group)), fields, children, notifications: Vec::new(), credentials_set: false, proxy_credentials_set: false };
        for field in phase5_form::fields(kind) {
            draft.set(field.name, field.displayed(&Value::Null));
        }
        if let Some(monitor) = previous {
            draft.set("name", monitor.name.clone());
            draft.set_location(monitor.location_id);
            draft.set("description", monitor.description.clone().unwrap_or_default());
            draft.set("tags", tags.join(", "));
            if let Some(parent) = monitor.parent {
                draft.set("parent", parent.to_string());
            }
            draft.set_check("expiry_notification", monitor.expiry_notification);
            draft.set_check("upside_down", monitor.upside_down);
            draft.notifications.clone_from(&monitor.notifications);
            if kind.code() == monitor.kind.name() {
                draft.probe(&monitor.kind);
            }
        }
        draft
    }

    /// Starts a new monitor at the fastest rate its organisation may use, when the usual one is faster.
    pub fn slow_down(&mut self, minimum: Option<u32>) {
        let timing = Timing::default();
        for (field, usual) in [("interval", timing.interval), ("retry_interval", timing.retry_interval)] {
            if let Some(minimum) = minimum.filter(|minimum| *minimum > usual) {
                self.set(field, minimum.to_string());
            }
        }
    }

    fn set(&mut self, field: &'static str, value: impl Into<String>) {
        self.fields.insert(field, value.into());
    }

    fn set_check(&mut self, field: &'static str, enabled: bool) {
        if enabled {
            self.set(field, "on");
        } else {
            self.fields.remove(field);
        }
    }

    fn probe(&mut self, kind: &Kind) {
        if let Some(http) = http_spec(kind) {
            self.set("url", http.url.to_string());
            self.set("method", http.method.clone());
            self.set("accepted_status_codes", http.accepted_status_codes.join(", "));
            self.set("max_redirects", http.max_redirects.to_string());
            self.set_check("ignore_tls", http.ignore_tls);
            if let Some(proxy) = &http.proxy {
                self.set("proxy_scheme", proxy.scheme.as_str());
                self.set("proxy_host", proxy.host.clone());
                self.set("proxy_port", proxy.port.to_string());
                self.proxy_credentials_set = proxy.auth.is_some();
            }
            self.credentials_set = http.query.is_some() || !http.headers.is_empty() || http.body.is_some() || http.basic_auth.is_some();
        }
        match kind {
            Kind::Keyword(_, check) => {
                self.set("keyword", check.keyword.clone());
                self.set_check("inverted", check.inverted);
            }
            Kind::JsonQuery(_, check) => {
                self.set("json_path", check.path.clone());
                self.set("operator", match check.operator {
                    JsonOperator::Eq => "==", JsonOperator::Ne => "!=", JsonOperator::Lt => "<",
                    JsonOperator::Le => "<=", JsonOperator::Gt => ">", JsonOperator::Ge => ">=",
                    JsonOperator::Contains => "contains",
                });
                self.set("expected", check.expected.to_string());
            }
            Kind::Dns(spec) => {
                self.set("host", spec.host.clone());
                self.set("record_type", format!("{:?}", spec.record_type));
                self.set("port", spec.port.to_string());
                self.set("servers", spec.servers.iter().map(IpAddr::to_string).collect::<Vec<_>>().join(", "));
                let conditions = spec.conditions.iter().map(|condition| {
                    let operator = match condition.operator {
                        DnsOperator::Eq => "==",
                        DnsOperator::Contains => "contains",
                    };
                    format!("{operator} {}", condition.value)
                }).collect::<Vec<_>>().join("\n");
                self.set("conditions", conditions);
            }
            Kind::Port(spec) => {
                self.set("host", spec.host.clone());
                self.set("port", spec.port.to_string());
                self.set_check("tls", spec.tls);
            }
            Kind::Ping(spec) => {
                self.set("host", spec.host.clone());
                self.set("ip_family", ip_family(&spec.host));
                self.set("packet_count", spec.packet_count.to_string());
            }
            Kind::Http(_) | Kind::Push | Kind::Group => {}
            _ => {
                let encoded = serde_json::to_value(WireKind::from(kind.clone())).unwrap_or_default();
                for field in phase5_form::fields(self.kind) {
                    self.set(field.name, field.displayed(&encoded["spec"]));
                }
            }
        }
    }

    pub fn overlay(&mut self, form: &Form, type_change: bool) {
        for &field in COMMON.iter().chain(if type_change { &[][..] } else { PROBE_FIELDS }) {
            if let Some(submitted) = form.get(field) {
                let value = submitted.expose();
                let safe = if field == "url" {
                    displayed_url(value, http_url)
                } else {
                    value.to_owned()
                };
                self.set(field, safe);
            } else if matches!(field, "active" | "upside_down" | "expiry_notification" | "ignore_tls" | "inverted" | "tls") {
                self.fields.remove(field);
            }
        }
        if !type_change {
            for field in phase5_form::fields(self.kind) {
                if let Some(input) = field.safe_overlay(form) {
                    self.set(field.name, input);
                }
            }
        }
        self.notifications = choices(form, "channel.");
        if !type_change {
            self.children = choices(form, "child.");
        }
    }

    pub fn value(&self, field: &str) -> &str {
        self.fields.get(field).map_or("", String::as_str)
    }

    pub fn set_location(&mut self, location: i64) {
        self.set("location_id", location.to_string());
    }

    pub fn location(&self) -> Option<i64> {
        self.value("location_id").parse().ok()
    }

    pub fn checked(&self, field: &str) -> bool {
        self.value(field) == "on"
    }
}

pub(super) fn value<'a>(form: &'a Form, field: &str) -> &'a str {
    form.get(field).map_or("", Secret::expose)
}

pub(super) fn choices(form: &Form, prefix: &str) -> Vec<i64> {
    form.keys().filter_map(|field| field.strip_prefix(prefix)?.parse().ok()).collect()
}

fn typed<T: FromStr>(form: &Form, field: &'static str) -> Result<Option<T>> {
    let entered = value(form, field).trim();
    if entered.is_empty() {
        Ok(None)
    } else {
        entered.parse().map(Some).map_err(|_| invalid(field))
    }
}

fn selected<T: DeserializeOwned>(form: &Form, field: &'static str, default: &str) -> Result<T> {
    let entered = value(form, field);
    serde_json::from_value(serde_json::Value::String(
        if entered.is_empty() { default } else { entered }.into(),
    )).map_err(|_| invalid(field))
}

fn comma_separated(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').map(str::trim).filter(|item| !item.is_empty())
}

fn check(form: &Form, field: &str) -> bool {
    form.contains_key(field)
}

fn ip_family(host: &str) -> &'static str {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if ip.is_ipv4() { "v4" } else { "v6" };
    }
    match Host::parse(host) {
        Ok(Host::Ipv4(_)) => "v4",
        Ok(Host::Ipv6(_)) => "v6",
        _ => "auto",
    }
}

fn write_secret(form: &Form, field: &str, retain: bool) -> Option<SecretWrite> {
    form.get(field).filter(|secret| !secret.expose().is_empty())
        .cloned().map(SecretWrite::Plain).or_else(|| retain.then(SecretWrite::keep))
}

fn with_default_scheme(address: &str, scheme: &str) -> Option<Url> {
    let address = address.trim();
    if address.starts_with(['/', '\\']) {
        return None;
    }

    match Url::parse(address) {
        // A qualified host followed by a port can look like an opaque URL.
        // Leave single labels other than localhost to the explicit scheme validator.
        Ok(url) if url.cannot_be_a_base() && address.split_once(':').is_some_and(|(host, rest)| {
            let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
            (host.contains('.') || host.eq_ignore_ascii_case("localhost"))
                && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
        }) => {}
        Ok(url) => return Some(url),
        Err(ParseError::RelativeUrlWithoutBase) => {}
        Err(_) => return None,
    }
    Url::parse(&format!("{scheme}://{address}")).ok()
}

fn http_url(address: &str) -> Option<Url> {
    with_default_scheme(address, "https").filter(crate::monitor::valid_web_url)
}

pub(super) fn websocket_url(address: &str) -> Option<Url> {
    with_default_scheme(address, "wss").filter(|url| {
        matches!(url.scheme(), "ws" | "wss")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

pub(super) fn displayed_url(address: &str, parse: impl FnOnce(&str) -> Option<Url>) -> String {
    if let Some(mut url) = parse(address) {
        url.set_query(None);
        url.to_string()
    } else if address.contains([':', '@', '?', '#']) {
        // A malformed URL can also contain secrets.
        String::new()
    } else {
        address.to_owned()
    }
}

fn http(form: &Form, previous: Option<&Monitor>) -> Result<HttpSpec<SecretWrite>> {
    let url = http_url(value(form, "url")).ok_or_else(|| invalid("url"))?;
    let keep = previous.and_then(|monitor| http_spec(&monitor.kind)).filter(|_| !check(form, "clear_credentials"));
    let mut headers = BTreeMap::new();
    if !value(form, "headers").trim().is_empty() {
        for line in value(form, "headers").lines().filter(|line| !line.trim().is_empty()) {
            let (name, value) = line.split_once(':').ok_or_else(|| invalid("headers"))?;
            if headers.insert(name.trim().to_ascii_lowercase(), SecretWrite::Plain(Secret::new(value.trim()))).is_some() {
                return Err(invalid("headers"));
            }
        }
    } else if let Some(old) = keep {
        headers.extend(old.headers.keys().map(|name| (name.clone(), SecretWrite::keep())));
    }
    let prior_auth = keep.is_some_and(|old| old.basic_auth.is_some());
    let username = write_secret(form, "username", prior_auth);
    let password = write_secret(form, "password", prior_auth);
    let basic_auth = match (username, password) {
        (Some(username), Some(password)) => Some(BasicAuth { username, password }),
        (None, None) => None,
        _ => return Err(invalid("basic_auth")),
    };
    let defaults = HttpSpec::new(url.clone());
    let method = value(form, "method");
    let codes = value(form, "accepted_status_codes");
    Ok(HttpSpec {
        query: write_secret(form, "query", url.query().is_none() && keep.is_some_and(|old| old.query.is_some())),
        url,
        method: if method.is_empty() { defaults.method } else { method.to_owned() },
        headers,
        body: write_secret(form, "body", keep.is_some_and(|old| old.body.is_some())),
        basic_auth,
        accepted_status_codes: if !form.contains_key("accepted_status_codes") {
            defaults.accepted_status_codes
        } else {
            comma_separated(codes).map(str::to_owned).collect()
        },
        max_redirects: typed(form, "max_redirects")?.unwrap_or(defaults.max_redirects),
        ignore_tls: check(form, "ignore_tls"),
        proxy: proxy_input(form, previous)?,
    })
}

pub(super) fn input(form: &Form, previous: Option<&Monitor>, location: i64) -> Result<MonitorInput> {
    let kind = parse_kind(value(form, "kind"))?;
    let host = value(form, "host").trim();
    let wire = match kind {
        MonitorType::Http => WireKind::Http(http(form, previous)?),
        MonitorType::Keyword => WireKind::Keyword {
            http: http(form, previous)?,
            check: KeywordSpec { keyword: value(form, "keyword").into(), inverted: check(form, "inverted") },
        },
        MonitorType::JsonQuery => WireKind::JsonQuery {
            http: http(form, previous)?,
            check: JsonSpec {
                path: value(form, "json_path").into(),
                operator: selected(form, "operator", "==")?,
                expected: serde_json::from_str(value(form, "expected")).map_err(|_| invalid("expected"))?,
            },
        },
        MonitorType::Dns => {
            let servers = comma_separated(value(form, "servers"))
                .map(|part| part.parse().map_err(|_| invalid("servers")))
                .collect::<Result<_>>()?;
            let conditions = value(form, "conditions").lines().filter(|line| !line.trim().is_empty()).map(|line| {
                let (operator, value) = line.trim().split_once(' ').ok_or_else(|| invalid("conditions"))?;
                let operator = match operator {
                    "==" => DnsOperator::Eq,
                    "contains" => DnsOperator::Contains,
                    _ => return Err(invalid("conditions")),
                };
                Ok(DnsCondition { operator, value: value.trim_start().into() })
            }).collect::<Result<_>>()?;
            WireKind::Dns(DnsSpec {
                host: host.into(),
                record_type: selected::<DnsRecordType>(form, "record_type", "A")?,
                servers,
                port: typed(form, "port")?.unwrap_or(53),
                conditions,
            })
        }
        MonitorType::Port => WireKind::Port(PortSpec { host: host.into(), port: typed(form, "port")?.unwrap_or(0), tls: check(form, "tls") }),
        MonitorType::Ping => {
            let family = value(form, "ip_family");
            if !matches!(family, "" | "auto") && family != ip_family(host) {
                return Err(invalid("ip_family"));
            }
            WireKind::Ping(PingSpec { host: host.into(), packet_count: typed(form, "packet_count")?.unwrap_or(3) })
        }
        MonitorType::Push => WireKind::Push,
        MonitorType::Group => WireKind::Group,
        phase5 => phase5_form::input(phase5, form, previous.map(|monitor| &monitor.kind))?,
    };
    let description = value(form, "description").trim();
    Ok(MonitorInput {
        name: value(form, "name").trim().into(),
        description: (!description.is_empty()).then(|| description.into()),
        active: Some(check(form, "active")),
        location_id: Some(typed(form, "location_id")?.or_else(|| previous.map(|monitor| monitor.location_id)).unwrap_or(location)),
        kind: wire,
        interval: typed(form, "interval")?,
        retry_interval: typed(form, "retry_interval")?,
        max_retries: typed(form, "max_retries")?,
        timeout: typed(form, "timeout")?,
        resend_interval: typed(form, "resend_interval")?,
        parent: typed(form, "parent")?,
        upside_down: Some(check(form, "upside_down")),
        expiry_notification: Some(check(form, "expiry_notification")),
        notifications: Some(choices(form, "channel.")),
        tags: Some(comma_separated(value(form, "tags")).map(str::to_owned).collect()),
        children: (kind == MonitorType::Group).then(|| choices(form, "child.")),
    })
}

fn proxy_input(form: &Form, previous: Option<&Monitor>) -> Result<Option<ProxySpec<SecretWrite>>> {
    if value(form, "proxy_scheme").is_empty() {
        return Ok(None);
    }
    let keep = previous.and_then(|monitor| http_spec(&monitor.kind)).and_then(|http| http.proxy.as_ref())
        .is_some_and(|proxy| proxy.auth.is_some()) && !check(form, "clear_proxy_auth");
    let auth = match (write_secret(form, "proxy_username", keep), write_secret(form, "proxy_password", keep)) {
        (None, None) => None,
        (Some(username), Some(password)) => Some(BasicAuth { username, password }),
        _ => return Err(invalid("proxy_auth")),
    };
    Ok(Some(ProxySpec {
        scheme: selected(form, "proxy_scheme", "")?, host: value(form, "proxy_host").trim().into(),
        port: typed(form, "proxy_port")?.unwrap_or(0), auth,
    }))
}
