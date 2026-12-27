//! Open sign-up. It is closed until a platform administrator opens it. An address is proved before
//! anything is stored: the emailed code carries its own expiry, sealed for that address.

use super::{
    normalize_email, password, rate, repository, valid_email, Decision, Denied, Digest, Identity,
};
use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{Context, Result};
use crate::http::admin::access::create_for_sign_up;
use crate::http::admin::contract::{AccountMail, MailKind, MailQueue};
use crate::http::admin::Locale;
use crate::store::quotas::Quota;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::Arc;

const SETTING: &str = "sign_up";
const LIFETIME: i64 = 60 * 60;

/// Whether anyone may sign up, and what the organisations created that way may hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SignUp {
    pub open: bool,
    pub quota: Quota,
}

impl SignUp {
    pub fn load(conn: &Connection) -> Result<Self> {
        let stored = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [SETTING], |row| row.get::<_, String>(0))
            .optional()?;
        match stored {
            Some(value) => serde_json::from_str(&value).or_code("invalid stored sign-up settings"),
            None => Ok(Self::default()),
        }
    }

    pub fn save(self, tx: &Transaction<'_>) -> Result<()> {
        let value = serde_json::to_string(&self).or_code("cannot encode sign-up settings")?;
        tx.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [SETTING, &value],
        )?;
        Ok(())
    }
}

pub(super) struct NewSignUp {
    pub email: String,
    pub code: Secret,
    pub password: Secret,
    pub organisation: String,
    pub locale: Locale,
    pub pre: Digest,
    pub client: IpAddr,
}

impl Identity {
    /// A password account could not sign in where local accounts are turned off.
    pub(super) async fn sign_up_open(&self) -> Result<bool> {
        Ok(self.providers.local_enabled() && self.store.read(SignUp::load).await?.open)
    }

    /// Emails a code unless a limit is reached or the address has an account. The caller answers the
    /// same in every case.
    pub(super) async fn request_sign_up(
        &self,
        queue: Arc<dyn MailQueue>,
        pre: Digest,
        client: IpAddr,
        email: &str,
        locale: Locale,
        now: i64,
    ) -> Result<()> {
        let Some(email) = valid_email(email) else { return Ok(()) };
        let key = self.key.clone();
        let result = self.store.write(move |tx| {
            if !SignUp::load(tx)?.open
                || repository::pre_session(tx, pre, now)?.is_none()
                || !rate::admit_sign_up_code(tx, client, &email, now)?
                || repository::account(tx, repository::AccountBy::Email(&email))?.is_some()
            {
                return Ok(());
            }
            let expires_at = now + LIFETIME;
            queue.enqueue(tx, AccountMail {
                scope: None,
                account_id: None,
                kind: MailKind::VerifyEmail,
                recipient: &Secret::new(&*email),
                code: &issue(&key, &email, expires_at)?,
                locale,
                created_at: now,
                expires_at,
            })?;
            Ok(())
        }).await;
        // An unavailable mailer must not reveal that the address has no account.
        if result.is_err() {
            tracing::warn!(event = "sign_up_mail", outcome = "enqueue_failed");
        }
        Ok(())
    }

