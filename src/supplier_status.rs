//! Bounded reads of public supplier status pages.

use crate::probe::{restricted_builder, tls, Deadline};
use crate::public_json::ComponentStatus;
use crate::target_policy::{host_key, TargetRules, Targets, CHECKS_PER_MINUTE};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{header, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::{Mutex as Turn, Semaphore};
use tokio::time::Instant;
use tracing::instrument::WithSubscriber;
use url::{Host, Url};

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const READ_INTERVAL: Duration = Duration::from_secs(60);
const MAX_AGE: Duration = Duration::from_secs(180);
const MAX_BYTES: usize = 256 * 1024;
const MAX_COMPONENTS: usize = 256;
const MAX_ADDRESS: usize = 2048;
const MAX_REDIRECTS: usize = 3;
const MAX_SUPPLIERS: usize = 1024;
const MAX_READS: usize = 32;
/// Shares that keep the slow or numerous suppliers of one organisation from delaying the others.
pub(crate) const READS_PER_ORGANIZATION: usize = 4;
const PREVIEWS_PER_ORGANIZATION: usize = 2;
pub(crate) const MAX_ADDRESSES_PER_ORGANIZATION: i64 = 20;

#[derive(Debug, Serialize)]
pub(crate) struct SupplierRead {
    pub name: String,
    pub read_at: i64,
    pub components: Vec<SupplierComponent>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SupplierComponent {
    pub id: String,
    pub name: String,
    pub status: ComponentStatus,
}

pub(crate) fn address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.len() > MAX_ADDRESS {
        return None;
    }
    let mut url = safe_url(Url::parse(input).ok()?)?;
    let path = url.path().trim_end_matches('/');
    let path = match path {
        "" => "/api/v2/summary.json".to_owned(),
        path if path.ends_with("/summary.json") => path.to_owned(),
        path if path
            .strip_prefix("/p/")
            .is_some_and(|slug| !slug.is_empty() && !slug.contains('/')) =>
        {
            format!("{path}/summary.json")
        }
        _ => return None,
    };
    url.set_path(&path);
    (url.as_str().len() <= MAX_ADDRESS).then(|| url.into())
}

fn safe_url(mut url: Url) -> Option<Url> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.as_str().len() > MAX_ADDRESS
    {
        return None;
    }
    if let Host::Domain(host) = url.host()? {
        if host.ends_with('.') {
            let host = host.trim_end_matches('.').to_owned();
            url.set_host(Some(&host)).ok()?;
        }
    }
    Some(url)
}

pub(crate) fn valid_component_id(id: &str) -> bool {
    valid_text(id, 128)
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

pub(crate) struct SupplierStatus {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    permits: Semaphore,
    previews: Mutex<HashMap<i64, Arc<Semaphore>>>,
    public_targets: OnceLock<Option<Targets>>,
}

impl Default for SupplierStatus {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            permits: Semaphore::new(MAX_READS),
            previews: Mutex::default(),
            public_targets: OnceLock::new(),
        }
    }
}

#[derive(Default)]
struct Entry {
    reading: Mutex<Option<CachedReading>>,
    turn: Turn<()>,
}

struct CachedReading {
    at: Instant,
    value: Option<Arc<SupplierRead>>,
}

impl SupplierStatus {
    /// Reads a page that a member is choosing. The result is not kept: only the addresses that a
    /// published page shows take room in the cache.
    pub(crate) async fn preview(&self, url: &str, org_id: i64, targets: &Targets) -> Option<Arc<SupplierRead>> {
        let url = address(url)?;
        if let Some(reading) = self.cached(&url) {
            return Some(reading);
        }
        let places = self
            .previews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(org_id)
            .or_insert_with(|| Arc::new(Semaphore::new(PREVIEWS_PER_ORGANIZATION)))
            .clone();
        let reading = Deadline::new(READ_TIMEOUT).run(async {
            let _place = places.acquire().await.ok()?;
            self.load(&url, org_id, targets).await
        });
        reading.await.ok().flatten().map(Arc::new)
    }

