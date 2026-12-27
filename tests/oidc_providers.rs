//! Sign-in through an identity provider and a trusted proxy, against a local OpenID Connect
//! provider that signs its ID tokens with ES256.

mod identity_fixture;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use identity_fixture::*;
use one_auth::AuthSettings;
use serde_json::{json, Value};
use status_page::http::admin::{CSRF_HEADER, PRE_SESSION_COOKIE, SESSION_COOKIE};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const GUEST: &str = "guest@example.com";
const CLIENT_ID: &str = "status-page";
const PROXY_PEER: &str = "192.0.2.10:443";

/// A local OpenID Connect provider: discovery, keys, and a token endpoint that answers each code
/// the test registered with the claims it chose.
struct FakeProvider {
    issuer: String,
    codes: Arc<Mutex<HashMap<String, Value>>>,
    next: AtomicU32,
}

#[derive(Clone)]
struct ProviderState {
    issuer: String,
    key: Arc<EcdsaKeyPair>,
    codes: Arc<Mutex<HashMap<String, Value>>>,
}

impl FakeProvider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let key = Arc::new(EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap());
        let codes = Arc::default();
        let state = ProviderState {
            issuer: issuer.clone(),
            key,
            codes: Arc::clone(&codes),
        };
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .route("/token", post(token))
            .with_state(state);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            issuer,
            codes,
            next: AtomicU32::new(1),
        }
    }

    /// What the provider does once the person signed in: a code for `claims`, and the callback
    /// that carries it, as a path and query of the administration.
    fn authorize(&self, authorization_url: &str, claims: Value) -> String {
        assert!(
            authorization_url.starts_with(&format!("{}/auth?", self.issuer)),
            "{authorization_url}"
        );
        let url = url::Url::parse(authorization_url).unwrap();
        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["client_id"], CLIENT_ID);
        let now = now();
        let mut all = json!({
            "iss": self.issuer, "aud": CLIENT_ID, "iat": now, "exp": now + 300, "nonce": query["nonce"],
        });
        all.as_object_mut().unwrap().extend(claims.as_object().unwrap().clone());
        let code = format!("fixture-code-{}", self.next.fetch_add(1, Ordering::SeqCst));
        self.codes.lock().unwrap().insert(code.clone(), all);
        callback_path(&format!(
            "{}?code={code}&state={}",
            query["redirect_uri"], query["state"]
        ))
    }
}

async fn discovery(State(state): State<ProviderState>) -> Json<Value> {
    let issuer = &state.issuer;
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/auth"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/keys"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
    }))
}

async fn keys(State(state): State<ProviderState>) -> Json<Value> {
    let point = state.key.public_key().as_ref();
    Json(json!({"keys": [{
        "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": "fixture",
        "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
    }]}))
}

