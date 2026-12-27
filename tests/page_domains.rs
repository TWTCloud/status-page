use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use futures_util::future::join_all;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::collector_contract::MONITORS_PATH;
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::page_domains::{CustomDomains, DnsUnavailable, DomainDns};
use status_page::phase3::Phase3;
use status_page::settings::Settings;
use status_page::store::pages::RELEASE_AFTER;
use status_page::store::Store;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://app.example.com";
const APP: &str = "app.example.com";
const TARGET: &str = "pages.example.com";
const CUSTOM: &str = "status.example.net";
const OWNER: i64 = 1;
const VIEWER: i64 = 2;
const RIVAL: i64 = 3;

fn session(account: i64) -> String {
    format!("fixture-domains-session-{account}")
}

/// Records by name. A name set to `None` makes its lookups fail.
#[derive(Default)]
struct FakeDns {
    records: Mutex<HashMap<String, Option<Vec<String>>>>,
    lookups: AtomicUsize,
    slow: AtomicBool,
}

impl FakeDns {
    fn set(&self, name: &str, values: Option<&[&str]>) {
        let values = values.map(|values| values.iter().map(|value| (*value).to_owned()).collect());
        self.records.lock().unwrap().insert(name.into(), values);
    }

    async fn read(&self, name: &str) -> Result<Vec<String>, DnsUnavailable> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        if self.slow.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        match self.records.lock().unwrap().get(name) {
            Some(Some(values)) => Ok(values.clone()),
            Some(None) => Err(DnsUnavailable),
            None => Ok(Vec::new()),
        }
    }
}

#[async_trait]
impl DomainDns for FakeDns {
    async fn txt(&self, name: &str) -> Result<Vec<String>, DnsUnavailable> {
        self.read(name).await
    }

    async fn cname(&self, name: &str) -> Result<Vec<String>, DnsUnavailable> {
        self.read(name).await
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    phase3: Phase3,
    app: Router,
    dns: Arc<FakeDns>,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_domains(true).await
    }