    /// Reads an address again when its last reading is no longer recent.
    pub(crate) async fn refresh(&self, url: &str, org_id: i64, targets: &Targets) {
        self.read_using(url, async || self.load(url, org_id, targets).await)
            .await;
    }

    /// Forgets the addresses that no published page shows any more.
    pub(crate) fn keep_only(&self, shown: &BTreeMap<i64, Vec<String>>) {
        let shown: HashSet<_> = shown.values().flatten().collect();
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|url, entry| shown.contains(url) || Arc::strong_count(entry) > 1);
    }

    async fn load(&self, url: &str, org_id: i64, targets: &Targets) -> Option<SupplierRead> {
        let resolve = async |deadline: Deadline, host: &str| deadline.resolve(host, 443).await.ok();
        self.fetch(Url::parse(url).ok()?, org_id, targets, resolve, request)
            .with_subscriber(tracing::Dispatch::none())
            .await
    }

    async fn fetch(
        &self,
        mut url: Url,
        org_id: i64,
        targets: &Targets,
        resolve: impl AsyncFn(Deadline, &str) -> Option<Vec<SocketAddr>>,
        request: impl AsyncFn(Url, Vec<SocketAddr>) -> Option<Response>,
    ) -> Option<SupplierRead> {
        let public_targets = self.public_targets()?;
        let mut contacted = HashSet::new();
        for _ in 0..=MAX_REDIRECTS {
            let host = url.host_str()?.to_owned();
            let key = host_key(&host);
            if !contacted.contains(&key) {
                // In turn with the other organisations, also on a host it is redirected to.
                public_targets.wait(&key, org_id).await;
                contacted.insert(key);
            }
            let _permit = self.permits.acquire().await.ok()?;
            // The deadline starts afterwards: waiting for a place says nothing about the supplier.
            let deadline = Deadline::new(READ_TIMEOUT);
            let answer = deadline.run(async {
                let addresses = resolve(deadline, &host).await?;
                let guard = targets.guard().or_else(|| public_targets.guard())?;
                if !guard.allows_url(&url) {
                    return None;
                }
                let addresses = guard.keep(addresses).ok()?;
                let response = request(url.clone(), addresses).await?;
                if !matches!(
                    response.status(),
                    StatusCode::MOVED_PERMANENTLY
                        | StatusCode::FOUND
                        | StatusCode::SEE_OTHER
                        | StatusCode::TEMPORARY_REDIRECT
                        | StatusCode::PERMANENT_REDIRECT
                ) {
                    return read_summary(response).await.map(Answer::Read);
                }
                let location = response.headers().get(header::LOCATION)?.to_str().ok()?;
                safe_url(url.join(location).ok()?).map(Answer::Moved)
            });
            match answer.await.ok().flatten()? {
                Answer::Read(reading) => return Some(reading),
                Answer::Moved(next) => url = next,
            }
        }
        None
    }

    /// Counts the reads of each host apart from the monitors, which would otherwise use up its limit.
    fn public_targets(&self) -> Option<&Targets> {
        self.public_targets
            .get_or_init(|| {
                let targets = Targets::default();
                targets
                    .restrict(Some(TargetRules {
                        checks_per_minute: CHECKS_PER_MINUTE,
                        denied_networks: Vec::new(),
                    }))
                    .ok()?;
                Some(targets)
            })
            .as_ref()
    }

    pub(crate) fn cached(&self, url: &str) -> Option<Arc<SupplierRead>> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.get(url)?.recent(MAX_AGE)?
    }

    fn entry(&self, url: &str) -> Option<Arc<Entry>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = entries.get(url) {
            return Some(entry.clone());
        }
        if entries.len() >= MAX_SUPPLIERS {
            return None;
        }
        Some(entries.entry(url.to_owned()).or_default().clone())
    }

    async fn read_using(
        &self,
        url: &str,
        load: impl AsyncFnOnce() -> Option<SupplierRead>,
    ) -> Option<Arc<SupplierRead>> {
        let entry = self.entry(url)?;
        let _turn = entry.turn.lock().await;
        if let Some(value) = entry.recent(READ_INTERVAL) {
            return value;
        }
        let value = load().await.map(Arc::new);
        entry.set(value.clone());
        value
    }

    #[cfg(test)]
    pub(crate) fn seed(&self, url: &str, reading: Option<SupplierRead>) {
        self.entry(&address(url).unwrap()).unwrap().set(reading.map(Arc::new));
    }
}

