//! Subscriptions by email, from the form of a page to the message its reader receives.

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::params;
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::http::admin::mail::{SmtpSettings, SmtpTransport};
use twt_status::http::admin::{credential_digest, AdminState};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::phase3::Phase3;
use twt_status::store::Store;
use url::Url;

const ORIGIN: &str = "https://status.example.com";
const WRITER: &str = "subscribers-test-writer";
const READER: &str = "subscribers-test-reader";
const OTHER: &str = "subscribers-test-other";
const ANNA: &str = "anna@example.net";
const BASIL: &str = "basil@example.net";
const PAGE: &str = "/api/v1/pages/1";

/// A message as its reader sees it.
#[derive(Clone, Debug)]
struct Mail {
    to: String,
    headers: String,
    body: String,
}

impl Mail {
    fn read(raw: &str) -> Self {
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        // A long header continues on lines that start with a space.
        let headers = headers.replace("\r\n ", " ");
        let to = headers.lines().find_map(|line| line.strip_prefix("To: ")).unwrap();
        let body: String = body.split_whitespace().collect();
        Self {
            to: to.trim_matches(['<', '>']).to_owned(),
            body: String::from_utf8(STANDARD.decode(body).unwrap()).unwrap(),
            headers: headers.clone(),
        }
    }

    /// What follows a mark in a link of the message.
    fn token(&self, mark: &str) -> String {
        let link = self.body.lines().find_map(|line| line.split_once(mark)).unwrap();
        link.1.trim().to_owned()
    }
}

struct Relay {
    port: u16,
    ca: tempfile::TempDir,
    inbox: Arc<Mutex<Vec<Mail>>>,
    /// The answers to the next messages. Accepted once there are none left.
    replies: Arc<Mutex<VecDeque<&'static str>>>,
    task: JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = rcgen::KeyPair::generate().unwrap();
        let params = rcgen::CertificateParams::new(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let ca = tempfile::tempdir().unwrap();
        let encoded = STANDARD.encode(certificate.der());
        let pem = format!("-----BEGIN CERTIFICATE-----\n{encoded}\n-----END CERTIFICATE-----\n");
        std::fs::write(ca.path().join("ca.pem"), pem).unwrap();
        let tls = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls));
        let (inbox, replies) = (Arc::default(), Arc::default());
        let task = tokio::spawn({
            let (inbox, replies) = (Arc::clone(&inbox), Arc::clone(&replies));
            async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    tokio::spawn(receive(stream, tls.clone(), Arc::clone(&inbox), Arc::clone(&replies)));
                }
            }
        });
        Self {
            port,
            ca,
            inbox,
            replies,
            task,
        }
    }

    fn transport(&self) -> SmtpTransport {
        let settings: SmtpSettings = serde_json::from_value(json!({
            "host": Ipv4Addr::LOCALHOST.to_string(),
            "port": self.port,
            "tls": "implicit",
            "from": "status@example.com",
            "ca_file": self.ca.path().join("ca.pem"),
        }))
        .unwrap();
        settings.validate().unwrap()
    }

    fn take(&self) -> Vec<Mail> {
        let mut mails = std::mem::take(&mut *self.inbox.lock().unwrap());
        mails.sort_by(|a, b| a.to.cmp(&b.to));
        mails
    }

    fn answer(&self, reply: &'static str) {
        self.replies.lock().unwrap().push_back(reply);
    }
}

async fn receive(
    stream: TcpStream,
    tls: TlsAcceptor,
    inbox: Arc<Mutex<Vec<Mail>>>,
    replies: Arc<Mutex<VecDeque<&'static str>>>,
) -> Option<()> {
    let mut stream = BufReader::new(tls.accept(stream).await.ok()?);
    stream.write_all(b"220 example.org SMTP\r\n").await.ok()?;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let answer = match line.get(..4).unwrap_or_default() {
            "EHLO" | "MAIL" | "RCPT" => "250 ok",
            "DATA" => {
                stream.write_all(b"354 go on\r\n").await.ok()?;
                let mut raw = String::new();
                while !raw.ends_with("\r\n.\r\n") {
                    stream.read_line(&mut raw).await.ok()?;
                }
                let reply = replies.lock().unwrap().pop_front().unwrap_or("250 accepted");
                if reply.starts_with('2') {
                    inbox.lock().unwrap().push(Mail::read(raw.trim_end_matches(".\r\n")));
                }
                reply
            }
            "QUIT" => {
                let _ = stream.write_all(b"221 bye\r\n").await;
                return None;
            }
            _ => "250 ok",
        };
        stream.write_all(format!("{answer}\r\n").as_bytes()).await.ok()?;
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    phase3: Phase3,
    app: Router,
    relay: Option<Relay>,
    now: Arc<AtomicI64>,
}

impl Fixture {
    /// One published page with two services, open to subscriptions.
    async fn new() -> Self {
        let fixture = Self::closed().await;
        let settings = fixture
            .manage(Method::PUT, &format!("{PAGE}/subscriptions"), json!({"email": true}))
            .await;
        assert_eq!(settings["email"], true);
        fixture
    }

    async fn closed() -> Self {
        Self::with_static_host(None).await
    }

    async fn with_static_host(static_host: Option<&str>) -> Self {
        Self::build(static_host, Some(Relay::start().await)).await
    }

