//! Phase 5 form fields use the same typed wire settings as API writes.

use super::super::model::{MonitorType, SecretWrite};
use super::form::{displayed_url, value, websocket_url, Form};
use crate::error::{invalid, Result};
use crate::monitor::wire::WireKind;
use crate::monitor::Kind;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(super) struct Field {
    pub name: &'static str,
    path: &'static [&'static str],
    pub control: &'static str,
    pub options: &'static [&'static str],
    default: &'static str,
}

macro_rules! field {
    ($key:literal, [$($path:literal),+], $control:literal $(, $default:literal $(, $option:literal)*)?) => {
        Field {
            name: $key, path: &[$($path),+], control: $control,
            options: &[$($($option),*)?], default: field!(@default $($default)?),
        }
    };
    ($key:literal, $control:literal) => { field!($key, [$key], $control) };
    (@default $default:literal) => { $default };
    (@default) => { "" };
}

const HOST: Field = field!("host", "text");
const PORT: Field = field!("port", "number");
const TLS: [Field; 2] = [
    field!("tls_mode", ["tls", "mode"], "select", "verified", "verified", "plain"),
    field!("ca_pem", ["tls", "ca_pem"], "textarea"),
];
const LOGIN: [Field; 2] = [field!("username", "secret"), field!("password", "secret")];
const DATABASE: Field = field!("database", "text");
const SQL_READ: [Field; 4] = [
    field!("relation", ["read", "relation"], "text"),
    field!("column", ["read", "column"], "text"),
    field!("where_column", ["read", "where_equal", "column"], "text"),
    field!("where_value", ["read", "where_equal", "value"], "json"),
];

pub(super) fn fields(kind: MonitorType) -> Vec<Field> {
    use MonitorType::*;
    match kind {
        Snmp => vec![HOST, port("161"), field!("version", ["version"], "select", "v2c", "v2c", "v3", "v1"),
            field!("oid", "text"), field!("condition_operator", ["condition", "operator"], "select", "equals", "equals", "contains", "lt", "le", "gt", "ge"),
            field!("condition", ["condition", "value"], "json"), field!("community", "secret"),
            field!("security", ["security"], "select", "", "", "noAuthNoPriv", "authNoPriv", "authPriv"),
            field!("security_name", "secret"), field!("auth_protocol", ["auth_protocol"], "select", "", "", "sha256", "sha1"),
            field!("auth_passphrase", "secret"), field!("privacy_protocol", ["privacy_protocol"], "select", "", "", "aes128-cfb"),
            field!("privacy_passphrase", "secret")],
        Mysql | Postgres | SqlServer => {
            let default = match kind { Mysql => "3306", Postgres => "5432", _ => "1433" };
            [vec![HOST, port(default), DATABASE], TLS.to_vec(), LOGIN.to_vec(), SQL_READ.to_vec()].concat()
        }
        Mongodb => [vec![HOST, port("27017"), DATABASE, field!("auth_database", "text")], TLS.to_vec(), LOGIN.to_vec(), vec![
            field!("collection", ["read", "collection"], "text"),
            field!("where_field", ["read", "where_equal", "field"], "text"),
            field!("where_value", ["read", "where_equal", "value"], "json"),
        ]].concat(),
        Redis => [vec![HOST, port("6379"), field!("database", ["database"], "number", "0")], TLS.to_vec(), LOGIN.to_vec(), vec![field!("key", "text")]].concat(),
        Smtp => vec![HOST, port("587"), field!("smtp_tls", ["tls"], "select", "starttls", "starttls", "implicit_tls", "plain")],
        GrpcKeyword => [vec![field!("host", ["address", "host"], "text"), field!("port", ["address", "port"], "number"),
            field!("service", "text"), field!("grpc_method", ["method"], "text")], TLS.to_vec(), vec![
            field!("schema_format", ["schema", "format"], "select", "descriptor_set", "descriptor_set", "proto_files"),
            field!("descriptor_set", ["schema", "data"], "textarea"), field!("proto_files", ["schema", "files"], "json"),
            field!("request", "secret_textarea"), field!("authorization", "secret"), field!("keyword", "text"), field!("inverted", "flag"),
        ]].concat(),
        Mqtt => [vec![HOST, port("8883")], TLS.to_vec(), LOGIN.to_vec(), vec![
            field!("topic", ["subscription", "topic"], "text"), field!("payload", ["subscription", "payload"], "textarea"),
        ]].concat(),
        RabbitMq => [vec![HOST, port("5671"), field!("virtual_host", ["virtual_host"], "text", "/")], TLS.to_vec(), LOGIN.to_vec()].concat(),
        KafkaProducer => [vec![field!("bootstrap", "json"), field!("topic", "text"),
            field!("partition", ["partition"], "number", "0")], TLS.to_vec(), LOGIN.to_vec()].concat(),
        Radius => [vec![HOST, port("1812")], LOGIN.to_vec(), vec![field!("shared_secret", "secret")]].concat(),
        SipOptions => vec![field!("sip_uri", ["uri"], "text"), HOST, port("5060"),
            field!("transport", ["transport"], "select", "udp", "udp", "tcp", "tls"), field!("statuses", ["statuses"], "json", "[200]")],
        WebSocketUpgrade => vec![field!("websocket_url", ["url"], "url"), field!("query", "secret"),
            field!("authorization", "secret"), field!("subprotocol", "text")],
        Docker => vec![field!("container", "text"), field!("docker_url", ["url"], "url")],
        GameServer => vec![HOST, port("25565"),
            field!("game_protocol", ["protocol"], "select", "minecraft", "minecraft", "source")],
        TailscalePing => vec![HOST],
        Globalping => vec![field!("measurement", ["measurement"], "select", "http", "http", "ping", "dns"), field!("target", "text"),
            field!("probe_location", ["location"], "text", "world"), field!("token", "secret")],
        _ => Vec::new(),
    }
}

