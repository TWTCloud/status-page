//! The administration with identity providers, driven as a browser would: cookies kept between
//! requests, forms posted with their CSRF token, redirections read rather than followed.

#![allow(dead_code)]

use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::{Extension, Router};
use one_auth::AuthSettings;
use rusqlite::params;
use status_page::crypto::{Key, Secret};
use status_page::http::admin::identity::{Identity, InvitationAcceptance, InvitationClaim, Providers};
use status_page::http::admin::{self, credential_digest, csrf_token, AdminState, PRE_SESSION_COOKIE, SESSION_COOKIE};
use status_page::store::Store;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

pub const START: i64 = 1_800_000_000;
/// The administration's public URL, where providers send the browser back.
pub const ORIGIN: &str = "https://example.com";
pub const ADMIN: &str = "admin@example.com";
pub const PASSWORD: &str = "fixture password one";
pub const INVITATION: &str = "fixture-invitation";
pub const PENDING_COOKIE: &str = "__Host-sp_oidc";
pub const OUTSIDE: &str = "203.0.113.8:443";

struct FixtureInvitations;

impl InvitationAcceptance for FixtureInvitations {
    fn accept(&self, tx: &rusqlite::Transaction<'_>, claim: InvitationClaim<'_>) -> status_page::error::Result<bool> {
        let member = tx
            .query_row(
                "UPDATE invitation SET accepted_at = ?3
                 WHERE email = ?1 AND code_hash = ?2 AND expires_at > ?3 AND accepted_at IS NULL AND revoked_at IS NULL
                 RETURNING org_id, role",
                params![claim.verified_email.expose(), claim.code_digest, claim.now],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .ok();
        let Some((org, role)) = member else { return Ok(false) };
        tx.execute(
            "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![org, claim.account_id, role, claim.now],
        )?;
        Ok(true)
    }
}

/// The cookies a browser holds, by name.
#[derive(Default, Clone)]
pub struct Browser(pub HashMap<&'static str, String>);

impl Browser {
    fn keep(&mut self, response: &Response) {
        for name in [SESSION_COOKIE, PRE_SESSION_COOKIE, PENDING_COOKIE] {
            if let Some(value) = cookie_value(response.headers(), name) {
                if value.is_empty() {
                    self.0.remove(name);
                } else {
                    self.0.insert(name, value.to_owned());
                }
            }
        }
    }

    fn header(&self) -> String {
        self.0
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn csrf(&self, name: &str) -> String {
        csrf_token(&self.0[name]).expose().to_owned()
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

pub struct Fixture {
    _dir: TempDir,
    pub store: Store,
    app: Router,
}

impl Fixture {
    pub async fn new(settings: AuthSettings) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[3; 32]);
        let identity = Arc::new(
            Identity::new(store.clone(), key.clone(), Vec::new())
                .with_invitations(Arc::new(FixtureInvitations))
                .with_providers(Providers::new(&settings).unwrap()),
        );
        identity
            .bootstrap_admin(ADMIN, Secret::new(PASSWORD), START)
            .await
            .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key, ORIGIN.parse().unwrap())
            .with_clock(|| START + 60);
        state.identity = identity.clone();
        let app = admin::router(state).layer(Extension(identity));
        Self { _dir: dir, store, app }
    }

    /// Invites `email` to the default organisation with the code `INVITATION`.
    pub async fn invite(&self, email: &str) {
        let email = email.to_owned();
        self.store
            .write(move |tx| {
                let org: i64 = tx.query_row("SELECT id FROM organization WHERE slug = 'default'", [], |row| {
                    row.get(0)
                })?;
                tx.execute(
                    "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
                     VALUES (?1, ?2, 'viewer', ?3, ?4, ?5)",
                    params![org, email, credential_digest(INVITATION), START, START + 7 * 86400],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    pub async fn send(&self, browser: &mut Browser, request: axum::http::request::Builder, body: Body) -> Response {
        let request = request.header(header::COOKIE, browser.header()).body(body).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        browser.keep(&response);
        response
    }

    pub async fn get(&self, browser: &mut Browser, path: &str) -> Response {
        self.send(browser, request("GET", path, OUTSIDE), Body::empty()).await
    }

    /// A form posted from the administration, with the CSRF token of the cookie `cookie`.
    pub async fn form(&self, browser: &mut Browser, path: &str, cookie: &str, fields: &[(&str, &str)]) -> Response {
        self.form_from(browser, request("POST", path, OUTSIDE), cookie, fields)
            .await
    }

    /// A form posted with `request`, which may carry headers and another peer address.
    pub async fn form_from(
        &self,
        browser: &mut Browser,
        request: axum::http::request::Builder,
        cookie: &str,
        fields: &[(&str, &str)],
    ) -> Response {
        let mut body = url::form_urlencoded::Serializer::new(String::new());
        body.append_pair("csrf_token", &browser.csrf(cookie));
        for (name, value) in fields {
            body.append_pair(name, value);
        }
        let request = request
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        self.send(browser, request, Body::from(body.finish())).await
    }

    pub async fn pre_session(&self, browser: &mut Browser) {
        let response = self.get(browser, "/app/sign-in").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(browser.has(PRE_SESSION_COOKIE));
    }

    /// The bootstrap administrator, signed in with a password.
    pub async fn password_session(&self) -> Browser {
        let mut browser = Browser::default();
        self.pre_session(&mut browser).await;
        let fields = [("email", ADMIN), ("password", PASSWORD)];
        let response = self
            .form(&mut browser, "/app/sign-in", PRE_SESSION_COOKIE, &fields)
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(browser.has(SESSION_COOKIE));
        browser
    }

    /// Starts a sign-in with the provider's link and gives the authorization URL.
    pub async fn start(&self, browser: &mut Browser, provider: &str) -> String {
        let response = self.get(browser, &format!("/app/sign-in/oidc/{provider}")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(browser.has(PENDING_COOKIE));
        location(&response)
    }

    /// Accepts the invitation of `email` through the provider and gives the authorization URL.
    pub async fn accept_invitation(&self, browser: &mut Browser, provider: &str, email: &str) -> String {
        self.pre_session(browser).await;
        let fields = [("email", email), ("code", INVITATION)];
        let path = format!("/app/invitations/accept/oidc/{provider}");
        let response = self.form(browser, &path, PRE_SESSION_COOKIE, &fields).await;
        continue_url(response).await
    }

    /// The linked identities, as (account email, provider, subject).
    pub async fn identities(&self) -> Vec<(String, String, String)> {
        self.store
            .read(|db| {
                let mut query = db.prepare(
                    "SELECT account.email, account_identity.provider, account_identity.subject
                     FROM account_identity JOIN account ON account.id = account_identity.account_id ORDER BY 1, 2",
                )?;
                let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    /// The identity events of the audit, as (action, provider).
    pub async fn audit(&self) -> Vec<(String, Option<String>)> {
        self.store
            .read(|db| {
                let mut query =
                    db.prepare("SELECT action, provider FROM audit_event WHERE resource = 'identity' ORDER BY id")?;
                let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }
}

pub fn request(method: &str, path: &str, peer: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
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
        (key == name).then_some(value)
    })
}

pub fn location(response: &Response) -> String {
    response.headers()[header::LOCATION].to_str().unwrap().to_owned()
}

pub async fn text(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 256 * 1024).await.unwrap().to_vec()).unwrap()
}

/// The provider link of the page that continues a round trip started by a form.
pub async fn continue_url(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(cookie_value(response.headers(), PENDING_COOKIE).is_some_and(|value| !value.is_empty()));
    let page = text(response).await;
    let start = page
        .find("class=\"btn primary\" href=\"")
        .expect("a link to the provider")
        + 26;
    let end = start + page[start..].find('"').unwrap();
    page[start..end].replace("&amp;", "&").replace("&#38;", "&")
}

/// The path and query of a redirection to the administration's callback.
pub fn callback_path(location: &str) -> String {
    let url = url::Url::parse(location).unwrap();
    assert_eq!(url.origin().ascii_serialization(), ORIGIN, "{location}");
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}
