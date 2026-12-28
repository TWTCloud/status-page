use super::*;
use crate::clock::DAY;
use crate::crypto::Key;
use crate::http::admin::AdminState;
use crate::http::{router_with_phase3, AppState};
use crate::phase3::Phase3;
use crate::store::pages::{AuditActor, SubscriptionSettings};
use crate::store::Store;
use crate::subscribers::sms::{GatewayInput, Invitation};
use crate::target_policy::TargetRules;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request as HttpRequest, StatusCode};
use rustls::{pki_types::PrivatePkcs8KeyDer, ClientConfig, RootCertStore, ServerConfig};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const ACTOR: AuditActor = AuditActor::Account(1);
const NUMBER: &str = "+12025550100";
const OTHER: &str = "+12025550101";

type Request = (BTreeMap<String, String>, Value);

struct GatewayMock {
    url: String,
    client: reqwest::Client,
    inbox: Arc<Mutex<Vec<Request>>>,
    replies: Arc<Mutex<VecDeque<&'static str>>>,
    task: JoinHandle<()>,
}

impl Drop for GatewayMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl GatewayMock {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("https://{}/send", listener.local_addr().unwrap());
        let generated = rcgen::generate_simple_self_signed(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
        let leaf = generated.cert.der().clone();
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let server = ServerConfig::builder_with_provider(provider.clone().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.clone()],
                PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der()).into(),
            )
            .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(leaf).unwrap();
        let client = restricted_client(
            ClientConfig::builder_with_provider(provider.into())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
        .unwrap();
        let tls = TlsAcceptor::from(Arc::new(server));
        let inbox: Arc<Mutex<Vec<Request>>> = Arc::default();
        let replies: Arc<Mutex<VecDeque<&'static str>>> = Arc::default();
        let task = tokio::spawn({
            let (inbox, replies) = (inbox.clone(), replies.clone());
            async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(tls.accept(stream).await.unwrap());
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert_eq!(line.trim(), "POST /send HTTP/1.1");
                    let mut headers = BTreeMap::new();
                    loop {
                        line.clear();
                        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                        let (name, value) = line.split_once(':').unwrap();
                        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                    }
                    let mut body = vec![0; headers["content-length"].parse().unwrap()];
                    stream.read_exact(&mut body).await.unwrap();
                    inbox
                        .lock()
                        .unwrap()
                        .push((headers, serde_json::from_slice(&body).unwrap()));
                    let response = replies.lock().unwrap().pop_front().unwrap_or("200 OK");
                    stream
                        .write_all(
                            format!("HTTP/1.1 {response}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
                        )
                        .await
                        .unwrap();
                }
            }
        });
        Self {
            url,
            client,
            inbox,
            replies,
            task,
        }
    }

    fn take(&self) -> Vec<Request> {
        std::mem::take(&mut *self.inbox.lock().unwrap())
    }
}

fn gateway_config(url: &str, daily_limit: u32) -> Value {
    json!({
            "key": "fixture-key",
            "settings": {
                "url": url, "country_prefixes": ["+1"], "daily_limit": daily_limit,
                "recipient_field": "destination", "message_field": "text",
                "idempotency_header": "X-Request-ID", "extra_fields": {"sender": "Status"}
            }
    })
}

struct Fixture {
    _directory: tempfile::TempDir,
    key: Key,
    store: Store,
    phase: Phase3,
    deliveries: Deliveries,
    now: Arc<AtomicI64>,
    mock: Option<GatewayMock>,
}

