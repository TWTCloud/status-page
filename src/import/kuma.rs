//! Conversion of an Uptime Kuma SQLite database into an import document.

use super::{ImportCounts, ImportDocument, MonitorInput, NotificationInput, SecretInput};
use crate::crypto::{Key, Secret};
use crate::error::{Context, Error, Result};
use crate::files;
use crate::monitor::{timeout_limit, validate};
use crate::notify::channel::{Field, Kind};
use crate::store::{configuration, OrgScope, Store};
use rusqlite::types::Value as Cell;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use url::{form_urlencoded, Url};

const UNREADABLE: &str = "cannot read the Uptime Kuma database";
const NO_EQUIVALENT: &str = "this type has no automatic conversion";
const MAX_NAME_CHARS: usize = 90;
const MAX_GROUP_DEPTH: usize = 5;

#[derive(Debug, Serialize)]
pub struct KumaReport {
    #[serde(flatten)]
    pub counts: ImportCounts,
    /// Entries left out of the import.
    pub skipped: Vec<Remark>,
    /// Imported entries that behave differently from Kuma.
    pub review: Vec<Remark>,
}

/// Names and fixed text only: the report is printed.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Remark {
    pub item: &'static str,
    pub name: String,
    pub reason: String,
}

pub async fn import(store: &Store, key: &Key, path: &Path, organization: String) -> Result<KumaReport> {
    let path = path.to_owned();
    let conversion = tokio::task::spawn_blocking(move || Conversion::read(&open(&path)?))
        .await
        .or_code("import read task failed")??;
    let document = ImportDocument {
        organization,
        notifications: conversion.notifications,
        monitors: conversion.monitors,
        locations: BTreeMap::new(),
        pages: Vec::new(),
    };
    Ok(KumaReport {
        counts: configuration::apply(store, key, document).await?,
        skipped: conversion.skipped,
        review: conversion.review,
    })
}

fn open(path: &Path) -> Result<Connection> {
    files::open_private(path, false)?;
    let path = path.canonicalize().or_code(UNREADABLE)?;
    let mut wal = path.clone().into_os_string();
    wal.push("-wal");
    if std::fs::metadata(wal).is_ok_and(|file| file.len() > 0) {
        return Err(Error::Code(
            "stop Uptime Kuma before copying kuma.db: its latest changes are still in kuma.db-wal",
        ));
    }
    // Without this flag, a database in WAL mode cannot be opened from a read-only mount.
    let mut uri = Url::from_file_path(&path).or_code(UNREADABLE)?;
    uri.set_query(Some("immutable=1"));
    Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_code(UNREADABLE)
}

/// Columns are read by name because they vary from one Kuma version to the next.
struct Row(HashMap<String, Cell>);

impl Row {
    fn all(conn: &Connection, table: &'static str) -> Result<Vec<Self>> {
        let mut statement = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY id"))
            .or_code(UNREADABLE)?;
        let columns = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let rows = statement
            .query_map([], |row| {
                columns
                    .iter()
                    .enumerate()
                    .map(|(index, name)| Ok((name.clone(), row.get(index)?)))
                    .collect::<rusqlite::Result<_>>()
                    .map(Self)
            })
            .or_code(UNREADABLE)?;
        rows.collect::<rusqlite::Result<_>>().or_code(UNREADABLE)
    }

    /// Empty when the database comes from a version without this table.
    fn by_id(conn: &Connection, table: &'static str) -> Result<HashMap<i64, Self>> {
        if !conn.table_exists(None, table).or_code(UNREADABLE)? {
            return Ok(HashMap::new());
        }
        Ok(Self::all(conn, table)?
            .into_iter()
            .filter_map(|row| Some((row.integer("id")?, row)))
            .collect())
    }

    fn text(&self, column: &str) -> Option<String> {
        match self.0.get(column)? {
            Cell::Text(text) if !text.trim().is_empty() => Some(text.clone()),
            Cell::Integer(number) => Some(number.to_string()),
            Cell::Real(number) => Some(number.to_string()),
            _ => None,
        }
    }

