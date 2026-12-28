//! Loopback server for the UI capture tool. Run only with an isolated readiness file and a stdin pipe.

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rusqlite::params;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower::ServiceExt;
use twt_status::crypto::{Key, Secret};
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::runtime::Runtime;
use twt_status::http::admin::{
    credential_digest, csrf_token, CSRF_HEADER, ORGANISATION_HEADER, PRE_SESSION_COOKIE, SESSION_COOKIE,
};
use twt_status::phase3::Phase3;
use twt_status::platform_control::PlatformControl;
use twt_status::public_snapshot::Clock;
use twt_status::settings::{Settings, SettingsSource};
use twt_status::store::Store;
use uuid::Uuid;

#[path = "ui_audit/appearance.rs"]
mod appearance;
#[path = "ui_audit/groups.rs"]
mod groups;
#[path = "ui_audit/incident_report.rs"]
mod incident_report;
#[path = "ui_audit/organisations.rs"]
mod organisations;
#[path = "ui_audit/page_copies.rs"]
mod page_copies;
#[path = "ui_audit/response_times.rs"]
mod response_times;
#[path = "ui_audit/roles.rs"]
mod roles;
#[path = "ui_audit/scenarios.rs"]
mod scenarios;
#[path = "ui_audit/setup.rs"]
mod setup;
#[path = "ui_audit/snapshots.rs"]
mod snapshots;
#[path = "ui_audit/subscriptions.rs"]
mod subscriptions;
#[path = "ui_audit/suppliers.rs"]
mod suppliers;
#[path = "ui_audit/updates.rs"]
mod updates;
#[path = "ui_audit/users.rs"]
mod users;

const KEY: [u8; 32] = [13; 32];
const NOW_ISO: &str = "2026-12-14T10:00:00Z";
const NOW: i64 = 1_797_242_400;
const ADMIN: &str = "/app/o/default";
const PUBLIC: &str = "/p/example-services";
const FROZEN_PUBLIC: &str = "/p/frozen-services/";
const UNAVAILABLE_PUBLIC: &str = "/p/unavailable-services/";
const PUBLIC_HOST: &str = "status.example.test";
const OWNER: &str = "owner@example.test";
const EDITOR: &str = "editor@example.test";
const VIEWER: &str = "viewer@example.test";
const ADMINISTRATOR: &str = "admin@example.test";

#[derive(Clone, Serialize)]
struct Cookie {
    name: &'static str,
    value: String,
}

impl Cookie {
    fn from_response(response: &Response, name: &'static str) -> Self {
        let value = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .find_map(|cookie| {
                let pair = cookie.to_str().ok()?.split(';').next()?;
                let (key, value) = pair.split_once('=')?;
                (key == name && !value.is_empty()).then_some(value.to_owned())
            })
            .unwrap_or_else(|| panic!("missing {name} cookie"));
        Self { name, value }
    }

    fn header(&self) -> String {
        format!("{}={}", self.name, self.value)
    }
}

#[derive(Serialize)]
struct Screen {
    id: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ready: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    open: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_submit: Option<&'static str>,
}

impl Screen {
    fn new(id: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
            session: None,
            status: None,
            ready: None,
            open: None,
            pending_submit: None,
        }
    }

    fn admin(id: impl Into<String>, path: impl Into<String>) -> Self {
        Self::new(id, path).session("owner")
    }

    fn session(mut self, name: &'static str) -> Self {
        self.session = Some(name);
        self
    }

    fn status(mut self, code: StatusCode) -> Self {
        self.status = Some(code.as_u16());
        self
    }

    fn ready(mut self, selector: &'static str) -> Self {
        self.ready = Some(selector);
        self
    }

    /// A folded section to unfold before the capture.
    fn open(mut self, details: &'static str) -> Self {
        self.open = Some(details);
        self
    }

    fn pending_submit(mut self, button: &'static str) -> Self {
        self.pending_submit = Some(button);
        self
    }
}

struct Fixture {
    app: Router,
    origin: String,
    sessions: BTreeMap<&'static str, Cookie>,
    screens: Vec<Screen>,
    prepared: Router,
}