impl Entry {
    fn recent(&self, max_age: Duration) -> Option<Option<Arc<SupplierRead>>> {
        self.reading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|reading| reading.at.elapsed() < max_age)
            .map(|reading| reading.value.clone())
    }

    fn set(&self, value: Option<Arc<SupplierRead>>) {
        *self.reading.lock().unwrap_or_else(PoisonError::into_inner) = Some(CachedReading {
            at: Instant::now(),
            value,
        });
    }
}

enum Answer {
    Read(SupplierRead),
    Moved(Url),
}

struct Pinned {
    host: String,
    addresses: Vec<SocketAddr>,
}

impl Resolve for Pinned {
    fn resolve(&self, name: Name) -> Resolving {
        let addresses = (name.as_str() == self.host).then(|| self.addresses.clone());
        Box::pin(async move {
            let addresses = addresses.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

async fn request(url: Url, addresses: Vec<SocketAddr>) -> Option<Response> {
    // A client per hop has no existing connection or second DNS lookup to bypass its checked addresses.
    let pinned = Pinned {
        host: url.host_str()?.to_owned(),
        addresses,
    };
    restricted_builder(tls::client_config(false))
        .https_only(true)
        .dns_resolver(Arc::new(pinned))
        .build()
        .ok()?
        .get(url)
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .ok()
}

async fn read_summary(mut response: Response) -> Option<SupplierRead> {
    if response.status() != StatusCode::OK || response.content_length().is_some_and(|len| len > MAX_BYTES as u64) {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    parse_summary(&body)
}

fn parse_summary(body: &[u8]) -> Option<SupplierRead> {
    #[derive(Deserialize)]
    struct Summary {
        page: Page,
        components: Vec<Component>,
    }

    #[derive(Deserialize)]
    struct Page {
        name: String,
    }

    #[derive(Deserialize)]
    struct Component {
        id: String,
        name: String,
        status: ComponentStatus,
        #[serde(default)]
        group: bool,
    }

    let summary: Summary = serde_json::from_slice(body).ok()?;
    if !valid_text(&summary.page.name, 160) || summary.components.len() > MAX_COMPONENTS {
        return None;
    }
    let mut ids = HashSet::new();
    let mut components = Vec::new();
    for component in summary.components {
        if !valid_component_id(&component.id) || !valid_text(&component.name, 160) || !ids.insert(component.id.clone())
        {
            return None;
        }
        if !component.group {
            components.push(SupplierComponent {
                id: component.id,
                name: component.name,
                status: component.status,
            });
        }
    }
    Some(SupplierRead {
        name: summary.page.name,
        read_at: crate::clock::now(),
        components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const URL: &str = "https://status.example.test/api/v2/summary.json";
    const SUMMARY: &str =
        r#"{"page":{"name":"Supplier"},"components":[{"id":"service","name":"Payments","status":"operational"}]}"#;

    fn response(status: u16, body: impl Into<reqwest::Body>) -> Response {
        http::Response::builder()
            .status(status)
            .body(body.into())
            .unwrap()
            .into()
    }

    fn redirect(location: &str) -> Response {
        http::Response::builder()
            .status(302)
            .header(header::LOCATION, location)
            .body("")
            .unwrap()
            .into()
    }

    fn targets(denied_networks: Vec<ipnet::IpNet>) -> Targets {
        let targets = Targets::default();
        targets
            .restrict(Some(TargetRules {
                checks_per_minute: CHECKS_PER_MINUTE,
                denied_networks,
            }))
            .unwrap();
        targets
    }

    #[test]
    fn normalizes_supplier_pages_and_summary_addresses() {
        for input in ["https://Status.Example.Test./", URL] {
            assert_eq!(address(input).as_deref(), Some(URL));
        }
        assert_eq!(
            address("https://status.example.test/p/sample/").as_deref(),
            Some("https://status.example.test/p/sample/summary.json")
        );
        assert_eq!(
            address("https://status.example.test/summary.json").as_deref(),
            Some("https://status.example.test/summary.json")
        );
        for input in [
            "http://status.example.test",
            "https://name@status.example.test",
            "https://status.example.test:8080",
            "https://status.example.test/?query",
            "https://status.example.test/#fragment",
        ] {
            assert!(address(input).is_none());
        }
    }

    #[tokio::test]
    async fn unreadable_malformed_or_oversized_summaries_do_not_return_a_status() {
        let malformed = r#"{"page":{"name":"Supplier"},"components":[{"id":"service","name":"Payments"}]}"#;
        let oversized = reqwest::Body::wrap_stream(futures_util::stream::iter([
            Ok::<_, std::io::Error>(vec![b' '; MAX_BYTES]),
            Ok(vec![b' ']),
        ]));
        for answer in [
            response(503, SUMMARY),
            response(200, malformed),
            response(200, "<html>Unavailable</html>"),
            response(200, vec![b' '; MAX_BYTES + 1]),
            response(200, oversized),
        ] {
            assert!(read_summary(answer).await.is_none());
        }
        let ok = read_summary(response(200, SUMMARY)).await.unwrap();
        assert_eq!(ok.components[0].status, ComponentStatus::Operational);
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_clears_the_previous_status_and_caches_the_failure() {
        let cache = SupplierStatus::default();
        cache.seed(URL, parse_summary(SUMMARY.as_bytes()));
        tokio::time::advance(READ_INTERVAL).await;
        let start = Instant::now();
        let url = Url::parse(URL).unwrap();
        let unresponsive = async || {
            let resolve = async |_: Deadline, _: &str| std::future::pending().await;
            cache.fetch(url, 1, &Targets::default(), resolve, request).await
        };
        assert!(cache.read_using(URL, unresponsive).await.is_none());
        assert_eq!(start.elapsed(), READ_TIMEOUT);
        assert!(cache.cached(URL).is_none());
        assert!(cache
            .read_using(URL, async || panic!("the failed read is cached"))
            .await
            .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_reads_share_one_result_until_refresh() {
        let cache = SupplierStatus::default();
        let calls = Cell::new(0);
        let load = async || {
            calls.set(calls.get() + 1);
            tokio::task::yield_now().await;
            parse_summary(SUMMARY.as_bytes())
        };
        let (first, second) = tokio::join!(cache.read_using(URL, &load), cache.read_using(URL, &load));
        let first = first.unwrap();
        assert!(Arc::ptr_eq(&first, &second.unwrap()));
        assert_eq!(calls.get(), 1);
        assert!(first.read_at > 0);
        tokio::time::advance(MAX_AGE).await;
        assert!(cache.cached(URL).is_none());
        assert!(cache.read_using(URL, load).await.is_some());
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_organisation_does_not_hold_back_the_readings_of_another() {
        let cache = SupplierStatus::default();
        for index in 0..MAX_SUPPLIERS {
            cache.seed(&format!("https://status-{index}.example.test"), None);
        }
        assert!(cache.entry(URL).is_none(), "a full cache drops no address in use");
        let shown = BTreeMap::from([(1, vec!["https://status-0.example.test/api/v2/summary.json".to_owned()])]);
        cache.keep_only(&shown);
        assert_eq!(cache.entries.lock().unwrap().len(), 1);
        cache.seed(URL, None);

        // The first organisation uses all the room of a host, then keeps asking. The page that the
        // other one follows leads there.
        const BUSY: &str = "https://busy.example.test/summary.json";
        let read = async |org_id: i64, url: &str| {
            let request = async |url: Url, _| {
                Some(match url.as_str() {
                    BUSY => response(200, SUMMARY),
                    _ => redirect(BUSY),
                })
            };
            let resolve = async |_: Deadline, _: &str| Some(vec!["1.1.1.1:443".parse().unwrap()]);
            let url = Url::parse(url).unwrap();
            cache.fetch(url, org_id, &Targets::default(), resolve, request).await
        };
        for _ in 0..CHECKS_PER_MINUTE {
            assert!(read(1, BUSY).await.is_some());
        }
        let start = Instant::now();
        let greedy = async {
            for _ in 0..3 {
                assert!(read(1, BUSY).await.is_some());
            }
        };
        let other = async {
            assert!(read(2, URL).await.is_some());
            start.elapsed()
        };
        let (_, waited) = tokio::join!(greedy, other);
        assert!(waited + READ_TIMEOUT < MAX_AGE - READ_INTERVAL);

        // Places held elsewhere delay a read without turning its status into a failure.
        tokio::time::advance(READ_INTERVAL).await;
        let places = cache.permits.acquire_many(MAX_READS as u32).await.unwrap();
        let release = async {
            tokio::time::sleep(READ_TIMEOUT * 2).await;
            drop(places);
        };
        assert!(tokio::join!(read(2, URL), release).0.is_some());
    }

    #[tokio::test]
    async fn redirect_rechecks_dns_and_uses_only_approved_addresses() {
        let public: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let private: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let lookups = Cell::new(0);
        let requests = Cell::new(0);
        let result = SupplierStatus::default()
            .fetch(
                Url::parse(URL).unwrap(),
                1,
                &Targets::default(),
                async |_, host| {
                    assert_eq!(host, "status.example.test");
                    lookups.set(lookups.get() + 1);
                    Some(if lookups.get() == 1 {
                        vec![private, public]
                    } else {
                        vec![private]
                    })
                },
                async |url, addresses| {
                    requests.set(requests.get() + 1);
                    assert_eq!(url.as_str(), URL);
                    assert_eq!(addresses, vec![public]);
                    Some(redirect("/changed/summary.json"))
                },
            )
            .await;
        assert!(result.is_none());
        assert_eq!(lookups.get(), 2);
        assert_eq!(requests.get(), 1);
    }

    #[tokio::test]
    async fn redirects_obey_the_operator_policy_and_require_https() {
        let allowed: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let denied: SocketAddr = "8.8.4.4:443".parse().unwrap();
        let operator = targets(vec!["8.8.4.4/32".parse().unwrap()]);
        for location in [
            "https://other.example.test/summary.json",
            "https://127.0.0.1/summary.json",
            "http://status.example.test/summary.json",
        ] {
            let requests = Cell::new(0);
            let result = SupplierStatus::default()
                .fetch(
                    Url::parse(URL).unwrap(),
                    1,
                    &operator,
                    async |_, host| Some(vec![if host == "other.example.test" { denied } else { allowed }]),
                    async |_, _| {
                        requests.set(requests.get() + 1);
                        Some(redirect(location))
                    },
                )
                .await;
            assert!(result.is_none());
            assert_eq!(requests.get(), 1);
        }
    }

    #[tokio::test]
    async fn pinned_resolution_returns_only_the_addresses_of_the_checked_host() {
        let address: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let pinned = Pinned {
            host: "status.example.test".into(),
            addresses: vec![address],
        };
        let resolved = pinned.resolve("status.example.test".parse().unwrap()).await.unwrap();
        assert_eq!(resolved.collect::<Vec<_>>(), vec![address]);
        assert!(pinned.resolve("other.example.test".parse().unwrap()).await.is_err());
    }

    #[test]
    fn supplier_labels_are_text_and_selection_uses_stable_ids() {
        let reading = parse_summary(SUMMARY.as_bytes()).unwrap();
        let renamed = SUMMARY
            .replace("Payments", "<b>Renamed</b>")
            .replace("Supplier", "<img src=x>");
        let renamed = parse_summary(renamed.as_bytes()).unwrap();
        assert_eq!(renamed.name, "<img src=x>");
        assert_eq!(renamed.components[0].id, reading.components[0].id);
        assert_eq!(renamed.components[0].name, "<b>Renamed</b>");
        let removed = r#"{"page":{"name":"Supplier"},"components":[]}"#;
        assert!(parse_summary(removed.as_bytes()).unwrap().components.is_empty());
    }
}
