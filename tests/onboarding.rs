use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::{Extension, Router};
use status_page::crypto::{Key, Secret};
use status_page::http::admin::identity::Identity;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{PRE_SESSION_COOKIE, SESSION_COOKIE};
use status_page::http::setup::session::SetupTls;
use status_page::http::setup::{CollectorSetupError, Wizard};
use status_page::platform_control::PlatformControl;
use status_page::platform_settings::{setup_available, PlatformSettings};
use status_page::settings::SettingsSource;
use status_page::store::Store;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const START: i64 = 1_800_000_000;
const LOCAL: &str = "https://127.0.0.1:8787";
const PUBLIC: &str = "https://status.example.com";
const EMAIL: &str = "admin@example.com";
const PASSWORD: &str = "example-1234";
const SETUP_COOKIE: &str = "__Host-sp_setup";

struct Fixture {
    directory: TempDir,
    store: Store,
    key: Key,
    source: SettingsSource,
    now: Arc<AtomicI64>,
    app: Router,
    plain: Router,
    writer: JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let store = Store::open(&data).await.unwrap();
        let key = Key::from_bytes(&[17; 32]);
        let source = SettingsSource::default();
        let (control, mut changes) = PlatformControl::new(source.clone(), store.clone(), key.clone());
        let writer_store = store.clone();
        let writer_key = key.clone();
        let writer = tokio::spawn(async move {
            while let Some(mut change) = changes.recv().await {
                let result = change.commit(&writer_store, &writer_key).await;
                let _ = change.reply.send(result);
            }
        });
        let now = Arc::new(AtomicI64::new(START));
        let clock = now.clone();
        let wizard = Wizard::with_clock(control, store.clone(), &data, move || clock.load(Ordering::SeqCst))
            .unwrap()
            .with_collector_setup(|address, code, _locale| {
                Box::pin(async move {
                    if address != PUBLIC {
                        return Err(CollectorSetupError::Address);
                    }
                    if code.expose() != "example-pairing-code" {
                        return Err(CollectorSetupError::Code);
                    }
                    Ok(())
                })
            });
        let plain = wizard.guide(
            Router::new()
                .fallback(|| async { "Public status" })
                .route("/app/sign-in", axum::routing::get(|| async { "Existing sign-in" }))
                .merge(wizard.routes()),
        );
        let app = plain.clone().layer(Extension(SetupTls));
        Self {
            directory,
            store,
            key,
            source,
            now,
            app,
            plain,
            writer,
        }
    }

    fn code_path(&self) -> PathBuf {
        self.directory.path().join("data/setup.code")
    }

    fn code(&self) -> Secret {
        Secret::new(std::fs::read_to_string(self.code_path()).unwrap().trim())
    }

    async fn open(&self) -> Browser {
        let response = get(&self.app, LOCAL, "/setup", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let browser = Browser::from_page(response, SETUP_COOKIE).await;
        assert!(browser.html.contains("data-setup-step=\"code\""));
        browser
    }

    async fn submit(&self, browser: &Browser, step: &str, values: &[(&str, &str)]) -> Response {
        self.submit_from(browser, step, values, LOCAL).await
    }

    async fn submit_from(&self, browser: &Browser, step: &str, values: &[(&str, &str)], origin: &str) -> Response {
        let mut fields = vec![("step", step)];
        fields.extend_from_slice(values);
        post(&self.app, LOCAL, origin, "/setup", browser, &fields).await
    }

    async fn advance(&self, browser: &Browser, step: &str, values: &[(&str, &str)], next: &str) -> String {
        redirect(self.submit(browser, step, values).await, "/setup");
        let response = get(&self.app, LOCAL, "/setup", Some(&browser.cookie)).await;
        let html = assert_status(response, StatusCode::OK).await;
        assert!(
            html.contains(&format!("data-setup-step=\"{next}\"")),
            "expected step {next}"
        );
        html
    }

    async fn review(&self, browser: &Browser) -> String {
        let code = self.code();
        self.advance(browser, "code", &[("code", code.expose()), ("lang", "fr")], "role")
            .await;
        self.advance(browser, "role", &[("role", "server")], "account").await;
        self.advance(
            browser,
            "account",
            &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "Europe/Paris")],
            "organisation",
        )
        .await;
        self.advance(
            browser,
            "organisation",
            &[("organisation", "Example organisation")],
            "review",
        )
        .await
    }

    async fn assert_not_configured(&self) {
        assert!(setup_available(&self.store).await.unwrap());
        assert_eq!(
            PlatformSettings::load(&self.store, &self.key).await.unwrap(),
            PlatformSettings::default()
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.writer.abort();
    }
}

