use super::{publish_endpoint, stdin_closed, Cookie, Fixture, ADMIN, NOW, NOW_ISO};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::serve::{Listener, ListenerExt};
use axum::{Extension, Router};
use serde_json::json;
use status_page::crypto::Key;
use status_page::http::admin::csrf_token;
use status_page::http::admin::runtime::Runtime;
use status_page::http::setup::{collector_status_routes, session::SetupTls, Contact, Wizard};
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::public_snapshot::Clock;
use status_page::settings::SettingsSource;
use status_page::store::Store;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;

#[path = "../../src/local_tls.rs"]
mod local_tls;

const AUTHORITY: &str = "127.0.0.1:8787";
const LAN_AUTHORITY: &str = "192.0.2.10:8787";
const PROXY_AUTHORITY: &str = "status.example.test";
const PROXY_CIDR: &str = "192.0.2.20/32";
const SETUP_COOKIE: &str = "__Host-sp_setup";
const EMAIL: &str = "owner@example.test";
const PASSWORD: &str = "An example onboarding passphrase";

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

async fn request(
    app: &Router,
    method: Method,
    authority: &str,
    cookie: Option<&Cookie>,
    form: Option<String>,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri("/setup")
        .header(header::HOST, authority)
        .header(header::ACCEPT, "text/html")
        .header(header::ACCEPT_LANGUAGE, "fr");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie.header());
    }
    if form.is_some() {
        request = request
            .header(header::ORIGIN, format!("https://{authority}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    app.clone()
        .oneshot(request.body(form.map_or_else(Body::empty, Body::from)).unwrap())
        .await
        .unwrap()
}

// Model the headers and peer address seen by the app behind a TLS terminator.
async fn from_proxy(mut request: Request, next: Next) -> Response {
    request
        .headers_mut()
        .insert("x-forwarded-proto", "https".parse().unwrap());
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 20], 53210))));
    next.run(request).await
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
    for secret in [code, PASSWORD] {
        assert!(!html.contains(secret), "a setup secret appeared in snapshot HTML");
    }
}

async fn capture_dashboard(fixture: &mut Fixture, setup: &Setup) {
    let persisted = setup.control.current().await.unwrap();
    let mut config = setup.control.source().resolve(&persisted).unwrap();
    config.settings.public_url = fixture.origin.parse().unwrap();
    let clock: Clock = Arc::new(|| NOW);
    let runtime = Runtime::new_with_clock(
        setup.store.clone(),
        setup.key.clone(),
        &config.settings,
        config.smtp,
        clock.clone(),
    )
    .await
    .unwrap();
    let phase3 = Phase3::new(
        setup.store.clone(),
        &setup.key,
        config.settings.public_url,
        vec![],
        None,
        clock,
    )
    .unwrap();
    let app = runtime
        .with_platform_control(setup.control.clone())
        .router_with_phase3(&phase3)
        .unwrap();
    let mut dashboard = Fixture {
        app,
        origin: fixture.origin.clone(),
        sessions: Default::default(),
        screens: Vec::new(),
        prepared: Router::new(),
    };
    dashboard.sign_in("owner", EMAIL, PASSWORD).await;
    let owner = &dashboard.sessions["owner"];
    let response = dashboard.get(&format!("{ADMIN}/monitors"), Some(owner)).await;
    let token = csrf_token(&owner.value);
    fixture
        .prepared("setup-dashboard", response, StatusCode::OK, |html| {
            assert!(html.contains("id=\"getting-started-heading\">Premiers pas</h2>"));
            assert!(html.contains("Installer un collecteur sur une autre machine"));
            assert_eq!(html.matches("class=\"status paused\"").count(), 6);
            html.replace(token.expose(), "fixture-proof")
        })
        .await;
}

