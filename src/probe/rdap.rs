//! Registration expiry from the registry listed by IANA.

use super::{limited_body, ProbeCtx};
use crate::clock::DAY;
use crate::error::{Context, Result};
use crate::store::Store;
use crate::target_policy::host_key;
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::instrument::WithSubscriber;
use url::{Host, Url};

const IANA: &str = "https://data.iana.org/rdap/dns.json";
const CACHE: &str = "rdap_bootstrap";
const BODY_LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Without any list, no domain can be read: a failed download is not left for a whole day.
const FIRST_LIST_RETRY: i64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DomainNameError {
    Invalid,
    Ambiguous,
}

pub(crate) fn registered_domain(input: &str, confirmed: bool) -> std::result::Result<String, DomainNameError> {
    let name = hostname(input).ok_or(DomainNameError::Invalid)?;
    let (parent, suffix) = name.rsplit_once('.').ok_or(DomainNameError::Invalid)?;
    let Some((_, label)) = parent.rsplit_once('.') else {
        return Ok(name);
    };
    // These registries register directly under the top-level domain.
    if matches!(suffix, "com" | "net" | "org") {
        return Ok(format!("{label}.{suffix}"));
    }
    if confirmed {
        return Ok(name);
    }
    Err(DomainNameError::Ambiguous)
}

fn hostname(input: &str) -> Option<String> {
    let input = input.trim();
    if input.contains('%') {
        return None;
    }
    let Host::Domain(mut name) = Host::parse(input).ok()? else {
        return None;
    };
    if name.ends_with('.') {
        name.pop();
    }
    (name.len() <= 253 && name.split('.').all(valid_label)).then_some(name)
}

fn valid_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum DomainStatus {
    OnHold,
    Redemption,
    PendingDelete,
}

impl DomainStatus {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::OnHold => "on-hold",
            Self::Redemption => "redemption",
            Self::PendingDelete => "pending-delete",
        }
    }

    fn parse(status: &str) -> Option<Self> {
        match status.to_ascii_lowercase().as_str() {
            "hold" | "on hold" | "client hold" | "clienthold" | "server hold" | "serverhold" => Some(Self::OnHold),
            "redemption" | "redemption period" | "redemptionperiod" => Some(Self::Redemption),
            "pending delete" | "pendingdelete" => Some(Self::PendingDelete),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Registration {
    pub(crate) expiry: Option<Date>,
    pub(crate) statuses: Vec<DomainStatus>,
}

#[derive(Default)]
pub(crate) struct Rdap {
    refreshing: Mutex<()>,
}

impl Rdap {
    pub(crate) async fn lookup(
        &self,
        org_id: i64,
        host: &str,
        ctx: &ProbeCtx,
        store: &Store,
        now: i64,
    ) -> Option<Registration> {
        self.lookup_with(host, store, now, |url| get(ctx, org_id, url)).await
    }

    async fn lookup_with<F, Fut>(&self, host: &str, store: &Store, now: i64, get: F) -> Option<Registration>
    where
        F: Fn(Url) -> Fut + Sync,
        Fut: Future<Output = Option<Vec<u8>>> + Send,
    {
        let (_, suffix) = host.rsplit_once('.')?;
        let mut endpoint = self.endpoint(suffix, store, now, &get).await?;
        endpoint
            .path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push("domain")
            .push(host);
        registration(&get(endpoint).await?, host)
    }

    async fn endpoint<F, Fut>(&self, suffix: &str, store: &Store, now: i64, get: &F) -> Option<Url>
    where
        F: Fn(Url) -> Fut + Sync,
        Fut: Future<Output = Option<Vec<u8>>> + Send,
    {
        let _turn = self.refreshing.lock().await;
        // Claim the attempt before sending, so failure or restart cannot cause a retry at once.
        let (mut cache, refresh) = store
            .write(move |tx| {
                let mut cache = Bootstrap::load(tx)?;
                let pause = if cache.endpoints.is_empty() {
                    FIRST_LIST_RETRY
                } else {
                    DAY
                };
                let refresh = cache.attempted_at.is_none_or(|last| now >= last.saturating_add(pause));
                if refresh {
                    cache.attempted_at = Some(now);
                    cache.save(tx)?;
                }
                Ok((cache, refresh))
            })
            .await
            .ok()?;
        if refresh {
            if let Some(endpoints) = get(Url::parse(IANA).expect("fixed IANA URL"))
                .await
                .and_then(|bytes| bootstrap(&bytes))
            {
                cache.endpoints = endpoints;
                let value = cache.encode().ok()?;
                store
                    .write(move |tx| {
                        if Bootstrap::load(tx)?.attempted_at == Some(now) {
                            Bootstrap::save_value(tx, value)?;
                        }
                        Ok(())
                    })
                    .await
                    .ok()?;
            }
        }
        cache.endpoints.remove(suffix).filter(registry_url)
    }
}

async fn get(ctx: &ProbeCtx, org_id: i64, url: Url) -> Option<Vec<u8>> {
    async {
        // One read a day: it waits for its turn on a busy registry instead of being lost.
        ctx.targets.wait(&host_key(url.host_str()?), org_id).await;
        let response = ctx
            .client_for(&url)
            .ok()?
            .get(url)
            .header(reqwest::header::ACCEPT, "application/rdap+json, application/json")
            .timeout(TIMEOUT)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        limited_body(response, BODY_LIMIT).await.ok()
    }
    .with_subscriber(tracing::Dispatch::none())
    .await
}

#[derive(Default, Deserialize, Serialize)]
struct Bootstrap {
    attempted_at: Option<i64>,
    endpoints: BTreeMap<String, Url>,
}

impl Bootstrap {
    fn load(conn: &Connection) -> Result<Self> {
        let value: Option<String> = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [CACHE], |row| row.get(0))
            .optional()?;
        value.map_or_else(
            || Ok(Self::default()),
            |value| serde_json::from_str(&value).or_code("invalid stored RDAP bootstrap"),
        )
    }

    fn encode(&self) -> Result<String> {
        serde_json::to_string(self).or_code("cannot encode RDAP bootstrap")
    }

    fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        Self::save_value(tx, self.encode()?)
    }

    fn save_value(tx: &Transaction<'_>, value: String) -> Result<()> {
        tx.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            (CACHE, value),
        )?;
        Ok(())
    }
}

