//! Validated configuration model. It does no I/O: `source` loads it from a
//! file today, and another source (database, API) can build the same model.

use crate::error::{fail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

pub const CONFIG_VERSION: u32 = 1;
pub const RESERVED_SLUGS: [&str; 6] = ["api", "admin", "data", "status", "index", "pages"];
pub const MAX_TENANTS: usize = 32;
pub const MAX_SERVICES_PER_TENANT: usize = 100;
pub const MAX_PAGE_HOSTS: usize = 64;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub enabled: bool,
    #[serde(default = "default_schema")]
    pub schema: String,
    pub database_cert_sha256: String,
    pub state_dir: PathBuf,
    pub public_dir: PathBuf,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_freshness")]
    pub kuma_max_age_seconds: i64,
    #[serde(default = "default_freshness")]
    pub stale_after_seconds: i64,
    pub spool_files: usize,
    pub spool_bytes: u64,
    pub spool_age_seconds: i64,
    pub flush_per_run: usize,
    #[serde(default = "default_retention")]
    pub retention_days: i32,
    pub purge_batch: i64,
    #[serde(default)]
    pub serve: ServeConfig,
    pub tenants: Vec<Tenant>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServeConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_connections")]
    pub max_connections: usize,
    /// Optional: also serve the static page, per host name.
    #[serde(default)]
    pub page: Option<PageConfig>,
}

impl Default for ServeConfig {
    fn default() -> Self {
        ServeConfig {
            listen: default_listen(),
            max_connections: default_connections(),
            page: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageConfig {
    /// Directory holding index.html, status.js, status-config.js, ...
    pub dir: PathBuf,
    /// Host name (no port) -> tenant slug.
    pub hosts: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tenant {
    pub slug: String,
    pub name: String,
    /// Exact HTTPS origin allowed by CORS on `/<slug>.json`, when the page
    /// is hosted elsewhere. Omit it when the page is served by `serve`.
    #[serde(default)]
    pub origin: Option<String>,
    pub probes: Vec<Probe>,
}

/// Probe kinds. New kinds (TCP, DNS, ...) are new variants: existing
/// configurations stay valid.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Probe {
    Http(HttpProbe),
    Kuma(KumaProbe),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpProbe {
    pub id: String,
    pub name: String,
    pub url: String,
}

/// Reads monitors from a published Uptime Kuma status page.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KumaProbe {
    pub status_url: String,
    pub monitors: Vec<Monitor>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    pub id: String,
    pub name: String,
    pub monitor_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Service<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub source: &'static str,
}

fn default_schema() -> String {
    "status".into()
}
fn default_timeout() -> u64 {
    8
}
fn default_freshness() -> i64 {
    300
}
fn default_retention() -> i32 {
    90
}
fn default_listen() -> String {
    "127.0.0.1:8787".into()
}
fn default_connections() -> usize {
    16
}

impl Tenant {
    /// Services in display order, the order of the probes.
    pub fn services(&self) -> Vec<Service<'_>> {
        let mut out = Vec::new();
        for probe in &self.probes {
            match probe {
                Probe::Http(p) => out.push(Service {
                    id: &p.id,
                    name: &p.name,
                    source: "http",
                }),
                Probe::Kuma(p) => out.extend(p.monitors.iter().map(|m| Service {
                    id: &m.id,
                    name: &m.name,
                    source: "kuma",
                })),
            }
        }
        out
    }
}

pub fn valid_slug(slug: &str) -> bool {
    let b = slug.as_bytes();
    (1..=63).contains(&b.len())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
        && !RESERVED_SLUGS.contains(&slug)
        // `<a>-history.json` must never be another tenant's current file.
        && !slug.ends_with("-history")
}

fn valid_service_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

fn valid_name(name: &str) -> bool {
    (1..=100).contains(&name.chars().count()) && name.trim() == name && !name.chars().any(char::is_control)
}

pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.contains("..")
        && !host.starts_with(['.', '-'])
        && host
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-')
}

fn split_authority(rest: &str) -> (&str, &str) {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    (&rest[..end], &rest[end..])
}

fn host_and_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(inner) = authority.strip_prefix('[') {
        let (host, rest) = inner.split_once(']')?;
        let port = match rest {
            "" => None,
            _ => Some(rest.strip_prefix(':')?.parse().ok()?),
        };
        return (host == "::1").then(|| ("[::1]".to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_ascii_lowercase(), Some(port.parse().ok().filter(|p| *p > 0)?))),
        None => Some((authority.to_ascii_lowercase(), None)),
    }
}