    async fn build(static_host: Option<&str>, relay: Option<Relay>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicI64::new(clock::now()));
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let url = Url::parse(ORIGIN).unwrap();
        let time = now.clone();
        let clock = Arc::new(move || time.load(Ordering::Relaxed));
        let static_host = static_host.map(|host| Url::parse(host).unwrap());
        let phase3 = Phase3::with_shell_origin(store.clone(), &key, url.clone(), static_host, vec![], None, clock)
            .unwrap()
            .with_mail(relay.as_ref().map(Relay::transport));
        let time = now.clone();
        let mut admin = AdminState::new(store.clone())
            .with_security(key.clone(), url)
            .with_clock(move || time.load(Ordering::Relaxed));
        admin.access = Arc::new(twt_status::http::admin::access::Access::new(store.clone()));
        let identity = Arc::new(twt_status::http::admin::identity::Identity::new(
            store.clone(),
            key,
            vec![],
        ));
        admin.identity = identity.clone();
        let app =
            router_with_phase3(AppState { store: store.clone() }, admin, &phase3).layer(axum::Extension(identity));
        let created_at = now.load(Ordering::Relaxed);
        store
            .write(move |tx| {
                tx.execute_batch(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 0);
                     INSERT INTO account (id, email, password_hash, created_at)
                     VALUES (1, 'editor@example.com', 'fixture', 0);
                     INSERT INTO membership (org_id, account_id, role, created_at)
                     VALUES (1, 1, 'editor', 0), (2, 1, 'editor', 0);
                     INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                         max_retries, timeout, resend_interval, upside_down, expiry_notification)
                     VALUES (1, 1, 'private-api', 1, 1, 'http', X'00', 60, 60, 0, 10, 0, 0, 0),
                            (2, 1, 'private-shop', 1, 1, 'http', X'00', 60, 60, 0, 10, 0, 0, 0);
                     INSERT INTO status_page (org_id, id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'services', 'published', 'public', 'Services', '', 'en', '[]'),
                            (1, 2, 'draft', 'draft', 'public', 'Draft', '', 'en', '[]'),
                            (1, 3, 'second', 'published', 'public', 'Second', '', 'en', '[]');
                     INSERT INTO page_component (org_id, page_id, id, monitor_id, public_id, name, published, position)
                     VALUES (1, 1, 1, 1, 'c-api', 'API', 1, 0), (1, 1, 2, 2, 'c-shop', 'Shop', 1, 1),
                            (1, 1, 3, 2, 'c-hidden', 'Hidden', 0, 2);",
                )?;
                for (org, secret, scope) in [(1, WRITER, "write"), (1, READER, "read"), (2, OTHER, "write")] {
                    tx.execute(
                        "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                         VALUES (?1, ?2, 'Fixture', ?3, 1, ?4)",
                        params![org, credential_digest(secret).as_slice(), scope, created_at],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        Self {
            _directory: directory,
            store,
            phase3,
            app,
            relay,
            now,
        }
    }

    fn relay(&self) -> &Relay {
        self.relay.as_ref().unwrap()
    }

    fn advance(&self, seconds: i64) {
        self.now.fetch_add(seconds, Ordering::Relaxed);
    }

    async fn call(
        &self,
        request: axum::http::request::Builder,
        client: &str,
        body: String,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let peer: SocketAddr = format!("{client}:12345").parse().unwrap();
        let request = request
            .header(header::HOST, "status.example.com")
            .extension(ConnectInfo(peer));
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        (
            status,
            headers,
            to_bytes(response.into_body(), 1024 * 1024).await.unwrap(),
        )
    }

    async fn api(&self, method: Method, path: &str, token: &str, body: Value) -> (StatusCode, Bytes) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let (status, _, bytes) = self.call(request, "192.0.2.10", body.to_string()).await;
        (status, bytes)
    }

    async fn manage(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, bytes) = self.api(method, path, WRITER, body).await;
        assert!(
            status.is_success(),
            "{path}: {status} {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    async fn visit(&self, path: &str, client: &str, body: Value) -> (StatusCode, Bytes) {
        let request = Request::post(format!("/p/services/{path}")).header(header::CONTENT_TYPE, "application/json");
        let (status, _, bytes) = self.call(request, client, body.to_string()).await;
        (status, bytes)
    }

    /// Asks for the messages of the page, as one visitor per address.
    async fn ask(&self, email: &str, choice: Value) -> StatusCode {
        let mut body = json!({"email": email});
        body.as_object_mut()
            .unwrap()
            .extend(choice.as_object().unwrap().clone());
        let client = format!("198.51.100.{}", email.len());
        self.visit("subscriptions", &client, body).await.0
    }

    async fn subscribe(&self, email: &str, choice: Value) {
        assert_eq!(self.ask(email, choice).await, StatusCode::ACCEPTED);
        let mail = self.deliver().await.pop().unwrap();
        assert_eq!(mail.to, email);
        assert_eq!(self.confirm(&mail.token("#subscribe=")).await, StatusCode::NO_CONTENT);
    }

    async fn confirm(&self, token: &str) -> StatusCode {
        self.visit("subscriptions/confirm", "198.51.100.1", json!({"token": token}))
            .await
            .0
    }

    /// What arrives once the page has been followed and the queue emptied.
    async fn deliver(&self) -> Vec<Mail> {
        self.phase3.follow_incidents().await.unwrap();
        self.phase3.deliver_once().await.unwrap();
        self.relay().take()
    }

    async fn restart_deliveries(&self) -> Phase3 {
        let store = Store::open(&self._directory.path().join("data")).await.unwrap();
        let now = self.now.clone();
        Phase3::new(
            store,
            &Key::from_bytes(&[7; 32]),
            Url::parse(ORIGIN).unwrap(),
            vec![],
            None,
            Arc::new(move || now.load(Ordering::Relaxed)),
        )
        .unwrap()
        .with_mail(Some(self.relay().transport()))
    }

    async fn maintenance(&self, rule: Option<i64>, schedule: Value) -> String {
        let base = "/api/v1/maintenances";
        let body = json!({"name": "Service update", "monitor_ids": [1], "schedule": schedule});
        let id = if let Some(id) = rule {
            self.manage(Method::PUT, &format!("{base}/{id}"), body).await;
            id
        } else {
            self.manage(Method::POST, base, body).await["id"].as_i64().unwrap()
        };
        format!("{base}/{id}")
    }

    async fn announce(&self, rule: &str, start: i64, mail: Value) -> Value {
        let mut body = json!({
            "page_id": 1, "name": "Service update", "component_ids": [1],
            "body_markdown": "We will update the service.", "occurrence": start.to_string(),
        });
        body.as_object_mut().unwrap().extend(mail.as_object().unwrap().clone());
        self.manage(Method::POST, &format!("{rule}/announcements"), body).await
    }

    async fn publish(&self, name: &str, components: &[i64]) -> i64 {
        let components: Vec<_> = components
            .iter()
            .map(|id| json!({"id": id, "override_state": null}))
            .collect();
        let body = json!({"page_id": 1, "name": name, "impact": "major", "components": components,
                          "body_markdown": "We are looking into it."});
        let id = self.manage(Method::POST, "/api/v1/incidents", body).await["id"]
            .as_i64()
            .unwrap();
        self.manage(Method::POST, &format!("/api/v1/incidents/{id}/publish"), Value::Null)
            .await;
        id
    }

    async fn update(&self, id: i64, status: &str, text: &str) {
        let body = json!({"status": status, "body_markdown": text});
        self.manage(Method::POST, &format!("/api/v1/incidents/{id}/updates"), body)
            .await;
    }

    async fn resolve(&self, id: i64) {
        let body = json!({"body_markdown": "Everything works again."});
        self.manage(Method::POST, &format!("/api/v1/incidents/{id}/resolve"), body)
            .await;
    }

    async fn subscribers(&self) -> Vec<Value> {
        let list = self
            .manage(Method::GET, &format!("{PAGE}/subscribers"), Value::Null)
            .await;
        list["items"].as_array().unwrap().clone()
    }

    async fn sql(&self, statement: &'static str) {
        self.store
            .write(move |tx| Ok(tx.execute_batch(statement)?))
            .await
            .unwrap();
    }