async fn token(State(state): State<ProviderState>, body: Bytes) -> Response {
    let code = url::form_urlencoded::parse(&body)
        .find(|(key, _)| key == "code")
        .map(|(_, code)| code.into_owned());
    let claims = code.and_then(|code| state.codes.lock().unwrap().remove(&code));
    match claims {
        Some(claims) => Json(json!({
            "access_token": "fixture-access-token", "token_type": "Bearer", "expires_in": 300,
            "id_token": sign(&state.key, &claims),
        }))
        .into_response(),
        None => (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"}))).into_response(),
    }
}

fn sign(key: &EcdsaKeyPair, claims: &Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(json!({"alg": "ES256", "typ": "JWT", "kid": "fixture"}).to_string());
    let input = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature = key.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

fn settings(issuer: &str, local: bool) -> AuthSettings {
    serde_json::from_value(json!({
        "oidc": {"providers": [{
            "name": "fake", "issuer": issuer, "client_id": CLIENT_ID, "client_secret": "fixture-client-secret",
            "label": "Fake SSO",
        }]},
        "proxy": {
            "trusted_networks": ["192.0.2.0/24"], "user_header": "Remote-User", "email_header": "Remote-Email",
            "assume_email_verified": true,
        },
        "local": {"enabled": local},
    }))
    .unwrap()
}

async fn fixture(local: bool) -> (Fixture, FakeProvider) {
    let provider = FakeProvider::start().await;
    let fixture = Fixture::new(settings(&provider.issuer, local)).await;
    fixture.invite(GUEST).await;
    (fixture, provider)
}

fn person(subject: &str, email: &str, verified: bool) -> Value {
    json!({"sub": subject, "email": email, "email_verified": verified})
}

#[tokio::test]
async fn invited_person_signs_in_through_the_provider_and_comes_back() {
    let (f, provider) = fixture(true).await;
    let mut browser = Browser::default();
    let authorization = f.accept_invitation(&mut browser, "fake", GUEST).await;
    let callback = provider.authorize(&authorization, person("guest-1", GUEST, true));
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(location(&response), "/app/organisations");
    assert!(browser.has(SESSION_COOKIE));
    assert!(!browser.has(PENDING_COOKIE));
    assert_eq!(f.identities().await, [(GUEST.into(), "fake".into(), "guest-1".into())]);
    assert_eq!(
        f.audit().await,
        [
            ("linked".into(), Some("fake".into())),
            ("signed_in".into(), Some("fake".into()))
        ]
    );

    let mut later = Browser::default();
    let authorization = f.start(&mut later, "fake").await;
    let callback = provider.authorize(&authorization, person("guest-1", GUEST, true));
    let response = f.get(&mut later, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(later.has(SESSION_COOKIE));

    let account = f.get(&mut later, "/app/account").await;
    assert_eq!(account.status(), StatusCode::OK);
    let page = text(account).await;
    assert!(page.contains("Fake SSO"));
    assert!(
        !page.contains("/app/account/totp/start"),
        "an account without a password cannot set up TOTP"
    );

    let unlink = f
        .form(
            &mut later,
            "/app/account/identities/unlink",
            SESSION_COOKIE,
            &[("identity", "1")],
        )
        .await;
    assert_eq!(unlink.status(), StatusCode::CONFLICT, "its only way to sign in stays");
    assert_eq!(f.identities().await.len(), 1);
}

#[tokio::test]
async fn unknown_person_is_refused() {
    let (f, provider) = fixture(true).await;
    let mut browser = Browser::default();
    let authorization = f.start(&mut browser, "fake").await;
    let callback = provider.authorize(&authorization, person("stranger", GUEST, true));
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!browser.has(SESSION_COOKIE));
    assert!(text(response).await.contains("Ask an administrator for an invitation"));
    assert!(f.identities().await.is_empty());
}

#[tokio::test]
async fn invitation_needs_the_invited_address_verified_by_the_provider() {
    let (f, provider) = fixture(true).await;
    for claims in [
        person("guest-1", GUEST, false),
        person("guest-1", "other@example.com", true),
    ] {
        let mut browser = Browser::default();
        let authorization = f.accept_invitation(&mut browser, "fake", GUEST).await;
        let callback = provider.authorize(&authorization, claims);
        let response = f.get(&mut browser, &callback).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!browser.has(SESSION_COOKIE));
    }
    let count: i64 = f
        .store
        .read(|db| {
            Ok(
                db.query_row("SELECT count(*) FROM account WHERE email = ?1", [GUEST], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(count, 0, "a refused invitation leaves no account behind");
}

#[tokio::test]
async fn forged_replayed_or_foreign_callbacks_are_refused() {
    let (f, provider) = fixture(true).await;
    let mut browser = Browser::default();
    let authorization = f.start(&mut browser, "fake").await;
    let callback = provider.authorize(&authorization, person("guest-1", GUEST, true));

    let foreign = f.get(&mut Browser::default(), &callback).await;
    assert_eq!(
        foreign.status(),
        StatusCode::BAD_REQUEST,
        "another browser has no pending login"
    );

    let forged = callback.replace("state=", "state=forged");
    let response = f.get(&mut browser.clone(), &forged).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // The forged attempt used up the pending login: the genuine callback cannot reuse it.
    let replay = f.get(&mut browser, &callback).await;
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    assert!(!browser.has(SESSION_COOKIE));

    let query = f.get(&mut browser, "/app/sign-in/oidc/fake?code=x").await;
    assert_eq!(
        query.status(),
        StatusCode::BAD_REQUEST,
        "only the callback takes a query"
    );
}

#[tokio::test]
async fn account_links_a_provider_then_reauthenticates_with_it() {
    let (f, provider) = fixture(true).await;
    let mut browser = f.password_session().await;
    let response = f
        .form(
            &mut browser,
            "/app/account/identities/oidc/fake",
            SESSION_COOKIE,
            &[("password", PASSWORD)],
        )
        .await;
    let authorization = continue_url(response).await;
    let callback = provider.authorize(&authorization, person("admin-1", "elsewhere@example.com", false));
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(location(&response), "/app/account");
    assert_eq!(f.identities().await, [(ADMIN.into(), "fake".into(), "admin-1".into())]);

    let reauthenticate = "/app/account/reauthenticate/oidc/fake";
    let session = browser.0[SESSION_COOKIE].clone();
    let response = f
        .form(
            &mut browser,
            reauthenticate,
            SESSION_COOKIE,
            &[("return_to", "/app/organisations")],
        )
        .await;
    let authorization = continue_url(response).await;
    assert!(
        authorization.contains("prompt=login") && authorization.contains("max_age=60"),
        "{authorization}"
    );
    let mut claims = person("admin-1", ADMIN, true);
    claims["auth_time"] = json!(now());
    let response = f.get(&mut browser, &provider.authorize(&authorization, claims)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(location(&response), "/app/organisations");
    assert_ne!(
        browser.0[SESSION_COOKIE], session,
        "a reauthentication rotates the session"
    );

    let mut stale = person("admin-1", ADMIN, true);
    stale["auth_time"] = json!(now() - 3600);
    let mut someone_else = person("guest-1", GUEST, true);
    someone_else["auth_time"] = json!(now());
    for claims in [stale, someone_else] {
        let response = f.form(&mut browser, reauthenticate, SESSION_COOKIE, &[]).await;
        let authorization = continue_url(response).await;
        let response = f.get(&mut browser, &provider.authorize(&authorization, claims)).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "only a recent sign-in of the same person confirms"
        );
    }

    let signed_out = f.form(&mut browser, "/app/sign-out", SESSION_COOKIE, &[]).await;
    assert_eq!(signed_out.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&signed_out), "/app/sign-in");
    assert!(!browser.has(SESSION_COOKIE));
}

#[tokio::test]
async fn other_sites_and_provider_links_do_not_spend_the_password_sign_in_quota() {
    let (f, _provider) = fixture(true).await;
    for _ in 0..31 {
        let mut visitor = Browser::default();
        let image = request("GET", "/app/sign-in/oidc/fake", OUTSIDE).header("sec-fetch-site", "cross-site");
        let response = f.send(&mut visitor, image, Body::empty()).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), "/app/sign-in", "another site starts no round trip");
        assert!(!visitor.has(PENDING_COOKIE));
    }
    for _ in 0..30 {
        f.start(&mut Browser::default(), "fake").await;
    }
    f.password_session().await;
}

#[tokio::test]
async fn linking_takes_the_password_not_just_a_fresh_session() {
    let (f, provider) = fixture(true).await;
    let mut stolen = f.password_session().await;
    let link = "/app/account/identities/oidc/fake";
    for (fields, status) in [
        (&[][..], StatusCode::FORBIDDEN),
        (&[("password", "not the password")][..], StatusCode::UNAUTHORIZED),
    ] {
        let response = f.form(&mut stolen, link, SESSION_COOKIE, fields).await;
        assert_eq!(response.status(), status);
        assert!(!stolen.has(PENDING_COOKIE), "no round trip starts");
    }
    let proxy = request("POST", "/app/account/identities/proxy", PROXY_PEER).header("remote-user", "mallory");
    let response = f.form_from(&mut stolen, proxy, SESSION_COOKIE, &[]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(f.identities().await.is_empty(), "a session alone links nothing");

    let response = f
        .form(&mut stolen, link, SESSION_COOKIE, &[("password", PASSWORD)])
        .await;
    let authorization = continue_url(response).await;
    let callback = provider.authorize(&authorization, person("admin-1", ADMIN, true));
    let response = f.get(&mut stolen, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(f.identities().await, [(ADMIN.into(), "fake".into(), "admin-1".into())]);
}

#[tokio::test]
async fn a_confirmation_does_not_replace_the_password_when_linking() {
    let (f, _provider) = fixture(true).await;
    let mut browser = f.password_session().await;
    let fields = [("password", PASSWORD)];
    let confirmed = f
        .form(&mut browser, "/app/account/reauthenticate", SESSION_COOKIE, &fields)
        .await;
    assert_eq!(confirmed.status(), StatusCode::SEE_OTHER);
    let link = "/app/account/identities/oidc/fake";
    let response = f.form(&mut browser, link, SESSION_COOKIE, &[]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!browser.has(PENDING_COOKIE), "no round trip starts");
}

#[tokio::test]
async fn an_account_without_a_password_confirms_through_its_provider_before_linking() {
    let (f, provider) = fixture(true).await;
    let mut browser = Browser::default();
    let authorization = f.accept_invitation(&mut browser, "fake", GUEST).await;
    let callback = provider.authorize(&authorization, person("guest-1", GUEST, true));
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO setting (key, value) VALUES ('sensitive_confirmation', 'none')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let link = || request("POST", "/app/account/identities/proxy", PROXY_PEER).header("remote-user", "guest");
    let refused = f.form_from(&mut browser, link(), SESSION_COOKIE, &[]).await;
    assert_eq!(
        refused.status(),
        StatusCode::FORBIDDEN,
        "no setting waives the confirmation of a new way to sign in"
    );

    let reauthenticate = "/app/account/reauthenticate/oidc/fake";
    let response = f.form(&mut browser, reauthenticate, SESSION_COOKIE, &[]).await;
    let authorization = continue_url(response).await;
    let mut claims = person("guest-1", GUEST, true);
    claims["auth_time"] = json!(now());
    let response = f.get(&mut browser, &provider.authorize(&authorization, claims)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    let linked = f.form_from(&mut browser, link(), SESSION_COOKIE, &[]).await;
    assert_eq!(linked.status(), StatusCode::SEE_OTHER, "{}", text(linked).await);
    assert_eq!(f.identities().await.len(), 2);
}

#[tokio::test]
async fn a_password_closed_to_the_account_keeps_guarding_its_factor_when_linking() {
    let (f, _provider) = fixture(false).await;
    f.store
        .write(|tx| {
            let hash: String = tx.query_row("SELECT password_hash FROM account WHERE email = ?1", [ADMIN], |row| {
                row.get(0)
            })?;
            tx.execute(
                "INSERT INTO account (email, password_hash, created_at, email_verified_at, totp_seed)
                 VALUES ('bob@example.com', ?1, 0, 0, zeroblob(48))",
                [hash],
            )?;
            tx.execute(
                "INSERT INTO account_identity (account_id, provider, issuer, subject, created_at)
                 VALUES (?1, 'proxy', 'proxy', 'bob', 0)",
                [tx.last_insert_rowid()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut bob = Browser::default();
    f.pre_session(&mut bob).await;
    let sign_in = request("POST", "/app/sign-in/proxy", PROXY_PEER).header("remote-user", "bob");
    let response = f.form_from(&mut bob, sign_in, PRE_SESSION_COOKIE, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let fields = [("password", PASSWORD)];
    let confirmed = f
        .form(&mut bob, "/app/account/reauthenticate", SESSION_COOKIE, &fields)
        .await;
    assert_eq!(
        confirmed.status(),
        StatusCode::SEE_OTHER,
        "sensitive actions take the password"
    );
    let link = "/app/account/identities/oidc/fake";
    let response = f.form(&mut bob, link, SESSION_COOKIE, &[]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!bob.has(PENDING_COOKIE), "no round trip starts");
}

#[tokio::test]
async fn password_sign_in_closes_to_all_but_administrators() {
    let (f, _provider) = fixture(false).await;
    let mut browser = Browser::default();
    f.pre_session(&mut browser).await;
    let fields = [("email", GUEST), ("code", INVITATION), ("password", PASSWORD)];
    let response = f
        .form(&mut browser, "/app/invitations/accept", PRE_SESSION_COOKIE, &fields)
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "no new password account");

    let page = text(f.get(&mut browser, "/app/sign-in").await).await;
    let (providers, administrator) = page.split_once("<details").expect("administrator sign-in disclosure");
    assert!(providers.contains("/app/sign-in/oidc/fake") && providers.contains("action=\"/app/sign-in/proxy\""));
    assert_eq!(providers.matches("class=\"btn primary\"").count(), 1);
    assert!(administrator.contains("action=\"/app/sign-in\""));

    f.password_session().await;
}

#[tokio::test]
async fn a_member_keeps_its_last_provider_while_passwords_are_closed() {
    let (f, _provider) = fixture(false).await;
    f.store
        .write(|tx| {
            let hash: String = tx.query_row("SELECT password_hash FROM account WHERE email = ?1", [ADMIN], |row| {
                row.get(0)
            })?;
            tx.execute(
                "INSERT INTO account (email, password_hash, created_at, email_verified_at)
                 VALUES ('bob@example.com', ?1, 0, 0)",
                [hash],
            )?;
            tx.execute(
                "INSERT INTO account_identity (account_id, provider, issuer, subject, created_at)
                 VALUES (?1, 'proxy', 'proxy', 'bob', 0)",
                [tx.last_insert_rowid()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut bob = Browser::default();
    f.pre_session(&mut bob).await;
    let sign_in = request("POST", "/app/sign-in/proxy", PROXY_PEER).header("remote-user", "bob");
    let response = f.form_from(&mut bob, sign_in, PRE_SESSION_COOKIE, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let id: i64 = f
        .store
        .read(|db| {
            Ok(
                db.query_row("SELECT id FROM account_identity WHERE subject = 'bob'", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    let response = f
        .form(
            &mut bob,
            "/app/account/identities/unlink",
            SESSION_COOKIE,
            &[("identity", &id.to_string())],
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::CONFLICT,
        "a password closed to the account is no way to sign in"
    );
    assert_eq!(
        f.identities().await,
        [("bob@example.com".into(), "proxy".into(), "bob".into())]
    );
}

#[tokio::test]
async fn proxy_identity_needs_a_trusted_peer_and_a_single_header() {
    let (f, _provider) = fixture(true).await;
    let mut browser = f.password_session().await;
    let link = request("POST", "/app/account/identities/proxy", PROXY_PEER).header("remote-user", "jane");
    let linked = f
        .form_from(&mut browser, link, SESSION_COOKIE, &[("password", PASSWORD)])
        .await;
    assert_eq!(linked.status(), StatusCode::SEE_OTHER);
    assert_eq!(f.identities().await, [(ADMIN.into(), "proxy".into(), "jane".into())]);

    async fn proxy_sign_in(f: &Fixture, peer: &str, users: &[&str]) -> (StatusCode, Browser) {
        let mut browser = Browser::default();
        f.pre_session(&mut browser).await;
        let mut request = request("POST", "/app/sign-in/proxy", peer);
        for user in users {
            request = request.header("remote-user", *user);
        }
        let response = f.form_from(&mut browser, request, PRE_SESSION_COOKIE, &[]).await;
        (response.status(), browser)
    }

    let (status, browser) = proxy_sign_in(&f, OUTSIDE, &["jane"]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "an untrusted peer asserts nothing");
    assert!(!browser.has(SESSION_COOKIE));

    let (status, browser) = proxy_sign_in(&f, PROXY_PEER, &["jane", "admin"]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!browser.has(SESSION_COOKIE));

    let (status, _) = proxy_sign_in(&f, PROXY_PEER, &["mallory"]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, browser) = proxy_sign_in(&f, PROXY_PEER, &["jane"]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(browser.has(SESSION_COOKIE));
}

/// The console's JSON, with the CSRF token of the cookie `cookie`, from the proxy.
async fn console_from_proxy(f: &Fixture, browser: &mut Browser, path: &str, cookie: &str, body: Value) -> Response {
    let request = request("POST", path, PROXY_PEER)
        .header("remote-user", "jane")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CSRF_HEADER, browser.csrf(cookie));
    f.send(browser, request, Body::from(body.to_string())).await
}

#[tokio::test]
async fn the_proxy_header_is_read_only_under_app_where_the_console_sends_json() {
    let (f, _provider) = fixture(true).await;
    let mut browser = f.password_session().await;
    let body = || json!({"password": PASSWORD});
    for path in [
        "/api/v1/auth/sign-in/proxy",
        "/api/v1/auth/invitations/accept/proxy",
        "/api/v1/account/identities/proxy",
    ] {
        let response = console_from_proxy(&f, &mut browser, path, SESSION_COOKIE, body()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    let path = "/app/account/identities/proxy";
    let response = console_from_proxy(&f, &mut browser, path, SESSION_COOKIE, body()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, r#"{"result":"linked"}"#);

    let mut jane = Browser::default();
    f.pre_session(&mut jane).await;
    let path = "/app/sign-in/proxy";
    let forged = request("POST", path, PROXY_PEER)
        .header("remote-user", "jane")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    let response = f.send(&mut jane, forged, Body::from("{}")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "JSON needs the CSRF header");
    let response = console_from_proxy(&f, &mut jane, path, PRE_SESSION_COOKIE, json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, r#"{"next":"authenticated"}"#);
    assert!(jane.has(SESSION_COOKIE));

    let mut guest = Browser::default();
    f.pre_session(&mut guest).await;
    let invited = request("POST", "/app/invitations/accept/proxy", PROXY_PEER)
        .header("remote-user", "guest")
        .header("remote-email", GUEST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CSRF_HEADER, guest.csrf(PRE_SESSION_COOKIE));
    let body = json!({"email": GUEST, "code": INVITATION}).to_string();
    let response = f.send(&mut guest, invited, Body::from(body)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, r#"{"next":"authenticated"}"#);
    assert!(guest.has(SESSION_COOKIE));
}