struct Browser {
    cookie: String,
    csrf: String,
    html: String,
}

impl Browser {
    async fn from_page(response: Response, cookie_name: &str) -> Self {
        let cookie = cookie(&response, cookie_name);
        Self::with_html(cookie, body(response).await)
    }

    fn with_html(cookie: String, html: String) -> Self {
        let csrf = html
            .split_once("name=\"csrf_token\" value=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned();
        Self { cookie, csrf, html }
    }
}

fn cookie(response: &Response, name: &str) -> String {
    let line = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.split_once('=').is_some_and(|(key, _)| key == name))
        .unwrap_or_else(|| panic!("missing cookie {name}"));
    for attribute in ["; Path=/", "; Secure", "; HttpOnly"] {
        assert!(line.contains(attribute), "missing {name} attribute {attribute}");
    }
    assert!(!line.contains("; Domain="));
    if name == SETUP_COOKIE {
        assert!(line.contains("; SameSite=Strict"));
    }
    line.split(';').next().unwrap().to_owned()
}

fn request(method: Method, authority: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, authority.strip_prefix("https://").unwrap())
        .header(header::ACCEPT, "text/html")
        .header(header::ACCEPT_LANGUAGE, "en")
        .extension(ConnectInfo("192.0.2.10:40000".parse::<SocketAddr>().unwrap()))
}

async fn get(app: &Router, authority: &str, path: &str, cookie: Option<&str>) -> Response {
    let mut request = request(Method::GET, authority, path);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap()
}

async fn post(
    app: &Router,
    authority: &str,
    origin: &str,
    path: &str,
    browser: &Browser,
    values: &[(&str, &str)],
) -> Response {
    post_with_csrf(app, authority, origin, path, browser, values, Some(&browser.csrf)).await
}

async fn post_with_csrf(
    app: &Router,
    authority: &str,
    origin: &str,
    path: &str,
    browser: &Browser,
    values: &[(&str, &str)],
    csrf: Option<&str>,
) -> Response {
    let body = {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        if let Some(csrf) = csrf {
            form.append_pair("csrf_token", csrf);
        }
        form.extend_pairs(values.iter().copied());
        form.finish()
    };
    let request = request(Method::POST, authority, path)
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, &browser.cookie)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 512 * 1024).await.unwrap().to_vec()).unwrap()
}

async fn assert_status(response: Response, expected: StatusCode) -> String {
    let received = response.status();
    let html = body(response).await;
    assert_eq!(received, expected);
    html
}

fn redirect(response: Response, location: &str) {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], location);
}