    async fn public_id(&self, page: i64) -> String {
        self.store
            .read(move |conn| {
                Ok(
                    conn.query_row("SELECT public_id FROM status_page WHERE id = ?1", [page], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap()
    }

    async fn affect(&self, id: i64, components: &[i64]) {
        let components: Vec<_> = components
            .iter()
            .map(|id| json!({"id": id, "override_state": null}))
            .collect();
        self.manage(
            Method::PATCH,
            &format!("/api/v1/incidents/{id}"),
            json!({"components": components}),
        )
        .await;
    }

    async fn manage_other(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, bytes) = self.api(method, path, OTHER, body).await;
        assert!(status.is_success(), "{path}: {status}");
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    /// Another organisation has a page, and BASIL follows it.
    async fn follow_small_page(&self) {
        self.sql(
            "INSERT INTO status_page (org_id, id, slug, lifecycle, visibility, title, description, locale, footer_links)
             VALUES (2, 4, 'small', 'published', 'public', 'Small', '', 'en', '[]');",
        )
        .await;
        self.manage_other(Method::PUT, "/api/v1/pages/4/subscriptions", json!({"email": true}))
            .await;
        let visit = async |path: &str, body: Value| {
            let request = Request::post(format!("/p/small/{path}")).header(header::CONTENT_TYPE, "application/json");
            self.call(request, "203.0.113.1", body.to_string()).await.0
        };
        let asked = visit("subscriptions", json!({"email": BASIL})).await;
        assert_eq!(asked, StatusCode::ACCEPTED);
        let token = self.deliver().await[0].token("#subscribe=");
        let confirmed = visit("subscriptions/confirm", json!({"token": token})).await;
        assert_eq!(confirmed, StatusCode::NO_CONTENT);
    }

    async fn publish_small_outage(&self) {
        let body = json!({"page_id": 4, "name": "Small outage", "impact": "major", "components": [],
                          "body_markdown": "We are looking into it."});
        let id = self.manage_other(Method::POST, "/api/v1/incidents", body).await["id"].clone();
        self.manage_other(Method::POST, &format!("/api/v1/incidents/{id}/publish"), Value::Null)
            .await;
    }

    async fn count(&self, table: &'static str) -> i64 {
        self.store
            .read(move |conn| Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))?))
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn maintenance_notice_moves_and_reminds_once_across_restart_and_clock_change() {
    let f = Fixture::new().await;
    f.sql(
        "INSERT OR REPLACE INTO organization_preference (org_id, time_zone) VALUES (1, 'Europe/Paris');
           UPDATE status_page SET locale = 'fr' WHERE org_id = 1 AND id = 1;",
    )
    .await;
    f.subscribe(ANNA, json!({"components": ["c-api"]})).await;
    f.subscribe(BASIL, json!({"components": ["c-shop"]})).await;
    let start = clock::parse_stamp("2030-03-30T23:00:00Z").unwrap();
    let moved = start + 26 * 3600;
    f.now.store(start - 3 * clock::DAY, Ordering::Relaxed);
    let rule = f
        .maintenance(
            None,
            json!({"kind": "single", "starts": "2030-03-31T00:00", "duration_minutes": 60}),
        )
        .await;
    let plain = f.announce(&rule, start, json!({})).await;
    assert_eq!(plain["notify_subscribers"], false);
    assert!(f.deliver().await.is_empty());
    let notice = f
        .announce(&rule, start, json!({"notify_subscribers": true, "reminder_hours": 24}))
        .await;
    assert_eq!(notice["id"], plain["id"]);
    let restarted = f.restart_deliveries().await;
    restarted.deliver_once().await.unwrap();
    let initial = f.relay().take();
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].to, ANNA);
    assert!(initial[0].body.contains("Maintenance annoncée"));
    assert!(initial[0]
        .headers
        .contains("List-Unsubscribe-Post: List-Unsubscribe=One-Click"));
    assert!(f.deliver().await.is_empty());

    let id = rule.rsplit('/').next().unwrap().parse().unwrap();
    f.maintenance(
        Some(id),
        json!({"kind": "single", "starts": "2030-04-01T03:00", "duration_minutes": 60}),
    )
    .await;
    let detail = format!("{rule}/announcements/{}", notice["id"]);
    let edited = f.manage(Method::GET, &detail, Value::Null).await;
    assert_eq!(edited["occurrence"], moved.to_string());
    f.now.store(start - clock::DAY, Ordering::Relaxed);
    assert!(f.deliver().await.is_empty());
    f.now.store(moved - clock::DAY - 1, Ordering::Relaxed);
    assert!(f.deliver().await.is_empty());

    f.advance(1);
    restarted.follow_incidents().await.unwrap();
    restarted.deliver_once().await.unwrap();
    let reminder = f.relay().take();
    assert_eq!(reminder.len(), 1);
    assert_eq!(reminder[0].to, ANNA);
    assert!(reminder[0].body.contains("Rappel de maintenance"));
    assert!(reminder[0].body.contains("2030-04-01 01:00 UTC"));
    assert!(f.deliver().await.is_empty());
    f.maintenance(
        Some(id),
        json!({"kind": "single", "starts": "2030-04-03T03:00", "duration_minutes": 60}),
    )
    .await;
    f.advance(2 * clock::DAY);
    assert!(f.deliver().await.is_empty());

    f.manage(Method::DELETE, &rule, Value::Null).await;
    let cancellation = f.deliver().await;
    assert_eq!(cancellation.len(), 1);
    assert_eq!(cancellation[0].to, ANNA);
    assert!(cancellation[0].body.contains("Maintenance annulée"));
    assert!(f.deliver().await.is_empty());
}

#[tokio::test]
async fn short_notice_and_withdrawal_only_mail_recipients_already_notified() {
    let f = Fixture::new().await;
    f.subscribe(ANNA, json!({})).await;
    f.subscribe(BASIL, json!({})).await;
    let now = f.now.load(Ordering::Relaxed);
    let start = (now + 3600) / 60 * 60;
    let local = clock::stamp(start);
    let schedule = json!({"kind": "single", "starts": &local[..16], "duration_minutes": 60});
    let rule = f.maintenance(None, schedule.clone()).await;
    let mail = json!({"notify_subscribers": true, "reminder_hours": 24});
    let detail = f.announce(&rule, start, mail.clone()).await;
    f.manage(
        Method::DELETE,
        &format!("{rule}/announcements/{}", detail["id"]),
        Value::Null,
    )
    .await;
    assert!(f.deliver().await.is_empty());

    let rule = f.maintenance(None, schedule).await;
    f.announce(&rule, start, mail).await;
    f.relay().answer("550 mailbox unavailable");
    let initial = f.deliver().await;
    assert_eq!(initial.len(), 1);
    assert!(initial[0].body.contains("Maintenance announcement"));
    f.advance(30 * 60);
    assert!(f.deliver().await.is_empty());
    f.manage(Method::DELETE, &rule, Value::Null).await;
    let cancellation = f.deliver().await;
    assert_eq!(cancellation.len(), 1);
    assert_eq!(cancellation[0].to, initial[0].to);
    assert!(cancellation[0].body.contains("Maintenance cancelled"));
}

fn recipients(mails: &[Mail]) -> Vec<&str> {
    mails.iter().map(|mail| mail.to.as_str()).collect()
}

#[tokio::test]
async fn page_takes_no_address_until_its_owner_says_so() {
    let page = Fixture::closed().await;
    let offered = |body: &Bytes| serde_json::from_slice::<Value>(body).unwrap()["page"]["email_subscriptions"].clone();
    let summary = || Request::get("/p/services/summary.json");
    assert_eq!(
        offered(&page.call(summary(), "192.0.2.1", String::new()).await.2),
        Value::Null
    );
    assert_eq!(page.ask(ANNA, json!({})).await, StatusCode::NOT_FOUND);

    let settings = format!("{PAGE}/subscriptions");
    assert_eq!(
        page.api(Method::PUT, &settings, READER, json!({"email": true})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        page.api(Method::PUT, &settings, OTHER, json!({"email": true})).await.0,
        StatusCode::NOT_FOUND
    );
    page.manage(Method::PUT, &settings, json!({"email": true})).await;
    assert_eq!(offered(&page.call(summary(), "192.0.2.1", String::new()).await.2), true);
    assert_eq!(page.ask(ANNA, json!({})).await, StatusCode::ACCEPTED);

    // Turning it off again drops what was waiting.
    page.manage(Method::PUT, &settings, json!({"email": false})).await;
    assert!(page.deliver().await.is_empty());
}

#[tokio::test]
async fn address_is_stored_only_once_confirmed() {
    let page = Fixture::new().await;
    assert_eq!(page.ask(" Anna@Example.net ", json!({})).await, StatusCode::ACCEPTED);
    let mail = page.deliver().await.pop().unwrap();
    assert_eq!(mail.to, ANNA);
    assert!(mail.headers.contains("Confirm your subscription to Services"));
    assert!(mail.body.contains("https://status.example.com/p/services/#subscribe="));
    assert_eq!(page.count("page_subscriber").await, 0);
    assert_eq!(page.count("page_delivery").await, 0);

    let token = mail.token("#subscribe=");
    let elsewhere = Request::post("/p/second/subscriptions/confirm").header(header::CONTENT_TYPE, "application/json");
    page.manage(Method::PUT, "/api/v1/pages/3/subscriptions", json!({"email": true}))
        .await;
    let (status, ..) = page
        .call(elsewhere, "192.0.2.1", json!({"token": token}).to_string())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a link works on its own page only");
    assert_eq!(page.confirm("not-a-token").await, StatusCode::NOT_FOUND);
    // Mail software opens links: only a press on the page confirms.
    let (status, ..) = page
        .call(
            Request::get("/p/services/subscriptions/confirm"),
            "192.0.2.1",
            String::new(),
        )
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    page.advance(24 * 3600);
    assert_eq!(page.confirm(&token).await, StatusCode::NOT_FOUND, "a link lasts a day");
    page.advance(-60);
    assert_eq!(page.confirm(&token).await, StatusCode::NO_CONTENT);
    assert_eq!(page.confirm(&token).await, StatusCode::NO_CONTENT);
    let subscribers = page.subscribers().await;
    assert_eq!(subscribers.len(), 1);
    assert_eq!(subscribers[0]["email"], ANNA);
    let stored: Vec<u8> = page
        .store
        .read(|conn| {
            Ok(
                conn.query_row("SELECT address, address_digest FROM page_subscriber", [], |row| {
                    Ok([row.get::<_, Vec<u8>>(0)?, row.get(1)?].concat())
                })?,
            )
        })
        .await
        .unwrap();
    assert!(!stored.windows(4).any(|bytes| bytes == b"anna"));
}

#[tokio::test]
async fn form_never_tells_whether_an_address_is_known() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.advance(120);
    let known = page.visit("subscriptions", "203.0.113.1", json!({"email": ANNA})).await;
    let unknown = page
        .visit("subscriptions", "203.0.113.2", json!({"email": BASIL}))
        .await;
    assert_eq!(known, unknown);
    // A second request within the minute sends nothing and answers the same.
    assert_eq!(
        page.visit("subscriptions", "203.0.113.3", json!({"email": BASIL}))
            .await,
        unknown
    );
    // The same mailbox under another label.
    assert_eq!(
        page.visit("subscriptions", "203.0.113.4", json!({"email": "basil+2@example.net"}))
            .await,
        unknown
    );
    assert_eq!(recipients(&page.deliver().await), [ANNA, BASIL]);
}

#[tokio::test]
async fn spellings_of_one_mailbox_share_its_limit() {
    let page = Fixture::new().await;
    for email in [
        "anna.smith@gmail.com",
        "a.n.n.a.smith@gmail.com",
        "annasmith+status@googlemail.com",
    ] {
        assert_eq!(page.ask(email, json!({})).await, StatusCode::ACCEPTED);
    }
    // Elsewhere, dots may tell two people apart.
    for email in ["anna.smith@example.net", "annasmith@example.net"] {
        assert_eq!(page.ask(email, json!({})).await, StatusCode::ACCEPTED);
    }
    assert_eq!(
        recipients(&page.deliver().await),
        [
            "anna.smith@example.net",
            "anna.smith@gmail.com",
            "annasmith@example.net"
        ]
    );
}

#[tokio::test]
async fn one_network_sends_a_limited_number_of_confirmations() {
    let page = Fixture::new().await;
    for number in 0..12 {
        let body = json!({"email": format!("visitor-{number}@example.net")});
        let expected = if number < 10 {
            StatusCode::ACCEPTED
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(page.visit("subscriptions", "203.0.113.1", body).await.0, expected);
    }
    assert_eq!(page.deliver().await.len(), 10);
}

#[tokio::test]
async fn wrong_choices_are_refused() {
    let page = Fixture::new().await;
    for body in [
        json!({"email": "nobody"}),
        json!({"email": "root@localhost"}),
        json!({"email": "someone@192.0.2.1"}),
        json!({"email": "a\r\nBcc: b@example.net"}),
        json!({"email": ANNA, "components": []}),
        json!({"email": ANNA, "components": ["c-hidden"]}),
        json!({"email": ANNA, "components": ["c-unknown"]}),
        json!({"email": ANNA, "surprise": true}),
        json!({}),
    ] {
        let (status, _) = page.visit("subscriptions", "192.0.2.1", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(page.deliver().await.is_empty());
}

#[tokio::test]
async fn subscriber_hears_the_start_and_the_end() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.subscribe(BASIL, json!({"every_update": true})).await;

    let id = page.publish("Payments are failing", &[1]).await;
    let start = page.deliver().await;
    assert_eq!(recipients(&start), [ANNA, BASIL]);
    let public_id = page
        .manage(Method::GET, &format!("/api/v1/incidents/{id}"), Value::Null)
        .await["public_id"]
        .clone();
    let mail = &start[0];
    assert!(mail.body.starts_with("Payments are failing\r\nInvestigating, "));
    assert!(mail.body.contains("We are looking into it."));
    assert!(mail.body.contains("Affected services: API"));
    assert!(mail.body.contains(&format!(
        "{ORIGIN}/p/services/incidents/{}",
        public_id.as_str().unwrap()
    )));
    assert!(!mail.body.contains("private") && !mail.body.contains("Automatic"));
    assert!(mail
        .headers
        .contains("List-Unsubscribe-Post: List-Unsubscribe=One-Click"));
    assert!(page.deliver().await.is_empty(), "a message leaves once");

    page.update(id, "identified", "A supplier is down.").await;
    assert_eq!(recipients(&page.deliver().await), [BASIL]);
    page.resolve(id).await;
    let end = page.deliver().await;
    assert_eq!(recipients(&end), [ANNA, BASIL]);
    assert!(end[0].body.contains("Everything works again."));
    assert_eq!(page.count("page_subscriber_incident").await, 0);
}

#[tokio::test]
async fn report_reaches_the_subscribers_only_when_its_publisher_asks() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.subscribe(BASIL, json!({"components": ["c-shop"]})).await;
    let id = page.publish("Payments are failing", &[1]).await;
    page.resolve(id).await;
    page.deliver().await;
    let report = format!("/api/v1/incidents/{id}/report");
    let text = json!({"what_happened": "A disk was full.", "impact": "No payment.", "cause": "",
                      "follow_up": "An alert was added."});
    page.manage(Method::PUT, &report, text).await;
    let publish = async |body: Value| {
        page.manage(Method::POST, &format!("{report}/publish"), body).await;
    };
    let withdraw = async || {
        page.manage(Method::POST, &format!("{report}/withdraw"), Value::Null)
            .await;
    };

    for body in [Value::Null, json!({"notify_subscribers": false})] {
        publish(body).await;
        assert!(page.deliver().await.is_empty());
        withdraw().await;
    }

    publish(json!({"notify_subscribers": true})).await;
    page.phase3.follow_incidents().await.unwrap();
    withdraw().await;
    assert_eq!(page.count("page_delivery").await, 0);
    publish(json!({"notify_subscribers": false})).await;
    assert!(page.deliver().await.is_empty(), "withdrawn before it left");
    withdraw().await;

    page.advance(60);
    publish(json!({"notify_subscribers": true})).await;
    let sent = page.deliver().await;
    assert_eq!(recipients(&sent), [ANNA], "the other service was not concerned");
    let mail = &sent[0];
    assert!(mail.body.starts_with("Payments are failing\r\nIncident report, "));
    for part in [
        "Affected services\r\nAPI",
        "What happened\r\nA disk was full.",
        "What changes\r\nAn alert was added.",
    ] {
        assert!(mail.body.contains(part), "{part} is missing from {}", mail.body);
    }
    assert!(!mail.body.contains("Everything works again.") && !mail.body.contains("Cause"));
    assert!(mail.headers.contains("List-Unsubscribe-Post"));
    assert!(page.deliver().await.is_empty(), "a report leaves once");
}

#[tokio::test]
async fn subscriber_of_one_service_hears_about_that_service_only() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({"components": ["c-shop"]})).await;
    let id = page.publish("API errors", &[1]).await;
    assert!(page.deliver().await.is_empty());