    fn number(&self, column: &str) -> Option<f64> {
        match self.0.get(column)? {
            Cell::Integer(number) => Some(*number as f64),
            Cell::Real(number) => Some(*number),
            Cell::Text(text) => text.trim().parse().ok(),
            _ => None,
        }
    }

    fn integer(&self, column: &str) -> Option<i64> {
        self.number(column).map(|number| number as i64)
    }

    fn flag(&self, column: &str) -> bool {
        self.integer(column).is_some_and(|number| number != 0)
    }

    /// Kuma stores 0 or nothing when the port was left at its default.
    fn port(&self, default: Option<u16>) -> Option<i64> {
        self.integer("port")
            .filter(|port| *port != 0)
            .or(default.map(i64::from))
    }
}

#[derive(Default)]
struct Conversion {
    notifications: Vec<NotificationInput>,
    monitors: Vec<MonitorInput>,
    skipped: Vec<Remark>,
    review: Vec<Remark>,
}

/// The settings of one converted monitor, with what the user has to know.
struct Converted {
    kind: Value,
    remarks: Vec<&'static str>,
    paused: bool,
    token: Option<String>,
}

impl Converted {
    fn new(kind: &str, spec: Value) -> Self {
        Self {
            kind: json!({"type": kind, "spec": spec}),
            remarks: Vec::new(),
            paused: false,
            token: None,
        }
    }

    fn unit(kind: &str) -> Self {
        let mut converted = Self::new(kind, Value::Null);
        converted.kind = json!({"type": kind});
        converted
    }
}

/// Rows that a monitor points to.
struct Related {
    proxies: HashMap<i64, Row>,
    docker_hosts: HashMap<i64, Row>,
}

/// The reason names what stands in the way, never a value read from the database.
type Conversions<T> = std::result::Result<T, &'static str>;

impl Conversion {
    fn read(conn: &Connection) -> Result<Self> {
        let mut conversion = Self::default();
        let channels = conversion.channels(Row::all(conn, "notification")?);
        let mut links = HashMap::<i64, Vec<String>>::new();
        for link in Row::all(conn, "monitor_notification")? {
            let ids = link.integer("monitor_id").zip(link.integer("notification_id"));
            if let Some((monitor, names)) = ids.and_then(|(monitor, id)| Some((monitor, channels.get(&id)?))) {
                links.entry(monitor).or_default().extend(names.iter().cloned());
            }
        }
        let related = Related {
            proxies: Row::by_id(conn, "proxy")?
                .into_iter()
                .filter(|(_, proxy)| proxy.flag("active"))
                .collect(),
            docker_hosts: Row::by_id(conn, "docker_host")?,
        };
        conversion.monitors(&Row::all(conn, "monitor")?, &links, &related);
        Ok(conversion)
    }

    fn skip(&mut self, item: &'static str, name: String, reason: impl Into<String>) {
        self.skipped.push(Remark {
            item,
            name,
            reason: reason.into(),
        });
    }

    fn channels(&mut self, rows: Vec<Row>) -> HashMap<i64, Vec<String>> {
        let mut taken = HashSet::new();
        let mut imported = HashMap::new();
        for row in rows {
            let title = row.text("name").unwrap_or_else(|| "Notification".into());
            let config = row
                .text("config")
                .and_then(|config| serde_json::from_str(&config).ok())
                .unwrap_or(Value::Null);
            let Channel {
                kind,
                destinations,
                mut remarks,
            } = match channel(&config) {
                Ok(channel) => channel,
                Err(reason) => {
                    self.skip("notification", title, reason);
                    continue;
                }
            };
            if row.flag("is_default") {
                remarks.push("was added to new monitors by default: turn this on again in its settings");
            }
            let mut names = Vec::new();
            for secrets in destinations {
                let name = unique(&mut taken, title.trim().chars().take(MAX_NAME_CHARS).collect());
                if let Some((field, _)) = secrets.iter().find(|(field, value)| !field.valid(value)) {
                    self.skip("notification", name, format!("invalid {}", field.code()));
                    continue;
                }
                self.remark("notification", &name, &remarks);
                names.push(name.clone());
                self.notifications.push(NotificationInput {
                    name,
                    kind,
                    url: None,
                    secrets: secrets
                        .into_iter()
                        .map(|(field, value)| (field, SecretInput::Plain(value)))
                        .collect(),
                    is_default: false,
                });
            }
            if let Some(id) = row.integer("id") {
                imported.insert(id, names);
            }
        }
        imported
    }

