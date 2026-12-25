use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use serde_json::{json, Value};
use status_page::collector_contract::{
    eligibility, fixtures, LocationKind, ProtocolOffer, Transport, UnavailableReason, HEARTBEATS_PATH, KINDS_HEADER,
    MONITORS_PATH, OFFLINE_AFTER_S, OPTIONS_HEADER, PROTOCOL_HEADER, PUBLIC_UNKNOWN_AFTER_S, VERSION_HEADER,
};
use status_page::crypto::Key;
use status_page::engine::Status;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{credential_digest, csrf_token, SESSION_COOKIE};
use status_page::import;
use status_page::monitor::{repo as monitors, Kind, Monitor, Timing};
use status_page::phase3::Phase3;
use status_page::settings::Settings;
use status_page::store::{OrgScope, Store};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::time::{sleep, timeout, Instant};
use tower::ServiceExt;
use uuid::Uuid;

const NOW: i64 = fixtures::NOW;
const ORIGIN: &str = "https://status.example.com";
const HOST: &str = "status.example.com";
const DEFAULT: OrgScope = OrgScope { org_id: 1 };
const MONITORS: &str = "/api/v1/monitors";
const PRIVATE: &str = "/api/v1/collectors";
const SHARED: &str = "/api/v1/platform/collectors";

struct Fixture {
    dir: TempDir,
    store: Store,
    key: Key,
    now: Arc<AtomicI64>,
    session: String,
    app: Router,
    stop: watch::Sender<bool>,
    registry: Arc<status_page::engine::Registry<status_page::store::StoreSink>>,
    workers: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let session = Uuid::new_v4().to_string();
        let digest = credential_digest(&session);
        store.write(move |tx| {
            tx.execute_batch(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1);
                 INSERT INTO account (id, email, password_hash, platform_admin, created_at)
                 VALUES (1, 'owner@example.org', '', 1, 1);
                 INSERT INTO membership VALUES (1, 1, 'owner', 1), (2, 1, 'owner', 1);
                 INSERT INTO notification (id, org_id, name, kind, config, is_default) VALUES
                    (1, 1, 'Default', 'webhook', x'00', 1), (2, 2, 'Default', 'webhook', x'00', 1);",
            )?;
            tx.execute(
                "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                 VALUES (1, ?1, ?2, ?2, ?2, ?2)", (digest.as_slice(), NOW),
            )?;
            Ok(())
        }).await.unwrap();
        let settings: Settings = serde_json::from_value(json!({
            "listen":"127.0.0.1:0", "public_url":ORIGIN,
            "data_dir":dir.path().join("data"), "secret_key_file":dir.path().join("key")
        }))
        .unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let time: status_page::public_snapshot::Clock = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        let phase3 = Phase3::new(store.clone(), &key, ORIGIN.parse().unwrap(), vec![], None, time.clone()).unwrap();
        let (stop, requested) = watch::channel(false);
        let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, time)
            .await
            .unwrap()
            .with_shutdown(requested.clone());
        runtime.start_checks().await.unwrap();
        let app = runtime.router_with_phase3(&phase3).unwrap();
        let registry = runtime.registry().clone();
        let workers = tokio::spawn(runtime.run_workers(requested));
        Self {
            dir,
            store,
            key,
            now,
            session,
            app,
            stop,
            registry,
            workers,
        }
    }

    async fn close(self) {
        self.stop.send_replace(true);
        self.registry.stop_all().await;
        self.workers.await.unwrap();
    }

    fn at(&self, time: i64) {
        self.now.store(time, Ordering::Relaxed);
    }

    async fn api(&self, method: Method, path: &str, org: &str, body: Value) -> Response {
        send(
            &self.app,
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={}", self.session))
                .header(header::ORIGIN, ORIGIN)
                .header("x-csrf-token", csrf_token(&self.session).expose())
                .header("x-organisation", org)
                .header(
                    "idempotency-key",
                    if path.ends_with("/pair") {
                        "acceptance-pairing".to_owned()
                    } else {
                        Uuid::new_v4().to_string()
                    },
                ),
            body,
        )
        .await
    }

    async fn pair(&self, root: &str, org: &str, name: &str) -> (i64, String) {
        let input = if root == SHARED {
            json!({"name":name,"region":"North"})
        } else {
            json!({"name":name})
        };
        let collector = read(self.api(Method::POST, root, org, input).await, StatusCode::CREATED).await;
        let id = collector["id"].as_i64().unwrap();
        let path = format!("{root}/{id}/pair");
        let issued = self.api(Method::POST, &path, org, json!({})).await;
        assert_eq!(issued.headers()[header::CACHE_CONTROL], "no-store");
        let issued = read(issued, StatusCode::CREATED).await;
        let replay = read(
            self.api(Method::POST, &path, org, json!({})).await,
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(replay["code"], "already_issued");
        assert!(replay.get("token").is_none());
        (id, issued["token"].as_str().unwrap().to_owned())
    }

    async fn create(&self, org: &str, input: Value) -> i64 {
        read(self.api(Method::POST, MONITORS, org, input).await, StatusCode::CREATED).await["id"]
            .as_i64()
            .unwrap()
    }

    async fn component(&self) -> Value {
        let request = Request::get("/p/overview/components/checks.json").header(header::HOST, HOST);
        read(send(&self.app, request, Value::Null).await, StatusCode::OK).await
    }

    async fn group_is(&self, id: i64, status: Option<Status>) {
        timeout(Duration::from_secs(8), async {
            while self.registry.group_observation(DEFAULT, id) != status {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("group observation did not converge");
    }

    async fn count(&self, sql: &'static str) -> i64 {
        self.store
            .read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?))
            .await
            .unwrap()
    }
}

async fn send(app: &Router, mut request: axum::http::request::Builder, input: Value) -> Response {
    let body = if input.is_null() {
        Body::empty()
    } else {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(input.to_string())
    };
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1234))));
    app.clone().oneshot(request).await.unwrap()
}