impl Fixture {
    fn request(&self, method: Method, path: &str, cookie: Option<&Cookie>) -> axum::http::request::Builder {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.origin.split_once("://").unwrap().1)
            .header(header::ACCEPT, "text/html")
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42000))));
        if let Some(cookie) = cookie {
            builder.header(header::COOKIE, cookie.header())
        } else {
            builder
        }
    }

    async fn get(&self, path: &str, cookie: Option<&Cookie>) -> Response {
        let request = self.request(Method::GET, path, cookie).body(Body::empty()).unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn form(&self, path: &str, cookie: &Cookie, fields: &[(&str, &str)]) -> Response {
        let proof = csrf_token(&cookie.value);
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("csrf_token", proof.expose());
        form.extend_pairs(fields.iter().copied());
        let request = self
            .request(Method::POST, path, Some(cookie))
            .header(header::ORIGIN, &self.origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(form.finish()))
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn api(&self, path: &str, data: Value, expected: StatusCode) -> Value {
        let owner = &self.sessions["owner"];
        let request = self
            .request(Method::POST, path, Some(owner))
            .header(header::ORIGIN, &self.origin)
            .header(header::CONTENT_TYPE, "application/json")
            .header(CSRF_HEADER, csrf_token(&owner.value).expose())
            .header(ORGANISATION_HEADER, "default")
            .body(if data.is_null() {
                Body::empty()
            } else {
                Body::from(data.to_string())
            })
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = body(response).await;
        assert_eq!(status, expected, "{path}: {}", String::from_utf8_lossy(&bytes));
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        }
    }

    async fn open_pre_session(&self) -> Cookie {
        let response = self.get("/app/sign-in", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        Cookie::from_response(&response, PRE_SESSION_COOKIE)
    }

    async fn sign_in(&mut self, role: &'static str, email: &str, password: &str) {
        let pre = self.open_pre_session().await;
        let response = self
            .form("/app/sign-in", &pre, &[("email", email), ("password", password)])
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "sign in as {role}");
        assert_eq!(response.headers()[header::LOCATION], "/app/organisations");
        self.sessions
            .insert(role, Cookie::from_response(&response, SESSION_COOKIE));
    }

    /// Keep a response that needs a particular fixture configuration or form state.
    /// Prepare it once so the browser needs no setup interaction.
    async fn prepared(
        &mut self,
        id: &'static str,
        response: Response,
        expected: StatusCode,
        normalise: impl FnOnce(String) -> String,
    ) {
        assert_eq!(response.status(), expected, "prepare {id}");
        let mut headers = response.headers().clone();
        headers.remove(header::CONTENT_LENGTH);
        headers.remove(header::SET_COOKIE);
        let content = normalise(String::from_utf8(body(response).await.to_vec()).unwrap());
        let path = format!("/_ui-audit/{id}");
        let route = get(move || {
            let headers = headers.clone();
            let content = content.clone();
            async move { (expected, headers, content).into_response() }
        });
        self.prepared = std::mem::take(&mut self.prepared).route(&path, route);
        self.screens.push(Screen::new(id, path).status(expected));
    }
}

async fn prepare_provider_sign_in(fixture: &mut Fixture, mut settings: Settings, key: &Key) {
    settings.data_dir.set_file_name("provider-data");
    let providers = [("workspace", "Example Workspace"), ("identity", "Example Identity")].map(|(name, label)| {
        json!({
            "name": name, "issuer": format!("{}/_ui-audit/issuer/{name}", fixture.origin),
            "client_id": "fixture-twt-status", "client_secret": "fixture-client-secret", "label": label,
        })
    });
    settings.auth = Some(
        serde_json::from_value(json!({
            "oidc": { "providers": providers },
            "proxy": { "trusted_networks": ["192.0.2.0/24"], "user_header": "X-Example-User" },
            "local": { "enabled": false },
        }))
        .unwrap(),
    );
    let store = Store::open(&settings.data_dir).await.unwrap();
    let runtime = Runtime::new_with_clock(store, key.clone(), &settings, None, Arc::new(|| NOW))
        .await
        .unwrap();

    // GET only renders configured choices. Keep this router off the browser
    // listener so an OIDC or proxy sign-in cannot be started from the capture.
    let request = fixture
        .request(Method::GET, "/app/sign-in", None)
        .body(Body::empty())
        .unwrap();
    let response = runtime.router().oneshot(request).await.unwrap();
    fixture
        .prepared("sign-in-providers", response, StatusCode::OK, |html| {
            for path in [
                "/app/sign-in/oidc/workspace",
                "/app/sign-in/oidc/identity",
                "/app/sign-in/proxy",
            ] {
                assert!(html.contains(path), "missing sign-in choice {path}");
            }
            html
        })
        .await;
}

