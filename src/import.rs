use crate::crypto::{Key, Secret};
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::files;
use crate::monitor::wire::WireKind;
use crate::monitor::{timeout_limit, HttpSpec, Kind, Monitor, Timing};
use crate::store::pages::{shown, BarStyle, PageLayout, Theme};
use crate::store::{configuration, OrgScope, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufReader, Seek};
use std::path::Path;

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ImportCounts {
    pub monitors_created: usize,
    pub monitors_updated: usize,
    pub notifications_created: usize,
    pub notifications_updated: usize,
    pub pages_updated: usize,
    /// Slugs without a page in the organisation. An import creates no page.
    pub pages_skipped: Vec<String>,
}

pub async fn import(store: &Store, key: &Key, path: &Path) -> Result<ImportCounts> {
    let path = path.to_owned();
    let document = tokio::task::spawn_blocking(move || {
        let mut reader = BufReader::new(files::open_private(&path, false)?);
        if let Ok(document) = serde_json::from_reader(&mut reader) {
            return Ok(document);
        }
        // Preserve the typed parser's duplicate and unknown field checks. Inspect
        // rejected input only to give raw SQL imports a prominent field error.
        reader.rewind().or_code("invalid import JSON")?;
        let document = serde_json::from_reader(&mut reader).or_code("invalid import JSON")?;
        reject_legacy_queries(&document)?;
        Err(Error::Code("invalid import JSON"))
    })
    .await
    .or_code("import read task failed")??;
    configuration::apply(store, key, document).await
}

fn reject_legacy_queries(document: &Value) -> Result<()> {
    for monitor in document.get("monitors").and_then(Value::as_array).into_iter().flatten() {
        let kind = &monitor["kind"];
        if matches!(kind["type"].as_str(), Some("mysql" | "postgres" | "sqlserver"))
            && [&kind["spec"], &kind["spec"]["read"], monitor]
                .into_iter()
                .any(|object| {
                    ["query", "raw_query", "sql", "statement"]
                        .into_iter()
                        .any(|key| object.get(key).is_some())
                })
        {
            return Err(Error::Validation(vec![FieldError {
                field: "read",
                code: "use_relation_column_and_where_equal",
            }]));
        }
    }
    Ok(())
}

pub async fn export(scope: &OrgScope, store: &Store, key: &Key) -> Result<Value> {
    configuration::export(scope, store, key).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportDocument {
    #[serde(default = "default_organization")]
    pub organization: String,
    #[serde(default)]
    pub notifications: Vec<NotificationInput>,
    #[serde(default)]
    pub monitors: Vec<MonitorInput>,
    #[serde(default)]
    pub locations: BTreeMap<String, i64>,
    #[serde(default)]
    pub pages: Vec<PageAppearance>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageAppearance {
    pub slug: String,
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

fn default_organization() -> String {
    "default".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotificationInput {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: NotificationKind,
    pub url: SecretInput,
    #[serde(default, rename = "default")]
    pub is_default: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum NotificationKind {
    Webhook,
    Discord,
}

impl NotificationKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Discord => "discord",
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum SecretInput {
    Plain(Secret),
    Marker(SecretMarker),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretMarker {
    set: bool,
}

impl SecretInput {
    pub fn resolve(self, previous: Option<&Secret>, field: &'static str) -> Result<Secret> {
        match self {
            Self::Plain(value) => Ok(value),
            Self::Marker(marker) if marker.set => previous.cloned().ok_or_else(|| invalid(field)),
            Self::Marker(_) => Err(invalid(field)),
        }
    }

    pub fn retains_existing(&self) -> bool {
        matches!(self, Self::Marker(SecretMarker { set: true }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonitorInput {
    pub name: String,
    pub description: Option<String>,
    pub location: Option<String>,
    #[serde(default = "active")]
    pub active: bool,
    kind: WireKind<SecretInput>,
    interval: Option<u32>,
    retry_interval: Option<u32>,
    #[serde(default)]
    max_retries: u8,
    timeout: Option<u32>,
    #[serde(default)]
    resend_interval: u32,
    pub parent: Option<String>,
    #[serde(default)]
    upside_down: bool,
    #[serde(default)]
    expiry_notification: bool,
    pub notifications: Option<Vec<String>>,
    pub token: Option<SecretInput>,
}

fn active() -> bool {
    true
}

impl MonitorInput {
    pub fn into_monitor(
        mut self,
        scope: &OrgScope,
        previous: Option<&Monitor>,
        location_id: i64,
        notifications: Vec<i64>,
    ) -> Result<Monitor> {
        let prior_http = previous.and_then(|m| match &m.kind {
            Kind::Http(spec) | Kind::Keyword(spec, _) | Kind::JsonQuery(spec, _) => Some(spec),
            _ => None,
        });
        self.kind
            .split_websocket_query(|query| SecretInput::Plain(Secret::new(query)))?;
        let prior_phase5 = previous
            .map(|monitor| &monitor.kind)
            .filter(|kind| self.kind.is_same_phase5_target(kind));
        let kind = self
            .kind
            .map_secrets(
                |http| resolve_http(http, prior_http),
                |field, value| value.resolve(prior_phase5.and_then(|kind| kind.phase5_secret(field)), field),
            )?
            .into();
        let defaults = Timing::default();
        let interval = self.interval.unwrap_or(defaults.interval);
        Ok(Monitor {
            id: previous.map_or(0, |row| row.id),
            org_id: scope.org_id,
            name: self.name,
            description: self.description,
            active: self.active,
            location_id,
            kind,
            timing: Timing {
                interval,
                retry_interval: self.retry_interval.unwrap_or(interval),
                max_retries: self.max_retries,
                timeout: self.timeout.unwrap_or(defaults.timeout.min(timeout_limit(interval))),
                resend_interval: self.resend_interval,
            },
            parent: None,
            upside_down: self.upside_down,
            expiry_notification: self.expiry_notification,
            notifications,
        })
    }
}

fn resolve_http(mut input: HttpSpec<SecretInput>, previous: Option<&HttpSpec>) -> Result<HttpSpec> {
    if let Some(query) = input.url.query() {
        if input.query.is_some() {
            return Err(invalid("query"));
        }
        input.query = Some(SecretInput::Plain(Secret::new(query)));
        input.url.set_query(None);
    }
    let proxy_matches = previous.is_some_and(|prior| input.same_proxy(prior));
    let mut resolved = input.map_secrets(|field, value| {
        let prior = previous.filter(|_| !field.is_proxy() || proxy_matches);
        value.resolve(prior.and_then(|spec| spec.secret(field)), field.name())
    })?;
    let mut headers = std::collections::BTreeMap::new();
    for (name, value) in resolved.headers {
        if headers.insert(name.to_ascii_lowercase(), value).is_some() {
            return Err(invalid("headers"));
        }
    }
    resolved.headers = headers;
    Ok(resolved)
}