async fn read(response: Response, expected: StatusCode) -> Value {
    assert_eq!(response.status(), expected);
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

async fn poll(app: &Router, secret: &str, kinds: &str, tag: Option<HeaderValue>) -> Response {
    let mut request = Request::get(MONITORS_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {secret}"))
        .header(PROTOCOL_HEADER, "1")
        .header(VERSION_HEADER, "1.2.3")
        .header(KINDS_HEADER, kinds)
        .header(OPTIONS_HEADER, "proxy");
    if let Some(tag) = tag {
        request = request.header(header::IF_NONE_MATCH, tag);
    }
    send(app, request, Value::Null).await
}

async fn upload(f: &Fixture, secret: &str, batch: Value, status: StatusCode) -> Value {
    let request = Request::post(HEARTBEATS_PATH)
        .header(PROTOCOL_HEADER, "1")
        .header(header::AUTHORIZATION, format!("Bearer {secret}"));
    read(send(&f.app, request, batch).await, status).await
}

fn http_probe(name: &str, location: i64, parent: Option<i64>) -> Value {
    json!({"name":name, "location_id":location, "parent":parent, "interval":3600,
        "kind":{"type":"http","spec":{"url":"https://example.com/"}}})
}

fn assignment(snapshot: &Value, id: i64) -> &Value {
    snapshot["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["settings"]["monitor_id"] == id)
        .unwrap()
}

fn batch(id: i64, generation: &Value, sent: i64, observed: i64, status: &str) -> Value {
    let mut batch = fixtures::batch();
    batch["sent_at"] = sent.into();
    batch["queue"]["oldest_observed_at"] = observed.into();
    let beat = &mut batch["beats"][0];
    beat["uuid"] = json!(Uuid::new_v4());
    beat["monitor_id"] = id.into();
    beat["generation"] = generation.clone();
    beat["observed_at"] = observed.into();
    beat["status"] = status.into();
    beat["diagnostic"] = status.into();
    batch
}

#[tokio::test]
async fn shared_and_private_collectors_preserve_public_freshness_and_replay_policy() {
    let f = Fixture::new().await;
    let (shared, shared_secret) = f.pair(SHARED, "default", "Shared").await;
    let (private, private_secret) = f.pair(PRIVATE, "default", "Private").await;
    let group = f
        .create("default", json!({"name":"Checks", "kind":{"type":"group"}}))
        .await;
    let own = f
        .create("default", http_probe("Shared check", shared, Some(group)))
        .await;
    let other = f.create("other", http_probe("Other check", shared, None)).await;
    let mut private_probe = http_probe("Private check", private, None);
    let probe_secret = Uuid::new_v4().to_string();
    private_probe["kind"]["spec"]["headers"] = json!({"x-probe-secret":probe_secret});
    let private_monitor = f.create("default", private_probe).await;
    assert_eq!(
        f.api(Method::GET, &format!("{PRIVATE}/{private}"), "other", Value::Null)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let route = f
        .api(Method::GET, &format!("{PRIVATE}/{shared}"), "other", Value::Null)
        .await;
    assert_eq!(read(route, StatusCode::OK).await["assignment_count"], 1);

    f.store.write(move |tx| {
        tx.execute_batch("INSERT INTO status_page (id, org_id, public_id, slug, lifecycle, visibility, title, description, locale, footer_links)
            VALUES (1, 1, 'p-status', 'overview', 'published', 'public', 'Status', '', 'en', '[]');")?;
        tx.execute("INSERT INTO page_component (org_id, page_id, public_id, monitor_id, name, published)
            VALUES (1, 1, 'checks', ?1, 'Checks', 1)", [group])?;
        Ok(())
    }).await.unwrap();

    let shared_config = poll(&f.app, &shared_secret, "http", None).await;
    assert_eq!(shared_config.headers()[header::CACHE_CONTROL], "no-store");
    let tag = shared_config.headers()[header::ETAG].clone();
    let shared_config = read(shared_config, StatusCode::OK).await;
    assert_eq!(shared_config["assignments"].as_array().unwrap().len(), 2);
    assert_eq!(assignment(&shared_config, other)["settings"]["org_id"], 2);
    assert!(!shared_config.to_string().contains(&probe_secret));
    let generation = &assignment(&shared_config, own)["settings"]["generation"];
    let private_config = read(poll(&f.app, &private_secret, "http", None).await, StatusCode::OK).await;
    assert_eq!(private_config["assignments"].as_array().unwrap().len(), 1);
    assert_eq!(
        assignment(&private_config, private_monitor)["probe"]["spec"]["headers"]["x-probe-secret"],
        probe_secret
    );
    let export = import::export(&DEFAULT, &f.store, &f.key).await.unwrap();
    assert!(!export.to_string().contains(&probe_secret));
    let first = batch(own, generation, NOW, NOW, "up");
    assert_eq!(
        upload(&f, &private_secret, first.clone(), StatusCode::OK).await["results"][0]["outcome"],
        "refused"
    );
    assert_eq!(
        upload(&f, &shared_secret, first, StatusCode::OK).await["results"][0]["outcome"],
        "accepted"
    );
    f.group_is(group, Some(Status::Up)).await;

    let held = Instant::now();
    f.at(NOW + 30);
    let reply = timeout(Duration::from_secs(35), poll(&f.app, &shared_secret, "http", Some(tag)))
        .await
        .unwrap();
    assert!(held.elapsed() >= Duration::from_secs(30));
    assert_eq!(reply.status(), StatusCode::NOT_MODIFIED);
    let offline = NOW + 30 + OFFLINE_AFTER_S;
    let unknown = offline + PUBLIC_UNKNOWN_AFTER_S;
    let detail = format!("{SHARED}/{shared}");
    for (time, state, public, delayed) in [
        (offline - 1, "online", "operational", false),
        (offline, "offline", "operational", true),
        (unknown - 1, "offline", "operational", true),
        (unknown, "offline", "unknown", true),
    ] {
        f.at(time);
        let collector = read(
            f.api(Method::GET, &detail, "default", Value::Null).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(collector["state"], state);
        let component = f.component().await;
        assert_eq!(component["status"], public);
        assert_eq!(component["data_delayed"], delayed);
    }
    f.group_is(group, None).await;
    assert_eq!(
        f.count("SELECT count(*) FROM collector_event WHERE kind = 'collector_offline' AND occurred_at = 1800000120")
            .await,
        3
    );

    let skewed = batch(own, generation, unknown + 61, unknown, "down");
    assert_eq!(
        upload(&f, &shared_secret, skewed, StatusCode::UNPROCESSABLE_ENTITY).await["code"],
        "agent_clock_skew"
    );
    let replay_id = Uuid::new_v4();
    let mut replay = batch(own, generation, unknown, NOW + 10, "down");
    replay["replay_id"] = json!(replay_id);
    assert_eq!(
        upload(&f, &shared_secret, replay.clone(), StatusCode::OK).await["results"][0]["outcome"],
        "accepted"
    );
    assert_eq!(
        upload(&f, &shared_secret, replay, StatusCode::OK).await["results"][0]["outcome"],
        "duplicate"
    );
    let completion = json!({"sent_at":unknown,"replay_id":replay_id,"replay_complete":{"id":replay_id},
        "queue":{"pending":0,"bytes":0,"dropped_total":0},"beats":[]});
    assert_eq!(
        upload(&f, &shared_secret, completion, StatusCode::OK).await["replay"]["outcome"],
        "accepted"
    );
    assert_eq!(f.component().await["status"], "unknown");
    assert_eq!(
        f.count("SELECT count(*) FROM collector_event WHERE kind = 'collector_replay'")
            .await,
        2
    );
    assert_eq!(
        f.count("SELECT count(*) FROM notification_outbox WHERE collector_event_id IS NULL")
            .await,
        0
    );

    f.at(unknown + 1);
    let fresh = batch(own, generation, unknown + 1, unknown + 1, "down");
    assert_eq!(
        upload(&f, &shared_secret, fresh, StatusCode::OK).await["results"][0]["outcome"],
        "accepted"
    );
    f.group_is(group, Some(Status::Down)).await;
    assert_eq!(f.component().await["status"], "major_outage");
    assert_eq!(f.component().await["data_delayed"], false);
    let notifications = f
        .store
        .read(move |conn| {
            Ok(conn.query_row(
        "SELECT count(*) FROM notification_outbox WHERE org_id = 1 AND monitor_id = ?1 AND collector_event_id IS NULL",
        [own], |row| row.get::<_, i64>(0),
    )?)
        })
        .await
        .unwrap();
    assert_eq!(notifications, 1);
    f.close().await;
}

#[tokio::test]
async fn unsupported_kind_is_unavailable_and_proxy_policy_is_independent_of_capabilities() {
    let f = Fixture::new().await;
    let (private, secret) = f.pair(PRIVATE, "default", "Limited").await;
    let dns = json!({"name":"DNS", "location_id":private,
        "kind":{"type":"dns","spec":{"host":"example.com", "record_type":"A", "servers":"192.0.2.1"}}});
    let id = f.create("default", dns.clone()).await;
    let config = read(poll(&f.app, &secret, "http", None).await, StatusCode::OK).await;
    assert_eq!(config["assignments"], json!([]));
    assert_eq!(config["unavailable"][0]["monitor_id"], id);
    assert_eq!(config["unavailable"][0]["reason"], "unsupported_kind");
    let refused = f.api(Method::PUT, &format!("{MONITORS}/{id}"), "default", dns).await;
    assert_eq!(
        read(refused, StatusCode::UNPROCESSABLE_ENTITY).await["errors"][0]["code"],
        "location_unsupported_kind"
    );
    let plain = ProtocolOffer::parse("1", "1.2.3", "http", "").unwrap().capabilities;
    let proxy = ProtocolOffer::parse("1", "1.2.3", "http", "proxy")
        .unwrap()
        .capabilities;
    let private = LocationKind::Private { owner: DEFAULT };
    assert_eq!(
        eligibility(&private, &plain, "http", Transport::Proxy),
        Err(UnavailableReason::UnsupportedTransport)
    );
    assert_eq!(eligibility(&private, &proxy, "http", Transport::Proxy), Ok(()));
    assert_eq!(
        eligibility(
            &LocationKind::Shared { region: "North".into() },
            &proxy,
            "http",
            Transport::Proxy
        ),
        Err(UnavailableReason::LocationPolicy)
    );
    let spec = read(
        send(&f.app, Request::get("/api/v1/openapi.json"), Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert!(spec["paths"][MONITORS_PATH]["get"].is_object());
    assert!(spec["paths"][HEARTBEATS_PATH]["post"].is_object());
    f.close().await;
}

#[tokio::test]
async fn local_remote_local_converges_and_exports_require_scoped_mapping() {
    let f = Fixture::new().await;
    let (private, secret) = f.pair(PRIVATE, "default", "Private").await;
    let (foreign, _) = f.pair(PRIVATE, "other", "Other private").await;
    let group = f
        .create("default", json!({"name":"Checks", "kind":{"type":"group"}}))
        .await;
    let probe = |location| {
        json!({"name":"Local check","location_id":location,"parent":group,
        "kind":{"type":"port", "spec":{"host":"127.0.0.1", "port":1}}})
    };
    let local = f.create("default", probe(1)).await;
    let path = format!("{MONITORS}/{local}");
    f.group_is(group, Some(Status::Down)).await;
    let remote = read(
        f.api(Method::PUT, &path, "default", probe(private)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(remote["location_id"], private);
    f.group_is(group, None).await;
    let config = read(poll(&f.app, &secret, "port,http", None).await, StatusCode::OK).await;
    let old_generation = assignment(&config, local)["settings"]["generation"].clone();
    let mut export = import::export(&DEFAULT, &f.store, &f.key).await.unwrap();
    let remote_row = export["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Local check")
        .unwrap();
    let reference = remote_row["location"].as_str().unwrap().to_owned();
    assert!(remote_row.get("location_id").is_none());
    assert!(!export.to_string().contains(&secret));
    // Leave out notification markers, which independently require existing secrets.
    export["notifications"] = json!([]);
    let mut file = tempfile::NamedTempFile::new_in(f.dir.path()).unwrap();
    fn save(file: &mut tempfile::NamedTempFile, value: &Value) {
        file.as_file_mut().set_len(0).unwrap();
        std::io::Seek::rewind(file.as_file_mut()).unwrap();
        serde_json::to_writer(file.as_file_mut(), value).unwrap();
    }
    save(&mut file, &export);
    assert!(matches!(
        import::import(&f.store, &f.key, file.path()).await,
        Err(status_page::error::Error::Validation(_))
    ));
    export["locations"] = json!({(&reference): foreign});
    save(&mut file, &export);
    assert!(matches!(
        import::import(&f.store, &f.key, file.path()).await,
        Err(status_page::error::Error::Validation(_))
    ));
    export["locations"] = json!({(&reference): private});
    save(&mut file, &export);
    assert_eq!(
        import::import(&f.store, &f.key, file.path())
            .await
            .unwrap()
            .monitors_updated,
        2
    );
    let moved = read(f.api(Method::PUT, &path, "default", probe(1)).await, StatusCode::OK).await;
    assert_eq!(moved["location_id"], 1);
    f.group_is(group, Some(Status::Down)).await;
    let config = read(poll(&f.app, &secret, "port,http", None).await, StatusCode::OK).await;
    assert_eq!(config["assignments"], json!([]));
    let stale = batch(local, &old_generation, NOW, NOW, "up");
    assert_eq!(
        upload(&f, &secret, stale, StatusCode::OK).await["results"][0]["outcome"],
        "refused"
    );
    assert_eq!(
        f.api(Method::DELETE, &path, "default", Value::Null).await.status(),
        StatusCode::NO_CONTENT
    );
    let remote = f.create("default", http_probe("Remote check", private, None)).await;
    let collector_path = format!("{PRIVATE}/{private}");
    assert_eq!(
        f.api(Method::DELETE, &collector_path, "default", Value::Null)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.api(Method::DELETE, &format!("{MONITORS}/{remote}"), "default", Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        f.api(Method::DELETE, &collector_path, "default", Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    f.close().await;
}

#[tokio::test]
async fn phase_three_backup_upgrades_with_local_push_and_group_intact() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open_phase_three_fixture(&data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let local_monitor = |name: &str, kind, parent| Monitor {
        id: 0,
        org_id: DEFAULT.org_id,
        name: name.into(),
        description: None,
        active: true,
        location_id: 1,
        kind,
        timing: Timing::default(),
        parent,
        upside_down: false,
        expiry_notification: false,
        notifications: Vec::new(),
    };
    let group = monitors::create(&DEFAULT, &store, &key, local_monitor("Checks", Kind::Group, None))
        .await
        .unwrap()
        .id;
    let push = monitors::create(&DEFAULT, &store, &key, local_monitor("Push", Kind::Push, Some(group)))
        .await
        .unwrap()
        .id;
    let credential = Uuid::new_v4().to_string();
    let grant = credential_digest(&credential);
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO api_token (org_id, name, hash, scope, monitor_id) VALUES (1, 'Push', ?1, 'push', ?2)",
                (grant.as_slice(), push),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let restored = dir.path().join("restored");
    std::fs::create_dir(&restored).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&restored, std::fs::Permissions::from_mode(0o700)).unwrap();
    store.backup(&restored.join("status-page.sqlite3")).await.unwrap();
    drop(store);
    let upgraded = Store::open(&restored).await.unwrap();
    upgraded
        .read(move |conn| {
            let row: (i64, i64, i64, Vec<u8>) = conn.query_row(
                "SELECT g.location_id, m.location_id, m.assignment_generation, a.hash
             FROM monitor m JOIN monitor g ON g.id = m.parent AND g.org_id = m.org_id
             JOIN api_token a ON a.org_id = m.org_id AND a.monitor_id = m.id
             WHERE m.org_id = 1 AND m.id = ?1 AND g.kind = 'group' AND m.kind = 'push' AND a.scope = 'push'",
                [push],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(row, (1, 1, 1, grant.to_vec()));
            Ok(())
        })
        .await
        .unwrap();
    let settings: Settings = serde_json::from_value(json!({
        "listen":"127.0.0.1:0", "public_url":ORIGIN,
        "data_dir":restored, "secret_key_file":dir.path().join("key")
    }))
    .unwrap();
    let runtime = Runtime::new(upgraded, key, &settings, None).await.unwrap();
    runtime.start_checks().await.unwrap();
    let request = Request::post(format!("{MONITORS}/{push}/heartbeats"))
        .header(header::AUTHORIZATION, format!("Bearer {credential}"));
    let reply = send(&runtime.router(), request, json!({"status":"down"})).await;
    assert_eq!(reply.status(), StatusCode::NO_CONTENT);
    assert_eq!(runtime.registry().group_observation(DEFAULT, group), Some(Status::Down));
    runtime.registry().stop_all().await;
}