    fn remark(&mut self, item: &'static str, name: &str, reasons: &[&'static str]) {
        self.review.extend(reasons.iter().map(|reason| Remark {
            item,
            name: name.to_owned(),
            reason: (*reason).to_owned(),
        }));
    }

    fn monitors(&mut self, rows: &[Row], links: &HashMap<i64, Vec<String>>, related: &Related) {
        let by_id = rows
            .iter()
            .filter_map(|row| Some((row.integer("id")?, row)))
            .collect::<HashMap<_, _>>();
        let mut taken = HashSet::new();
        let names = rows
            .iter()
            .filter_map(|row| {
                let name = row.text("name").unwrap_or_else(|| "Monitor".into());
                Some((row.integer("id")?, unique(&mut taken, name.trim().to_owned())))
            })
            .collect::<HashMap<_, _>>();
        for row in rows {
            let Some((id, name)) = row.integer("id").and_then(|id| Some((id, names.get(&id)?))) else {
                continue;
            };
            let ancestors = ancestors(row, &by_id);
            let mut converted = match convert(row, related) {
                Ok(converted) => converted,
                Err(reason) => {
                    self.skip("monitor", name.clone(), reason);
                    continue;
                }
            };
            let is_group = converted.kind["type"] == "group";
            let mut parent = ancestors.first().and_then(|row| names.get(&row.integer("id")?));
            if is_group && ancestors.len() >= MAX_GROUP_DEPTH {
                parent = None;
                converted
                    .remarks
                    .push("moved to the top level: groups nest up to five levels");
            }
            let (timing, adjusted) = timing(row);
            if adjusted {
                converted.remarks.push("timing brought within the supported range");
            }
            let mut document = json!({
                "name": name,
                "description": row.text("description"),
                // Kuma does not run the children of a paused group.
                "active": !converted.paused
                    && row.flag("active")
                    && ancestors.iter().all(|group| group.flag("active")),
                "kind": converted.kind,
                "parent": parent,
                "upside_down": row.flag("upside_down"),
                "expiry_notification": converted.kind["spec"].get("url").or(converted.kind["spec"].get("http")).is_some()
                    && row.flag("expiry_notification"),
                "notifications": links.get(&id).cloned().unwrap_or_default(),
            });
            let fields = document.as_object_mut().expect("the document is an object");
            fields.extend(timing);
            if let Some(token) = converted.token {
                fields.insert("token".into(), json!(token));
            }
            match checked(document) {
                Ok(monitor) => {
                    self.remark("monitor", name, &converted.remarks);
                    self.monitors.push(monitor);
                }
                Err(reason) => self.skip("monitor", name.clone(), reason),
            }
        }
    }
}

/// Reject here what the import would reject, so that one monitor never stops the others.
fn checked(document: Value) -> std::result::Result<MonitorInput, String> {
    let parse =
        || serde_json::from_value::<MonitorInput>(document.clone()).map_err(|_| "unsupported settings".to_owned());
    let monitor = parse()?
        .into_monitor(&OrgScope { org_id: 0 }, None, 0, Vec::new())
        .and_then(|monitor| validate(&monitor).map_err(Error::Validation));
    match monitor {
        Ok(_) => parse(),
        Err(Error::Validation(errors)) => {
            let fields = errors.iter().map(|error| error.field).collect::<Vec<_>>();
            Err(format!("unsupported value: {}", fields.join(", ")))
        }
        Err(_) => Err("unsupported settings".into()),
    }
}

