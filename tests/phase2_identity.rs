use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use twt_status::crypto::{open, seal, Key, Secret};
use twt_status::error::Result;
use twt_status::http::admin::contract::{
    AccessLookup, AccountMail, AdapterFuture, MailKind, MailQueue, Membership, Organisation, Role, TokenIdentity,
};
use twt_status::http::admin::identity::{Identity, InvitationAcceptance, InvitationClaim};
use twt_status::http::admin::{
    self, credential_digest, csrf_token, AdminState, OrgRequest, PRE_SESSION_COOKIE, SESSION_COOKIE,
};
use twt_status::store::Store;

const START: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.com";
const EMAIL: &str = "admin@example.com";
const PASSWORD: &str = "fixture password one";
const SHORT_PASSWORD: &str = "example-123";
const NEW_PASSWORD: &str = "example-1234";
const AUTH: &str = "/api/v1/auth/";
const ACCOUNT: &str = "/api/v1/account";

struct FixtureMail(Key);

impl MailQueue for FixtureMail {
    fn enqueue(&self, tx: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64> {
        let payload = seal(&self.0, mail.code.expose());
        tx.execute(
            "INSERT INTO mail_job (account_id, kind, payload, created_at, expires_at, next_attempt_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?4)",
            params![
                mail.account_id,
                mail.kind.as_str(),
                payload,
                mail.created_at,
                mail.expires_at
            ],
        )?;
        Ok(tx.last_insert_rowid())
    }
}

struct FixtureInvitations;

impl InvitationAcceptance for FixtureInvitations {
    fn accept(&self, tx: &Transaction<'_>, claim: InvitationClaim<'_>) -> Result<bool> {
        let member = tx
            .query_row(
                "UPDATE invitation SET accepted_at = ?3
             WHERE email = ?1 AND code_hash = ?2 AND expires_at > ?3 AND accepted_at IS NULL AND revoked_at IS NULL
             RETURNING org_id, role",
                params![claim.verified_email.expose(), claim.code_digest, claim.now],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((org, role)) = member else { return Ok(false) };
        tx.execute(
            "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![org, claim.account_id, role, claim.now],
        )?;
        Ok(true)
    }
}

struct DefaultAccess(Organisation);

impl AccessLookup for DefaultAccess {
    fn membership(&self, account_id: i64, slug: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        let recognised = account_id == 1 && slug == self.0.slug;
        Box::pin(async move {
            Ok(recognised.then(|| Membership {
                organisation: self.0.clone(),
                permissions: Role::Owner.permissions(),
            }))
        })
    }