pub(super) async fn prepare_captures(fixture: &mut Fixture, root: &Path) {
    let setup = Setup::new(&root.join("capture-setup")).await;
    let app = setup.wizard.routes().layer(Extension(SetupTls));
    let entry = request(&app, Method::GET, AUTHORITY, None, None).await;
    let cookie = Cookie::from_response(&entry, SETUP_COOKIE);
    let mut proof = String::new();
    fixture
        .prepared("setup-code", entry, StatusCode::OK, |html| {
            check_screen(&html, "code", &setup.code);
            proof = csrf(&html).into();
            html.replace(&proof, "fixture-proof")
        })
        .await;
    let plain = request(&setup.wizard.routes(), Method::GET, LAN_AUTHORITY, None, None).await;
    fixture
        .prepared("setup-https", plain, StatusCode::FORBIDDEN, |html| {
            check_screen(&html, "https", &setup.code);
            assert!(html.contains("<code>https://192.0.2.10</code>"));
            assert!(html.contains("8787"));
            assert!(!html.contains("8788"));
            html
        })
        .await;
    type Transition<'a> = (&'static str, &'a [(&'a str, &'a str)], &'static str, &'static str);
    let transitions: &[Transition<'_>] = &[
        ("code", &[("code", &setup.code), ("lang", "fr")], "setup-role", "role"),
        ("role", &[("role", "server")], "setup-account", "account"),
        (
            "account",
            &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "Europe/Paris")],
            "setup-organisation",
            "organisation",
        ),
        (
            "organisation",
            &[("organisation", "Example Operations")],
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
        let response = request(&app, Method::POST, AUTHORITY, Some(&cookie), Some(encoded)).await;
        let response = if step == "completed" {
            response
        } else {
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "submit {previous}");
            request(&app, Method::GET, AUTHORITY, Some(&cookie), None).await
        };
        fixture
            .prepared(id, response, StatusCode::OK, |html| {
                check_screen(&html, step, &setup.code);
                html.replace(&proof, "fixture-proof")
            })
            .await;
        if step == "account" {
            let other_browser = request(&app, Method::GET, AUTHORITY, None, None).await;
            // Keep the screen ID so the audit compares the replacement to the old recovery page.
            fixture
                .prepared("setup-restart", other_browser, StatusCode::OK, |html| {
                    check_screen(&html, "resume", &setup.code);
                    assert!(html.contains("name=\"step\" value=\"code\""));
                    assert!(html.contains("name=\"code\""));
                    let proof = csrf(&html);
                    html.replace(proof, "fixture-proof")
                })
                .await;
        }
    }
    capture_dashboard(fixture, &setup).await;
    capture_proxied_review(fixture, &Setup::new(&root.join("capture-proxied-setup")).await).await;

    let setup = Setup::new(&root.join("capture-collector-setup")).await;
    let app = setup.wizard.routes().layer(Extension(SetupTls));
    let entry = request(&app, Method::GET, LAN_AUTHORITY, None, None).await;
    let cookie = Cookie::from_response(&entry, SETUP_COOKIE);
    let html = String::from_utf8(super::body(entry).await.to_vec()).unwrap();
    let proof = csrf(&html);
    for fields in [
        [("step", "code"), ("code", setup.code.as_str()), ("lang", "fr")],
        [("step", "role"), ("role", "collector"), ("lang", "fr")],
    ] {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf_token", proof)
            .extend_pairs(fields)
            .finish();
        let response = request(&app, Method::POST, LAN_AUTHORITY, Some(&cookie), Some(encoded)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }
    let collector = request(&app, Method::GET, LAN_AUTHORITY, Some(&cookie), None).await;
    fixture
        .prepared("setup-collector", collector, StatusCode::OK, |html| {
            check_screen(&html, "collector", &setup.code);
            html.replace(proof, "fixture-proof")
        })
        .await;

    let contact = Contact::default();
    contact.received(NOW, Some(3));
    let status = collector_status_routes(Some("https://status.example.com".into()), None, contact, None)
        .layer(Extension(SetupTls))
        .oneshot(
            Request::builder()
                .uri("/collector")
                .header(header::HOST, AUTHORITY)
                .header(header::ACCEPT_LANGUAGE, "fr")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    fixture
        .prepared("collector-local-status", status, StatusCode::OK, |html| html)
        .await;
}

async fn capture_proxied_review(fixture: &mut Fixture, setup: &Setup) {
    let app = setup.wizard.routes().layer(middleware::from_fn(from_proxy));
    let entry = request(&app, Method::GET, PROXY_AUTHORITY, None, None).await;
    let cookie = Cookie::from_response(&entry, SETUP_COOKIE);
    let html = String::from_utf8(super::body(entry).await.to_vec()).unwrap();
    let proof = csrf(&html);
    let transitions: &[&[(&str, &str)]] = &[
        &[("step", "code"), ("code", &setup.code), ("lang", "fr")],
        &[("step", "role"), ("role", "server")],
        &[
            ("step", "account"),
            ("email", EMAIL),
            ("password", PASSWORD),
            ("time_zone", "Europe/Paris"),
        ],
        &[("step", "organisation"), ("organisation", "Example Operations")],
    ];
    for fields in transitions {
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf_token", proof)
            .extend_pairs(fields.iter().copied())
            .finish();
        let response = request(&app, Method::POST, PROXY_AUTHORITY, Some(&cookie), Some(encoded)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }
    let review = request(&app, Method::GET, PROXY_AUTHORITY, Some(&cookie), None).await;
    fixture
        .prepared("setup-review-proxy", review, StatusCode::OK, |html| {
            check_screen(&html, "review", &setup.code);
            assert!(html.contains(&format!("value=\"{PROXY_CIDR}\"")));
            html.replace(proof, "fixture-proof")
        })
        .await;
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
        .layer(middleware::from_fn(from_proxy))
        .layer(Extension(setup.control));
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
    axum::serve(listener.tap_io(|_| {}), app)
        .with_graceful_shutdown(stdin_closed())
        .await
        .unwrap();
}