impl Fixture {
    async fn new(mock: Option<GatewayMock>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let now = Arc::new(AtomicI64::new(DAY));
        let clock = now.clone();
        let phase = Phase3::new(
            store.clone(),
            &key,
            Url::parse("https://status.example.com").unwrap(),
            vec![],
            None,
            Arc::new(move || clock.load(Ordering::Relaxed)),
        )
        .unwrap();
        store.write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (id, org_id, public_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (1, 1, 'p-fixture', 'example', 'published', 'public', 'Status', '', 'fr', '[]');
                 INSERT INTO notification (org_id, name, kind, is_default, config)
                 VALUES (1, 'Team', 'webhook', 1, X'00'), (1, 'SMS', 'sms', 1, X'00');",
            )?;
            Ok(())
        }).await.unwrap();
        let deliveries = Deliveries::new(phase.subscribers(), None, Targets::default());
        if let Some(mock) = &mock {
            assert!(deliveries.sms_client.set(Ok(mock.client.clone())).is_ok());
        }
        Self {
            _directory: directory,
            key,
            store,
            phase,
            deliveries,
            now,
            mock,
        }
    }

    fn subscribers(&self) -> &Subscribers {
        &self.deliveries.subscribers
    }

    async fn config(&self, config: Value, targets: Targets) -> Result<()> {
        self.subscribers()
            .set_sms_gateway(SCOPE, serde_json::from_value::<GatewayInput>(config).unwrap(), targets)
            .await
    }

    async fn enable(&self, limit: u32) {
        let address = self
            .mock
            .as_ref()
            .map_or("https://127.0.0.1/send", |mock| mock.url.as_str());
        self.config(gateway_config(address, limit), Targets::default())
            .await
            .unwrap();
        self.subscribers()
            .set_settings(
                &SCOPE,
                ACTOR,
                1,
                SubscriptionSettings {
                    sms: Some(true),
                    email: None,
                    browser: None,
                },
            )
            .await
            .unwrap();
    }

    async fn invite(&self, number: &str, purpose: &str) -> Result<bool> {
        let input: Invitation = serde_json::from_value(json!({"number": number, "purpose": purpose})).unwrap();
        self.subscribers().invite_sms(SCOPE, ACTOR, 1, input).await
    }

    async fn batch(&self) -> Vec<Request> {
        self.deliveries.run_once().await.unwrap();
        self.mock.as_ref().unwrap().take()
    }

    async fn incident(&self, id: i64, status: &str) {
        let now = self.now.load(Ordering::Relaxed);
        let status = status.to_owned();
        self.store.write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
                 VALUES (?1, 1, 1, 'Incident', 'minor', 'investigating', 0, ?2, ?2, ?2)", params![id, now])?;
            tx.execute(
                "INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, ?1, ?2, '', '', ?3)", params![id, status, now])?;
            Ok(())
        }).await.unwrap();
        self.subscribers().announce(now, &AtomicI64::new(0)).await.unwrap();
    }

    async fn confirm(&self, message: &Value) -> (String, String, String) {
        let text = message["text"].as_str().unwrap();
        let (first, link) = text.split_once('\n').unwrap();
        let code = first.split_whitespace().last().unwrap().to_owned();
        let url = Url::parse(link).unwrap();
        let path: Vec<_> = url.path_segments().unwrap().collect();
        assert_eq!((path[2], path[4]), ("unsubscribe", "confirm"));
        let (page, token) = (path[1].to_owned(), path[3].to_owned());
        let verify = |code| self.subscribers().sms_confirmation(page.clone(), token.clone(), code);
        assert!(!verify(None).await.unwrap().2);
        let wrong = if code == "123456" { "654321" } else { "123456" };
        assert!(!verify(Some(Secret::new(wrong))).await.unwrap().2);
        assert!(verify(Some(Secret::new(&code))).await.unwrap().2);
        (page, token, code)
    }
}