#[tokio::test]
async fn completes_four_steps_and_signs_in_with_the_chosen_locale() {
    let fixture = Fixture::new().await;
    redirect(get(&fixture.app, LOCAL, "/", None).await, "/setup");
    redirect(get(&fixture.app, LOCAL, "/app/sign-in", None).await, "/setup");
    assert_eq!(
        get(&fixture.plain, LOCAL, "/setup", None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&fixture.plain, LOCAL, "/app/sign-in", None).await.status(),
        StatusCode::OK
    );
    let code = fixture.code();
    assert_eq!(
        std::fs::metadata(fixture.code_path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let browser = fixture.open().await;
    assert!(browser.html.contains("<html lang=\"en\">"));
    assert!(browser.html.contains("docker logs status-page"));
    assert!(!browser.html.contains(code.expose()));

    assert_eq!(browser.html.matches("class=\"setup-step-marker\"").count(), 4);
    assert!(browser.html.contains("Step 1 of 4"));

    fixture
        .advance(&browser, "code", &[("code", code.expose()), ("lang", "fr")], "role")
        .await;
    let account = fixture
        .advance(&browser, "role", &[("role", "server")], "account")
        .await;
    assert!(account.contains("<html lang=\"fr\">"));
    assert!(account.contains("Étape 2 sur 4"));
    assert_eq!(account.matches("class=\"setup-step-marker\"").count(), 4);
    assert!(account.contains("minlength=\"12\""));
    assert!(!fixture.code_path().exists());
    let rejected = fixture
        .submit(
            &browser,
            "account",
            &[
                ("email", EMAIL),
                ("password", "example-123"),
                ("time_zone", "Europe/Paris"),
            ],
        )
        .await;
    let rejected = assert_status(rejected, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(rejected.contains("aria-describedby=\"password-help password-error\" autofocus"));
    assert!(!rejected.contains("example-123"));
    assert!(rejected.contains("12 caractères"));
    let organisation = fixture
        .advance(
            &browser,
            "account",
            &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "Europe/Paris")],
            "organisation",
        )
        .await;
    assert!(organisation.contains("Étape 3 sur 4"));
    let review = fixture
        .advance(
            &browser,
            "organisation",
            &[("organisation", "Example organisation")],
            "review",
        )
        .await;
    assert!(review.contains("Étape 4 sur 4"));
    for value in [LOCAL, EMAIL, "Europe/Paris", "Example organisation", "Aucun"] {
        assert!(review.contains(value), "missing review value {value}");
    }
    for value in [
        code.expose(),
        PASSWORD,
        "Facultatif",
        "SMTP",
        "Telegram",
        "OpenID Connect",
    ] {
        assert!(!review.contains(value), "unexpected review value {value}");
    }
    fixture.assert_not_configured().await;

    let (a, b) = tokio::join!(
        fixture.submit(&browser, "review", &[]),
        fixture.submit(&browser, "review", &[]),
    );
    let (response, repeated) = if a.status() == StatusCode::OK { (a, b) } else { (b, a) };
    // A concurrent request may arrive before the first transaction or after setup closes.
    assert!(matches!(repeated.status(), StatusCode::GONE | StatusCode::SEE_OTHER));
    assert_eq!(cookie(&response, SETUP_COOKIE), "__Host-sp_setup=");
    let completed = assert_status(response, StatusCode::OK).await;
    assert!(completed.contains("data-setup-step=\"completed\""));
    assert!(completed.contains(&format!("{LOCAL}/app/sign-in?lang=fr")));
    assert!(!completed.contains("<form"));
    assert!(!setup_available(&fixture.store).await.unwrap());
    assert!(!fixture.code_path().exists());
    redirect(fixture.submit(&browser, "review", &[]).await, "/app/sign-in");

    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.revision, 1);
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{LOCAL}/"));
    assert_eq!(settings.trusted_proxies, Some(vec![]));
    assert!(settings.smtp.is_none());
    assert!(settings.oidc.is_none());
    assert!(settings.telegram_api.is_none());

    fixture
        .store
        .read(|conn| {
            let account: (String, String, String, bool, Option<i64>, String, String) = conn.query_row(
                "SELECT a.email, a.locale, a.time_zone, a.platform_admin, a.email_verified_at, o.name, m.role
             FROM account a JOIN membership m ON m.account_id = a.id JOIN organization o ON o.id = m.org_id",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )?;
            assert_eq!(
                account,
                (
                    EMAIL.into(),
                    "fr".into(),
                    "Europe/Paris".into(),
                    true,
                    None,
                    "Example organisation".into(),
                    "owner".into()
                )
            );
            let counts = conn.query_row(
                "SELECT (SELECT count(*) FROM account), (SELECT count(*) FROM monitor),
                        (SELECT count(*) FROM status_page), (SELECT count(*) FROM notification)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )?;
            assert_eq!(counts, (1, 0, 0, 0));
            Ok(())
        })
        .await
        .unwrap();

    let active = fixture.source.resolve(&settings).unwrap();
    let app = Runtime::new_with_auth(
        fixture.store.clone(),
        fixture.key.clone(),
        &active.settings,
        active.smtp,
        &active.auth,
    )
    .await
    .unwrap()
    .router();
    let response = get(&app, LOCAL, "/app/sign-in?lang=fr", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let pre = Browser::from_page(response, PRE_SESSION_COOKIE).await;
    assert!(pre.html.contains("<html lang=\"fr\">"));
    let response = post(
        &app,
        LOCAL,
        LOCAL,
        "/app/sign-in",
        &pre,
        &[("email", EMAIL), ("password", PASSWORD)],
    )
    .await;
    let session = cookie(&response, SESSION_COOKIE);
    redirect(response, "/app/organisations");
    let response = get(&app, LOCAL, "/app/organisations", Some(&session)).await;
    let administration = assert_status(response, StatusCode::OK).await;
    assert!(administration.contains("<html lang=\"fr\">"));
}

#[tokio::test]
async fn rejects_an_invalid_origin_code_and_second_browser() {
    let fixture = Fixture::new().await;
    let code = fixture.code();
    let first = fixture.open().await;
    let second = fixture.open().await;
    assert_ne!(first.cookie, second.cookie);
    let settings = [("code", code.expose()), ("lang", "en")];
    let wrong_origin = fixture.submit_from(&first, "code", &settings, PUBLIC).await;
    let wrong_origin = assert_status(wrong_origin, StatusCode::FORBIDDEN).await;
    assert!(wrong_origin.contains(&format!("href=\"{LOCAL}/setup\"")));
    let wrong_code = fixture
        .submit(&first, "code", &[("code", "example-wrong-code"), ("lang", "en")])
        .await;
    let message = assert_status(wrong_code, StatusCode::FORBIDDEN).await;
    assert!(message.contains("aria-invalid=\"true\" aria-describedby=\"code-error\" autofocus"));
    assert!(!message.contains("example-wrong-code"));
    fixture.advance(&first, "code", &settings, "role").await;
    let replay = fixture.submit(&second, "code", &settings).await;
    assert_recovery(&assert_status(replay, StatusCode::FORBIDDEN).await);
    let replay = get(&fixture.app, LOCAL, "/setup", Some(&second.cookie)).await;
    assert_recovery(&assert_status(replay, StatusCode::FORBIDDEN).await);
    fixture.assert_not_configured().await;
}

fn assert_recovery(html: &str) {
    assert!(html.contains("data-setup-step=\"restart\""));
    assert!(html.contains("Setup started in another browser"));
    assert!(html.contains("Return to that browser to continue"));
    assert!(html.contains("value=\"restart\">Start over here</button>"));
    assert!(!html.contains("name=\"code\""));
    assert!(!html.contains(EMAIL));
}

#[tokio::test]
async fn restarting_without_the_owner_cookie_rotates_the_code_and_clears_the_draft() {
    let fixture = Fixture::new().await;
    let first = fixture.open().await;
    let old_code = fixture.code();
    fixture.review(&first).await;

    let response = get(&fixture.app, LOCAL, "/setup", None).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let second = Browser::from_page(response, SETUP_COOKIE).await;
    assert_ne!(first.cookie, second.cookie);
    assert_recovery(&second.html);

    let restart = [("intent", "restart")];
    let bad_csrf = post_with_csrf(&fixture.app, LOCAL, LOCAL, "/setup", &second, &restart, None).await;
    assert_eq!(bad_csrf.status(), StatusCode::FORBIDDEN);
    let wrong_origin = post(&fixture.app, LOCAL, PUBLIC, "/setup", &second, &restart).await;
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);
    assert!(!fixture.code_path().exists());
    let owner = get(&fixture.app, LOCAL, "/setup", Some(&first.cookie)).await;
    assert!(assert_status(owner, StatusCode::OK)
        .await
        .contains("Example organisation"));

    let response = post(&fixture.app, LOCAL, LOCAL, "/setup", &second, &restart).await;
    let new_cookie = cookie(&response, SETUP_COOKIE);
    redirect(response, "/setup");
    assert_ne!(second.cookie, new_cookie);
    let code = fixture.code();
    assert!(code.expose() != old_code.expose());
    let second_page = get(&fixture.app, LOCAL, "/setup", Some(&new_cookie)).await;
    let restarted = Browser::with_html(new_cookie, assert_status(second_page, StatusCode::OK).await);
    assert_ne!(second.csrf, restarted.csrf);
    assert!(restarted.html.contains("data-setup-step=\"code\""));
    let old_browser = get(&fixture.app, LOCAL, "/setup", Some(&first.cookie)).await;
    assert_recovery(&assert_status(old_browser, StatusCode::FORBIDDEN).await);
    let old_action = fixture.submit(&first, "review", &[]).await;
    assert_recovery(&assert_status(old_action, StatusCode::FORBIDDEN).await);

    let rejected = fixture.submit(&restarted, "code", &[("code", old_code.expose())]).await;
    let rejected = assert_status(rejected, StatusCode::FORBIDDEN).await;
    assert!(rejected.contains("id=\"code-error\""));
    fixture
        .advance(&restarted, "code", &[("code", code.expose()), ("lang", "en")], "role")
        .await;
    let new_account = fixture
        .advance(&restarted, "role", &[("role", "server")], "account")
        .await;
    assert!(!new_account.contains(EMAIL));
    assert!(new_account.contains("id=\"password\" name=\"password\" required"));
    let new_organisation = fixture
        .advance(
            &restarted,
            "account",
            &[
                ("email", "new-admin@example.com"),
                ("password", PASSWORD),
                ("time_zone", "UTC"),
            ],
            "organisation",
        )
        .await;
    assert!(!new_organisation.contains("Example organisation"));
    fixture.assert_not_configured().await;
}

#[tokio::test]
async fn accepts_localhost_and_keeps_loopback_origins_separate() {
    const LOCALHOST: &str = "https://localhost:8787";

    let fixture = Fixture::new().await;
    let foreign_host = get(&fixture.app, PUBLIC, "/setup", None).await;
    assert!(foreign_host.headers().get(header::SET_COOKIE).is_none());
    let local_address = assert_status(foreign_host, StatusCode::FORBIDDEN).await;
    assert!(local_address.contains(&format!("href=\"{LOCAL}/setup\"")));

    redirect(get(&fixture.app, LOCALHOST, "/", None).await, "/setup");
    let response = get(&fixture.app, LOCALHOST, "/setup", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let browser = Browser::from_page(response, SETUP_COOKIE).await;
    let code = fixture.code();
    let values = [("code", code.expose()), ("lang", "en")];
    for (host, origin) in [(LOCALHOST, LOCAL), (LOCAL, LOCAL)] {
        let response = post(&fixture.app, host, origin, "/setup", &browser, &values).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    redirect(
        post(&fixture.app, LOCALHOST, LOCALHOST, "/setup", &browser, &values).await,
        "/setup",
    );
    let own_page = get(&fixture.app, LOCALHOST, "/setup", Some(&browser.cookie)).await;
    assert!(assert_status(own_page, StatusCode::OK)
        .await
        .contains("data-setup-step=\"role\""));
    let foreign_loopback = get(&fixture.app, LOCAL, "/setup", Some(&browser.cookie)).await;
    assert_recovery(&assert_status(foreign_loopback, StatusCode::FORBIDDEN).await);
}

#[tokio::test]
async fn expires_unused_codes_and_redeemed_sessions() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let code = fixture.code();
    fixture.now.fetch_add(30 * 60 + 1, Ordering::SeqCst);
    assert_eq!(
        fixture
            .submit(&browser, "code", &[("code", code.expose())])
            .await
            .status(),
        StatusCode::GONE
    );
    assert!(!fixture.code_path().exists());
    fixture.assert_not_configured().await;

    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let code = fixture.code();
    fixture
        .advance(&browser, "code", &[("code", code.expose())], "role")
        .await;
    fixture
        .advance(&browser, "role", &[("role", "server")], "account")
        .await;
    fixture.now.fetch_add(60 * 60 + 1, Ordering::SeqCst);
    assert_eq!(
        fixture
            .submit(
                &browser,
                "account",
                &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "UTC")]
            )
            .await
            .status(),
        StatusCode::GONE
    );
    fixture.assert_not_configured().await;
}