/// HTTPS only, plain HTTP limited to the loopback; no user info, no fragment.
pub fn permitted_url(url: &str) -> bool {
    if url.len() > 2048 || url.contains('#') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let (https, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (_, Some(rest)) => (false, rest),
        _ => return false,
    };
    let (authority, _) = split_authority(rest);
    if authority.contains('@') {
        return false;
    }
    match host_and_port(authority) {
        Some((host, _)) if host == "[::1]" || host == "127.0.0.1" || host == "localhost" => true,
        Some((host, _)) => https && valid_host(&host),
        None => false,
    }
}

/// `(origin, slug)` of a Kuma status page URL: `/status/<slug>[/]`, no query.
pub fn kuma_parts(url: &str) -> Option<(String, String)> {
    if !permitted_url(url) {
        return None;
    }
    let scheme_end = url.find("://")? + 3;
    let (authority, path) = split_authority(&url[scheme_end..]);
    let slug = path.strip_prefix("/status/")?;
    let slug = slug.strip_suffix('/').unwrap_or(slug);
    let ok = !slug.is_empty()
        && slug
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
    ok.then(|| (format!("{}{}", &url[..scheme_end], authority), slug.to_owned()))
}

pub fn valid_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("https://") else {
        return false;
    };
    !authority.contains(['/', '?', '#', '@'])
        && authority.bytes().all(|c| !c.is_ascii_uppercase())
        && host_and_port(authority).is_some_and(|(host, _)| valid_host(&host))
}

pub fn valid_schema(schema: &str) -> bool {
    schema == "status"
        || schema.strip_prefix("status_").is_some_and(|rest| {
            (1..=40).contains(&rest.len())
                && rest
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        })
}