    async fn with_domains(enabled: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1)",
                    [],
                )?;
                for (id, org, role) in [(OWNER, 1, "owner"), (VIEWER, 1, "viewer"), (RIVAL, 2, "owner")] {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, locale, time_zone)
                         VALUES (?1, ?2, '', 1, 'en', 'UTC')",
                        params![id, format!("account{id}@example.org")],
                    )?;
                    tx.execute("INSERT INTO membership VALUES (?1, ?2, ?3, 1)", params![org, id, role])?;
                    tx.execute(
                        "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                         VALUES (?1, ?2, ?3, ?3, ?3)",
                        params![id, credential_digest(&session(id)).as_slice(), NOW],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[8; 32]);
        let origin: url::Url = ORIGIN.parse().unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let time = now.clone();
        let mut phase3 = Phase3::new(
            store.clone(),
            &key,
            origin.clone(),
            vec![],
            None,
            Arc::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap();
        let dns = Arc::new(FakeDns::default());
        if enabled {
            phase3 = phase3.with_custom_domains(CustomDomains::new(TARGET, [&origin], dns.clone()).unwrap());
        }
        let mut admin = AdminState::new(store.clone())
            .with_security(key.clone(), origin)
            .with_clock(|| NOW);
        admin.access = Arc::new(Access::new(store.clone()));
        admin.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        let app = router_with_phase3(AppState { store: store.clone() }, admin, &phase3);
        Self {
            _dir: dir,
            store,
            phase3,
            app,
            dns,
            now,
        }
    }

    async fn send(&self, host: &str, account: Option<i64>, method: Method, path: &str, body: Value) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
        if let Some(id) = account {
            request = request
                .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(id)))
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, csrf_token(&session(id)).expose())
                .header(ORGANISATION_HEADER, if id == RIVAL { "other" } else { "default" });
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let (parts, body) = self.app.clone().oneshot(request).await.unwrap().into_parts();
        let bytes = to_bytes(body, 1 << 20).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    /// As a reverse proxy passes it on, with the address of its own client.
    async fn relayed(&self, host: &str, path: &str) -> StatusCode {
        let request = Request::get(path)
            .header(header::HOST, host)
            .header("x-forwarded-for", "203.0.113.9")
            .extension(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()))
            .body(Body::empty())
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap().status()
    }

    async fn api(&self, account: i64, method: Method, path: &str, body: Value) -> Answer {
        self.send(APP, Some(account), method, path, body).await
    }

    async fn visit(&self, host: &str, path: &str) -> Answer {
        self.send(host, None, Method::GET, path, Value::Null).await
    }

    /// A published page of the account's organisation.
    async fn page(&self, account: i64, slug: &str) -> i64 {
        let created = self
            .api(
                account,
                Method::POST,
                "/api/v1/pages",
                json!({"slug": slug, "title": slug}),
            )
            .await;
        let id = created.json()["id"].as_i64().unwrap();
        self.publish(account, id).await;
        id
    }

    async fn publish(&self, account: i64, page: i64) {
        let path = format!("/api/v1/pages/{page}/publish");
        assert_eq!(self.api(account, Method::POST, &path, json!({})).await.status, 200);
    }

    async fn claim(&self, account: i64, page: i64, hostname: &str) -> Value {
        let path = format!("/api/v1/pages/{page}/domains");
        let answer = self
            .api(account, Method::POST, &path, json!({ "hostname": hostname }))
            .await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        answer.json()
    }

    async fn claims(&self, account: i64, page: i64) -> Value {
        let path = format!("/api/v1/pages/{page}/domains");
        self.api(account, Method::GET, &path, Value::Null).await.json()["items"].clone()
    }

    /// Publish the records a claim asks for.
    fn prove(&self, claim: &Value) {
        for record in claim["records"].as_array().unwrap() {
            self.dns.set(
                record["name"].as_str().unwrap(),
                Some(&[record["value"].as_str().unwrap()]),
            );
        }
    }

    async fn check_after(&self, seconds: i64) {
        self.now.fetch_add(seconds, Ordering::Relaxed);
        self.phase3.check_domains_once().await.unwrap();
    }

    async fn active_page(&self) -> (i64, Value) {
        let page = self.page(OWNER, "north").await;
        let claim = self.claim(OWNER, page, CUSTOM).await;
        self.prove(&claim);
        self.check_after(0).await;
        assert_eq!(self.visit(CUSTOM, "/").await.status, StatusCode::OK);
        (page, claim)
    }

    async fn certificate(&self, host: &str) -> StatusCode {
        self.visit("127.0.0.1:8787", &format!("/custom-domains/allowed?domain={host}"))
            .await
            .status
    }

    async fn assert_unserved(&self, reason: &str) {
        for path in ["/", "/summary.json", "/public-status/status.js"] {
            assert_eq!(self.visit(CUSTOM, path).await.status, StatusCode::NOT_FOUND, "{reason}");
        }
        assert_eq!(self.certificate(CUSTOM).await, StatusCode::NOT_FOUND, "{reason}");
    }
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("{}: {}", self.status, self.body))
    }
}