#[tokio::test]
async fn limits_attempts_across_browsers_and_reopens_after_the_window() {
    let fixture = Fixture::new().await;
    let first = fixture.open().await;
    let second = fixture.open().await;
    let code = fixture.code();
    for browser in [&first, &second, &first, &second, &first] {
        let response = fixture.submit(browser, "code", &[("code", "example-wrong-code")]).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let throttled = fixture.submit(&second, "code", &[("code", code.expose())]).await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let seconds = throttled.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!(seconds > 0);
    fixture.now.fetch_add(seconds, Ordering::SeqCst);
    fixture
        .advance(&second, "code", &[("code", code.expose())], "role")
        .await;
    fixture.assert_not_configured().await;
}

#[tokio::test]
async fn stops_setup_when_an_administrator_already_exists() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let code = fixture.code();
    let identity = Identity::new(fixture.store.clone(), fixture.key.clone(), Vec::new());
    let account = identity
        .bootstrap_admin("existing@example.com", Secret::new(PASSWORD), START)
        .await
        .unwrap();
    assert!(!setup_available(&fixture.store).await.unwrap());
    let response = get(&fixture.app, LOCAL, "/app/sign-in", None).await;
    assert_eq!(assert_status(response, StatusCode::OK).await, "Existing sign-in");
    redirect(
        fixture.submit(&browser, "code", &[("code", code.expose())]).await,
        "/app/sign-in",
    );
    assert!(!fixture.code_path().exists());
    fixture
        .store
        .read(move |conn| {
            let (id, email, count): (i64, String, i64) = conn.query_row(
                "SELECT id, email, (SELECT count(*) FROM account) FROM account",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!((id, email.as_str(), count), (account, "existing@example.com", 1));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap(),
        PlatformSettings::default()
    );
}

#[tokio::test]
async fn edits_the_access_address_from_review_and_keeps_other_values() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let review = fixture.review(&browser).await;
    for group in ["Adresse d’accès", "Administrateur", "Organisation"] {
        assert!(
            review.contains(&format!("Modifier : {group}")),
            "missing edit action for {group}"
        );
    }

    let connection = fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "connection")],
            "connection",
        )
        .await;
    assert!(connection.contains("Étape 4 sur 4"));
    assert!(connection.contains(&format!("value=\"{LOCAL}\"")));
    assert!(connection.contains("rows=\"3\" spellcheck=\"false\"></textarea>"));

    let rejected = fixture
        .submit(
            &browser,
            "connection",
            &[("public_url", "https://status.example.com/status")],
        )
        .await;
    let rejected = assert_status(rejected, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(rejected.contains("aria-describedby=\"public_url-help public_url-error\" autofocus"));
    assert!(rejected.contains("value=\"https://status.example.com/status\""));

    let review = fixture
        .advance(
            &browser,
            "connection",
            &[("intent", "back"), ("public_url", PUBLIC)],
            "review",
        )
        .await;
    assert!(review.contains(LOCAL));
    assert!(!review.contains(PUBLIC));
    fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "connection")],
            "connection",
        )
        .await;
    let review = fixture
        .advance(
            &browser,
            "connection",
            &[("public_url", PUBLIC), ("trusted_proxies", "192.0.2.20/32")],
            "review",
        )
        .await;
    for preserved in [PUBLIC, "192.0.2.20/32", EMAIL, "Europe/Paris", "Example organisation"] {
        assert!(review.contains(preserved), "missing {preserved} after editing access");
    }
    fixture.assert_not_configured().await;
    let completed = assert_status(fixture.submit(&browser, "review", &[]).await, StatusCode::OK).await;
    assert!(completed.contains(&format!("{PUBLIC}/app/sign-in?lang=fr")));
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{PUBLIC}/"));
    assert_eq!(
        settings.trusted_proxies.unwrap(),
        vec!["192.0.2.20/32".parse::<ipnet::IpNet>().unwrap()]
    );
}