pub fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn bound<T: PartialOrd>(value: T, low: T, high: T) -> Result<()> {
    if low <= value && value <= high {
        Ok(())
    } else {
        fail("invalid bound")
    }
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir))
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            return fail("unsupported configuration version");
        }
        bound(self.timeout_seconds, 1, 30)?;
        bound(self.kuma_max_age_seconds, 1, 86_400)?;
        bound(self.stale_after_seconds, 60, 3600)?;
        bound(self.spool_files, 1, 1440)?;
        bound(self.spool_bytes, 65_536, 16_777_216)?;
        bound(self.spool_age_seconds, 300, 86_400)?;
        bound(self.flush_per_run, 1, 16)?;
        bound(self.retention_days, 30, 400)?;
        bound(self.purge_batch, 1, 256)?;
        bound(self.serve.max_connections, 1, 64)?;
        self.serve
            .listen
            .parse::<SocketAddr>()
            .or_code("invalid listen address")?;
        if !valid_schema(&self.schema) {
            return fail("invalid schema");
        }
        if self.enabled && !valid_fingerprint(&self.database_cert_sha256) {
            return fail("approved TLS fingerprint required");
        }
        if !absolute(&self.state_dir) || !absolute(&self.public_dir) {
            return fail("directories must be absolute");
        }
        if self.state_dir == self.public_dir || self.public_dir.starts_with(self.spool_dir()) {
            return fail("public directory must be separate");
        }
        if self.tenants.is_empty() || self.tenants.len() > MAX_TENANTS {
            return fail("invalid tenant count");
        }
        let mut slugs = BTreeSet::new();
        for tenant in &self.tenants {
            if !valid_slug(&tenant.slug) || !slugs.insert(tenant.slug.as_str()) {
                return fail("invalid or duplicate tenant");
            }
            if !valid_name(&tenant.name) || tenant.origin.as_deref().is_some_and(|o| !valid_origin(o)) {
                return fail("invalid tenant name or origin");
            }
            let services = tenant.services();
            if services.is_empty() || services.len() > MAX_SERVICES_PER_TENANT {
                return fail("invalid service count");
            }
            let mut ids = BTreeSet::new();
            for service in &services {
                if !valid_service_id(service.id) || !ids.insert(service.id) || !valid_name(service.name) {
                    return fail("invalid or duplicate service");
                }
            }
            for probe in &tenant.probes {
                match probe {
                    Probe::Http(p) if !permitted_url(&p.url) => return fail("invalid HTTP probe URL"),
                    Probe::Kuma(p) if kuma_parts(&p.status_url).is_none() => return fail("invalid Kuma status URL"),
                    Probe::Kuma(p) if p.monitors.is_empty() || p.monitors.iter().any(|m| m.monitor_id == 0) => {
                        return fail("invalid Kuma monitors")
                    }
                    _ => {}
                }
            }
        }
        if let Some(page) = &self.serve.page {
            if !absolute(&page.dir) || page.hosts.is_empty() || page.hosts.len() > MAX_PAGE_HOSTS {
                return fail("invalid page configuration");
            }
            if page
                .hosts
                .iter()
                .any(|(host, slug)| !valid_host(host) || !slugs.contains(slug.as_str()))
            {
                return fail("invalid page host");
            }
        }
        Ok(())
    }

    pub fn tenant(&self, slug: &str) -> Option<&Tenant> {
        self.tenants.iter().find(|t| t.slug == slug)
    }

    pub fn spool_dir(&self) -> PathBuf {
        self.state_dir.join("spool")
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const EXAMPLE: &str = include_str!("../examples/config.example.json");

    pub fn example() -> Config {
        serde_json::from_str(EXAMPLE).unwrap()
    }

    #[test]
    fn container_example_matches_the_image_layout() {
        let config: Config = serde_json::from_str(include_str!("../examples/config.container.json")).unwrap();
        config.validate().unwrap();
        assert_eq!(config.serve.listen, "0.0.0.0:8787");
        assert_eq!(config.state_dir, std::path::Path::new("/var/lib/status-page"));
        let page = config.serve.page.as_ref().unwrap();
        assert_eq!(page.dir, std::path::Path::new("/usr/share/status-page/web"));
        assert_eq!(page.hosts["status.example.com"], "acme");
        assert_eq!(config.tenants.len(), example().tenants.len());
    }

    #[test]
    fn example_is_valid_and_disabled() {
        let config = example();
        config.validate().unwrap();
        assert!(!config.enabled);
        assert_eq!(config.retention_days, 90);
        assert_eq!(config.tenants.len(), 2);
        let sources: Vec<_> = config.tenants[0].services().iter().map(|s| s.source).collect();
        assert_eq!(sources, ["http", "http", "kuma", "kuma"]);
    }

    #[test]
    fn bounds_are_enforced() {
        let mutations: Vec<fn(&mut Config)> = vec![
            |c| c.version = 2,
            |c| c.spool_files = 1441,
            |c| c.spool_bytes = 16_777_217,
            |c| c.flush_per_run = 17,
            |c| c.purge_batch = 257,
            |c| c.retention_days = 29,
            |c| c.retention_days = 401,
            |c| c.timeout_seconds = 31,
            |c| c.stale_after_seconds = 59,
            |c| c.schema = "public".into(),
            |c| c.serve.max_connections = 65,
            |c| c.serve.listen = "localhost".into(),
            |c| c.public_dir = "relative".into(),
            |c| c.public_dir = c.state_dir.join("spool/x"),
            |c| {
                c.enabled = true;
                c.database_cert_sha256 = "REPLACE".into()
            },
            |c| c.tenants.clear(),
            |c| c.tenants[0].slug = "api".into(),
            |c| c.tenants[0].slug = "acme-history".into(),
            |c| c.tenants[0].slug = "-bad".into(),
            |c| c.tenants[0].origin = Some("http://status.example.com".into()),
            |c| c.tenants[0].origin = Some("https://status.example.com/path".into()),
            |c| c.tenants[0].origin = Some("https://user@status.example.com".into()),
            |c| c.tenants[0].name = " padded".into(),
            |c| c.tenants[0].probes.clear(),
            |c| {
                let copy = c.tenants[0].clone();
                c.tenants.push(copy)
            },
            |c| {
                let copy = c.tenants[0].probes[0].clone();
                c.tenants[0].probes.push(copy)
            },
            |c| set_http(c, |p| p.url = "http://example.com/".into()),
            |c| set_http(c, |p| p.url = "https://user:pw@example.com/".into()),
            |c| set_http(c, |p| p.url = "https://example.com/#x".into()),
            |c| set_kuma(c, |p| p.status_url = "https://kuma.example.com/status/a?b".into()),
            |c| set_kuma(c, |p| p.monitors[0].monitor_id = 0),
            |c| c.serve.page = Some(page("/srv/page", "status.example.com", "unknown")),
            |c| c.serve.page = Some(page("/srv/page", "Status.example.com", "acme")),
            |c| c.serve.page = Some(page("page", "status.example.com", "acme")),
        ];
        for (index, mutate) in mutations.iter().enumerate() {
            let mut config = example();
            mutate(&mut config);
            assert!(config.validate().is_err(), "mutation {index} accepted");
        }
    }

    pub fn page(dir: &str, host: &str, slug: &str) -> PageConfig {
        PageConfig {
            dir: dir.into(),
            hosts: [(host.to_owned(), slug.to_owned())].into(),
        }
    }

    fn set_http(config: &mut Config, change: fn(&mut HttpProbe)) {
        for probe in &mut config.tenants[0].probes {
            if let Probe::Http(p) = probe {
                return change(p);
            }
        }
        panic!("no HTTP probe in the example");
    }

    fn set_kuma(config: &mut Config, change: fn(&mut KumaProbe)) {
        for probe in &mut config.tenants[0].probes {
            if let Probe::Kuma(p) = probe {
                return change(p);
            }
        }
        panic!("no Kuma probe in the example");
    }

    #[test]
    fn urls_and_origins() {
        assert!(permitted_url("https://www.example.com/"));
        assert!(permitted_url("http://127.0.0.1:8080/x"));
        assert!(permitted_url("http://[::1]:8080/x"));
        assert!(!permitted_url("http://example.com/"));
        assert!(!permitted_url("ftp://example.com/"));
        assert!(!permitted_url("https://a@example.com/"));
        assert_eq!(
            kuma_parts("https://kuma.example.com/status/acme"),
            Some(("https://kuma.example.com".into(), "acme".into()))
        );
        assert_eq!(kuma_parts("https://kuma.example.com/dashboard"), None);
        assert!(valid_origin("https://status.example.com:8443"));
        assert!(!valid_origin("https://Status.example.com"));
    }

    #[test]
    fn unknown_fields_and_probe_types_are_refused() {
        for (pointer, field, value) in [
            ("", "spool_dir", serde_json::json!("/tmp")),
            ("/tenants/0/probes/0", "extra", serde_json::json!(1)),
            ("/tenants/0/probes/0", "type", serde_json::json!("tcp")),
        ] {
            let mut document: serde_json::Value = serde_json::from_str(EXAMPLE).unwrap();
            document.pointer_mut(pointer).unwrap()[field] = value;
            assert!(serde_json::from_value::<Config>(document).is_err(), "{pointer}/{field}");
        }
    }
}