    // The incident reaches their service: it starts for them.
    let components = json!({"components": [{"id": 1, "override_state": null}, {"id": 2, "override_state": null}]});
    page.manage(Method::PATCH, &format!("/api/v1/incidents/{id}"), components)
        .await;
    page.update(id, "identified", "The shop is affected too.").await;
    let mails = page.deliver().await;
    assert_eq!(recipients(&mails), [ANNA]);
    assert!(mails[0].body.contains("The shop is affected too."));

    // Choosing again replaces the earlier choice.
    page.advance(120);
    page.subscribe(ANNA, json!({"components": ["c-api"]})).await;
    let subscribers = page.subscribers().await;
    assert_eq!(subscribers.len(), 1);
    assert_eq!(subscribers[0]["component_ids"], json!([1]));
}

#[tokio::test]
async fn service_that_joins_or_leaves_an_incident_keeps_its_subscribers_informed() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({"components": ["c-shop"]})).await;
    page.subscribe(BASIL, json!({"every_update": true})).await;
    let id = page.publish("API errors", &[1]).await;
    assert_eq!(recipients(&page.deliver().await), [BASIL]);

    page.affect(id, &[1, 2]).await;
    let mails = page.deliver().await;
    assert_eq!(recipients(&mails), [ANNA], "nobody receives the same message twice");
    assert!(mails[0].body.contains("We are looking into it."));
    assert!(mails[0].body.contains("Affected services: API, Shop"));
    page.affect(id, &[2, 1]).await;
    assert!(page.deliver().await.is_empty());

    page.affect(id, &[1]).await;
    page.resolve(id).await;
    assert_eq!(recipients(&page.deliver().await), [ANNA, BASIL]);
}