    /// Creates the account, its organisation and the quota of that organisation, or nothing.
    pub(super) async fn sign_up(&self, input: NewSignUp, now: i64) -> Result<Decision<()>> {
        let NewSignUp { email, code, password, organisation, locale, pre, client } = input;
        let email = normalize_email(&email);
        if !proves(&self.key, &email, &code, now) {
            return Ok(Err(Denied::Invalid));
        }
        let hash = password::hash(password).await?;
        self.store.write(move |tx| {
            let settings = SignUp::load(tx)?;
            if !settings.open {
                return Ok(Err(Denied::Invalid));
            }
            let Some(pre_id) = repository::pre_session(tx, pre, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            if let Some(wait) = rate::admit_sign_up(tx, client, now)? {
                return Ok(Err(Denied::Delayed(wait)));
            }
            let Some(account) = repository::create_account(tx, &email, &hash, locale, now, false)? else {
                return Ok(Err(Denied::Invalid));
            };
            let scope = create_for_sign_up(tx, account, organisation, now)?;
            settings.quota.save(tx, scope)?;
            repository::delete_pre_session(tx, pre_id)?;
            Ok(Ok(()))
        }).await
    }
}

fn binding(email: &str) -> String {
    format!("sign-up:v1:{email}")
}

fn issue(key: &Key, email: &str, expires_at: i64) -> Result<Secret> {
    let sealed = seal_with_aad(key, &expires_at.to_string(), binding(email).as_bytes())?;
    Ok(Secret::new(URL_SAFE_NO_PAD.encode(sealed)))
}

/// Whether the code was sent to this address and is still valid.
fn proves(key: &Key, email: &str, code: &Secret, now: i64) -> bool {
    URL_SAFE_NO_PAD
        .decode(code.expose().trim())
        .ok()
        .and_then(|sealed| open_with_aad(key, &sealed, binding(email).as_bytes()).ok())
        .and_then(|expires_at| expires_at.expose().parse::<i64>().ok())
        .is_some_and(|expires_at| now < expires_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::admin::{self, csrf_token, AdminState, PRE_SESSION_COOKIE};
    use crate::store::{OrgScope, Store};
    use axum::body::{to_bytes, Body};
    use axum::extract::ConnectInfo;
    use axum::http::{header, Request, StatusCode};
    use axum::response::Response;
    use axum::{Extension, Router};
    use std::net::SocketAddr;
    use std::sync::Mutex;
    use tower::ServiceExt;

    const NOW: i64 = 1_800_000_000;
    const ORIGIN: &str = "https://example.test";
    const EMAIL: &str = "new@example.test";
    const PASSWORD: &str = "fixture password one";
    const QUOTA: Quota = Quota {
        max_monitors: Some(5),
        max_pages: Some(1),
        max_collectors: Some(0),
        min_interval_s: Some(300),
        max_emails_per_day: Some(20),
    };

    /// The messages sent, as (address, code).
    #[derive(Default)]
    struct Outbox(Mutex<Vec<(String, String)>>);

    impl MailQueue for Outbox {
        fn enqueue(&self, _: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64> {
            assert!(mail.kind == MailKind::VerifyEmail && mail.account_id.is_none());
            let message = (mail.recipient.expose().to_owned(), mail.code.expose().to_owned());
            self.0.lock().unwrap().push(message);
            Ok(1)
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        store: Store,
        outbox: Arc<Outbox>,
        app: Router,
    }

    impl Fixture {
        async fn new(open: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(&dir.path().join("data")).await.unwrap();
            store.write(move |tx| SignUp { open, quota: QUOTA }.save(tx)).await.unwrap();
            let key = Key::from_bytes(&[3; 32]);
            let identity = Arc::new(Identity::new(store.clone(), key.clone(), Vec::new()));
            let outbox = Arc::new(Outbox::default());
            let mut state = AdminState::new(store.clone())
                .with_security(key, ORIGIN.parse().unwrap())
                .with_clock(|| NOW);
            state.identity = identity.clone();
            state.mail_queue = outbox.clone();
            state.smtp_configured = true;
            let app = admin::router(state).layer(Extension(identity));
            Self { _dir: dir, store, outbox, app }
        }

        async fn send(&self, request: axum::http::request::Builder, body: String) -> Response {
            let peer: SocketAddr = "203.0.113.8:443".parse().unwrap();
            self.app.clone().oneshot(request.extension(ConnectInfo(peer)).body(Body::from(body)).unwrap()).await.unwrap()
        }

        async fn get(&self, path: &str) -> Response {
            self.send(Request::get(path), String::new()).await
        }

        /// Opens a page as a new browser and gives its pre-session.
        async fn browser(&self, path: &str) -> String {
            let response = self.get(path).await;
            assert_eq!(response.status(), StatusCode::OK);
            let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
            let cookie = cookie.strip_prefix(PRE_SESSION_COOKIE).unwrap().strip_prefix('=').unwrap();
            cookie.split(';').next().unwrap().to_owned()
        }

        async fn post(&self, cookie: &str, path: &str, fields: &[(&str, &str)]) -> Response {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(fields)
                .append_pair("csrf_token", csrf_token(cookie).expose())
                .finish();
            let request = Request::post(path)
                .header(header::COOKIE, format!("{PRE_SESSION_COOKIE}={cookie}"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            self.send(request, body).await
        }

        /// The answer as shown, without the token of the browser.
        async fn ask(&self, email: &str) -> String {
            let cookie = self.browser("/app/sign-up").await;
            let response = self.post(&cookie, "/app/sign-up", &[("email", email)]).await;
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            text(response).await.replace(csrf_token(&cookie).expose(), "")
        }

        async fn confirm(&self, email: &str, code: &str, organisation: &str) -> StatusCode {
            let cookie = self.browser("/app/sign-up").await;
            let fields = [("email", email), ("code", code), ("password", PASSWORD), ("organisation", organisation)];
            self.post(&cookie, "/app/sign-up/confirm", &fields).await.status()
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.outbox.0.lock().unwrap().clone()
        }

        /// The organisations of an account, as (identifier, slug, role).
        async fn organisations(&self, email: &'static str) -> Vec<(i64, String, String)> {
            self.store.read(move |conn| {
                let mut query = conn.prepare(
                    "SELECT o.id, o.slug, m.role FROM account a
                     JOIN membership m ON m.account_id = a.id JOIN organization o ON o.id = m.org_id
                     WHERE a.email = ?1 AND a.email_verified_at IS NOT NULL
                       AND a.platform_admin = 0 AND a.can_create_organisations = 0",
                )?;
                let rows = query.query_map([email], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            }).await.unwrap()
        }
    }

    async fn text(response: Response) -> String {
        String::from_utf8(to_bytes(response.into_body(), 256 * 1024).await.unwrap().to_vec()).unwrap()
    }

    #[test]
    fn a_code_proves_one_address_until_it_expires() {
        let key = Key::from_bytes(&[7; 32]);
        let code = issue(&key, EMAIL, NOW + LIFETIME).unwrap();
        assert!(proves(&key, EMAIL, &code, NOW));
        assert!(proves(&key, EMAIL, &code, NOW + LIFETIME - 1));
        assert!(!proves(&key, EMAIL, &code, NOW + LIFETIME));
        assert!(!proves(&key, "other@example.test", &code, NOW));
        assert!(!proves(&Key::from_bytes(&[8; 32]), EMAIL, &code, NOW));
        assert!(!proves(&key, EMAIL, &Secret::new("not a code"), NOW));
    }

    #[tokio::test]
    async fn a_closed_sign_up_offers_nothing() {
        let f = Fixture::new(false).await;
        assert_eq!(f.get("/app/sign-up").await.status(), StatusCode::NOT_FOUND);
        assert!(!text(f.get("/app/sign-in").await).await.contains("/app/sign-up"));
        assert!(text(f.get("/api/v1/auth/pre-session").await).await.contains(r#""sign_up":false"#));
        let cookie = f.browser("/app/sign-in").await;
        for path in ["/app/sign-up", "/app/sign-up/confirm"] {
            let fields = [("email", EMAIL), ("code", "x"), ("password", PASSWORD), ("organisation", "Team")];
            assert_eq!(f.post(&cookie, path, &fields).await.status(), StatusCode::NOT_FOUND, "{path}");
        }
        assert!(f.sent().is_empty());
    }

    #[tokio::test]
    async fn an_open_sign_up_creates_an_owner_with_the_chosen_quota() {
        let f = Fixture::new(true).await;
        assert!(text(f.get("/app/sign-in").await).await.contains("/app/sign-up"));
        assert!(text(f.get("/api/v1/auth/pre-session").await).await.contains(r#""sign_up":true"#));
        let answer = f.ask(" New@Example.test ").await;
        assert_eq!(f.sent().len(), 1);
        let (address, code) = f.sent().remove(0);
        assert_eq!(address, EMAIL);

        assert_eq!(f.confirm("other@example.test", &code, "Team").await, StatusCode::UNAUTHORIZED);
        assert_eq!(f.confirm(EMAIL, &code, " ").await, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(f.organisations(EMAIL).await.is_empty());
        assert_eq!(f.confirm(EMAIL, &code, "Équipe Nord 2").await, StatusCode::SEE_OTHER);
        let organisations = f.organisations(EMAIL).await;
        let [(id, slug, role)] = organisations.as_slice() else {
            panic!("expected one organisation, got {organisations:?}");
        };
        assert_eq!((slug.as_str(), role.as_str()), ("quipe-nord-2", "owner"));
        let scope = OrgScope { org_id: *id };
        assert_eq!(f.store.read(move |conn| Quota::load(conn, scope)).await.unwrap(), QUOTA);

        // The same code cannot make a second account, and the answer does not tell that one exists.
        assert_eq!(f.confirm(EMAIL, &code, "Again").await, StatusCode::UNAUTHORIZED);
        f.store.write(|tx| {
            tx.execute("DELETE FROM login_throttle", [])?;
            Ok(())
        }).await.unwrap();
        assert_eq!(f.ask(EMAIL).await, answer);
        assert_eq!(f.sent().len(), 1);

        let cookie = f.browser("/app/sign-in").await;
        let signed_in = f.post(&cookie, "/app/sign-in", &[("email", EMAIL), ("password", PASSWORD)]).await;
        assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn a_taken_name_gets_another_address() {
        let f = Fixture::new(true).await;
        for email in [EMAIL, "second@example.test"] {
            f.ask(email).await;
            let (_, code) = f.sent().pop().unwrap();
            assert_eq!(f.confirm(email, &code, "Default").await, StatusCode::SEE_OTHER);
        }
        let first = f.organisations(EMAIL).await.remove(0).1;
        let second = f.organisations("second@example.test").await.remove(0).1;
        assert!(first.starts_with("default-") && second.starts_with("default-"));
        assert_ne!(first, second);
    }

    #[tokio::test]
    async fn one_network_receives_a_limited_number_of_codes() {
        let f = Fixture::new(true).await;
        f.ask(EMAIL).await;
        f.ask(EMAIL).await;
        assert_eq!(f.sent().len(), 1, "one code a minute for an address");
        for index in 0..5 {
            f.ask(&format!("person{index}@example.test")).await;
        }
        assert_eq!(f.sent().len(), 4, "five requests an hour for a network");
    }
}