async fn body(response: Response) -> Bytes {
    to_bytes(response.into_body(), 2_000_000).await.unwrap()
}

async fn accounts(store: &Store, key: &Key, password: &str) {
    let owner = Identity::new(store.clone(), key.clone(), vec![])
        .bootstrap_admin(OWNER, Secret::new(password), NOW)
        .await
        .unwrap();
    store
        .write(move |tx| {
            tx.execute("UPDATE organization SET name = 'Example Operations' WHERE id = 1", [])?;
            tx.execute(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'empty', 'Example Sandbox', ?1)",
                [NOW],
            )?;
            tx.execute(
                "INSERT INTO membership VALUES (2, ?1, 'owner', ?2)",
                params![owner, NOW],
            )?;
            tx.execute(
                "UPDATE account SET email_verified_at = ?1, time_zone = 'America/Toronto' WHERE id = ?2",
                params![NOW, owner],
            )?;
            for (email, role, locale, zone) in [
                (ADMINISTRATOR, "admin", "en", "UTC"),
                (EDITOR, "editor", "fr", "Europe/Paris"),
                (VIEWER, "viewer", "fr", "Europe/Paris"),
            ] {
                let account: i64 = tx.query_row(
                    "INSERT INTO account (email, password_hash, created_at, email_verified_at, locale, time_zone)
                 SELECT ?1, password_hash, ?2, ?2, ?3, ?4 FROM account WHERE id = ?5 RETURNING id",
                    params![email, NOW, locale, zone, owner],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT INTO membership VALUES (1, ?1, ?2, ?3)",
                    params![account, role, NOW],
                )?;
            }
            tx.execute(
                "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
             VALUES (1, 'new-member@example.test', 'editor', ?1, ?2, ?3)",
                params![credential_digest("ui-audit-invitation"), NOW, NOW + 7 * 86400],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn public_fixture(mut request: Request, next: Next) -> Response {
    // Let the OS choose the listening port without making it part of the
    // public page's canonical address or visible footer.
    let path = request.uri().path();
    if matches!(path, "/" | "/history") || path.starts_with("/p/") || path.starts_with("/public-status/") {
        // Public browser requests deliberately omit credentials. Simulate an
        // unavailable origin by selecting test page slugs instead of cookies.
        let failed_source = path.starts_with(FROZEN_PUBLIC) && !path.contains("/snapshot/");
        if path.ends_with(".json") && (failed_source || path.starts_with(UNAVAILABLE_PUBLIC)) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static(PUBLIC_HOST));
    }
    next.run(request).await
}

#[tokio::test]
#[ignore = "started by tools/ui-audit/capture.mjs"]
async fn serve_ui_audit() {
    let endpoint = PathBuf::from(std::env::var_os("UI_AUDIT_ENDPOINT_FILE").expect("set UI_AUDIT_ENDPOINT_FILE"));
    let root = endpoint.parent().expect("readiness file has a parent directory");
    let temp = tempfile::tempdir_in(root).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let data = temp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&KEY);
    let password = Uuid::new_v4().to_string();
    accounts(&store, &key, &password).await;

    // This fixture never launches monitor, mail or notification workers and
    // uses explicit authentication settings so it cannot load real providers.
    let settings = serde_json::from_value::<Settings>(json!({
        "listen": "127.0.0.1:0", "public_url": origin, "data_dir": data,
        "secret_key_file": temp.path().join("key"), "auth": {},
    }))
    .unwrap();
    let clock: Clock = Arc::new(|| NOW);
    let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, clock.clone())
        .await
        .unwrap();
    let phase3 = Phase3::new(
        store.clone(),
        &key,
        format!("https://{PUBLIC_HOST}").parse().unwrap(),
        vec![],
        Some(Arc::new(snapshots::Storage::default())),
        clock,
    )
    .unwrap();
    let platform_file = temp.path().join("platform-settings.json");
    std::fs::write(
        &platform_file,
        json!({
            "listen": "127.0.0.1:0", "public_url": "https://status.example.com/", "data_dir": data,
            "secret_key_file": temp.path().join("key"), "auth": {},
        })
        .to_string(),
    )
    .unwrap();
    let source = SettingsSource::load(Some(&platform_file)).unwrap();
    let (platform, _changes) = PlatformControl::new(source, store.clone(), key.clone());
    let app = runtime
        .with_platform_control(platform.clone())
        .with_updates(updates::without_docker(&store))
        .router_with_phase3(&phase3)
        .unwrap();
    // The browser fixture runs over loopback HTTP. Render the pairing form
    // response using the configured HTTPS address and the same session store.
    let mut pairing_settings = settings.clone();
    pairing_settings.public_url = "https://status.example.com".parse().unwrap();
    let pairing = Fixture {
        app: Runtime::new_with_clock(store.clone(), key.clone(), &pairing_settings, None, Arc::new(|| NOW))
            .await
            .unwrap()
            .with_platform_control(platform.clone())
            .with_updates(updates::without_docker(&store))
            .router_with_phase3(&phase3)
            .unwrap(),
        origin: pairing_settings.public_url.origin().ascii_serialization(),
        sessions: BTreeMap::new(),
        screens: Vec::new(),
        prepared: Router::new(),
    };
    let mut fixture = Fixture {
        app,
        origin,
        sessions: BTreeMap::new(),
        screens: Vec::new(),
        prepared: Router::new(),
    };
    for (role, email) in [
        ("owner", OWNER),
        ("admin", ADMINISTRATOR),
        ("editor", EDITOR),
        ("viewer", VIEWER),
    ] {
        fixture.sign_in(role, email, &password).await;
    }
    let guest = fixture.open_pre_session().await;
    fixture.sessions.insert("guest", guest);
    scenarios::install(&mut fixture, &pairing, &store, &key, &password).await;
    subscriptions::prepare(&mut fixture, &store).await;
    incident_report::prepare(&mut fixture).await;
    response_times::prepare(&mut fixture).await;
    suppliers::prepare(&mut fixture).await;
    roles::prepare(&mut fixture, &store, &password).await;
    users::prepare(&mut fixture, &store).await;
    groups::prepare(&mut fixture, &store).await;
    organisations::prepare(&mut fixture).await;
    updates::prepare(&mut fixture, &settings, &store, &key, &phase3, &platform).await;
    prepare_provider_sign_in(&mut fixture, settings, &key).await;
    setup::prepare_captures(&mut fixture, temp.path()).await;
    phase3.publish_snapshots_once().await.unwrap();

    publish_endpoint(
        &endpoint,
        json!({
            "origin": fixture.origin,
            "now": NOW_ISO,
            "account": { "email": OWNER, "password": password },
            "sessions": fixture.sessions,
            "screens": fixture.screens,
        }),
    );

    let app = fixture
        .app
        .merge(fixture.prepared)
        .layer(middleware::from_fn(public_fixture));
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(stdin_closed())
        .await
        .unwrap();
}

fn publish_endpoint(endpoint: &std::path::Path, document: Value) {
    let mut file = tempfile::NamedTempFile::new_in(endpoint.parent().unwrap()).unwrap();
    serde_json::to_writer(&mut file, &document).unwrap();
    file.persist_noclobber(endpoint).unwrap();
}

async fn stdin_closed() {
    tokio::task::spawn_blocking(|| io::copy(&mut io::stdin().lock(), &mut io::sink()))
        .await
        .unwrap()
        .unwrap();
}
