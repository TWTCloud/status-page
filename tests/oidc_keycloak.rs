//! Sign-in against a real Keycloak, which `tests/fixtures/identity/keycloak/ci.sh` starts with a
//! generated client secret and password before running these ignored tests.

mod identity_fixture;

use axum::http::StatusCode;
use identity_fixture::*;
use one_auth::AuthSettings;
use reqwest::header::{CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};
use reqwest::redirect::Policy;
use status_page::http::admin::SESSION_COOKIE;
use std::collections::HashMap;
use std::sync::Arc;

const INVITEE: (&str, &str) = ("invitee", "invitee@example.test");
const STRANGER: &str = "stranger";

struct Keycloak {
    issuer: String,
    client_secret: String,
    password: String,
}

impl Keycloak {
    fn from_env() -> Self {
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is set by ci.sh"));
        Self {
            issuer: var("KEYCLOAK_ISSUER"),
            client_secret: var("KEYCLOAK_CLIENT_SECRET"),
            password: var("KEYCLOAK_USER_PASSWORD"),
        }
    }

    /// The settings as the README gives them, through `AUTH_*` variables.
    fn settings(&self) -> AuthSettings {
        let variables = HashMap::from([
            ("AUTH_OIDC_PROVIDERS", "keycloak"),
            ("AUTH_OIDC_KEYCLOAK_ISSUER", self.issuer.as_str()),
            ("AUTH_OIDC_KEYCLOAK_CLIENT_ID", "status-page"),
            ("AUTH_OIDC_KEYCLOAK_CLIENT_SECRET", self.client_secret.as_str()),
            ("AUTH_OIDC_KEYCLOAK_LABEL", "Keycloak"),
        ]);
        AuthSettings::from_vars(|name| variables.get(name).map(|value| (*value).to_owned())).unwrap()
    }
}

/// The person's browser on Keycloak's side: it keeps Keycloak's cookies, and stops at the
/// redirection to the administration, whose callback the test then opens in the fixture.
struct KeycloakBrowser {
    client: reqwest::Client,
    cookies: HashMap<String, String>,
}

impl KeycloakBrowser {
    fn new() -> Self {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        Self {
            client,
            cookies: HashMap::new(),
        }
    }

    async fn send(&mut self, request: reqwest::RequestBuilder) -> reqwest::Response {
        let cookies = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>();
        let response = request.header(COOKIE, cookies.join("; ")).send().await.unwrap();
        for value in response.headers().get_all(SET_COOKIE) {
            let pair = value.to_str().unwrap().split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            if value.is_empty() {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        response
    }

    /// Signs in on Keycloak's form and gives the callback, as a path and query.
    async fn sign_in(&mut self, authorization_url: &str, username: &str, password: &str) -> String {
        let page = self.send(self.client.get(authorization_url)).await;
        assert_eq!(page.status(), 200, "Keycloak shows its sign-in form");
        let html = page.text().await.unwrap();
        let action = html
            .split("action=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .find(|action| action.contains("/login-actions/authenticate"))
            .expect("Keycloak's sign-in form")
            .replace("&amp;", "&");
        let form = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([("username", username), ("password", password), ("credentialId", "")])
            .finish();
        let request = self
            .client
            .post(action)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form);
        let response = self.send(request).await;
        callback(&response)
    }

    /// Opens the authorization URL with Keycloak's session still open: it comes straight back.
    async fn single_sign_on(&mut self, authorization_url: &str) -> String {
        let response = self.send(self.client.get(authorization_url)).await;
        callback(&response)
    }
}

fn callback(response: &reqwest::Response) -> String {
    assert_eq!(
        response.status(),
        302,
        "Keycloak sends the browser back to the administration"
    );
    callback_path(response.headers()[LOCATION].to_str().unwrap())
}

#[tokio::test]
#[ignore = "needs the Keycloak of tests/fixtures/identity/keycloak/ci.sh"]
async fn invited_person_signs_in_reauthenticates_and_signs_out() {
    let keycloak = Keycloak::from_env();
    let f = Fixture::new(keycloak.settings()).await;
    f.invite(INVITEE.1).await;
    let mut person = KeycloakBrowser::new();

    let mut browser = Browser::default();
    let authorization = f.accept_invitation(&mut browser, "keycloak", INVITEE.1).await;
    let callback = person.sign_in(&authorization, INVITEE.0, &keycloak.password).await;
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(location(&response), "/app/organisations");
    let linked = f.identities().await;
    assert_eq!(linked.len(), 1);
    assert_eq!((linked[0].0.as_str(), linked[0].1.as_str()), (INVITEE.1, "keycloak"));

    let session = browser.0[SESSION_COOKIE].clone();
    let response = f
        .form(
            &mut browser,
            "/app/account/reauthenticate/oidc/keycloak",
            SESSION_COOKIE,
            &[],
        )
        .await;
    let authorization = continue_url(response).await;
    // `prompt=login`: Keycloak asks for the password again despite its open session.
    let callback = person.sign_in(&authorization, INVITEE.0, &keycloak.password).await;
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "{}", text(response).await);
    assert_eq!(location(&response), "/app/account");
    assert_ne!(browser.0[SESSION_COOKIE], session);

    let signed_out = f.form(&mut browser, "/app/sign-out", SESSION_COOKIE, &[]).await;
    assert_eq!(signed_out.status(), StatusCode::SEE_OTHER);
    assert!(!browser.has(SESSION_COOKIE));

    // Signing out closes the administration only: Keycloak's session stays open.
    let mut again = Browser::default();
    let authorization = f.start(&mut again, "keycloak").await;
    let callback = person.single_sign_on(&authorization).await;
    let response = f.get(&mut again, &callback).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(again.has(SESSION_COOKIE));
    assert_eq!(
        f.audit()
            .await
            .iter()
            .map(|(action, _)| action.as_str())
            .collect::<Vec<_>>(),
        ["linked", "signed_in", "signed_in"]
    );
}

#[tokio::test]
#[ignore = "needs the Keycloak of tests/fixtures/identity/keycloak/ci.sh"]
async fn person_neither_linked_nor_invited_is_refused() {
    let keycloak = Keycloak::from_env();
    let f = Fixture::new(keycloak.settings()).await;
    let mut browser = Browser::default();
    let authorization = f.start(&mut browser, "keycloak").await;
    let callback = KeycloakBrowser::new()
        .sign_in(&authorization, STRANGER, &keycloak.password)
        .await;
    let response = f.get(&mut browser, &callback).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!browser.has(SESSION_COOKIE));
    assert!(f.identities().await.is_empty());
}