#[tokio::test]
async fn only_the_latest_message_of_an_incident_leaves() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.subscribe(BASIL, json!({"every_update": true})).await;
    let body = json!({"page_id": 1, "name": "Draft", "impact": "minor", "components": [], "body_markdown": "Unknown."});
    let id = page.manage(Method::POST, "/api/v1/incidents", body).await["id"]
        .as_i64()
        .unwrap();
    page.update(id, "identified", "A cable is cut.").await;
    page.manage(Method::POST, &format!("/api/v1/incidents/{id}/publish"), Value::Null)
        .await;
    page.relay().answer("451 try later");
    page.relay().answer("451 try later");
    assert!(page.deliver().await.is_empty());

    // The first message could not leave: the next one takes its place, for both.
    page.update(id, "monitoring", "The cable is repaired.").await;
    let mails = page.deliver().await;
    assert_eq!(recipients(&mails), [ANNA, BASIL]);
    assert!(mails.iter().all(|mail| mail.body.contains("The cable is repaired.")));
    page.advance(3600);
    assert!(page.deliver().await.is_empty());
}

#[tokio::test]
async fn relay_that_refuses_the_instance_loses_no_message() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    let delayed = |view: Value| view["email_delayed"].as_bool().unwrap();
    let settings = format!("{PAGE}/subscriptions");
    page.publish("Outage", &[1]).await;
    for _ in 0..8 {
        page.relay().answer("535 authentication failed");
        assert!(page.deliver().await.is_empty());
        page.advance(15 * 60);
    }
    assert!(delayed(page.manage(Method::GET, &settings, Value::Null).await));
    assert_eq!(recipients(&page.deliver().await), [ANNA]);
    assert!(!delayed(page.manage(Method::GET, &settings, Value::Null).await));

    // A stranger may have typed this address: its confirmation is not tried for ever.
    assert_eq!(page.ask(BASIL, json!({})).await, StatusCode::ACCEPTED);
    for _ in 0..5 {
        assert_eq!(page.count("page_delivery").await, 1);
        page.relay().answer("451 try later");
        assert!(page.deliver().await.is_empty());
        page.advance(15 * 60);
    }
    assert_eq!(page.count("page_delivery").await, 0);
}