#[tokio::test]
async fn a_proved_domain_serves_its_page() {
    let f = Fixture::new().await;
    let page = f.page(OWNER, "north").await;
    let claim = f.claim(OWNER, page, " Status.Example.NET. ").await;
    assert_eq!(claim["hostname"], CUSTOM);
    assert_eq!(claim["status"], "pending");
    let [txt, cname] = [&claim["records"][0], &claim["records"][1]];
    assert_eq!(
        (&txt["type"], &txt["name"]),
        (&json!("TXT"), &json!("_status-page.status.example.net"))
    );
    assert_eq!(cname, &json!({"type": "CNAME", "name": CUSTOM, "value": TARGET}));
    f.assert_unserved("a claim proves nothing").await;

    // The CNAME alone, then someone else's value, are not a proof.
    f.dns.set(CUSTOM, Some(&["Pages.Example.com."]));
    f.dns
        .set(txt["name"].as_str().unwrap(), Some(&["status-page-verification=guess"]));
    f.check_after(0).await;
    let pending = &f.claims(OWNER, page).await[0];
    assert_eq!(pending["problem"], "record_missing");
    assert_eq!(pending["cname_ok"], true);
    f.assert_unserved("a wrong value proves nothing").await;

    f.prove(&claim);
    f.check_after(299).await;
    f.assert_unserved("the next check is not due").await;
    f.check_after(1).await;
    let active = &f.claims(OWNER, page).await[0];
    assert_eq!(active["status"], "active");
    assert_eq!(active["problem"], Value::Null);
    let home = f.visit(CUSTOM, "/").await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.headers[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let summary = f.visit("STATUS.example.net:443", "/summary.json").await.json();
    assert_eq!(summary["page"]["url"], "https://status.example.net/");
    assert_eq!(f.visit(CUSTOM, "/public-status/status.js").await.status, StatusCode::OK);
    assert_eq!(f.certificate(CUSTOM).await, StatusCode::OK);
    assert_eq!(f.certificate("other.example.net").await, StatusCode::NOT_FOUND);
    assert_eq!(f.certificate("").await, StatusCode::NOT_FOUND);
    // The page keeps its address on the instance.
    assert_eq!(f.visit(APP, "/p/north/").await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_customer_domain_never_reaches_the_administration() {
    let f = Fixture::new().await;
    let other = f.page(OWNER, "south").await;
    f.active_page().await;
    for path in [
        "/app",
        "/app/sign-in",
        "/api/v1/pages",
        "/api/v1/openapi.json",
        "/api/v1/account",
        "/assets/admin/admin.css",
        "/healthz",
        "/setup",
        "/console/",
        "/custom-domains/allowed?domain=status.example.net",
        "/p/south/",
        "/p/south/summary.json",
    ] {
        for host in [CUSTOM, "unknown.example.net", TARGET, "app.example.com."] {
            let answer = f.send(host, Some(OWNER), Method::GET, path, Value::Null).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{host}{path}");
            assert!(!answer.headers.contains_key(header::SET_COOKIE), "{host}{path}");
        }
    }
    let path = format!("/api/v1/pages/{other}");
    for host in [CUSTOM, "unknown.example.net"] {
        let answer = f.send(host, Some(OWNER), Method::DELETE, &path, Value::Null).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        f.api(OWNER, Method::GET, &path, Value::Null).await.status,
        StatusCode::OK
    );
    let refused = f.send(CUSTOM, None, Method::POST, "/", json!({})).await;
    assert_eq!(refused.status, StatusCode::METHOD_NOT_ALLOWED);

    // Two hosts in one request name none.
    let ambiguous = Request::get("/api/v1/openapi.json")
        .header(header::HOST, APP)
        .header(header::HOST, CUSTOM)
        .body(Body::empty())
        .unwrap();
    let answer = f.app.clone().oneshot(ambiguous).await.unwrap();
    assert_eq!(answer.status(), StatusCode::NOT_FOUND);

    for host in [
        APP,
        "localhost:8787",
        "127.0.0.1:8787",
        "[::1]:8787",
        "status-page:8787",
    ] {
        assert_eq!(f.visit(host, "/healthz").await.status, StatusCode::OK, "{host}");
    }
}

/// The proxy may protect the instance under its own name only. The block for customer domains must
/// not be a second way in.
#[tokio::test]
async fn a_proxy_reaches_the_instance_by_its_own_name_only() {
    let f = Fixture::new().await;
    f.active_page().await;
    assert_eq!(f.relayed(APP, "/app/sign-in").await, StatusCode::OK);
    assert_eq!(f.relayed(CUSTOM, "/").await, StatusCode::OK);
    for host in ["localhost", "status-page", "127.0.0.1:8787", "[::1]:8787"] {
        for path in ["/app/sign-in", "/healthz"] {
            assert_eq!(f.relayed(host, path).await, StatusCode::NOT_FOUND, "{host}{path}");
        }
    }
}

/// The running server also mounts the routes of the collectors.
#[tokio::test]
async fn the_running_server_sorts_hosts_too() {
    let f = Fixture::new().await;
    let settings = Settings {
        public_url: ORIGIN.parse().unwrap(),
        ..Settings::default()
    };
    let app = Runtime::new(f.store.clone(), Key::from_bytes(&[8; 32]), &settings, None)
        .await
        .unwrap()
        .router_with_phase3(&f.phase3)
        .unwrap();
    for path in ["/app/sign-in", MONITORS_PATH] {
        for host in [APP, "unknown.example.net"] {
            let request = Request::get(path)
                .header(header::HOST, host)
                .extension(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()))
                .body(Body::empty())
                .unwrap();
            let status = app.clone().oneshot(request).await.unwrap().status();
            assert_eq!(status == StatusCode::NOT_FOUND, host != APP, "{host}{path}: {status}");
        }
    }
}

#[tokio::test]
async fn one_organisation_cannot_take_the_domain_of_another() {
    let f = Fixture::new().await;
    let (page, claim) = f.active_page().await;
    let rival_page = f.page(RIVAL, "rival").await;
    let rival = f.claim(RIVAL, rival_page, CUSTOM).await;
    assert_ne!(claim["records"][0]["value"], rival["records"][0]["value"]);

    // The owner's record does not help the rival.
    f.check_after(0).await;
    assert_eq!(f.claims(RIVAL, rival_page).await[0]["problem"], "record_missing");

    // Nor do both records at once: the first one keeps the name.
    let record = claim["records"][0]["name"].as_str().unwrap();
    let value = |claim: &Value| claim["records"][0]["value"].as_str().unwrap().to_owned();
    f.dns.set(record, Some(&[&value(&claim), &value(&rival)]));
    f.check_after(3600).await;
    let refused = &f.claims(RIVAL, rival_page).await[0];
    assert_eq!(
        (&refused["status"], &refused["problem"]),
        (&json!("pending"), &json!("hostname_taken"))
    );
    let title = |answer: Answer| answer.json()["page"]["name"].clone();
    assert_eq!(title(f.visit(CUSTOM, "/summary.json").await), "north");

    // The name changed hands: it is released after the delay, then the new owner gets it.
    f.dns.set(record, Some(&[&value(&rival)]));
    f.check_after(3600).await;
    let losing = &f.claims(OWNER, page).await[0];
    assert_eq!(
        (&losing["status"], &losing["problem"]),
        (&json!("active"), &json!("record_missing"))
    );
    f.check_after(RELEASE_AFTER - 1).await;
    assert_eq!(title(f.visit(CUSTOM, "/summary.json").await), "north");
    f.check_after(3600).await;
    assert_eq!(f.claims(OWNER, page).await[0]["status"], "pending");
    f.check_after(300).await;
    assert_eq!(title(f.visit(CUSTOM, "/summary.json").await), "rival");
}

#[tokio::test]
async fn a_dns_failure_releases_nothing_and_a_returned_record_resets_the_delay() {
    let f = Fixture::new().await;
    let (page, claim) = f.active_page().await;
    let record = claim["records"][0]["name"].as_str().unwrap();
    f.dns.set(record, None);
    f.check_after(RELEASE_AFTER * 2).await;
    f.check_after(RELEASE_AFTER * 2).await;
    let kept = &f.claims(OWNER, page).await[0];
    assert_eq!(
        (&kept["status"], &kept["problem"]),
        (&json!("active"), &json!("dns_unavailable"))
    );

    f.dns.set(record, Some(&[]));
    f.check_after(3600).await;
    f.prove(&claim);
    f.check_after(3600).await;
    assert_eq!(f.claims(OWNER, page).await[0]["problem"], Value::Null);
    f.dns.set(record, Some(&[]));
    f.check_after(RELEASE_AFTER).await;
    assert_eq!(f.claims(OWNER, page).await[0]["status"], "active");
}

#[tokio::test]
async fn removal_unpublication_suspension_and_deletion_act_at_once() {
    let f = Fixture::new().await;
    let (page, claim) = f.active_page().await;

    let unpublish = format!("/api/v1/pages/{page}/unpublish");
    assert_eq!(
        f.api(OWNER, Method::POST, &unpublish, json!({})).await.status,
        StatusCode::OK
    );
    f.assert_unserved("unpublished").await;
    f.publish(OWNER, page).await;
    assert_eq!(f.certificate(CUSTOM).await, StatusCode::OK);

    for (suspended, served) in [(Some(NOW), StatusCode::NOT_FOUND), (None, StatusCode::OK)] {
        f.store
            .write(move |tx| {
                tx.execute("UPDATE organization SET suspended_at = ?1 WHERE id = 1", [suspended])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(f.visit(CUSTOM, "/").await.status, served);
        assert_eq!(f.certificate(CUSTOM).await, served);
    }

    let domain = format!("/api/v1/pages/{page}/domains/{}", claim["id"]);
    let removed = f.api(OWNER, Method::DELETE, &domain, Value::Null).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    f.assert_unserved("removed").await;

    // The old record does not bring a new claim back.
    let again = f.claim(OWNER, page, CUSTOM).await;
    f.check_after(0).await;
    f.assert_unserved("a new claim needs its own record").await;
    f.prove(&again);
    f.check_after(300).await;
    assert_eq!(f.visit(CUSTOM, "/").await.status, StatusCode::OK);
    let path = format!("/api/v1/pages/{page}");
    let deleted = f.api(OWNER, Method::DELETE, &path, Value::Null).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    f.assert_unserved("deleted page").await;

    let actions: Vec<String> = f
        .store
        .read(|conn| {
            let mut query =
                conn.prepare("SELECT action FROM audit_event WHERE action LIKE 'page.domain.%' ORDER BY id")?;
            let actions = query.query_map([], |row| row.get(0))?;
            Ok(actions.collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        actions,
        ["page.domain.create", "page.domain.delete", "page.domain.create"]
    );
}

#[tokio::test]
async fn domains_follow_the_rights_on_their_page() {
    let f = Fixture::new().await;
    let page = f.page(OWNER, "north").await;
    let claim = f.claim(OWNER, page, CUSTOM).await;
    let list = format!("/api/v1/pages/{page}/domains");
    let one = format!("{list}/{}", claim["id"]);
    let check = format!("{one}/check");
    let body = json!({"hostname": "other.example.net"});

    assert_eq!(
        f.api(VIEWER, Method::GET, &list, Value::Null).await.status,
        StatusCode::OK
    );
    for (account, status) in [(VIEWER, StatusCode::FORBIDDEN), (RIVAL, StatusCode::NOT_FOUND)] {
        for (method, path) in [(Method::POST, &list), (Method::DELETE, &one), (Method::POST, &check)] {
            let answer = f.api(account, method.clone(), path, body.clone()).await;
            assert_eq!(answer.status, status, "{account} {method} {path}");
        }
    }
    assert_eq!(
        f.api(RIVAL, Method::GET, &list, Value::Null).await.status,
        StatusCode::NOT_FOUND
    );
    // A domain is reached through its own page only.
    let sibling = f.page(OWNER, "south").await;
    let wrong = format!("/api/v1/pages/{sibling}/domains/{}", claim["id"]);
    assert_eq!(
        f.api(OWNER, Method::DELETE, &wrong, Value::Null).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(f.claims(OWNER, page).await.as_array().unwrap().len(), 1);

    // Checks by hand do not become a way to flood the resolver.
    f.prove(&claim);
    let checked = f.api(OWNER, Method::POST, &check, json!({})).await;
    assert_eq!(checked.json()["status"], "active");
    let lookups = f.dns.lookups.load(Ordering::Relaxed);
    assert_eq!(
        f.api(OWNER, Method::POST, &check, json!({})).await.status,
        StatusCode::OK
    );
    assert_eq!(f.dns.lookups.load(Ordering::Relaxed), lookups);
}

#[tokio::test]
async fn new_claims_do_not_delay_the_check_of_an_active_domain() {
    let f = Fixture::new().await;
    let (page, claim) = f.active_page().await;
    let mut others = Vec::new();
    for slug in ["east", "south", "west"] {
        others.push(f.page(OWNER, slug).await);
    }
    f.now.fetch_add(3600, Ordering::Relaxed);
    for other in others {
        for index in 0..10 {
            f.claim(OWNER, other, &format!("s{index}.p{other}.example.net")).await;
        }
    }
    f.dns.set(claim["records"][0]["name"].as_str().unwrap(), Some(&[]));
    f.check_after(0).await;
    assert_eq!(f.claims(OWNER, page).await[0]["problem"], "record_missing");
}

#[tokio::test]
async fn checks_asked_at_the_same_time_look_up_once() {
    let f = Fixture::new().await;
    let page = f.page(OWNER, "north").await;
    let claim = f.claim(OWNER, page, CUSTOM).await;
    f.prove(&claim);
    f.dns.slow.store(true, Ordering::Relaxed);
    let check = format!("/api/v1/pages/{page}/domains/{}/check", claim["id"]);
    let answers = join_all((0..5).map(|_| f.api(OWNER, Method::POST, &check, json!({})))).await;
    assert!(answers.iter().all(|answer| answer.status == StatusCode::OK));
    assert_eq!(f.dns.lookups.load(Ordering::Relaxed), 2, "one TXT and one CNAME");
    assert_eq!(f.claims(OWNER, page).await[0]["status"], "active");
}

#[tokio::test]
async fn refused_names_and_the_bound_per_page() {
    let f = Fixture::new().await;
    let page = f.page(OWNER, "north").await;
    let list = format!("/api/v1/pages/{page}/domains");
    let refusal = |answer: Answer| {
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", answer.body);
        answer.json()["errors"][0]["code"].clone()
    };
    for (hostname, code) in [
        ("192.0.2.1", "invalid"),
        ("*.example.net", "invalid"),
        ("https://status.example.net/", "invalid"),
        ("localhost", "invalid"),
        ("APP.example.com", "reserved"),
        ("pages.example.com.", "reserved"),
    ] {
        let answer = f.api(OWNER, Method::POST, &list, json!({ "hostname": hostname })).await;
        assert_eq!(refusal(answer), code, "{hostname}");
    }
    for index in 0..10 {
        f.claim(OWNER, page, &format!("s{index}.example.net")).await;
    }
    for (hostname, code) in [("s0.example.net", "duplicate"), ("s10.example.net", "limit_reached")] {
        let answer = f.api(OWNER, Method::POST, &list, json!({ "hostname": hostname })).await;
        assert_eq!(refusal(answer), code, "{hostname}");
    }

    // Abandoned claims stop costing lookups.
    f.check_after(8 * 86_400).await;
    assert_eq!(f.dns.lookups.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_instance_without_custom_domains_does_not_change() {
    let f = Fixture::with_domains(false).await;
    let page = f.page(OWNER, "north").await;
    let list = format!("/api/v1/pages/{page}/domains");
    let answer = f.api(OWNER, Method::GET, &list, Value::Null).await;
    assert_eq!(answer.json(), json!({"target": null, "items": []}));
    let refused = f.api(OWNER, Method::POST, &list, json!({ "hostname": CUSTOM })).await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert_eq!(f.visit("any.example.net", "/healthz").await.status, StatusCode::OK);
    assert_eq!(f.certificate(CUSTOM).await, StatusCode::NOT_FOUND);
}