#[tokio::test]
async fn review_edits_reject_missing_or_wrong_csrf_and_invalid_targets() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    fixture.review(&browser).await;
    for csrf in [None, Some("invalid-csrf-token")] {
        let response = post_with_csrf(
            &fixture.app,
            LOCAL,
            LOCAL,
            "/setup",
            &browser,
            &[("step", "review"), ("intent", "edit"), ("edit_step", "connection")],
            csrf,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let review = body(get(&fixture.app, LOCAL, "/setup", Some(&browser.cookie)).await).await;
        assert!(review.contains("data-setup-step=\"review\""));
        assert!(review.contains(LOCAL));
    }
    for target in ["code", "review"] {
        let response = fixture
            .submit(&browser, "review", &[("intent", "edit"), ("edit_step", target)])
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let review = body(get(&fixture.app, LOCAL, "/setup", Some(&browser.cookie)).await).await;
        assert!(review.contains("data-setup-step=\"review\""));
    }
    fixture.assert_not_configured().await;
}

#[tokio::test]
async fn edits_profile_without_changing_the_prepared_password() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    fixture.review(&browser).await;
    let account = fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "account")],
            "account",
        )
        .await;
    assert!(!account.contains(PASSWORD));
    let review = fixture
        .advance(
            &browser,
            "account",
            &[("email", "updated@example.com"), ("time_zone", "UTC"), ("password", "")],
            "review",
        )
        .await;
    assert!(review.contains("updated@example.com"));
    assert!(review.contains("UTC"));
    assert!(review.contains("Example organisation"));
    fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "organisation")],
            "organisation",
        )
        .await;
    let review = fixture
        .advance(
            &browser,
            "organisation",
            &[("organisation", "Updated organisation")],
            "review",
        )
        .await;
    assert!(review.contains("Updated organisation"));
    assert!(review.contains("updated@example.com"));
    assert!(!review.contains(PASSWORD));
    assert_status(fixture.submit(&browser, "review", &[]).await, StatusCode::OK).await;
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    let active = fixture.source.resolve(&settings).unwrap();
    let app = Runtime::new_with_auth(
        fixture.store.clone(),
        fixture.key.clone(),
        &active.settings,
        active.smtp,
        &active.auth,
    )
    .await
    .unwrap()
    .router();
    let browser = Browser::from_page(get(&app, LOCAL, "/app/sign-in", None).await, PRE_SESSION_COOKIE).await;
    let response = post(
        &app,
        LOCAL,
        LOCAL,
        "/app/sign-in",
        &browser,
        &[("email", "updated@example.com"), ("password", PASSWORD)],
    )
    .await;
    let _ = cookie(&response, SESSION_COOKIE);
    redirect(response, "/app/organisations");
}