#[tokio::test]
async fn unconfirmed_address_is_forgotten_after_a_day_even_without_a_relay() {
    let page = Fixture::new().await;
    assert_eq!(page.ask(ANNA, json!({})).await, StatusCode::ACCEPTED);
    page.advance(24 * 3600);
    let time = page.now.clone();
    let clock = Arc::new(move || time.load(Ordering::Relaxed));
    let key = Key::from_bytes(&[7; 32]);
    let without_relay = Phase3::new(
        page.store.clone(),
        &key,
        Url::parse(ORIGIN).unwrap(),
        vec![],
        None,
        clock,
    )
    .unwrap();
    without_relay.follow_incidents().await.unwrap();
    assert_eq!(page.count("page_delivery").await, 0);
    assert_eq!(page.count("login_throttle").await, 0);
}

#[tokio::test]
async fn nobody_hears_about_drafts_or_the_past() {
    let page = Fixture::new().await;
    let old = page.publish("Before the subscription", &[1]).await;
    page.deliver().await;
    page.subscribe(ANNA, json!({})).await;
    page.resolve(old).await;
    assert!(page.deliver().await.is_empty(), "no end without a start");

    let body = json!({"page_id": 1, "name": "Draft", "impact": "minor", "components": [], "body_markdown": "Later."});
    let id = page.manage(Method::POST, "/api/v1/incidents", body).await["id"].clone();
    assert!(page.deliver().await.is_empty());
    page.manage(Method::POST, &format!("/api/v1/incidents/{id}/publish"), Value::Null)
        .await;
    assert_eq!(recipients(&page.deliver().await), [ANNA]);
}

#[tokio::test]
async fn leaving_takes_one_press_and_erases_the_address() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.subscribe(BASIL, json!({})).await;
    page.publish("Outage", &[1]).await;
    let mails = page.deliver().await;
    let link = mails[0]
        .headers
        .lines()
        .find_map(|line| line.strip_prefix("List-Unsubscribe:"))
        .unwrap();
    let link = link.trim().trim_matches(['<', '>']);
    assert!(mails[0].body.contains(link));
    let path = link.strip_prefix(ORIGIN).unwrap();

    // The page has another address by now, and is no longer published.
    page.sql("UPDATE status_page SET lifecycle = 'draft', slug = 'renamed' WHERE id = 1")
        .await;
    let (status, headers, question) = page.call(Request::get(path), "192.0.2.1", String::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&question).contains("Stop receiving the incident messages of Services?"));
    assert!(headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("form-action 'self'"));
    assert_eq!(
        page.count("page_subscriber").await,
        2,
        "opening the link changes nothing"
    );
    let elsewhere = path.replace(path.split('/').nth(2).unwrap(), &page.public_id(3).await);
    let (status, ..) = page.call(Request::post(elsewhere), "192.0.2.1", String::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a link works for its own page only");
    for _ in 0..2 {
        let press = Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let (status, ..) = page
            .call(press, "192.0.2.1", "List-Unsubscribe=One-Click".to_owned())
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let left = page.subscribers().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["email"], BASIL);
}

#[tokio::test]
async fn relay_failure_delays_a_message_and_newer_news_replaces_it() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.relay().answer("451 try later");
    let id = page.publish("Outage", &[1]).await;
    assert!(page.deliver().await.is_empty());
    page.advance(29);
    assert!(page.deliver().await.is_empty(), "not before the delay");
    page.advance(1);
    assert_eq!(recipients(&page.deliver().await), [ANNA]);

    page.relay().answer("451 try later");
    page.resolve(id).await;
    assert!(page.deliver().await.is_empty());
    page.advance(7 * 3600);
    assert!(page.deliver().await.is_empty(), "news too old to be useful is dropped");

    page.relay().answer("451 try later");
    let id = page.publish("Second outage", &[1]).await;
    assert!(page.deliver().await.is_empty());
    page.resolve(id).await;
    page.advance(60);
    let mails = page.deliver().await;
    assert_eq!(mails.len(), 1);
    assert!(mails[0].body.contains("Everything works again."));

    page.relay().answer("550 no such mailbox");
    page.publish("Third outage", &[1]).await;
    assert!(page.deliver().await.is_empty());
    assert_eq!(page.count("page_delivery").await, 0);
}

