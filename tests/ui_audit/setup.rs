use super::{publish_endpoint, stdin_closed, Cookie, Fixture, NOW, NOW_ISO};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::Response;
use axum::serve::{Listener, ListenerExt};
use axum::{Extension, Router};
use serde_json::json;
use status_page::crypto::Key;
use status_page::http::admin::runtime::Runtime;
use status_page::http::setup::{session::SetupTls, Wizard};
use status_page::platform_control::PlatformControl;
use status_page::settings::SettingsSource;
use status_page::store::Store;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

#[path = "../../src/local_tls.rs"]
mod local_tls;

const AUTHORITY: &str = "127.0.0.1:8787";
const ORIGIN: &str = "https://127.0.0.1:8787";
const SETUP_COOKIE: &str = "__Host-sp_setup";
const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "An example onboarding passphrase";
const BOT_TOKEN: &str = "123:example-bot";
const CHAT_ID: &str = "192001";
const OIDC_SECRET: &str = "fictitious-oidc-secret";

struct Setup {
    wizard: Wizard,
    control: PlatformControl,
    store: Store,
    key: Key,
    code: String,
}

impl Setup {
    async fn new(directory: &Path) -> Self {
        let store = Store::open(directory).await.unwrap();
        let key = Key::from_bytes(&[13; 32]);
        let source = SettingsSource::default();
        let (control, mut changes) = PlatformControl::new(source, store.clone(), key.clone());
        let target = store.clone();
        let instance_key = key.clone();
        tokio::spawn(async move {
            while let Some(mut change) = changes.recv().await {
                let result = change.commit(&target, &instance_key).await;
                let _ = change.reply.send(result);
            }
        });
        let wizard = Wizard::with_clock(control.clone(), store.clone(), directory, || NOW).unwrap();
        let code = std::fs::read_to_string(directory.join("setup.code"))
            .unwrap()
            .trim()
            .to_owned();
        Self {
            wizard,
            control,
            store,
            key,
            code,
        }
    }
}

async fn request(app: &Router, method: Method, cookie: Option<&Cookie>, form: Option<String>) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri("/setup")
        .header(header::HOST, AUTHORITY)
        .header(header::ACCEPT, "text/html")
        .header(header::ACCEPT_LANGUAGE, "fr");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie.header());
    }
    if form.is_some() {
        request = request
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    app.clone()
        .oneshot(request.body(form.map_or_else(Body::empty, Body::from)).unwrap())
        .await
        .unwrap()
}

fn csrf(html: &str) -> &str {
    html.split_once("name=\"csrf_token\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

fn check_screen(html: &str, step: &str, code: &str) {
    assert!(
        html.contains(&format!("data-setup-step=\"{step}\"")),
        "expected setup step {step}"
    );
    assert!(html.contains("lang=\"fr\""));
    for secret in [code, PASSWORD, BOT_TOKEN, CHAT_ID, OIDC_SECRET] {
        assert!(!html.contains(secret), "a setup secret appeared in snapshot HTML");
    }
}

pub(super) async fn prepare_captures(fixture: &mut Fixture, root: &Path) {
    let setup = Setup::new(&root.join("capture-setup")).await;
    let app = setup.wizard.routes().layer(Extension(SetupTls));
    let entry = request(&app, Method::GET, None, None).await;
    let cookie = Cookie::from_response(&entry, SETUP_COOKIE);
    let mut proof = String::new();
    fixture
        .prepared("setup-code", entry, StatusCode::OK, |html| {
            check_screen(&html, "code", &setup.code);
            proof = csrf(&html).into();
            html.replace(&proof, "fixture-proof")
        })
        .await;
    type Transition<'a> = (&'static str, &'a [(&'a str, &'a str)], &'static str, &'static str);
    let transitions: &[Transition<'_>] = &[
        (
            "code",
            &[("code", &setup.code), ("lang", "fr")],
            "setup-connection",
            "connection",
        ),
        (
            "connection",
            &[("public_url", ORIGIN), ("trusted_proxies", "192.0.2.0/24")],
            "setup-account",
            "account",
        ),
        (
            "account",
            &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "Europe/Paris")],
            "setup-organisation",
            "organisation",
        ),
        (
            "organisation",
            &[("organisation", "Example Operations")],
            "setup-smtp",
            "smtp",
        ),
        (
            "smtp",
            &[("smtp_host", "smtp.example.com"), ("smtp_from", "status@example.com")],
            "setup-telegram",
            "telegram",
        ),
        (
            "telegram",
            &[("telegram_token", BOT_TOKEN), ("telegram_chat", CHAT_ID)],
            "setup-oidc",
            "oidc",
        ),
        (
            "oidc",
            &[
                ("oidc_name", "workspace"),
                ("oidc_issuer", "https://identity.example.com/"),
                ("oidc_client_id", "example-workspace"),
                ("oidc_client_secret", OIDC_SECRET),
                ("oidc_label", "Example Workspace"),
            ],
            "setup-monitor",
            "monitor",
        ),
        (
            "monitor",
            &[
                ("monitor_name", "Example Portal"),
                ("monitor_url", "https://example.com/health"),
            ],
            "setup-page",
            "page",
        ),
        (
            "page",
            &[
                ("page_title", "Example Services"),
                ("page_slug", "example-status"),
                ("publish_page", "true"),
            ],
            "setup-review",
            "review",
        ),
        ("review", &[], "setup-completed", "completed"),
    ];
    for &(previous, fields, id, step) in transitions {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.extend_pairs([("step", previous), ("csrf_token", proof.as_str())])
            .extend_pairs(fields.iter().copied());
        let encoded = form.finish();
        let response = request(&app, Method::POST, Some(&cookie), Some(encoded)).await;
        let response = if step == "completed" {
            response
        } else {
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "submit {previous}");
            request(&app, Method::GET, Some(&cookie), None).await
        };
        fixture
            .prepared(id, response, StatusCode::OK, |html| {
                check_screen(&html, step, &setup.code);
                html.replace(&proof, "fixture-proof")
            })
            .await;
    }
}

#[tokio::test]
#[ignore = "started by tools/ui-audit/check.mjs"]
async fn serve_setup_audit() {
    let endpoint = PathBuf::from(std::env::var_os("UI_AUDIT_ENDPOINT_FILE").expect("set UI_AUDIT_ENDPOINT_FILE"));
    let temp = tempfile::tempdir_in(endpoint.parent().unwrap()).unwrap();
    let data = temp.path().join("data");
    let setup = Setup::new(&data).await;
    let listener = local_tls::bind(&data, (Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    // Use the fixture browser origin for the sign-in form after setup. Workers
    // are left stopped so the illustrative providers and monitors stay offline.
    let mut settings = setup.control.source().base().clone();
    settings.public_url = origin.parse().unwrap();
    let runtime = Runtime::new_with_clock(setup.store, setup.key, &settings, None, Arc::new(|| NOW))
        .await
        .unwrap();
    let app = setup
        .wizard
        .guide(runtime.router())
        .merge(setup.wizard.routes())
        .layer(Extension(SetupTls));
    publish_endpoint(
        &endpoint,
        json!({
            "origin": origin,
            "now": NOW_ISO,
            "certificate": std::fs::read_to_string(data.join("setup-cert.pem")).unwrap(),
            "code": setup.code,
            "account": { "email": EMAIL, "password": PASSWORD },
        }),
    );
    axum::serve(
        listener.tap_io(|_| {}),
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stdin_closed())
    .await
    .unwrap();
}