fn unique(taken: &mut HashSet<String>, name: String) -> String {
    let mut candidate = name.clone();
    let mut copy = 2;
    while !taken.insert(candidate.clone()) {
        candidate = format!("{name} ({copy})");
        copy += 1;
    }
    candidate
}

/// The nearest group comes first.
fn ancestors<'a>(row: &'a Row, by_id: &HashMap<i64, &'a Row>) -> Vec<&'a Row> {
    let mut chain = Vec::new();
    let mut current = row;
    while let Some(parent) = current.integer("parent").and_then(|id| by_id.get(&id).copied()) {
        if parent.text("type").as_deref() != Some("group") || chain.len() == by_id.len() {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

fn timing(row: &Row) -> (Map<String, Value>, bool) {
    let number = |column| row.integer(column).unwrap_or(0);
    let wanted = [
        ("interval", number("interval"), 20, 86_400),
        ("retry_interval", number("retry_interval"), 20, 86_400),
        ("max_retries", number("maxretries"), 0, 10),
        ("resend_interval", number("resend_interval"), 0, 1000),
    ];
    let interval = wanted[0].1.clamp(20, 86_400);
    let mut adjusted = false;
    let mut fields = Map::new();
    for (name, value, min, max) in wanted {
        let value = if name == "retry_interval" && value == 0 {
            interval
        } else {
            value
        };
        adjusted |= !(min..=max).contains(&value);
        fields.insert(name.into(), json!(value.clamp(min, max)));
    }
    let limit = i64::from(timeout_limit(interval as u32));
    let timeout = Some(number("timeout")).filter(|timeout| *timeout > 0).unwrap_or(limit);
    fields.insert("timeout".into(), json!(timeout.clamp(1, limit)));
    (fields, adjusted)
}

fn convert(row: &Row, related: &Related) -> Conversions<Converted> {
    let host = || row.text("hostname").map(|host| host.trim().to_owned());
    let mut converted = match row.text("type").as_deref().unwrap_or_default() {
        "http" => Converted::new("http", http(row, related)?),
        "keyword" => Converted::new(
            "keyword",
            json!({
                "http": http(row, related)?,
                "check": {"keyword": row.text("keyword").unwrap_or_default(), "inverted": row.flag("invert_keyword")},
            }),
        ),
        "json-query" => json_query(row, related)?,
        "dns" => Converted::new(
            "dns",
            json!({
                "host": host(),
                "record_type": row.text("dns_resolve_type").unwrap_or_else(|| "A".into()),
                "servers": row.text("dns_resolve_server").unwrap_or_else(|| "1.1.1.1".into()),
                "port": row.port(Some(53)),
            }),
        ),
        "port" => Converted::new("port", json!({"host": host(), "port": row.port(None)})),
        "ping" => Converted::new(
            "ping",
            json!({"host": host(), "packet_count": row.integer("ping_count").filter(|count| *count > 0).unwrap_or(3)}),
        ),
        "group" => Converted::unit("group"),
        "push" => {
            let token = row.text("push_token").ok_or("the push token is missing")?;
            let mut converted = Converted::unit("push");
            converted.token = Some(format!("sp_{token}"));
            converted
                .remarks
                .push("change its sender: new address, and the old token prefixed with sp_");
            converted
        }
        "smtp" => Converted::new(
            "smtp",
            json!({
                "host": host(),
                "port": row.port(Some(25)),
                "tls": match row.text("smtp_security").as_deref() {
                    Some("secure") => "implicit_tls",
                    Some("starttls") => "starttls",
                    _ => "plain",
                },
            }),
        ),
        "snmp" => snmp(row)?,
        "radius" => Converted::new(
            "radius",
            json!({
                "host": host(),
                "port": row.port(Some(1812)),
                "username": row.text("radius_username"),
                "password": row.text("radius_password"),
                "shared_secret": row.text("radius_secret"),
            }),
        ),
        "websocket-upgrade" => Converted::new(
            "websocket-upgrade",
            json!({"url": row.text("url"), "subprotocol": row.text("ws_subprotocol")}),
        ),
        kind @ ("mysql" | "postgres" | "redis") => database(row, kind)?,
        "docker" => docker(row, related),
        "globalping" => globalping(row)?,
        "tailscale-ping" => {
            let mut converted = Converted::new("tailscale-ping", json!({"host": host()}));
            converted.remarks.push(
                "declare the tailscaled socket in STATUS_PAGE_TAILSCALE_SOCKET, and prefer an address to a short name",
            );
            converted
        }
        kind @ ("steam" | "gamedig") => {
            let game = row.text("game").unwrap_or_default();
            let protocol = match (kind, game.as_str()) {
                ("steam", _) => "source",
                (_, "minecraft") => "minecraft",
                // Their query port is the game port. Many other games answer on another one.
                (_, "counterstrike2" | "csgo" | "css" | "cs16" | "tf2" | "teamfortress2" | "garrysmod" | "gmod") => {
                    "source"
                }
                _ => return Err("create it again with the query port of the game"),
            };
            let mut converted = Converted::new(
                "game-server",
                json!({"host": host(), "port": row.port(None), "protocol": protocol}),
            );
            if kind == "steam" {
                converted
                    .remarks
                    .push("the server is asked directly, instead of the list kept by Steam");
            }
            converted
        }
        _ => return Err(NO_EQUIVALENT),
    };
    if row
        .text("conditions")
        .is_some_and(|conditions| conditions.trim() != "[]")
    {
        converted.remarks.push("its conditions were not imported");
    }
    Ok(converted)
}

fn http(row: &Row, related: &Related) -> Conversions<Value> {
    let mut url = row
        .text("url")
        .and_then(|url| Url::parse(url.trim()).ok())
        .ok_or("invalid address")?;
    // Never sent to the server, and refused by the import.
    url.set_fragment(None);
    let mut headers = Map::new();
    if let Some(text) = row.text("headers") {
        let parsed: Map<String, Value> = serde_json::from_str(&text).map_err(|_| "invalid headers")?;
        for (name, value) in parsed {
            headers.insert(
                name.to_ascii_lowercase(),
                match value {
                    Value::String(_) => value,
                    other => json!(other.to_string()),
                },
            );
        }
    }
    let body = row.text("body");
    if body.is_some() {
        let content_type = match row.text("http_body_encoding").as_deref() {
            None | Some("json") => "application/json",
            Some("xml") => "text/xml; charset=utf-8",
            Some(_) => return Err("form bodies are not converted"),
        };
        headers.entry("content-type").or_insert_with(|| json!(content_type));
    }
    let mut basic_auth = Value::Null;
    match row.text("auth_method").as_deref() {
        None => {}
        Some("basic") => {
            basic_auth = json!({
                "username": row.text("basic_auth_user").unwrap_or_default(),
                "password": row.text("basic_auth_pass").unwrap_or_default(),
            });
        }
        Some("bearer") => {
            let token = row.text("bearer_token").unwrap_or_default();
            headers.insert("authorization".into(), json!(format!("Bearer {token}")));
        }
        Some(_) => return Err("this authentication method is not supported"),
    }
    let mut proxy = Value::Null;
    if let Some(found) = row.integer("proxy_id").and_then(|id| related.proxies.get(&id)) {
        proxy = json!({"scheme": found.text("protocol"), "host": found.text("host"), "port": found.port(None)});
        if found.flag("auth") {
            proxy["auth"] = json!({"username": found.text("username"), "password": found.text("password")});
        }
    }
    let codes = row
        .text("accepted_statuscodes_json")
        .and_then(|codes| serde_json::from_str::<Vec<String>>(&codes).ok())
        .unwrap_or_else(|| vec!["200-299".into()]);
    Ok(json!({
        "url": url,
        "method": row.text("method").unwrap_or_else(|| "GET".into()),
        "headers": headers,
        "body": body,
        "basic_auth": basic_auth,
        "accepted_status_codes": codes,
        "max_redirects": row.integer("maxredirects").unwrap_or(10).clamp(0, 255),
        "ignore_tls": row.flag("ignore_tls"),
        "proxy": proxy,
    }))
}

fn json_query(row: &Row, related: &Related) -> Conversions<Converted> {
    let operator = row.text("json_path_operator").unwrap_or_else(|| "==".into());
    let path = json_path(&row.text("json_path").unwrap_or_else(|| "$".into()))
        .ok_or("rewrite its JSONata expression in JSONPath")?;
    let expected = row.text("expected_value").unwrap_or_default();
    // Kuma stores text. The comparison here distinguishes "200" from 200.
    let expected = if operator == "contains" {
        json!(expected)
    } else {
        scalar(&expected)
    };
    let guessed = !expected.is_string();
    let mut converted = Converted::new(
        "json-query",
        json!({
            "http": http(row, related)?,
            "check": {"path": path, "operator": operator, "expected": expected},
        }),
    );
    if guessed {
        converted
            .remarks
            .push("the expected value is compared as a number or a boolean, not as text");
    }
    Ok(converted)
}

fn scalar(text: &str) -> Value {
    serde_json::from_str(text)
        .ok()
        .filter(|value: &Value| value.is_number() || value.is_boolean())
        .unwrap_or_else(|| json!(text))
}

/// Plain member access reads the same in JSONata and JSONPath. Nothing else is translated.
fn json_path(expression: &str) -> Option<String> {
    let path = expression.trim();
    let path = path.strip_prefix('$').unwrap_or(path);
    let path = path.strip_prefix('.').unwrap_or(path);
    if path.is_empty() {
        return Some("$".into());
    }
    let member = |(index, segment): (usize, &str)| {
        let (name, indexes) = segment.split_at(segment.find('[').unwrap_or(segment.len()));
        let named = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        let indexed = indexes.is_empty()
            || indexes
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .is_some_and(|rest| {
                    rest.split("][")
                        .all(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                });
        indexed && (named || (index == 0 && name.is_empty()))
    };
    let separator = if path.starts_with('[') { "" } else { "." };
    path.split('.')
        .enumerate()
        .all(member)
        .then(|| format!("${separator}{path}"))
}

fn snmp(row: &Row) -> Conversions<Converted> {
    if row.text("json_path").is_some_and(|path| path.trim() != "$") {
        return Err("rewrite its JSONata expression as a condition");
    }
    let operator = match row.text("json_path_operator").as_deref() {
        None | Some("==") => "equals",
        Some("contains") => "contains",
        Some("<") => "lt",
        Some("<=") => "le",
        Some(">") => "gt",
        Some(">=") => "ge",
        Some(_) => return Err("its comparison operator is not supported"),
    };
    let expected = row.text("expected_value").unwrap_or_default();
    let value = if operator == "contains" {
        json!(expected)
    } else {
        scalar(&expected)
    };
    let mut spec = json!({
        "host": row.text("hostname"),
        "port": row.port(Some(161)),
        "oid": row.text("snmp_oid"),
        "condition": {"operator": operator, "value": value},
    });
    let (version, credential, column) = match row.text("snmp_version").as_deref() {
        Some("1") => ("v1", "community", "radius_password"),
        Some("3") => ("v3", "security_name", "snmp_v3_username"),
        _ => ("v2c", "community", "radius_password"),
    };
    spec["version"] = json!(version);
    // Kuma keeps the community in its RADIUS password column.
    spec[credential] = json!(row.text(column));
    if version == "v3" {
        spec["security"] = json!("noAuthNoPriv");
    }
    Ok(Converted::new("snmp", spec))
}

fn globalping(row: &Row) -> Conversions<Converted> {
    let measurement = row.text("subtype").unwrap_or_default();
    let target = match measurement.as_str() {
        "http" => {
            let mut url = row
                .text("url")
                .and_then(|url| Url::parse(url.trim()).ok())
                .ok_or("invalid address")?;
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        "dns" if row.text("dns_resolve_type").is_some_and(|kind| kind != "A") => {
            return Err("only the A record can be checked through Globalping");
        }
        _ => row.text("hostname").unwrap_or_default(),
    };
    let mut converted = Converted::new(
        "globalping",
        json!({"measurement": measurement, "target": target, "location": row.text("location")}),
    );
    converted
        .remarks
        .push("only the target and the location were kept; add the Globalping token to the monitor if you use one");
    Ok(converted)
}

fn docker(row: &Row, related: &Related) -> Converted {
    let address = row
        .integer("docker_host")
        .and_then(|id| related.docker_hosts.get(&id))
        .filter(|host| host.text("docker_type").as_deref() == Some("tcp"))
        .and_then(|host| host.text("docker_daemon"))
        .map(|address| address.trim().replacen("tcp://", "http://", 1));
    let remark = if address.is_some() {
        "a Docker address that needs a client certificate is not supported"
    } else {
        "declare the Docker socket in STATUS_PAGE_DOCKER_SOCKET, or give the address of a read-only proxy"
    };
    let mut converted = Converted::new(
        "docker",
        json!({"container": row.text("docker_container"), "url": address}),
    );
    converted.remarks.push(remark);
    converted
}

fn database(row: &Row, kind: &str) -> Conversions<Converted> {
    let url = row
        .text("database_connection_string")
        .and_then(|url| Url::parse(url.trim()).ok())
        .ok_or("its connection string is not an address")?;
    let password = url.password().map(decoded);
    let encrypted = url.scheme() == "rediss";
    let secured = encrypted || password.is_some();
    let name = decoded(url.path().trim_matches('/'));
    let mut spec = json!({
        "host": url.host_str(),
        "tls": {"mode": if secured { "verified" } else { "plain" }},
        "username": Some(decoded(url.username())).filter(|name| !name.is_empty()),
        "password": password,
    });
    if let Some(port) = url.port() {
        spec["port"] = json!(port);
    }
    spec["database"] = match kind {
        "redis" => json!(name.parse::<u32>().unwrap_or(0)),
        _ => json!(name),
    };
    let mut converted = Converted::new(kind, spec);
    if secured && !encrypted {
        converted.paused = true;
        converted
            .remarks
            .push("paused: a password is only sent over verified TLS, turn it on in the server first");
    }
    if row
        .text("database_query")
        .is_some_and(|query| !query.trim().trim_end_matches(';').eq_ignore_ascii_case("select 1"))
    {
        converted.remarks.push("its query was replaced with a connection test");
    }
    Ok(converted)
}

fn decoded(part: &str) -> String {
    let plain = part.replace('+', "%2B").replace('&', "%26").replace('=', "%3D");
    form_urlencoded::parse(plain.as_bytes())
        .next()
        .map_or_else(String::new, |(text, _)| text.into_owned())
}

struct Channel {
    kind: Kind,
    /// One Kuma email channel can list several addresses.
    destinations: Vec<BTreeMap<Field, Secret>>,
    remarks: Vec<&'static str>,
}

fn channel(config: &Value) -> Conversions<Channel> {
    let text = |key: &str| match &config[key] {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let one = |kind, fields: &[(Field, String)]| Channel {
        kind,
        destinations: vec![fields
            .iter()
            .map(|(field, value)| (*field, Secret::new(value.as_str())))
            .collect()],
        remarks: Vec::new(),
    };
    Ok(match text("type").as_str() {
        "webhook" => {
            if text("httpMethod").eq_ignore_ascii_case("get") {
                return Err("only POST webhooks are supported");
            }
            let mut channel = one(Kind::Webhook, &[(Field::Url, text("webhookURL"))]);
            channel
                .remarks
                .push("the JSON it sends differs from Kuma's, and additional headers were not imported");
            channel
        }
        "discord" => {
            let mut url = text("discordWebhookUrl");
            if text("discordChannelType") == "postToThread" {
                url = format!("{url}?thread_id={}", text("threadId"));
            }
            one(Kind::Discord, &[(Field::Url, url)])
        }
        "slack" => one(Kind::Slack, &[(Field::Url, text("slackwebhookURL"))]),
        "teams" => one(Kind::Teams, &[(Field::Url, text("webhookUrl"))]),
        "GoogleChat" => one(Kind::GoogleChat, &[(Field::Url, text("googleChatWebhookURL"))]),
        "mattermost" => one(Kind::Mattermost, &[(Field::Url, text("mattermostWebhookUrl"))]),
        "gotify" => one(
            Kind::Gotify,
            &[
                (Field::Server, text("gotifyserverurl")),
                (Field::AppToken, text("gotifyapplicationToken")),
            ],
        ),
        "pushover" => one(
            Kind::Pushover,
            &[
                (Field::AppToken, text("pushoverapptoken")),
                (Field::UserKey, text("pushoveruserkey")),
            ],
        ),
        "matrix" => one(
            Kind::Matrix,
            &[
                (Field::Server, text("homeserverUrl")),
                (Field::AccessToken, text("accessToken")),
                (Field::RoomId, text("internalRoomId")),
            ],
        ),
        "telegram" => {
            let server = text("telegramServerUrl");
            if !matches!(server.trim_end_matches('/'), "" | "https://api.telegram.org") {
                return Err("custom Telegram servers are not supported");
            }
            one(
                Kind::Telegram,
                &[
                    (Field::BotToken, text("telegramBotToken")),
                    (Field::ChatId, text("telegramChatID")),
                ],
            )
        }
        "ntfy" => {
            let mut fields = vec![
                (Field::Server, text("ntfyserverurl")),
                (Field::Topic, text("ntfytopic")),
            ];
            match text("ntfyAuthenticationMethod").as_str() {
                "" | "none" => {}
                "accessToken" => fields.push((Field::Token, text("ntfyaccesstoken"))),
                _ => return Err("ntfy needs an access token instead of a password"),
            }
            one(Kind::Ntfy, &fields)
        }
        "smtp" => {
            let recipients = ["smtpTo", "smtpCC", "smtpBCC"].map(text).join(",");
            let destinations = recipients
                .split(',')
                .map(str::trim)
                .filter(|address| !address.is_empty())
                .map(|address| BTreeMap::from([(Field::Recipient, Secret::new(address))]))
                .collect::<Vec<_>>();
            if destinations.is_empty() {
                return Err("it has no recipient");
            }
            Channel {
                kind: Kind::Email,
                destinations,
                remarks: vec!["emails are sent by the server set in the platform settings, not by Kuma's"],
            }
        }
        _ => return Err(NO_EQUIVALENT),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_member_access_becomes_a_json_path() {
        for (jsonata, path) in [
            ("$", "$"),
            ("status", "$.status"),
            ("$.data.items[0].state", "$.data.items[0].state"),
            ("$[1][2].ok", "$[1][2].ok"),
        ] {
            assert_eq!(json_path(jsonata).as_deref(), Some(path));
        }
        for expression in [
            "$count(items)",
            "services[name = 'api'].up",
            "a..b",
            "a.*",
            "a[]",
            "a + b",
        ] {
            assert_eq!(json_path(expression), None, "{expression}");
        }
    }

    #[test]
    fn connection_string_credentials_are_decoded() {
        assert_eq!(decoded("a%40b+c&d=e"), "a@b+c&d=e");
    }
}