#[tokio::test]
async fn stored_sms_token_does_not_expose_the_leave_link() {
    let f = Fixture::new(None).await;
    f.enable(10).await;
    assert!(f.invite(NUMBER, "incidents").await.unwrap());

    let jobs = f.deliveries.claim(DAY).await.unwrap();
    let Some(Delivery::Sms(sms)) = f.subscribers().envelope(&jobs[0], DAY).await.unwrap() else {
        panic!("expected an SMS confirmation");
    };
    let client = restricted_client(tls::client_config(false)).unwrap();
    let request = sms.request(&client).unwrap();
    let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
    let (_, link) = body["text"].as_str().unwrap().split_once('\n').unwrap();
    let link = Url::parse(link).unwrap();
    let app = router_with_phase3(
        AppState { store: f.store.clone() },
        AdminState::new(f.store.clone()),
        &f.phase,
    );
    let request = |method| {
        HttpRequest::builder()
            .method(method)
            .uri(link.path())
            .header(header::HOST, link.host_str().unwrap())
            .extension(ConnectInfo("192.0.2.1:12345".parse::<SocketAddr>().unwrap()))
    };
    let response = app
        .clone()
        .oneshot(request(Method::GET).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let wrong = request(Method::POST)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from("code=wrong"))
        .unwrap();
    assert_eq!(
        app.oneshot(wrong).await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (_, token, _) = f.confirm(&body).await;
    let stored: Vec<u8> = f
        .store
        .read(|conn| {
            Ok(
                conn.query_row("SELECT CAST(sms_token AS BLOB) FROM page_subscriber", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert!(
        !stored.windows(token.len()).any(|part| part == token.as_bytes()),
        "the database contains the usable SMS token"
    );
}

#[tokio::test]
async fn sealed_confirmation_and_quota_after_a_reclaimed_delivery() {
    let f = Fixture::new(None).await;
    f.enable(2).await;
    assert!(matches!(
        f.invite("+442079460000", "incidents").await,
        Err(Error::Validation(_))
    ));
    assert!(f.invite(NUMBER, "incidents").await.unwrap());
    f.incident(1, "investigating").await;
    let client = restricted_client(tls::client_config(false)).unwrap();
    let policy = Targets::default();
    policy
        .restrict(Some(TargetRules {
            checks_per_minute: 10,
            denied_networks: vec![],
        }))
        .unwrap();
    let mut requests = Vec::new();
    for now in [DAY, DAY + LEASE] {
        let jobs = f.deliveries.claim(now).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].update_id.is_none());
        let Some(Delivery::Sms(sms)) = f.subscribers().envelope(&jobs[0], now).await.unwrap() else {
            panic!("expected an SMS confirmation");
        };
        assert!(matches!(sms.send(&policy, &client).await.unwrap(), Sent::Refused));
        requests.push(sms.request(&client).unwrap());
    }
    let first = &requests[0];
    let retry = &requests[1];
    assert_eq!(first.headers()["x-request-id"], retry.headers()["x-request-id"]);
    assert!(first.headers()["authorization"].is_sensitive());
    let body = first.body().unwrap().as_bytes().unwrap();
    assert_eq!(Some(body), retry.body().unwrap().as_bytes());
    let body: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(body["destination"], NUMBER);
    f.confirm(&body).await;
    assert!(!f.invite(OTHER, "test").await.unwrap());
    f.store
        .read(|conn| {
            assert_eq!(crate::store::quotas::sms_remaining(conn, SCOPE, 2, DAY)?, 0);
            assert_eq!(crate::store::quotas::sms_remaining(conn, SCOPE, 2, DAY * 2)?, 2);
            assert_eq!(
                conn.query_row("SELECT count(*) FROM notification_outbox", [], |row| row
                    .get::<_, i64>(0))?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn consent_retry_and_incident_lifecycle() {
    let f = Fixture::new(Some(GatewayMock::start().await)).await;
    assert!(matches!(f.invite(NUMBER, "incidents").await, Err(Error::NotFound)));
    f.enable(10).await;
    assert!(matches!(
        f.invite("+442079460000", "incidents").await,
        Err(Error::Validation(_))
    ));
    assert!(f.invite(NUMBER, "incidents").await.unwrap());
    f.incident(1, "investigating").await;
    f.mock
        .as_ref()
        .unwrap()
        .replies
        .lock()
        .unwrap()
        .push_back("503 Service Unavailable");
    let sent = f.batch().await;
    assert_eq!(sent.len(), 1);
    let (headers, body) = &sent[0];
    assert!(headers
        .get("authorization")
        .is_some_and(|value| value == "Bearer fixture-key"));
    assert_eq!(body["sender"], "Status");
    assert_eq!(body["destination"], NUMBER);
    assert!(!headers["x-request-id"].is_empty());
    assert!(f.batch().await.is_empty());
    f.now.fetch_add(30, Ordering::Relaxed);
    let retry = f.batch().await;
    assert_eq!(retry.len(), 1);
    assert_eq!(headers["x-request-id"], retry[0].0["x-request-id"]);
    assert_eq!(body, &retry[0].1);
    let (page, token, code) = f.confirm(body).await;
    assert!(matches!(
        f.subscribers()
            .sms_confirmation(page.clone(), token.clone(), Some(Secret::new(code)))
            .await,
        Err(Error::NotFound)
    ));

    f.incident(2, "investigating").await;
    let started = f.batch().await;
    assert_eq!(started.len(), 1);
    let text = started[0].1["text"].as_str().unwrap();
    assert!(text.contains("En cours d’analyse") && text.contains("/p/example/") && text.contains(&token));
    f.incident(2, "identified").await;
    assert!(f.batch().await.is_empty());
    f.incident(2, "resolved").await;
    assert!(f.batch().await[0].1["text"].as_str().unwrap().contains("Résolu"));
    f.subscribers().leave(page, token).await.unwrap();
    f.incident(3, "investigating").await;
    assert!(f.batch().await.is_empty());
}

#[tokio::test]
async fn test_requires_its_own_consent_and_shares_the_daily_limit() {
    let f = Fixture::new(Some(GatewayMock::start().await)).await;
    f.enable(2).await;
    assert!(f.invite(NUMBER, "test").await.unwrap());
    let confirmation = f.batch().await;
    assert_eq!(confirmation.len(), 1);
    assert!(f.batch().await.is_empty());
    f.confirm(&confirmation[0].1).await;
    let test = f.batch().await;
    assert_eq!(test.len(), 1);
    assert_eq!(test[0].1["destination"], NUMBER);
    assert_eq!(test[0].1["text"], "SMS d’essai TWT Status.");
    assert!(!f.invite(OTHER, "incidents").await.unwrap());
    assert!(f.batch().await.is_empty());
    f.store
        .read(|conn| {
            let (channel, payload): (String, String) = conn.query_row(
            "SELECT n.kind, d.payload FROM notification_outbox AS d JOIN notification AS n ON n.id = d.notification_id",
            [], |row| Ok((row.get(0)?, row.get(1)?)))?;
            assert_eq!(channel, "webhook");
            assert!(payload.contains("sms_limit_reached"));
            assert_eq!(
                conn.query_row("SELECT count(*) FROM notification_outbox", [], |row| row
                    .get::<_, i64>(0))?,
                1
            );
            assert_eq!(
                conn.query_row("SELECT count(*) FROM page_subscriber", [], |row| row.get::<_, i64>(0))?,
                0
            );
            assert_eq!(
                crate::store::quotas::sms_remaining(conn, OrgScope { org_id: 2 }, 2, DAY)?,
                2
            );
            Ok(())
        })
        .await
        .unwrap();
    f.now.fetch_add(DAY, Ordering::Relaxed);
    assert!(f.invite(OTHER, "incidents").await.unwrap());
}

#[tokio::test]
async fn credentials_are_sealed_and_outbound_rules_apply_to_each_attempt() {
    let f = Fixture::new(Some(GatewayMock::start().await)).await;
    let mock = f.mock.as_ref().unwrap();
    let mut invalid_config = gateway_config(&mock.url, 10);
    invalid_config["settings"]["url"] = json!("http://192.0.2.1/send");
    assert!(f.config(invalid_config, Targets::default()).await.is_err());
    f.enable(10).await;
    assert!(f.invite(NUMBER, "team").await.unwrap());
    f.store
        .read(|conn| {
            let sealed: Vec<u8> = conn.query_row("SELECT secret FROM sms_gateway", [], |row| row.get(0))?;
            assert!(!sealed.windows(b"fixture-key".len()).any(|part| part == b"fixture-key"));
            let (address, request): (Vec<u8>, Vec<u8>) = conn.query_row(
            "SELECT s.address, d.request FROM page_subscriber AS s JOIN page_delivery AS d ON s.id = d.subscriber_id",
            [], |row| Ok((row.get(0)?, row.get(1)?)))?;
            assert!(!address.windows(NUMBER.len()).any(|part| part == NUMBER.as_bytes()));
            assert!(request.len() > 6);
            Ok(())
        })
        .await
        .unwrap();
    let origin = Url::parse("https://status.example.com").unwrap();
    let key = f.key.clone();
    let contact = f
        .store
        .read(|conn| Ok(conn.query_row("SELECT id FROM page_subscriber", [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap();
    let prepare = |key: Key, origin: Url| {
        f.store
            .write(move |tx| Sms::for_team(tx, SCOPE, &key, contact, &origin, ("Test", "down", "alert".into()), DAY))
    };
    assert!(matches!(
        prepare(key.clone(), origin.clone()).await,
        Err(Error::NotFound)
    ));
    let confirmation = f.batch().await;
    let (page, token, _) = f.confirm(&confirmation[0].1).await;
    f.incident(1, "investigating").await;
    assert!(f.batch().await.is_empty());
    let alert = prepare(key.clone(), origin.clone()).await.unwrap().unwrap();
    let policy = Targets::default();
    policy
        .restrict(Some(TargetRules {
            checks_per_minute: 10,
            denied_networks: vec![],
        }))
        .unwrap();
    assert!(matches!(
        alert.send(&policy, &mock.client).await.unwrap(),
        Sent::Refused
    ));
    assert!(mock.take().is_empty());
    assert!(matches!(
        alert.send(&Targets::default(), &mock.client).await.unwrap(),
        Sent::Accepted
    ));
    assert!(mock.take()[0].1["text"].as_str().unwrap().contains("En panne"));
    f.subscribers().leave(page, token).await.unwrap();
    assert!(matches!(prepare(key, origin).await, Err(Error::NotFound)));
}