#[tokio::test]
async fn role_buttons_describe_both_choices_in_the_selected_language() {
    for (lang, server, collector) in [
        (
            "en",
            "Sets up administration and status pages.",
            "Adds a machine that checks monitors from another network",
        ),
        (
            "fr",
            "Installe l’administration et les pages de statut.",
            "Ajoute une machine qui vérifie des moniteurs depuis un autre réseau",
        ),
    ] {
        let fixture = Fixture::new().await;
        let browser = fixture.open().await;
        let code = fixture.code();
        let html = fixture
            .advance(&browser, "code", &[("code", code.expose()), ("lang", lang)], "role")
            .await;
        assert!(html.contains(&format!("<html lang=\"{lang}\">")));
        for (role, description) in [("server", server), ("collector", collector)] {
            let id = format!("setup-role-{role}-detail");
            assert!(html.contains(&format!("name=\"role\" value=\"{role}\" aria-describedby=\"{id}\"")));
            assert!(html.contains(&format!("id=\"{id}\">{description}")));
        }
    }
}

#[tokio::test]
async fn collector_role_only_asks_for_server_and_pairing_code() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let code = fixture.code();
    let role = fixture
        .advance(&browser, "code", &[("code", code.expose()), ("lang", "fr")], "role")
        .await;
    assert!(role.contains("Collecteur pour un serveur existant"));
    assert!(role.contains("Étape 1 sur 4"));
    let collector = fixture
        .advance(&browser, "role", &[("role", "collector")], "collector")
        .await;
    assert!(collector.contains("name=\"server_url\""));
    assert!(collector.contains("name=\"pairing_code\""));
    assert!(!collector.contains("name=\"email\""));
    assert!(!collector.contains("class=\"setup-steps\""));
    assert!(!collector.contains("class=\"setup-progress"));

    let refused = fixture
        .submit(
            &browser,
            "collector",
            &[("server_url", PUBLIC), ("pairing_code", "example-refused-code")],
        )
        .await;
    let refused = assert_status(refused, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(refused.contains("id=\"pairing_code-error\""));
    assert!(!refused.contains("example-refused-code"));
    assert!(!refused.contains("class=\"setup-steps\""));

    redirect(
        fixture
            .submit(
                &browser,
                "collector",
                &[("server_url", PUBLIC), ("pairing_code", "example-pairing-code")],
            )
            .await,
        "/collector",
    );
    redirect(
        get(&fixture.app, LOCAL, "/setup", Some(&browser.cookie)).await,
        "/collector",
    );
    fixture.assert_not_configured().await;
}