fn port(default: &'static str) -> Field { Field { default, ..PORT } }

impl Field {
    pub fn secret(self) -> bool {
        matches!(self.control, "secret" | "secret_textarea")
    }

    pub fn displayed(self, spec: &Value) -> String {
        let value = self.path.iter().fold(spec, |value, field| &value[field]);
        if self.secret() {
            return if value["set"] == true { "on".into() } else { String::new() };
        }
        if self.control == "flag" {
            return if value == true { "on".into() } else { String::new() };
        }
        if value.is_null() && self.path.iter().try_fold(spec, |value, field| value.get(*field)).is_none() {
            return self.default.into();
        }
        if self.control == "json" {
            return serde_json::to_string_pretty(value).unwrap_or_default();
        }
        value.as_str().map_or_else(|| value.to_string(), str::to_owned)
    }

    pub fn safe_overlay(self, form: &Form) -> Option<String> {
        if self.secret() { return None; }
        let input = value(form, self.name);
        if self.control == "flag" && !form.contains_key(self.name) { return Some(String::new()); }
        if self.name == "websocket_url" {
            return Some(displayed_url(input, websocket_url));
        }
        if self.name == "sip_uri" && (input.contains(['?', '#']) || input.split_once('@').is_some_and(|(user, _)| user.matches(':').count() > 1)) {
            return Some(String::new());
        }
        Some(input.into())
    }
}

pub(super) fn input(kind: MonitorType, form: &Form, previous: Option<&Kind>) -> Result<WireKind<SecretWrite>> {
    let mut spec = json!({});
    let previous = previous.filter(|old| old.name() == kind.code());
    let fields = fields(kind);
    for &field in &fields {
        let text = value(form, field.name);
        let entry = if field.secret() {
            if text.is_empty() {
                if previous.and_then(|kind| kind.phase5_secret(field.name)).is_none()
                    || form.contains_key(&format!("clear_{}", field.name)) {
                    continue;
                }
                json!({"set":true})
            } else {
                json!(text)
            }
        } else if field.control == "flag" {
            json!(form.contains_key(field.name))
        } else if field.name == "payload" && !value(form, "topic").is_empty() {
            json!(text)
        } else if field.name == "websocket_url" {
            json!(websocket_url(text).ok_or_else(|| invalid(field.name))?)
        } else if text.is_empty() {
            continue;
        } else {
            match field.control {
                "number" => json!(text.parse::<u32>().map_err(|_| invalid(field.name))?),
                "json" => serde_json::from_str(text).map_err(|_| invalid(field.name))?,
                "select" if !field.options.contains(&text) => return Err(invalid(field.name)),
                _ => json!(text),
            }
        };
        let mut path = spec.as_object_mut().expect("form spec is an object");
        let (last, parents) = field.path.split_last().expect("each field has a path");
        for parent in parents {
            path = path.entry(*parent).or_insert_with(|| json!({})).as_object_mut().expect("nested form object");
        }
        path.insert((*last).into(), entry);
    }
    for field in fields {
        let (last, parents) = field.path.split_last().expect("each field has a path");
        let input = parents.iter().fold(&spec, |value, key| &value[key]);
        // A missing root setting gets its specific field error instead of an opaque spec error.
        if input.get(*last).is_none() && required(kind, field.name) {
            return Err(invalid(field.name));
        }
    }
    serde_json::from_value(json!({"type":kind.code(), "spec":spec})).map_err(|_| invalid("probe_settings"))
}

fn required(kind: MonitorType, field: &str) -> bool {
    matches!(field, "host" | "tls_mode" | "oid" | "condition" | "smtp_tls" | "service" | "grpc_method" |
        "keyword" | "schema_format" | "sip_uri" | "transport" | "websocket_url" | "bootstrap" | "virtual_host" | "topic" | "container" |
        "target" | "probe_location")
        && !(kind == MonitorType::Mqtt && field == "topic")
}