fn registry_url(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(url.host(), Some(Host::Domain(_)))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn bootstrap(bytes: &[u8]) -> Option<BTreeMap<String, Url>> {
    #[derive(Deserialize)]
    struct Response {
        services: Vec<(Vec<String>, Vec<String>)>,
    }

    let response: Response = serde_json::from_slice(bytes).ok()?;
    let mut endpoints = BTreeMap::new();
    for (suffixes, urls) in response.services {
        let Some(endpoint) = urls.iter().filter_map(|url| Url::parse(url).ok()).find(registry_url) else {
            continue;
        };
        for suffix in suffixes.into_iter().filter(|suffix| valid_label(suffix)) {
            endpoints.entry(suffix).or_insert_with(|| endpoint.clone());
        }
    }
    (!endpoints.is_empty()).then_some(endpoints)
}

fn registration(bytes: &[u8], host: &str) -> Option<Registration> {
    // The response can contain registrant contact details. Decode only the fields used here.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Response {
        object_class_name: String,
        ldh_name: Option<String>,
        unicode_name: Option<String>,
        #[serde(default)]
        status: Vec<String>,
        #[serde(default)]
        events: Vec<Event>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Event {
        event_action: String,
        event_date: String,
    }

    let response: Response = serde_json::from_slice(bytes).ok()?;
    if response.object_class_name != "domain"
        || hostname(&response.ldh_name.or(response.unicode_name)?).as_deref() != Some(host)
    {
        return None;
    }
    let expiry = response
        .events
        .into_iter()
        .filter(|event| event.event_action == "expiration")
        .filter_map(|event| event.event_date.parse::<Timestamp>().ok())
        .min()
        .map(|timestamp| TimeZone::UTC.to_datetime(timestamp).date());
    let mut statuses: Vec<_> = response
        .status
        .iter()
        .filter_map(|status| DomainStatus::parse(status))
        .collect();
    statuses.sort_unstable();
    statuses.dedup();
    Some(Registration { expiry, statuses })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;
    use crate::target_policy::{TargetRules, Targets};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BOOTSTRAP: &[u8] = br#"{
        "version": "1.0",
        "services": [
          [["com", "xn--p1ai"], ["http://rdap.example/", "https://rdap.example/registry/"]],
          [["org"], ["https://192.0.2.1/", "https://rdap.example/?query"]],
          [["net"], ["https://rdap.example/second"]]
        ]
    }"#;
    const DOMAIN: &[u8] = br#"{
        "objectClassName": "domain",
        "ldhName": "EXAMPLE.COM",
        "status": ["client hold", "on hold", "redemption period", "pending delete", "contact sentinel"],
        "events": [
          {"eventAction":"registration","eventDate":"2021-12-27T00:00:00Z"},
          {"eventAction":"expiration","eventDate":"2027-01-02T00:10:00+01:00"},
          {"eventAction":"registrar expiration","eventDate":"2026-12-31T23:59:59Z"}
        ],
        "entities": [{"roles": ["registrant"], "vcardArray": ["vcard", [["fn", {}, "text", "contact sentinel"]]]}],
        "remarks": [{"description": ["contact sentinel"]}]
    }"#;

    #[test]
    fn normalizes_idna_and_only_reduces_known_flat_names() {
        assert_eq!(
            registered_domain(" WWW.MONTRÉAL.com. ", false).unwrap(),
            "xn--montral-fya.com"
        );
        assert_eq!(registered_domain("exemple.fr", false).unwrap(), "exemple.fr");
        assert_eq!(
            registered_domain("example.co.uk", false),
            Err(DomainNameError::Ambiguous)
        );
        assert_eq!(registered_domain("Example.Co.Uk", true).unwrap(), "example.co.uk");
        for invalid in [
            "localhost",
            "127.0.0.1",
            "https://example.com",
            "-example.com",
            "example..com",
            "%65xample.com",
            "user@example.com",
        ] {
            assert_eq!(registered_domain(invalid, true), Err(DomainNameError::Invalid));
        }
    }

    #[test]
    fn uses_only_https_registry_entries() {
        let endpoints = bootstrap(BOOTSTRAP).unwrap();
        assert_eq!(endpoints["com"].as_str(), "https://rdap.example/registry/");
        assert_eq!(endpoints["xn--p1ai"], endpoints["com"]);
        assert_eq!(endpoints["net"].as_str(), "https://rdap.example/second");
        assert!(!endpoints.contains_key("org"));
        assert!(bootstrap(br#"{"services":[]}"#).is_none());
    }

    #[test]
    fn reads_only_expiry_and_known_risks_of_the_requested_domain() {
        let observed = registration(DOMAIN, "example.com").unwrap();
        assert_eq!(observed.expiry.unwrap().to_string(), "2027-01-01");
        assert_eq!(
            serde_json::to_string(&observed.statuses).unwrap(),
            r#"["on-hold","redemption","pending-delete"]"#
        );
        assert!(!format!("{observed:?}").contains("contact sentinel"));
        assert!(registration(DOMAIN, "other.example").is_none());
        assert!(registration(b"unreadable", "example.com").is_none());
        let idna = br#"{"objectClassName":"domain","unicodeName":"montr\u00e9al.net","status":["serverHold"]}"#;
        assert_eq!(
            registration(idna, "xn--montral-fya.net"),
            Some(Registration {
                expiry: None,
                statuses: vec![DomainStatus::OnHold],
            })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daily_read_waits_for_its_turn_on_a_busy_registry() {
        let targets = Targets::default();
        targets
            .restrict(Some(TargetRules {
                checks_per_minute: 1,
                denied_networks: Vec::new(),
            }))
            .unwrap();
        assert!(targets.try_start("rdap.example"));
        let ctx = ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap().with_targets(targets);
        let read = get(&ctx, 1, Url::parse("https://rdap.example/domain/example.com").unwrap());
        // It would have given up at once instead of still waiting just before there is room.
        assert!(tokio::time::timeout(Duration::from_secs(59), read).await.is_err());
    }

    #[tokio::test]
    async fn a_first_list_that_fails_is_read_again_within_the_day() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("store")).await.unwrap();
        let rdap = Rdap::default();
        let lists = AtomicUsize::new(0);
        let read = |url: Url| {
            std::future::ready(match url.as_str() {
                IANA => (lists.fetch_add(1, Ordering::Relaxed) > 0).then(|| BOOTSTRAP.to_vec()),
                _ => Some(DOMAIN.to_vec()),
            })
        };
        for (now, found, reads) in [
            (100, false, 1),
            (99 + FIRST_LIST_RETRY, false, 1),
            (100 + FIRST_LIST_RETRY, true, 2),
        ] {
            let registration = rdap.lookup_with("example.com", &store, now, read).await;
            assert_eq!(registration.is_some(), found);
            assert_eq!(lists.load(Ordering::Relaxed), reads);
        }
    }

    #[tokio::test]
    async fn remembers_daily_bootstrap_attempts_and_keeps_old_routes_on_failure() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("store");
        let store = Store::open(&data).await.unwrap();
        let rdap = Rdap::default();
        let bootstrap_reads = AtomicUsize::new(0);
        let read = |url: Url| {
            std::future::ready(match url.as_str() {
                IANA => (bootstrap_reads.fetch_add(1, Ordering::Relaxed) != 1).then(|| BOOTSTRAP.to_vec()),
                "https://rdap.example/registry/domain/example.com" => Some(DOMAIN.to_vec()),
                _ => panic!("unexpected RDAP request"),
            })
        };
        let (first, second) = tokio::join!(
            rdap.lookup_with("example.com", &store, 100, read),
            rdap.lookup_with("example.com", &store, 100, read)
        );
        assert!(first.is_some() && second.is_some());
        assert_eq!(bootstrap_reads.load(Ordering::Relaxed), 1);

        assert!(rdap
            .lookup_with("example.org", &store, 100 + DAY - 1, read)
            .await
            .is_none());
        assert_eq!(bootstrap_reads.load(Ordering::Relaxed), 1);
        assert!(rdap.lookup_with("example.com", &store, 100 + DAY, read).await.is_some());
        assert_eq!(bootstrap_reads.load(Ordering::Relaxed), 2);

        drop(store);
        let store = Store::open(&data).await.unwrap();
        let new_process = Rdap::default();
        assert!(new_process
            .lookup_with("example.com", &store, 101 + DAY, read)
            .await
            .is_some());
        assert_eq!(bootstrap_reads.load(Ordering::Relaxed), 2);
        assert!(new_process
            .lookup_with("example.com", &store, 100 + 2 * DAY, read)
            .await
            .is_some());
        assert_eq!(bootstrap_reads.load(Ordering::Relaxed), 3);
    }
}