#[tokio::test]
async fn owner_lists_and_erases_subscribers() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({"components": ["c-api"]})).await;
    page.subscribe(BASIL, json!({})).await;
    let path = format!("{PAGE}/subscribers");
    assert_eq!(
        page.api(Method::GET, &path, READER, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        page.api(Method::GET, &path, OTHER, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );

    let first = page.manage(Method::GET, &format!("{path}?limit=1"), Value::Null).await;
    assert_eq!(first["items"][0]["email"], ANNA);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = page
        .manage(Method::GET, &format!("{path}?limit=1&cursor={cursor}"), Value::Null)
        .await;
    assert_eq!(second["items"][0]["email"], BASIL);
    assert_eq!(second["items"][0]["component_ids"], Value::Null);
    assert_eq!(second["next_cursor"], Value::Null);

    let id = first["items"][0]["id"].clone();
    assert_eq!(
        page.api(Method::DELETE, &format!("{path}/{id}"), OTHER, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    page.manage(Method::DELETE, &format!("{path}/{id}"), Value::Null).await;
    assert_eq!(page.subscribers().await.len(), 1);
    page.manage(Method::DELETE, PAGE, Value::Null).await;
    assert_eq!(page.count("page_subscriber").await, 0);
}

#[tokio::test]
async fn daily_limit_of_the_organisation_applies_to_its_pages() {
    let page = Fixture::new().await;
    page.subscribe(ANNA, json!({})).await;
    page.subscribe(BASIL, json!({})).await;
    page.sql("INSERT INTO setting (key, value) VALUES ('quota.organisation.1', '{\"max_emails_per_day\":2}')")
        .await;
    // Strangers have used up the confirmations of the day: the subscribers still hear the news.
    assert_eq!(
        page.ask("carl@example.net", json!({})).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(page.deliver().await.is_empty());
    page.relay().answer("451 try later");
    let id = page.publish("Outage", &[1]).await;
    assert_eq!(page.deliver().await.len(), 1);
    page.advance(60);
    assert_eq!(
        page.deliver().await.len(),
        1,
        "a message that did not leave is not counted"
    );
    page.resolve(id).await;
    assert!(page.deliver().await.is_empty());
    let settings = page
        .manage(Method::GET, &format!("{PAGE}/subscriptions"), Value::Null)
        .await;
    assert_eq!(settings["email_limit_reached"], true);
    assert_eq!(settings["confirmation_limit_reached"], true);
}

#[tokio::test]
async fn message_beyond_the_daily_limit_is_not_queued() {
    let page = Fixture::new().await;
    for email in [ANNA, BASIL, "carl.smith@example.net"] {
        page.subscribe(email, json!({})).await;
    }
    page.sql("INSERT INTO setting (key, value) VALUES ('quota.organisation.1', '{\"max_emails_per_day\":2}')")
        .await;
    page.relay().answer("451 try later");
    page.relay().answer("451 try later");
    let id = page.publish("Outage", &[1]).await;
    page.publish("Second outage", &[1]).await;
    assert!(page.deliver().await.is_empty());
    assert_eq!(page.count("page_delivery").await, 2);
    assert_eq!(page.count("page_subscriber_incident").await, 2);

    // The end takes the place of the start, for those who were to hear about it.
    page.resolve(id).await;
    let mails = page.deliver().await;
    assert_eq!(recipients(&mails), [ANNA, BASIL]);
    assert!(mails.iter().all(|mail| mail.body.contains("Everything works again.")));
}

#[tokio::test]
async fn one_network_leaves_confirmations_to_the_others() {
    let page = Fixture::new().await;
    page.sql("INSERT INTO setting (key, value) VALUES ('quota.organisation.1', '{\"max_emails_per_day\":20}')")
        .await;
    let ask = async |number: usize, client: &str| {
        let body = json!({"email": format!("visitor-{number}@example.net")});
        page.visit("subscriptions", client, body).await.0
    };
    for number in 0..5 {
        assert_eq!(ask(number, "203.0.113.1").await, StatusCode::ACCEPTED);
    }
    page.advance(3 * 3600);
    assert_eq!(ask(5, "203.0.113.1").await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(ask(6, "203.0.113.2").await, StatusCode::ACCEPTED);
    assert_eq!(page.deliver().await.len(), 6);
}

#[tokio::test]
async fn organisations_take_turns_in_the_queue() {
    let page = Fixture::new().await;
    for number in 0..6 {
        let email = format!("{}@example.net", "a".repeat(number + 1));
        page.subscribe(&email, json!({})).await;
    }
    page.follow_small_page().await;

    page.publish("Large outage", &[1]).await;
    page.publish_small_outage().await;

    // The relay stops after the first batch, which is smaller than the queue of the large page.
    for _ in 0..4 {
        page.relay().answer("535 authentication failed");
    }
    assert!(page.deliver().await.is_empty());
    let tried: i64 = page
        .store
        .read(|conn| {
            Ok(
                conn.query_row("SELECT attempts FROM page_delivery WHERE org_id = 2", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(tried, 1);
    page.advance(60);
    assert_eq!(page.deliver().await.len(), 7);
}

#[tokio::test]
async fn many_incidents_of_one_organisation_do_not_hold_back_another() {
    let page = Fixture::new().await;
    page.follow_small_page().await;
    // More than one round queues, all older than the one of the small page.
    page.sql(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 150)
         INSERT INTO incident (org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
         SELECT 1, 1, 'Many ' || i, 'minor', 'investigating', 0, 1, 1, 1 FROM n;
         INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
         SELECT org_id, id, status, 'Text', 'Text', 1 FROM incident WHERE name LIKE 'Many %';",
    )
    .await;
    page.publish_small_outage().await;
    assert_eq!(recipients(&page.deliver().await), [BASIL]);
    assert_eq!(page.count("incident_update WHERE announced = 0").await, 51);
}

#[tokio::test]
async fn only_the_static_host_may_show_the_form_elsewhere() {
    let host = "https://pages.example.org";
    for (static_host, allowed) in [(None, ORIGIN), (Some(host), host)] {
        let page = Fixture::with_static_host(static_host).await;
        let request = Request::options("/p/services/subscriptions").header(header::ORIGIN, "https://other.example.net");
        let (status, headers, _) = page.call(request, "192.0.2.1", String::new()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], allowed);
    }
}

#[tokio::test]
async fn browser_notifications_use_the_shared_queue_and_the_canonical_origin() {
    let shell = "https://pages.example.org";
    let page = Fixture::build(Some(shell), None).await;
    let request = |origin: &str| {
        Request::post("/p/services/subscriptions/browser")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json")
    };
    let key = json!({"action": "key"}).to_string();
    let client = "192.0.2.1";
    assert_eq!(
        page.call(request(shell), client, key.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(page.count("browser_push_key").await, 0);
    let config = format!("{PAGE}/subscriptions");
    let settings = page.manage(Method::PUT, &config, json!({"browser": true})).await;
    assert_eq!(
        (settings["email"].as_bool(), settings["browser"].as_bool()),
        (Some(false), Some(true))
    );
    assert_eq!(
        page.call(request(ORIGIN), client, key.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, headers, first) = page.call(request(shell), client, key.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], shell);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let (_, _, second) = page.call(request(shell), client, key).await;
    assert_eq!(first, second);

    let backup = page._directory.path().join("backup.sqlite3");
    page.store.backup(&backup).await.unwrap();
    let snapshot = rusqlite::Connection::open(backup).unwrap();
    let sealed: Vec<u8> = snapshot
        .query_row("SELECT private_key FROM browser_push_key", [], |row| row.get(0))
        .unwrap();
    assert!(twt_status::crypto::open(&Key::from_bytes(&[7; 32]), &sealed).is_err());
    assert!(sealed.len() > 32);

    let mut address = json!({
        "action": "subscribe",
        "endpoint": "https://fcm.googleapis.com/fcm/send/fixture",
        "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        "auth": "BTBZMqHH6r4Tts7J_aSIgg",
        "components": ["c-api"]
    });
    let mut invalid = address.clone();
    invalid["components"] = json!(["c-hidden"]);
    assert_eq!(
        page.call(request(shell), client, invalid.to_string()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        page.call(request(shell), client, address.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        page.call(request(shell), client, address.to_string()).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        page.count("page_subscriber WHERE kind = 'browser' AND every_update = 0 AND whole_page = 0")
            .await,
        1
    );
    assert_eq!(
        page.count("page_subscriber WHERE instr(address, 'fixture') > 0").await,
        0
    );
    assert!(page.subscribers().await.is_empty());

    page.publish("Another component", &[2]).await;
    page.phase3.follow_incidents().await.unwrap();
    assert_eq!(page.count("page_delivery").await, 0);
    let incident = page.publish("API outage", &[1]).await;
    page.phase3.follow_incidents().await.unwrap();
    assert_eq!(page.count("page_delivery").await, 1);
    let topic = page
        .store
        .read(move |conn| {
            Ok(
                conn.query_row("SELECT push_topic FROM incident WHERE id = ?1", [incident], |row| {
                    row.get::<_, String>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(topic.len(), 32);
    page.resolve(incident).await;
    page.phase3.follow_incidents().await.unwrap();
    assert_eq!(page.count("page_delivery JOIN incident_update ON incident_update.id = page_delivery.update_id WHERE status = 'resolved'").await, 1);
    assert_eq!(page.count("page_delivery").await, 1);
    let again = page
        .store
        .read(move |conn| {
            Ok(
                conn.query_row("SELECT push_topic FROM incident WHERE id = ?1", [incident], |row| {
                    row.get::<_, String>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(topic, again);

    address["action"] = json!("unsubscribe");
    address.as_object_mut().unwrap().remove("components");
    assert_eq!(
        page.call(request(shell), client, address.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(page.count("page_subscriber").await, 0);
    assert_eq!(page.count("page_delivery").await, 0);
}

#[tokio::test]
async fn browser_subscriptions_limit_new_endpoints_per_page() {
    let page = Fixture::build(None, None).await;
    for id in [1, 3] {
        page.manage(
            Method::PUT,
            &format!("/api/v1/pages/{id}/subscriptions"),
            json!({"browser": true}),
        )
        .await;
    }
    page.sql(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 999)
         INSERT INTO page_subscriber (org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
         SELECT 1, 1, 'browser', X'00', CAST(printf('%032d', i) AS BLOB), 1, 0, 0 FROM n;
         INSERT INTO page_subscriber (org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
         VALUES (1, 1, 'email', X'00', zeroblob(32), 1, 0, 0);",
    ).await;
    let request = |slug: &str| {
        Request::post(format!("/p/{slug}/subscriptions/browser"))
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
    };
    let mut address = json!({
        "action": "subscribe",
        "endpoint": "https://fcm.googleapis.com/fcm/send/last-slot",
        "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        "auth": "BTBZMqHH6r4Tts7J_aSIgg"
    });
    let client = "192.0.2.1";
    assert_eq!(
        page.call(request("services"), client, address.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
    let mut extra = address.clone();
    extra["endpoint"] = json!("https://fcm.googleapis.com/fcm/send/extra");
    let (status, _, body) = page.call(request("services"), client, extra.to_string()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"],
        "browser_subscription_limit"
    );
    assert_eq!(
        page.call(request("second"), client, extra.to_string()).await.0,
        StatusCode::NO_CONTENT
    );

    page.advance(60);
    address["every_update"] = json!(true);
    assert_eq!(
        page.call(request("services"), client, address.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        page.count("page_subscriber WHERE page_id = 1 AND kind = 'browser'")
            .await,
        1000
    );
    assert_eq!(
        page.count("page_subscriber WHERE page_id = 1 AND kind = 'browser' AND every_update = 1")
            .await,
        1
    );
    address["action"] = json!("unsubscribe");
    address.as_object_mut().unwrap().remove("every_update");
    assert_eq!(
        page.call(request("services"), client, address.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        page.call(request("services"), client, extra.to_string()).await.0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn sms_configuration_and_invitations_are_scoped_and_leave_public_pages_unchanged() {
    const GATEWAY_ADMIN: &str = "fixture-gateway-admin";
    const OTHER_GATEWAY_ADMIN: &str = "fixture-other-gateway-admin";
    let page = Fixture::build(None, None).await;
    page.store
        .write(|tx| {
            tx.execute("UPDATE membership SET role = 'admin' WHERE account_id = 1", [])?;
            for (org, secret) in [(1, GATEWAY_ADMIN), (2, OTHER_GATEWAY_ADMIN)] {
                tx.execute(
                    "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                 VALUES (?1, ?2, 'Fixture gateway', 'admin', 1, 0)",
                    params![org, credential_digest(secret).as_slice()],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let gateway = "/api/v1/sms-gateway";
    let subscriptions = format!("{PAGE}/subscriptions");
    let subscribers = format!("{PAGE}/subscribers");
    let view = page.manage(Method::GET, &subscriptions, Value::Null).await;
    assert_eq!(view["sms"], false);
    assert_eq!(view["sms_available"], false);
    assert_eq!(
        page.api(Method::GET, gateway, READER, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        page.api(Method::GET, gateway, WRITER, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = page.api(Method::GET, gateway, GATEWAY_ADMIN, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"null");
    let public = "/p/services/summary.json";
    let snapshot = page.call(Request::get(public), "192.0.2.1", String::new()).await;
    let mut config = json!({
        "key": "fixture-key",
        "settings": {
            "url": "https://gateway.example.net/send", "country_prefixes": ["+1"], "daily_limit": 10,
            "recipient_field": "to", "message_field": "text", "idempotency_header": "Idempotency-Key"
        }
    });
    assert_eq!(
        page.api(Method::PUT, gateway, GATEWAY_ADMIN, config.clone()).await.0,
        StatusCode::NO_CONTENT
    );
    let (status, body) = page.api(Method::GET, gateway, GATEWAY_ADMIN, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let saved: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(saved["settings"]["country_prefixes"], json!(["+1"]));
    assert!(saved.get("key").is_none());
    let (status, body) = page.api(Method::GET, gateway, OTHER_GATEWAY_ADMIN, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"null");
    config["settings"]["url"] = json!("https://second.example.net/send");
    config.as_object_mut().unwrap().remove("key");
    assert_eq!(
        page.api(Method::PUT, gateway, GATEWAY_ADMIN, config).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let invite = json!({"number": "+12025550100", "purpose": "incidents"});
    assert_eq!(
        page.api(Method::POST, &subscribers, WRITER, invite.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        page.manage(Method::PUT, &subscriptions, json!({"sms": true})).await["sms"],
        true
    );
    assert_eq!(
        page.api(Method::POST, &subscribers, READER, invite.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        page.api(Method::POST, &subscribers, OTHER, invite.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        page.api(Method::POST, &subscribers, WRITER, invite.clone()).await.0,
        StatusCode::ACCEPTED
    );
    let list = page
        .manage(Method::GET, &format!("{subscribers}?kind=sms"), Value::Null)
        .await;
    assert_eq!(list["items"][0]["phone_suffix"], "0100");
    assert_eq!(list["items"][0]["confirmed"], false);
    assert!(page.subscribers().await.is_empty());
    assert_eq!(page.count("page_delivery").await, 1);
    assert_eq!(page.count("page_subscriber WHERE sms_code IS NULL").await, 0);
    assert_ne!(
        page.visit("subscriptions", "192.0.2.1", invite).await.0,
        StatusCode::ACCEPTED
    );
    let updated = page.call(Request::get(public), "192.0.2.1", String::new()).await;
    assert_eq!(updated.0, StatusCode::OK);
    assert_eq!(updated.2, snapshot.2);
    page.manage(Method::PUT, &subscriptions, json!({"sms": false})).await;
    assert_eq!(page.count("page_delivery").await, 0);
    assert_eq!(page.count("page_subscriber").await, 0);
}
