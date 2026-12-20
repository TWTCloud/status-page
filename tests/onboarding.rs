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
use status_page::http::setup::Wizard;
use status_page::platform_control::PlatformControl;
use status_page::platform_settings::{setup_available, PlatformSettings};
use status_page::settings::SettingsSource;
use status_page::store::Store;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const START: i64 = 1_800_000_000;
const LOCAL: &str = "https://127.0.0.1:8787";
const PUBLIC: &str = "https://status.example.com";
const EMAIL: &str = "admin@example.com";
const PASSWORD: &str = "fixture administrator password";
const SMTP_PASSWORD: &str = "fixture SMTP password";
const TELEGRAM_TOKEN: &str = "1000:example_bot_token";
const TELEGRAM_CHAT: &str = "-1000123456789";
const OIDC_SECRET: &str = "fixture OIDC client secret";
const SETUP_COOKIE: &str = "__Host-sp_setup";

type StepSubmission<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);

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
        let wizard = Wizard::with_clock(control, store.clone(), &data, move || clock.load(Ordering::SeqCst)).unwrap();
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

    async fn review(&self, browser: &Browser, skip_optional: bool) -> String {
        let code = self.code();
        self.advance(
            browser,
            "code",
            &[("code", code.expose()), ("lang", "fr")],
            "connection",
        )
        .await;
        self.advance(
            browser,
            "connection",
            &[("public_url", PUBLIC), ("trusted_proxies", "192.0.2.10/32")],
            "account",
        )
        .await;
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
            "smtp",
        )
        .await;
        let optional: &[StepSubmission<'_>] = &[
            (
                "smtp",
                &[
                    ("smtp_host", "smtp.example.com"),
                    ("smtp_port", "465"),
                    ("smtp_tls", "implicit"),
                    ("smtp_from", "status@example.com"),
                    ("smtp_username", "fixture"),
                    ("smtp_password", SMTP_PASSWORD),
                ],
                "telegram",
            ),
            (
                "telegram",
                &[("telegram_token", TELEGRAM_TOKEN), ("telegram_chat", TELEGRAM_CHAT)],
                "oidc",
            ),
            (
                "oidc",
                &[
                    ("oidc_name", "example-id"),
                    ("oidc_issuer", "https://sso.example.com/realm"),
                    ("oidc_client_id", "status-page"),
                    ("oidc_client_secret", OIDC_SECRET),
                    ("oidc_label", "Example identity"),
                ],
                "monitor",
            ),
            (
                "monitor",
                &[
                    ("monitor_name", "Example monitor"),
                    ("monitor_url", "https://up.example.com/"),
                ],
                "page",
            ),
            (
                "page",
                &[
                    ("page_title", "Example status"),
                    ("page_slug", "example-status"),
                    ("publish_page", "true"),
                ],
                "review",
            ),
        ];
        let mut html = String::new();
        for (step, values, next) in optional {
            let values = if skip_optional {
                &[("intent", "skip")][..]
            } else {
                values
            };
            html = self.advance(browser, step, values, next).await;
        }
        html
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
        let html = body(response).await;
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
async fn completes_all_steps_and_signs_in_with_the_chosen_locale() {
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

    let connection = fixture
        .advance(
            &browser,
            "code",
            &[("code", code.expose()), ("lang", "fr")],
            "connection",
        )
        .await;
    assert!(connection.contains("<html lang=\"fr\">"));
    assert!(connection.contains(&format!("value=\"{LOCAL}\"")));
    assert!(!fixture.code_path().exists());
    fixture
        .advance(
            &browser,
            "connection",
            &[("public_url", PUBLIC), ("trusted_proxies", "192.0.2.10/32")],
            "account",
        )
        .await;
    let rejected = fixture
        .submit(
            &browser,
            "account",
            &[
                ("email", EMAIL),
                ("password", "short-password"),
                ("time_zone", "Europe/Paris"),
            ],
        )
        .await;
    let rejected = assert_status(rejected, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(rejected.contains("aria-describedby=\"password-help password-error\" autofocus"));
    assert!(!rejected.contains("short-password"));
    fixture
        .advance(
            &browser,
            "account",
            &[("email", EMAIL), ("password", PASSWORD), ("time_zone", "Europe/Paris")],
            "organisation",
        )
        .await;
    fixture
        .advance(
            &browser,
            "organisation",
            &[("organisation", "Example organisation")],
            "smtp",
        )
        .await;

    // A disposable relay closes before sending its SMTP greeting.
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = relay.local_addr().unwrap().port().to_string();
    let closed = tokio::spawn(async move {
        drop(relay.accept().await.unwrap());
    });
    let tested = fixture
        .submit(
            &browser,
            "smtp",
            &[
                ("intent", "test_smtp"),
                ("smtp_host", "127.0.0.1"),
                ("smtp_port", &port),
                ("smtp_tls", "starttls"),
                ("smtp_from", "status@example.com"),
                ("smtp_username", "fixture"),
                ("smtp_password", SMTP_PASSWORD),
            ],
        )
        .await;
    let tested = assert_status(tested, StatusCode::OK).await;
    assert!(tested.contains("data-setup-step=\"smtp\""));
    assert!(tested.contains("role=\"alert\""));
    assert!(tested.contains("Le relais"));
    assert!(!tested.contains(SMTP_PASSWORD));
    tokio::time::timeout(Duration::from_secs(2), closed)
        .await
        .unwrap()
        .unwrap();
    fixture.assert_not_configured().await;
    fixture
        .advance(
            &browser,
            "smtp",
            &[
                ("smtp_host", "smtp.example.com"),
                ("smtp_port", "465"),
                ("smtp_tls", "implicit"),
                ("smtp_from", "status@example.com"),
                ("smtp_username", "fixture"),
                ("smtp_password", SMTP_PASSWORD),
            ],
            "telegram",
        )
        .await;
    fixture
        .advance(
            &browser,
            "telegram",
            &[("telegram_token", TELEGRAM_TOKEN), ("telegram_chat", TELEGRAM_CHAT)],
            "oidc",
        )
        .await;
    fixture
        .advance(
            &browser,
            "oidc",
            &[
                ("oidc_name", "example-id"),
                ("oidc_issuer", "https://sso.example.com/realm"),
                ("oidc_client_id", "status-page"),
                ("oidc_client_secret", OIDC_SECRET),
                ("oidc_label", "Example identity"),
            ],
            "monitor",
        )
        .await;
    fixture
        .advance(&browser, "monitor", &[("intent", "skip")], "page")
        .await;
    fixture
        .advance(&browser, "page", &[("intent", "back")], "monitor")
        .await;
    let page = fixture
        .advance(
            &browser,
            "monitor",
            &[
                ("monitor_name", "Example monitor"),
                ("monitor_url", "https://up.example.com/"),
            ],
            "page",
        )
        .await;
    assert!(page.contains("for=\"page_slug\""));
    let review = fixture
        .advance(
            &browser,
            "page",
            &[
                ("page_title", "Example status"),
                ("page_slug", "example-status"),
                ("publish_page", "true"),
            ],
            "review",
        )
        .await;
    for value in [
        PUBLIC,
        EMAIL,
        "Europe/Paris",
        "Example organisation",
        "smtp.example.com",
        "Example identity",
        "Example monitor",
        "Example status",
        "Publier maintenant",
    ] {
        assert!(review.contains(value), "missing review value {value}");
    }
    for secret in [
        code.expose(),
        PASSWORD,
        SMTP_PASSWORD,
        TELEGRAM_TOKEN,
        TELEGRAM_CHAT,
        OIDC_SECRET,
    ] {
        assert!(!review.contains(secret), "a credential appeared in the review");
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
    assert!(completed.contains(&format!("{PUBLIC}/app/sign-in?lang=fr")));
    assert!(!completed.contains("<form"));
    assert!(!setup_available(&fixture.store).await.unwrap());
    assert!(!fixture.code_path().exists());
    redirect(fixture.submit(&browser, "review", &[]).await, "/app/sign-in");

    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.revision, 1);
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{PUBLIC}/"));
    assert_eq!(
        settings.trusted_proxies.as_ref().unwrap()[0].to_string(),
        "192.0.2.10/32"
    );
    assert_eq!(
        settings.telegram_api.as_ref().unwrap().as_str(),
        "https://api.telegram.org/"
    );
    let smtp = settings.smtp.as_ref().unwrap();
    assert_eq!(smtp.host, "smtp.example.com");
    assert_eq!(smtp.port, Some(465));
    assert_eq!(smtp.password.as_ref().unwrap().expose(), SMTP_PASSWORD);
    let oidc = settings.oidc.as_ref().unwrap();
    assert_eq!(oidc.name, "example-id");
    assert_eq!(oidc.client_secret.expose(), OIDC_SECRET);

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
            let page: (String, String, String, String, bool) = conn.query_row(
                "SELECT p.locale, p.lifecycle, p.visibility, m.name, c.published
             FROM status_page p JOIN page_component c ON c.org_id = p.org_id AND c.page_id = p.id
             JOIN monitor m ON m.org_id = c.org_id AND m.id = c.monitor_id WHERE p.slug = 'example-status'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            assert_eq!(
                page,
                (
                    "fr".into(),
                    "published".into(),
                    "public".into(),
                    "Example monitor".into(),
                    true
                )
            );
            let (is_default, encrypted): (bool, Vec<u8>) = conn.query_row(
                "SELECT is_default, config FROM notification WHERE kind = 'telegram'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert!(is_default);
            for secret in [TELEGRAM_TOKEN, TELEGRAM_CHAT] {
                assert!(!encrypted
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes()));
            }
            let count: i64 = conn.query_row("SELECT count(*) FROM account", [], |r| r.get(0))?;
            assert_eq!(count, 1);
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
    let response = get(&app, PUBLIC, "/app/sign-in?lang=fr", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let pre = Browser::from_page(response, PRE_SESSION_COOKIE).await;
    assert!(pre.html.contains("<html lang=\"fr\">"));
    let response = post(
        &app,
        PUBLIC,
        PUBLIC,
        "/app/sign-in",
        &pre,
        &[("email", EMAIL), ("password", PASSWORD)],
    )
    .await;
    let session = cookie(&response, SESSION_COOKIE);
    redirect(response, "/app/organisations");
    let response = get(&app, PUBLIC, "/app/organisations", Some(&session)).await;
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
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);
    let wrong_code = fixture
        .submit(&first, "code", &[("code", "example-wrong-code"), ("lang", "en")])
        .await;
    let message = assert_status(wrong_code, StatusCode::FORBIDDEN).await;
    assert!(message.contains("aria-invalid=\"true\" aria-describedby=\"code-error\" autofocus"));
    assert!(!message.contains("example-wrong-code"));
    fixture.advance(&first, "code", &settings, "connection").await;
    let replay = fixture.submit(&second, "code", &settings).await;
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);
    let replay = get(&fixture.app, LOCAL, "/setup", Some(&second.cookie)).await;
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);
    fixture.assert_not_configured().await;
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
        .advance(&browser, "code", &[("code", code.expose())], "connection")
        .await;
    fixture.now.fetch_add(60 * 60 + 1, Ordering::SeqCst);
    assert_eq!(
        fixture
            .submit(&browser, "connection", &[("public_url", PUBLIC)])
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
        .advance(&second, "code", &[("code", code.expose())], "connection")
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
async fn edits_every_review_group_and_preserves_other_values_and_credentials() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let review = fixture.review(&browser, false).await;
    for group in [
        "Accès",
        "Administrateur",
        "Organisation",
        "Notifications",
        "Connexion",
        "Supervision",
    ] {
        assert!(
            review.contains(&format!("Modifier : {group}")),
            "missing edit action for {group}"
        );
    }

    let edits: &[StepSubmission<'_>] = &[
        (
            "connection",
            &[
                ("public_url", "https://updated.example.com"),
                ("trusted_proxies", "192.0.2.20/32"),
            ],
            "https://updated.example.com",
        ),
        (
            "account",
            &[("email", "updated@example.com"), ("time_zone", "UTC"), ("password", "")],
            "updated@example.com",
        ),
        (
            "organisation",
            &[("organisation", "Updated organisation")],
            "Updated organisation",
        ),
        (
            "smtp",
            &[
                ("smtp_host", "smtp.example.com"),
                ("smtp_port", "587"),
                ("smtp_tls", "starttls"),
                ("smtp_from", "updated@example.com"),
                ("smtp_username", "fixture"),
                ("smtp_password", ""),
            ],
            "smtp.example.com",
        ),
        (
            "telegram",
            &[("telegram_token", ""), ("telegram_chat", "")],
            "smtp.example.com",
        ),
        (
            "oidc",
            &[
                ("oidc_name", "example-id"),
                ("oidc_issuer", "https://sso.example.com/realm"),
                ("oidc_client_id", "status-page"),
                ("oidc_client_secret", ""),
                ("oidc_label", "Updated identity"),
            ],
            "Updated identity",
        ),
        (
            "monitor",
            &[
                ("monitor_name", "Updated monitor"),
                ("monitor_url", "https://up.example.com/"),
            ],
            "Updated monitor",
        ),
        (
            "page",
            &[
                ("page_title", "Updated status"),
                ("page_slug", "example-status"),
                ("publish_page", "true"),
            ],
            "Updated status",
        ),
    ];
    for (step, values, expected) in edits {
        let form = fixture
            .advance(&browser, "review", &[("intent", "edit"), ("edit_step", step)], step)
            .await;
        for secret in [PASSWORD, SMTP_PASSWORD, TELEGRAM_TOKEN, TELEGRAM_CHAT, OIDC_SECRET] {
            assert!(!form.contains(secret), "credential exposed when editing {step}");
        }
        let review = fixture.advance(&browser, step, values, "review").await;
        assert!(review.contains(expected), "missing updated {step} value");
        // These values were set by earlier edits and must survive every later edit.
        for preserved in ["https://updated.example.com", "192.0.2.20/32", "Example status"] {
            if preserved != "Example status" || *step != "page" {
                assert!(review.contains(preserved), "lost {preserved} after editing {step}");
            }
        }
    }
    fixture.assert_not_configured().await;
    assert_status(fixture.submit(&browser, "review", &[]).await, StatusCode::OK).await;
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(
        settings.public_url.as_ref().unwrap().as_str(),
        "https://updated.example.com/"
    );
    assert_eq!(settings.smtp.as_ref().unwrap().port, Some(587));
    assert_eq!(
        settings.smtp.as_ref().unwrap().password.as_ref().unwrap().expose(),
        SMTP_PASSWORD
    );
    assert_eq!(settings.oidc.as_ref().unwrap().client_secret.expose(), OIDC_SECRET);
    fixture
        .store
        .read(|conn| {
            let administrator: (String, String, String) = conn.query_row(
                "SELECT a.email, a.time_zone, o.name FROM account a JOIN membership m ON m.account_id = a.id
                 JOIN organization o ON o.id = m.org_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(
                administrator,
                (
                    "updated@example.com".into(),
                    "UTC".into(),
                    "Updated organisation".into()
                )
            );
            let notifications: i64 =
                conn.query_row("SELECT count(*) FROM notification WHERE kind = 'telegram'", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(notifications, 1);
            let supervision: (String, String, bool) = conn.query_row(
                "SELECT m.name, p.title, c.published FROM monitor m JOIN page_component c ON c.monitor_id = m.id
                 JOIN status_page p ON p.id = c.page_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(supervision, ("Updated monitor".into(), "Updated status".into(), true));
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
    let pre = Browser::from_page(
        get(&app, "https://updated.example.com", "/app/sign-in", None).await,
        PRE_SESSION_COOKIE,
    )
    .await;
    let signed_in = post(
        &app,
        "https://updated.example.com",
        "https://updated.example.com",
        "/app/sign-in",
        &pre,
        &[("email", "updated@example.com"), ("password", PASSWORD)],
    )
    .await;
    let _ = cookie(&signed_in, SESSION_COOKIE);
    redirect(signed_in, "/app/organisations");
}

#[tokio::test]
async fn review_edits_reject_missing_or_wrong_csrf_and_invalid_targets() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    fixture.review(&browser, false).await;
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
        assert!(review.contains(PUBLIC));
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
async fn skipped_optional_steps_are_named_in_review_and_edit_can_be_cancelled() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let review = fixture.review(&browser, true).await;
    assert_eq!(review.matches("Non configuré").count(), 6);
    assert_eq!(review.matches("Ignorée").count(), 5);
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
            &[("intent", "back"), ("organisation", "Unsaved organisation")],
            "review",
        )
        .await;
    assert!(review.contains("Example organisation"));
    assert!(!review.contains("Unsaved organisation"));
    fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "monitor")],
            "monitor",
        )
        .await;
    let rejected = fixture
        .submit(&browser, "monitor", &[("monitor_name", ""), ("monitor_url", "invalid")])
        .await;
    let rejected = assert_status(rejected, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(rejected.contains("data-setup-step=\"monitor\""));
    let review = fixture
        .advance(
            &browser,
            "monitor",
            &[
                ("monitor_name", "Temporary monitor"),
                ("monitor_url", "https://up.example.com/"),
            ],
            "review",
        )
        .await;
    assert!(review.contains("Temporary monitor"));
    assert_eq!(review.matches("Non configuré").count(), 5);
    fixture
        .advance(
            &browser,
            "review",
            &[("intent", "edit"), ("edit_step", "monitor")],
            "monitor",
        )
        .await;
    let review = fixture
        .advance(&browser, "monitor", &[("intent", "skip")], "review")
        .await;
    assert!(!review.contains("Temporary monitor"));
    assert_eq!(review.matches("Non configuré").count(), 6);
    assert!(review.contains(EMAIL));
    fixture.assert_not_configured().await;
}