    fn bearer(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async { Ok(None) })
    }
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    key: Key,
    identity: Arc<Identity>,
    now: Arc<AtomicI64>,
    app: Router,
}

impl Fixture {
    async fn empty() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[3; 32]);
        let now = Arc::new(AtomicI64::new(START));
        let clock = now.clone();
        let identity = Arc::new(
            Identity::new(store.clone(), key.clone(), vec!["192.0.2.0/24".parse().unwrap()])
                .with_invitations(Arc::new(FixtureInvitations)),
        );
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(move || clock.load(Ordering::SeqCst));
        state.identity = identity.clone();
        state.mail_queue = Arc::new(FixtureMail(key.clone()));
        state.access = Arc::new(DefaultAccess(Organisation {
            scope: store.organization("default").await.unwrap(),
            slug: "default".into(),
            name: "Default".into(),
        }));
        async fn organisation(_: OrgRequest) -> StatusCode {
            StatusCode::NO_CONTENT
        }
        let app = admin::router(state.clone())
            .merge(
                Router::new()
                    .route("/app/o/{slug}/fixture", get(organisation))
                    .with_state(state),
            )
            .layer(Extension(identity.clone()));
        Self {
            _dir: dir,
            store,
            key,
            identity,
            now,
            app,
        }
    }

    async fn new() -> Self {
        let fixture = Self::empty().await;
        fixture
            .identity
            .bootstrap_admin(EMAIL, Secret::new(PASSWORD), START)
            .await
            .unwrap();
        fixture
    }

    fn clock(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn at(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn pre(&self) -> Cookie {
        let response = self
            .send(
                request("GET", &format!("{AUTH}pre-session"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = Cookie::from_response(response.headers(), PRE_SESSION_COOKIE);
        let body = body_json(response).await;
        assert!(body["csrf_token"]
            .as_str()
            .is_some_and(|token| token == cookie.csrf().expose()));
        cookie
    }

    async fn post(&self, path: &str, cookie: &Cookie, payload: Value) -> Response {
        self.send(post(path, cookie, payload)).await
    }

    async fn web_form(&self, path: &str, cookie: &Cookie, values: &[(&str, &str)]) -> Response {
        let csrf = cookie.csrf();
        let fields = values
            .iter()
            .copied()
            .chain([("csrf_token", csrf.expose())])
            .collect::<Vec<_>>();
        self.send(
            request("POST", path)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, cookie.header())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn sign_in(&self, pre: &Cookie, email: &str, password: &str) -> Response {
        self.post(
            &format!("{AUTH}sign-in"),
            pre,
            json!({"email": email, "password": password}),
        )
        .await
    }

    async fn login(&self, password: &str) -> Cookie {
        let response = self.sign_in(&self.pre().await, EMAIL, password).await;
        assert_eq!(response.status(), StatusCode::OK);
        Cookie::from_response(response.headers(), SESSION_COOKIE)
    }

    async fn pending(&self, password: &str) -> Cookie {
        let pre = self.pre().await;
        let response = self.sign_in(&pre, EMAIL, password).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(cookie_value(response.headers(), SESSION_COOKIE).is_none());
        let next = Cookie::from_response(response.headers(), PRE_SESSION_COOKIE);
        assert!(next.1.expose() != pre.1.expose());
        assert_eq!(body_json(response).await["next"], "second_factor");
        assert_eq!(
            self.sign_in(&pre, EMAIL, password).await.status(),
            StatusCode::UNAUTHORIZED
        );
        next
    }

    async fn start_enrolment(&self, session: &Cookie) -> Secret {
        let response = self
            .post(&format!("{ACCOUNT}/totp/start"), session, json!({"password": PASSWORD}))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        Secret::new(body_json(response).await["setup_key"].as_str().unwrap())
    }

    async fn enrol(&self, session: &Cookie) -> (Cookie, Secret, Vec<Secret>) {
        let seed = self.start_enrolment(session).await;
        let response = self
            .post(
                &format!("{ACCOUNT}/totp/confirm"),
                session,
                json!({"totp": totp(&seed, self.clock())}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let rotated = Cookie::from_response(response.headers(), SESSION_COOKIE);
        let codes = body_json(response).await["recovery_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| Secret::new(value.as_str().unwrap()))
            .collect();
        (rotated, seed, codes)
    }

    async fn account(&self, session: &Cookie) -> Response {
        self.send(
            request("GET", ACCOUNT)
                .header(header::COOKIE, session.header())
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    fn reset_admin_cli(&self, email: &str, password_file: &Path, mode: &str) -> Output {
        let settings = self._dir.path().join("settings.json");
        std::fs::write(
            &settings,
            json!({
                "mode": mode,
                "public_url": ORIGIN,
                "data_dir": self._dir.path().join("data"),
                "secret_key_file": self._dir.path().join("data").join("instance.key"),
            })
            .to_string(),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_twt-status"))
            .args(["reset-admin-password", "--email", email, "--password-file"])
            .arg(password_file)
            .arg("--settings")
            .arg(settings)
            .output()
            .unwrap()
    }

    /// What the platform settings ask for before sensitive actions.
    async fn require(&self, confirmation: &'static str) {
        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO setting (key, value) VALUES ('sensitive_confirmation', ?1)",
                    [confirmation],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn confirmation_page(&self, session: &Cookie) -> String {
        let response = self
            .send(
                request("GET", "/app/account/reauthenticate")
                    .header(header::COOKIE, session.header())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        String::from_utf8(to_bytes(response.into_body(), 256 * 1024).await.unwrap().to_vec()).unwrap()
    }

    async fn mailed(&self, kind: MailKind) -> Secret {
        let payload: Vec<u8> = self
            .store
            .read(move |db| {
                Ok(db.query_row(
                    "SELECT payload FROM mail_job WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
                    [kind.as_str()],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        open(&self.key, &payload).unwrap()
    }

    async fn verify_email(&self, session: &Cookie) -> Cookie {
        assert_eq!(
            self.post(&format!("{ACCOUNT}/verification/send"), session, json!({}))
                .await
                .status(),
            StatusCode::ACCEPTED,
        );
        let code = self.mailed(MailKind::VerifyEmail).await;
        let response = self
            .post(
                &format!("{ACCOUNT}/verification"),
                session,
                json!({"code": code.expose()}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        Cookie::from_response(response.headers(), SESSION_COOKIE)
    }
}

struct Cookie(&'static str, Secret);

impl Cookie {
    fn from_response(headers: &HeaderMap, name: &'static str) -> Self {
        Self(name, Secret::new(cookie_value(headers, name).unwrap()))
    }

    fn header(&self) -> String {
        format!("{}={}", self.0, self.1.expose())
    }

    fn csrf(&self) -> Secret {
        csrf_token(self.1.expose())
    }
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get_all(header::SET_COOKIE).iter().find_map(|value| {
        let (key, value) = value
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap();
        (key == name && !value.is_empty()).then_some(value)
    })
}

fn request(method: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo("203.0.113.8:443".parse::<SocketAddr>().unwrap()))
}

fn post(path: &str, cookie: &Cookie, payload: Value) -> Request<Body> {
    request("POST", path)
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, cookie.header())
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-csrf-token", cookie.csrf().expose())
        .body(Body::from(payload.to_string()))
        .unwrap()
}

async fn body_json(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
}

fn totp(seed: &Secret, now: i64) -> String {
    use totp_rs::{Builder, Secret as TotpSecret};
    let seed = TotpSecret::try_from_base32(seed.expose()).unwrap();
    Builder::new()
        .with_secret(seed)
        .build()
        .unwrap()
        .generate(now.try_into().unwrap())
        .to_string()
}

#[tokio::test]
async fn passwords_are_salted_argon2id() {
    let (a, b) = tokio::join!(Fixture::new(), Fixture::new());
    async fn hash(fixture: &Fixture) -> String {
        fixture
            .store
            .read(|db| Ok(db.query_row("SELECT password_hash FROM account", [], |row| row.get(0))?))
            .await
            .unwrap()
    }
    let (first, second) = tokio::join!(hash(&a), hash(&b));
    assert!(first.starts_with("$argon2id$v=19$") && second.starts_with("$argon2id$v=19$"));
    assert!(first.split('$').nth(4) != second.split('$').nth(4));
    let (a_cookie, b_cookie) = tokio::join!(a.login(PASSWORD), b.login(PASSWORD));
    assert_eq!(a.account(&a_cookie).await.status(), StatusCode::OK);
    assert_eq!(b.account(&b_cookie).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn login_throttle_covers_unknown_accounts() {
    let f = Fixture::new().await;
    let pre = f.pre().await;
    let unknown = "missing@example.com";
    for offset in [0, 800, 850, 890, 899] {
        f.at(START + offset);
        let real = f.sign_in(&pre, EMAIL, "incorrect").await;
        let absent = f.sign_in(&pre, unknown, "incorrect").await;
        assert_eq!(real.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(absent.status(), real.status());
        let problem = body_json(real).await;
        assert_eq!(body_json(absent).await, problem);
    }
    for (offset, expected) in [(899, 1), (901, 2)] {
        f.at(START + offset);
        if offset == 901 {
            // The oldest failure left the window. Four recent failures remain.
            for email in [EMAIL, unknown] {
                assert_eq!(
                    f.sign_in(&pre, email, "incorrect").await.status(),
                    StatusCode::UNAUTHORIZED
                );
            }
        }
        let mut problems = Vec::new();
        for email in [EMAIL, unknown] {
            let response = f.sign_in(&pre, email, "incorrect").await;
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()[header::RETRY_AFTER], expected.to_string());
            problems.push(body_json(response).await);
        }
        assert_eq!(problems[0], problems[1]);
        assert_eq!(problems[0]["code"], "invalid_credentials");
    }

    async fn forwarded(f: &Fixture, pre: &Cookie, peer: &str, chain: &str, path: &str, data: Value) -> Response {
        let mut request = post(&format!("{AUTH}{path}"), pre, data);
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        request.headers_mut().insert("x-forwarded-for", chain.parse().unwrap());
        f.send(request).await
    }

    let trusted = "192.0.2.9:443";
    let untrusted = "203.0.113.9:443";
    for peer in [trusted, untrusted] {
        for number in 1..=30 {
            let chain = format!("203.0.113.{number}, 198.51.100.7, 192.0.2.8");
            let response = forwarded(&f, &pre, peer, &chain, "recover", json!({"email": unknown})).await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }
        let response = forwarded(
            &f,
            &pre,
            peer,
            "198.51.100.7",
            "sign-in",
            json!({
                "email": "other@example.com", "password": "incorrect",
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    let allowed = forwarded(
        &f,
        &pre,
        trusted,
        "198.51.100.8",
        "sign-in",
        json!({
            "email": "other@example.com", "password": "incorrect",
        }),
    )
    .await;
    assert_eq!(allowed.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_rotation_and_cookie_flags() {
    let f = Fixture::new().await;
    let old = f.login(PASSWORD).await;
    let pre = f.pre().await;
    let mut request = post(
        &format!("{AUTH}sign-in"),
        &pre,
        json!({"email": EMAIL, "password": PASSWORD}),
    );
    request
        .headers_mut()
        .append(header::COOKIE, old.header().parse().unwrap());
    let response = f.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let new = Cookie::from_response(response.headers(), SESSION_COOKIE);
    assert!(old.1.expose() != new.1.expose());
    for value in response.headers().get_all(header::SET_COOKIE) {
        let flags = value.to_str().unwrap();
        assert!(flags.contains("; Path=/") && flags.contains("; Secure") && flags.contains("; HttpOnly"));
        assert!(flags.contains("; SameSite=Lax") && !flags.contains("Domain="));
    }
    assert_eq!(f.account(&old).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.account(&new).await.status(), StatusCode::OK);
    assert_eq!(
        f.sign_in(&pre, EMAIL, PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let logout = f.post(&format!("{AUTH}sign-out"), &new, json!({})).await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert_eq!(f.account(&new).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_idle_and_absolute_expiry() {
    let f = Fixture::new().await;
    let idle = f.login(PASSWORD).await;
    f.at(START + 12 * 3600);
    assert_eq!(f.account(&idle).await.status(), StatusCode::UNAUTHORIZED);

    let signed_in = f.clock();
    let mut session = f.login(PASSWORD).await;
    for n in 1..=15 {
        f.at(signed_in + n * 11 * 3600);
        assert_eq!(f.account(&session).await.status(), StatusCode::OK);
        if n == 14 {
            (session, _, _) = f.enrol(&session).await;
        }
    }
    f.at(signed_in + 7 * 86400 - 1);
    assert_eq!(f.account(&session).await.status(), StatusCode::OK);
    f.at(signed_in + 7 * 86400);
    assert_eq!(f.account(&session).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn totp_and_recovery_cannot_replay() {
    let f = Fixture::new().await;
    let (_, seed, recovery) = f.enrol(&f.login(PASSWORD).await).await;
    f.at(START + 30);
    let a = f.pending(PASSWORD).await;
    let b = f.pending(PASSWORD).await;
    let pending = f
        .send(
            request("GET", "/app/o/default/fixture")
                .header(header::COOKIE, a.header())
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(pending.status(), StatusCode::UNAUTHORIZED);

    let path = format!("{AUTH}second-factor");
    let payload = json!({"totp": totp(&seed, f.clock())});
    let (left, right) = tokio::join!(f.post(&path, &a, payload.clone()), f.post(&path, &b, payload));
    let (success, failure) = if left.status() == StatusCode::OK {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(success.status(), StatusCode::OK);
    assert_eq!(failure.status(), StatusCode::UNAUTHORIZED);
    let session = Cookie::from_response(success.headers(), SESSION_COOKIE);
    let member = f
        .send(
            request("GET", "/app/o/default/fixture")
                .header(header::COOKIE, session.header())
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(member.status(), StatusCode::NO_CONTENT);

    let a = f.pending(PASSWORD).await;
    let b = f.pending(PASSWORD).await;
    let code = json!({"recovery_code": recovery[0].expose()});
    let (left, right) = tokio::join!(f.post(&path, &a, code.clone()), f.post(&path, &b, code.clone()));
    assert_eq!(
        usize::from(left.status() == StatusCode::OK) + usize::from(right.status() == StatusCode::OK),
        1
    );
    let c = f.pending(PASSWORD).await;
    assert_eq!(f.post(&path, &c, code).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn email_codes_expire_and_are_single_use() {
    let f = Fixture::new().await;
    f.verify_email(&f.login(PASSWORD).await).await;
    for (path, kind) in [
        ("recover", MailKind::ResetPassword),
        ("email-sign-in", MailKind::EmailSignIn),
    ] {
        for expired in [true, false] {
            let pre = f.pre().await;
            assert_eq!(
                f.post(&format!("{AUTH}{path}"), &pre, json!({"email": EMAIL}))
                    .await
                    .status(),
                StatusCode::ACCEPTED
            );
            let code = f.mailed(kind).await;
            f.at(f.clock() + if expired { 900 } else { 899 });
            let finish = format!("{AUTH}{path}/confirm");
            let payload = if path == "recover" {
                json!({"code": code.expose(), "password": PASSWORD})
            } else {
                json!({"code": code.expose()})
            };
            let a = f.pre().await;
            let b = f.pre().await;
            let (left, right) = tokio::join!(f.post(&finish, &a, payload.clone()), f.post(&finish, &b, payload),);
            assert_eq!(
                usize::from(left.status().is_success()) + usize::from(right.status().is_success()),
                usize::from(!expired)
            );
            f.at(f.clock() + 61);
        }
    }
}

#[tokio::test]
async fn reset_is_generic_and_revokes_sessions() {
    let f = Fixture::new().await;
    let (session, seed, _) = f.enrol(&f.login(PASSWORD).await).await;
    let pre = f.pre().await;
    let path = format!("{AUTH}recover");
    let existing = f.post(&path, &pre, json!({"email": EMAIL})).await;
    let absent = f.post(&path, &pre, json!({"email": "absent@example.com"})).await;
    assert_eq!(existing.status(), StatusCode::ACCEPTED);
    assert_eq!(absent.status(), existing.status());
    assert_eq!(body_json(existing).await, body_json(absent).await);
    let old = f.mailed(MailKind::ResetPassword).await;
    f.at(START + 61);
    assert_eq!(
        f.post(&path, &pre, json!({"email": EMAIL})).await.status(),
        StatusCode::ACCEPTED
    );
    let code = f.mailed(MailKind::ResetPassword).await;
    let finish = format!("{path}/confirm");
    let response = f
        .web_form(
            "/app/recover/confirm",
            &pre,
            &[("code", code.expose()), ("password", SHORT_PASSWORD)],
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = f
        .web_form(
            "/app/recover/confirm",
            &pre,
            &[("code", code.expose()), ("password", NEW_PASSWORD)],
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(cookie_value(response.headers(), SESSION_COOKIE).is_none());
    assert_eq!(f.account(&session).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.post(
            &finish,
            &f.pre().await,
            json!({"code": old.expose(), "password": PASSWORD})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.sign_in(&f.pre().await, EMAIL, PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let pending = f.pending(NEW_PASSWORD).await;
    assert_eq!(
        f.post(
            &format!("{AUTH}second-factor"),
            &pending,
            json!({"totp": totp(&seed, f.clock())}),
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn operator_reset_preserves_admin_and_mfa_and_revokes_access() {
    let f = Fixture::new().await;
    let (session, seed, recovery) = f.enrol(&f.login(PASSWORD).await).await;
    let old_mfa = f.pending(PASSWORD).await;
    let pre = f.pre().await;
    let path = format!("{AUTH}recover");
    assert_eq!(
        f.post(&path, &pre, json!({"email": EMAIL})).await.status(),
        StatusCode::ACCEPTED
    );
    let old_reset = f.mailed(MailKind::ResetPassword).await;
    let password_file = tempfile::NamedTempFile::new_in(&f._dir).unwrap();
    std::fs::write(password_file.path(), format!("{NEW_PASSWORD}\r\n")).unwrap();

    let result = f.reset_admin_cli("ADMIN@example.com", password_file.path(), "self-hosted");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(!result
        .stdout
        .windows(NEW_PASSWORD.len())
        .any(|bytes| bytes == NEW_PASSWORD.as_bytes()));
    assert!(!String::from_utf8_lossy(&result.stderr).contains(NEW_PASSWORD));
    assert_eq!(f.account(&session).await.status(), StatusCode::UNAUTHORIZED);
    f.at(START + 61);
    assert_eq!(
        f.post(
            &format!("{AUTH}second-factor"),
            &old_mfa,
            json!({"totp": totp(&seed, f.clock())})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.post(
            &format!("{path}/confirm"),
            &pre,
            json!({"code": old_reset.expose(), "password": PASSWORD})
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.sign_in(&f.pre().await, EMAIL, PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let pending = f.pending(NEW_PASSWORD).await;
    assert_eq!(
        f.post(
            &format!("{AUTH}second-factor"),
            &pending,
            json!({"totp": totp(&seed, f.clock())})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let pending = f.pending(NEW_PASSWORD).await;
    assert_eq!(
        f.post(
            &format!("{AUTH}second-factor"),
            &pending,
            json!({"recovery_code": recovery[0].expose()})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let rights = f
        .store
        .read(|db| {
            Ok(db.query_row(
                "SELECT account.platform_admin, membership.role
             FROM account JOIN membership ON membership.account_id = account.id
             WHERE account.email = ?1",
                [EMAIL],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(rights, (true, "owner".into()));
}

#[tokio::test]
async fn operator_reset_requires_private_input_and_an_active_local_platform_admin() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO account (email, password_hash, created_at, disabled_at, platform_admin)
             SELECT 'member@example.com', password_hash, created_at, NULL, 0 FROM account WHERE email = ?1
             UNION ALL
             SELECT 'disabled@example.com', password_hash, created_at, created_at, 1 FROM account WHERE email = ?1
             UNION ALL
             SELECT 'external@example.com', '', created_at, NULL, 1 FROM account WHERE email = ?1",
                [EMAIL],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let password_file = tempfile::NamedTempFile::new_in(&f._dir).unwrap();
    std::fs::write(password_file.path(), NEW_PASSWORD).unwrap();
    let reject = |email, path, mode, reason| {
        let result = f.reset_admin_cli(email, path, mode);
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        assert!(!stderr.contains(NEW_PASSWORD));
    };
    for email in [
        "unknown@example.com",
        "member@example.com",
        "disabled@example.com",
        "external@example.com",
    ] {
        reject(
            email,
            password_file.path(),
            "self-hosted",
            "active local platform administrator not found",
        );
    }
    reject(EMAIL, password_file.path(), "hosted", "requires self-hosted mode");
    let link = f._dir.path().join("linked-password");
    std::os::unix::fs::symlink(password_file.path(), &link).unwrap();
    reject(EMAIL, &link, "self-hosted", "cannot open private file");
    std::fs::set_permissions(password_file.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
    reject(EMAIL, password_file.path(), "self-hosted", "file must be private");
    f.login(PASSWORD).await;
}

#[tokio::test]
async fn enrolment_requires_password_and_valid_totp() {
    let f = Fixture::new().await;
    let session = f.login(PASSWORD).await;
    let start = format!("{ACCOUNT}/totp/start");
    let confirm = format!("{ACCOUNT}/totp/confirm");
    assert_eq!(
        f.post(&start, &session, json!({"password": "wrong"})).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let seed = f.start_enrolment(&session).await;
    let code = totp(&seed, f.clock());
    let wrong = if code == "123456" { "654321" } else { "123456" };
    assert_eq!(
        f.post(&confirm, &session, json!({"totp": wrong})).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let other = f.login(PASSWORD).await;
    assert_eq!(
        f.post(&confirm, &other, json!({"totp": code})).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let response = f.post(&confirm, &session, json!({"totp": code})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let rotated = Cookie::from_response(response.headers(), SESSION_COOKIE);
    let codes = body_json(response).await;
    let codes = codes["recovery_codes"].as_array().unwrap();
    assert_eq!(codes.len(), 10);
    assert_eq!(f.account(&other).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.post(&confirm, &rotated, json!({"totp": code})).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let (sealed, stored): (Vec<u8>, Vec<Vec<u8>>) = f
        .store
        .read(|db| {
            let sealed = db.query_row("SELECT totp_seed FROM account", [], |row| row.get(0))?;
            let mut query = db.prepare("SELECT hash FROM recovery_code")?;
            let hashes = query
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((sealed, hashes))
        })
        .await
        .unwrap();
    assert_ne!(sealed, seed.expose().as_bytes());
    assert_eq!(stored.len(), codes.len());
    for code in codes {
        assert!(stored
            .iter()
            .any(|hash| hash.as_slice() == credential_digest(code.as_str().unwrap())));
    }
    let loaded = body_json(f.account(&rotated).await).await;
    assert_eq!(loaded["two_factor_enabled"], true);
    assert!(loaded.get("recovery_codes").is_none() && loaded.get("setup_key").is_none());
}

#[tokio::test]
async fn bootstrap_is_atomic_and_refuses_a_second_first_admin() {
    let f = Fixture::empty().await;
    let (left, right) = tokio::join!(
        f.identity.bootstrap_admin(EMAIL, Secret::new(PASSWORD), START),
        f.identity
            .bootstrap_admin("second@example.com", Secret::new(PASSWORD), START),
    );
    assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
    let row = f
        .store
        .read(|db| {
            Ok(db.query_row(
                "SELECT (SELECT COUNT(*) FROM account), COUNT(*)
             FROM account a JOIN membership m ON a.id = m.account_id
             JOIN organization o ON m.org_id = o.id
             WHERE a.platform_admin = 1 AND m.role = 'owner' AND o.slug = 'default'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(row, (1, 1));

    let empty = Fixture::empty().await;
    empty
        .store
        .write(|tx| {
            tx.execute("DELETE FROM organization WHERE slug = 'default'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(empty
        .identity
        .bootstrap_admin(EMAIL, Secret::new(PASSWORD), START)
        .await
        .is_err());
    let count = empty
        .store
        .read(|db| Ok(db.query_row("SELECT COUNT(*) FROM account", [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn reauthentication_and_factor_changes_require_both_proofs() {
    let f = Fixture::new().await;
    f.require("password_and_code").await;
    let (session, seed, recovery) = f.enrol(&f.login(PASSWORD).await).await;
    assert_eq!(body_json(f.account(&session).await).await["reauthenticated"], false);
    f.at(START + 30);
    for operation in ["totp/start", "totp/disable", "reauthenticate"] {
        let response = f
            .post(
                &format!("{ACCOUNT}/{operation}"),
                &session,
                json!({"password": PASSWORD}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let payload = json!({"password": PASSWORD, "totp": totp(&seed, f.clock())});
    let reauth = format!("{ACCOUNT}/reauthenticate");
    let wrong = json!({"password": "incorrect", "totp": payload["totp"]});
    assert_eq!(
        f.post(&reauth, &session, wrong).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let response = f.post(&reauth, &session, payload.clone()).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let fresh = Cookie::from_response(response.headers(), SESSION_COOKIE);
    assert_eq!(f.account(&session).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], true);
    assert_eq!(
        f.post(&reauth, &fresh, payload).await.status(),
        StatusCode::UNAUTHORIZED
    );
    f.at(START + 331);
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], false);

    let response = f
        .post(
            &format!("{ACCOUNT}/totp/disable"),
            &fresh,
            json!({"password": PASSWORD, "recovery_code": recovery[0].expose()}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let rotated = Cookie::from_response(response.headers(), SESSION_COOKIE);
    assert_eq!(f.account(&fresh).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(f.account(&rotated).await).await["two_factor_enabled"], false);
}

#[tokio::test]
async fn the_password_alone_confirms_by_default_but_never_changes_the_factor() {
    let f = Fixture::new().await;
    let (session, _, _) = f.enrol(&f.login(PASSWORD).await).await;
    for operation in ["totp/start", "totp/disable"] {
        let response = f
            .post(
                &format!("{ACCOUNT}/{operation}"),
                &session,
                json!({"password": PASSWORD}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{operation}");
    }
    let page = f.confirmation_page(&session).await;
    assert!(
        page.contains("name=\"password\"") && !page.contains("name=\"totp\""),
        "{page}"
    );
    let response = f
        .post(
            &format!("{ACCOUNT}/reauthenticate"),
            &session,
            json!({"password": PASSWORD}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let fresh = Cookie::from_response(response.headers(), SESSION_COOKIE);
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], true);
}

#[tokio::test]
async fn the_platform_setting_decides_what_a_confirmation_takes() {
    let f = Fixture::new().await;
    let (session, seed, _) = f.enrol(&f.login(PASSWORD).await).await;
    let reauth = format!("{ACCOUNT}/reauthenticate");

    f.require("code").await;
    let page = f.confirmation_page(&session).await;
    assert!(
        page.contains("name=\"totp\"") && !page.contains("name=\"password\""),
        "{page}"
    );
    assert_eq!(
        f.post(&reauth, &session, json!({"password": PASSWORD})).await.status(),
        StatusCode::UNAUTHORIZED
    );
    f.at(START + 30);
    let response = f.post(&reauth, &session, json!({"totp": totp(&seed, f.clock())})).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let fresh = Cookie::from_response(response.headers(), SESSION_COOKIE);
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], true);

    f.at(START + 600);
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], false);
    f.require("none").await;
    assert_eq!(body_json(f.account(&fresh).await).await["reauthenticated"], true);
    let page = f.confirmation_page(&fresh).await;
    assert!(!page.contains("action=\"/app/account/reauthenticate\""), "{page}");
}

#[tokio::test]
async fn a_required_code_sends_an_account_without_a_factor_to_enrol_one() {
    let f = Fixture::new().await;
    let session = f.login(PASSWORD).await;
    for mode in ["code", "password_and_code"] {
        f.require(mode).await;
        let page = f.confirmation_page(&session).await;
        assert!(
            !page.contains("action=\"/app/account/reauthenticate\""),
            "{mode}: {page}"
        );
        assert!(page.contains("href=\"/app/account\""), "{mode}: {page}");
        assert_eq!(
            f.post(
                &format!("{ACCOUNT}/reauthenticate"),
                &session,
                json!({"password": PASSWORD}),
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED,
            "{mode}"
        );
    }
}

#[tokio::test]
async fn reauthentication_returns_only_to_a_safe_admin_path() {
    let f = Fixture::new().await;
    let (mut session, seed, _) = f.enrol(&f.login(PASSWORD).await).await;
    let page = |cookie: &Cookie, query: &str| {
        request("GET", &format!("/app/account/reauthenticate?return_to={query}"))
            .header(header::COOKIE, cookie.header())
            .body(Body::empty())
            .unwrap()
    };
    let html = |response: Response| async {
        String::from_utf8(to_bytes(response.into_body(), 256 * 1024).await.unwrap().to_vec()).unwrap()
    };
    let tokens = "/app/o/default/tokens";
    let shown = html(f.send(page(&session, tokens)).await).await;
    assert!(
        shown.contains("action=\"/app/account/reauthenticate?return_to=/app/o/default/tokens\""),
        "{shown}"
    );
    let settings = html(f.send(page(&session, "/platform/settings")).await).await;
    assert!(
        settings.contains("action=\"/app/account/reauthenticate?return_to=/platform/settings\""),
        "{settings}"
    );
    for unsafe_path in [
        "https://example.net/",
        "//example.net/app/",
        "/app/../sign-out",
        "/app/o/x?y=1",
        "/elsewhere",
    ] {
        let encoded = serde_urlencoded::to_string([("return_to", unsafe_path)]).unwrap();
        let shown = html(f.send(page(&session, &encoded["return_to=".len()..])).await).await;
        assert!(
            shown.contains("action=\"/app/account/reauthenticate\""),
            "{unsafe_path}"
        );
    }

    let other = request("GET", "/app/account?return_to=/app/o/default/tokens")
        .header(header::COOKIE, session.header())
        .body(Body::empty())
        .unwrap();
    assert_eq!(f.send(other).await.status(), StatusCode::BAD_REQUEST);

    for (step, query, expected) in [
        (30, tokens, tokens),
        (60, "https%3A%2F%2Fexample.net%2F", "/app/account"),
    ] {
        f.at(START + step);
        let values = [
            ("password", PASSWORD.to_owned()),
            ("totp", totp(&seed, f.clock())),
            ("csrf_token", session.csrf().expose().to_owned()),
        ];
        let response = f
            .send(
                request("POST", &format!("/app/account/reauthenticate?return_to={query}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::COOKIE, session.header())
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(serde_urlencoded::to_string(values).unwrap()))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], expected);
        session = Cookie::from_response(response.headers(), SESSION_COOKIE);
    }
}

#[tokio::test]
async fn browser_forms_use_locale_origin_and_cookie_bound_csrf() {
    let f = Fixture::new().await;
    let page = f
        .send(
            request("GET", "/app/sign-in")
                .header(header::ACCEPT_LANGUAGE, "de,fr-FR;q=0.9,en;q=0.8")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
    assert!(page.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(page.headers()[header::REFERRER_POLICY], "same-origin");
    let pre = Cookie::from_response(page.headers(), PRE_SESSION_COOKIE);
    let html = String::from_utf8(to_bytes(page.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(html.contains("lang=\"fr\"") && html.contains("Se connecter"));
    assert!(html.contains(&format!("name=\"csrf_token\" value=\"{}\"", pre.csrf().expose())));

    let form = |path: &str, cookie: &Cookie, origin: &str, values: &[(&str, &str)]| {
        request("POST", path)
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, cookie.header())
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(serde_urlencoded::to_string(values).unwrap()))
            .unwrap()
    };
    let other = f.pre().await;
    for (origin, cookie) in [("https://example.net", &pre), (ORIGIN, &other)] {
        let rejected = f
            .send(form(
                "/app/sign-in",
                cookie,
                origin,
                &[
                    ("email", EMAIL),
                    ("password", PASSWORD),
                    ("csrf_token", pre.csrf().expose()),
                ],
            ))
            .await;
        assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    }
    let response = f
        .send(form(
            "/app/sign-in",
            &pre,
            ORIGIN,
            &[
                ("email", EMAIL),
                ("password", PASSWORD),
                ("csrf_token", pre.csrf().expose()),
            ],
        ))
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let session = Cookie::from_response(response.headers(), SESSION_COOKIE);
    let response = f
        .send(form(
            "/app/account/preferences",
            &session,
            ORIGIN,
            &[
                ("locale", "fr"),
                ("time_zone", "Europe/Paris"),
                ("csrf_token", session.csrf().expose()),
            ],
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let locale = Cookie::from_response(response.headers(), "__Host-sp_locale");
    assert_eq!(locale.header(), "__Host-sp_locale=fr");
    let html = String::from_utf8(to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(html.contains("lang=\"fr\"") && html.contains("Préférences enregistrées."));
    let account = body_json(f.account(&session).await).await;
    assert_eq!(account["time_zone"], "Europe/Paris");
    for (path, cookie) in [
        ("/app/sign-in", locale.header()),
        ("/app/sign-in?lang=fr", String::new()),
    ] {
        let response = f
            .send(
                request("GET", path)
                    .header(header::ACCEPT_LANGUAGE, "en")
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = String::from_utf8(to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
        assert!(html.contains("lang=\"fr\"") && html.contains("Se connecter"));
    }
    let query = f
        .send(
            request("GET", "/app/sign-in?verification_code=fixture")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(query.status(), StatusCode::BAD_REQUEST);
    assert!(!body_json(query).await.to_string().contains("fixture"));
}

#[tokio::test]
async fn invitation_adapter_accepts_in_the_account_transaction() {
    let f = Fixture::new().await;
    let (admin_code, invite_code) = ("fixture-admin-invitation", "fixture-new-invitation");
    f.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO organization (slug, name, created_at) VALUES ('other', 'Other', ?1)",
                [START],
            )?;
            let org = tx.last_insert_rowid();
            for (email, code) in [(EMAIL, admin_code), ("guest@example.com", invite_code)] {
                tx.execute(
                    "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
                 VALUES (?1, ?2, 'viewer', ?3, ?4, ?5)",
                    params![org, email, credential_digest(code), START, START + 7 * 86400],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let pre = f.pre().await;
    let path = format!("{AUTH}invitations/accept");
    let invalid = f
        .post(
            &path,
            &pre,
            json!({"email": "guest@example.com", "password": PASSWORD, "code": admin_code}),
        )
        .await;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    let short = f
        .web_form(
            "/app/invitations/accept",
            &pre,
            &[
                ("email", "guest@example.com"),
                ("password", SHORT_PASSWORD),
                ("code", invite_code),
            ],
        )
        .await;
    assert_eq!(short.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let accepted = f
        .web_form(
            "/app/invitations/accept",
            &pre,
            &[
                ("email", "guest@example.com"),
                ("password", NEW_PASSWORD),
                ("code", invite_code),
            ],
        )
        .await;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
    assert!(cookie_value(accepted.headers(), SESSION_COOKIE).is_none());
    let guest = f.sign_in(&f.pre().await, "guest@example.com", NEW_PASSWORD).await;
    assert_eq!(guest.status(), StatusCode::OK);
    let guest = Cookie::from_response(guest.headers(), SESSION_COOKIE);
    let accept = format!("{ACCOUNT}/invitations/accept");
    let invitation = json!({"email": EMAIL, "code": admin_code});
    assert_eq!(
        f.post(&accept, &guest, invitation.clone()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let admin = f.login(PASSWORD).await;
    assert_eq!(
        f.post(&accept, &admin, invitation.clone()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let admin = f.verify_email(&admin).await;
    let accepted = f.post(&accept, &admin, invitation.clone()).await;
    assert_eq!(accepted.status(), StatusCode::NO_CONTENT);
    let rotated = Cookie::from_response(accepted.headers(), SESSION_COOKIE);
    assert_eq!(f.account(&admin).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.post(&accept, &rotated, invitation).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let memberships = f
        .store
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM membership m
             JOIN organization o ON o.id = m.org_id JOIN account a ON a.id = m.account_id
             WHERE o.slug = 'other' AND a.email_verified_at IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(memberships, 2);
}
