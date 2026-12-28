use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::response::Response;
use axum::{Extension, Router};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tower::ServiceExt;
use twt_status::crypto::{Key, Secret};
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::runtime::Runtime;
use twt_status::http::admin::{PRE_SESSION_COOKIE, SESSION_COOKIE};
use twt_status::http::setup::session::SetupTls;
use twt_status::http::setup::{CollectorSetupError, Wizard};
use twt_status::phase3::Phase3;
use twt_status::platform_control::PlatformControl;
use twt_status::platform_settings::{setup_available, PlatformSettings};
use twt_status::settings::SettingsSource;
use twt_status::store::Store;

const START: i64 = 1_800_000_000;
const LAN: &str = "https://192.0.2.10:8787";
const PUBLIC: &str = "https://status.example.test";
const COLLECTOR_SERVER: &str = "https://status.example.test/";
const EMAIL: &str = "admin@example.test";
const PASSWORD: &str = "example-1234";
const SETUP_COOKIE: &str = "__Host-sp_setup";
const PAIRING_CODE: &str = "example-pairing-code";
const REJECTED_PAIRING_CODE: &str = "example-refused-code";
const ORGANISATION: &str = "Example organisation";
const SECURE_LISTENERS: [(&str, bool); 2] = [(LAN, false), (PUBLIC, true)];
const SETUP_API: &str = "/api/v1/setup";

#[derive(Clone, Copy)]
enum SetupPath {
    Server,
    Collector,
}

impl SetupPath {
    const BOTH: [Self; 2] = [Self::Server, Self::Collector];

    fn step(self) -> &'static str {
        match self {
            Self::Server => "review",
            Self::Collector => "collector",
        }
    }

    fn destination(self) -> &'static str {
        match self {
            Self::Server => "/app/sign-in",
            Self::Collector => "/collector",
        }
    }

    fn assert_draft(self, html: &str) {
        assert!(html.contains("<html lang=\"fr\">"));
        assert!(html.contains("Recommencer depuis le début"));
        assert!(html.contains("name=\"intent\" value=\"restart\""));
        assert!(!html.contains(PASSWORD));
        assert!(!html.contains(REJECTED_PAIRING_CODE));
        match self {
            Self::Server => {
                for value in [EMAIL, "Europe/Paris", ORGANISATION] {
                    assert!(html.contains(value), "missing review value {value}");
                }
            }
            Self::Collector => {
                assert!(input_attributes(html, "server_url").contains(&format!("value=\"{COLLECTOR_SERVER}\"")));
                assert!(!input_attributes(html, "pairing_code").contains("value="));
            }
        }
    }
}

struct Fixture {
    directory: TempDir,
    store: Store,
    key: Key,
    source: SettingsSource,
    now: Arc<AtomicI64>,
    origin: &'static str,
    app: Router,
    plain: Router,
    writer: JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        Self::at(LAN, false).await
    }

    async fn at(origin: &'static str, via_proxy: bool) -> Self {
        Self::build(origin, via_proxy, false).await
    }

    /// A server that has the console.
    async fn console() -> Self {
        Self::build(LAN, false, true).await
    }

    async fn build(origin: &'static str, via_proxy: bool, console: bool) -> Self {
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
            .with_console(console)
            .with_collector_setup(|address, code, _locale| {
                Box::pin(async move {
                    if address != PUBLIC && address != COLLECTOR_SERVER {
                        return Err(CollectorSetupError::Address);
                    }
                    if code.expose() != PAIRING_CODE {
                        return Err(CollectorSetupError::Code);
                    }
                    Ok(())
                })
            });
        let runtime = Runtime::new(store.clone(), key.clone(), source.base(), None)
            .await
            .unwrap();
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            source.base().public_url.clone(),
            Vec::new(),
            None,
            Arc::new(|| START),
        )
        .unwrap();
        let server = runtime.router_with_phase3(&phase3).unwrap();
        let plain = wizard.guide(Router::new().fallback_service(server).merge(wizard.routes()));
        let app = if via_proxy {
            plain.clone().layer(axum::middleware::map_request(
                |mut request: axum::extract::Request| async move {
                    request
                        .headers_mut()
                        .insert("x-forwarded-proto", HeaderValue::from_static("https"));
                    request
                        .headers_mut()
                        .insert("x-forwarded-for", HeaderValue::from_static("192.0.2.100"));
                    request
                },
            ))
        } else {
            plain.clone().layer(Extension(SetupTls))
        };
        Self {
            directory,
            store,
            key,
            source,
            now,
            origin,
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
        let response = get(&self.app, self.origin, "/setup", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let browser = Browser::from_page(response, SETUP_COOKIE).await;
        assert!(browser.html.contains("data-setup-step=\"code\""));
        browser
    }

    async fn open_resume(&self) -> Browser {
        let mut request = request(Method::GET, self.origin, "/setup").body(Body::empty()).unwrap();
        request
            .headers_mut()
            .insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("fr"));
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let browser = Browser::from_page(response, SETUP_COOKIE).await;
        assert_resume(&browser.html);
        assert!(browser
            .html
            .contains("La configuration a déjà commencé dans un autre navigateur."));
        assert!(browser
            .html
            .contains("Saisissez le code de configuration pour la reprendre ici."));
        browser
    }

    async fn submit(&self, browser: &Browser, step: &str, values: &[(&str, &str)]) -> Response {
        self.submit_from(browser, step, values, self.origin).await
    }

    async fn submit_from(&self, browser: &Browser, step: &str, values: &[(&str, &str)], origin: &str) -> Response {
        let mut fields = vec![("step", step)];
        fields.extend_from_slice(values);
        post(&self.app, self.origin, origin, "/setup", browser, &fields).await
    }

    async fn advance(&self, browser: &Browser, step: &str, values: &[(&str, &str)], next: &str) -> String {
        redirect(self.submit(browser, step, values).await, "/setup");
        self.page(browser, next).await
    }

    async fn page(&self, browser: &Browser, step: &str) -> String {
        let response = get(&self.app, self.origin, "/setup", Some(&browser.cookie)).await;
        let html = assert_status(response, StatusCode::OK).await;
        assert!(
            html.contains(&format!("data-setup-step=\"{step}\"")),
            "expected step {step}"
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
        self.advance(browser, "organisation", &[("organisation", ORGANISATION)], "review")
            .await
    }

    async fn prepare_draft(&self, browser: &Browser, path: SetupPath) {
        match path {
            SetupPath::Server => path.assert_draft(&self.review(browser).await),
            SetupPath::Collector => {
                let code = self.code();
                self.advance(browser, "code", &[("code", code.expose()), ("lang", "fr")], "role")
                    .await;
                self.advance(browser, "role", &[("role", "collector")], "collector")
                    .await;
                let response = self
                    .submit(
                        browser,
                        "collector",
                        &[("server_url", PUBLIC), ("pairing_code", REJECTED_PAIRING_CODE)],
                    )
                    .await;
                path.assert_draft(&assert_status(response, StatusCode::UNPROCESSABLE_ENTITY).await);
            }
        }
    }

    async fn finish(&self, browser: &Browser, path: SetupPath) {
        match path {
            SetupPath::Server => {
                let response = self.submit(browser, "review", &[]).await;
                assert_eq!(cookie(&response, SETUP_COOKIE), "__Host-sp_setup=");
                let completed = assert_status(response, StatusCode::OK).await;
                assert!(!completed.contains(PASSWORD));
                let settings = PlatformSettings::load(&self.store, &self.key).await.unwrap();
                assert_administration(self, &settings).await;
            }
            SetupPath::Collector => {
                let response = self
                    .submit(
                        browser,
                        "collector",
                        &[("server_url", COLLECTOR_SERVER), ("pairing_code", PAIRING_CODE)],
                    )
                    .await;
                assert_eq!(cookie(&response, SETUP_COOKIE), "__Host-sp_setup=");
                redirect(response, path.destination());
            }
        }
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

fn input_attributes<'a>(html: &'a str, name: &str) -> &'a str {
    html.split_once(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("missing field {name}"))
        .1
        .split('>')
        .next()
        .unwrap()
}

fn assert_https_refusal(html: &str, host: &str) {
    assert!(html.contains(&format!("<code>https://{host}</code>")));
    assert!(!html.contains("8788"));
    assert!(html.contains("8787"));
    assert!(html.contains("published"));
    assert!(!html.contains("name=\"code\""));
}

fn redirect(response: Response, location: &str) {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], location);
}

#[tokio::test]
async fn guides_page_paths_on_both_listeners_until_setup_finishes() {
    let fixture = Fixture::at(PUBLIC, true).await;
    let direct = fixture.plain.clone().layer(Extension(SetupTls));
    let ingress = [
        (&direct, LAN, true),
        (&direct, PUBLIC, true),
        (&fixture.app, PUBLIC, true),
        (&fixture.plain, PUBLIC, false),
    ];
    let paths = [
        ("/", StatusCode::SEE_OTHER, None),
        ("/app", StatusCode::SEE_OTHER, Some("/app/sign-in")),
        ("/app/settings", StatusCode::NOT_FOUND, None),
        ("/p/statut", StatusCode::NOT_FOUND, None),
        ("/admin", StatusCode::NOT_FOUND, None),
        ("/nimporte-quoi", StatusCode::NOT_FOUND, None),
        ("/api/v1/openapi.json", StatusCode::OK, None),
        ("/healthz", StatusCode::OK, None),
    ];
    let browser = fixture.open().await;
    fixture.review(&browser).await;

    for pending in [true, false] {
        // The console is only part of a build made after its own.
        let home = match get(&fixture.app, PUBLIC, "/console/", None).await.status() {
            StatusCode::OK => "/console/",
            _ => "/app",
        };
        for (app, origin, https) in ingress {
            for (path, status, location) in paths {
                for method in [Method::GET, Method::HEAD] {
                    let request = request(method.clone(), origin, path).body(Body::empty()).unwrap();
                    let response = app.clone().oneshot(request).await.unwrap();
                    let (status, location) = match (pending, path) {
                        (true, "/api/v1/openapi.json") => (StatusCode::SERVICE_UNAVAILABLE, None),
                        (false, "/") => (status, Some(home)),
                        (true, "/healthz") | (false, _) => (status, location),
                        (true, _) if https => (StatusCode::SEE_OTHER, Some("/setup")),
                        (true, _) => (StatusCode::FORBIDDEN, None),
                    };
                    assert_eq!(response.status(), status, "{pending} {origin} {method} {path}");
                    assert_eq!(
                        response
                            .headers()
                            .get(header::LOCATION)
                            .map(|value| value.to_str().unwrap()),
                        location
                    );
                    if pending && path.starts_with("/api/") {
                        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/problem+json");
                        if method == Method::GET {
                            let problem: serde_json::Value = serde_json::from_str(&body(response).await).unwrap();
                            assert_eq!(problem["code"], "setup_required");
                        }
                    } else if method == Method::HEAD {
                        assert!(body(response).await.is_empty());
                    } else if pending && !https && path != "/healthz" {
                        assert_https_refusal(&body(response).await, "status.example.test");
                    }
                }
            }
        }
        if pending {
            for (app, origin, _) in ingress {
                assert_eq!(
                    get(app, origin, "/assets/admin/admin.css", None).await.status(),
                    StatusCode::OK
                );
            }
            assert_status(fixture.submit(&browser, "review", &[]).await, StatusCode::OK).await;
        }
    }
}

#[tokio::test]
async fn completes_four_steps_and_signs_in_with_the_chosen_locale() {
    let fixture = Fixture::new().await;
    redirect(get(&fixture.app, LAN, "/", None).await, "/setup");
    redirect(get(&fixture.app, LAN, "/app/sign-in", None).await, "/setup");
    assert_eq!(
        get(&fixture.plain, LAN, "/setup", None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&fixture.plain, LAN, "/app/sign-in", None).await.status(),
        StatusCode::FORBIDDEN
    );
    let code = fixture.code();
    assert_eq!(
        std::fs::metadata(fixture.code_path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let browser = fixture.open().await;
    assert!(browser.html.contains("<html lang=\"en\">"));
    assert!(browser.html.contains("docker logs twt-status"));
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
    assert!(fixture.code_path().exists());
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
    for value in [LAN, EMAIL, "Europe/Paris", "Example organisation", "Aucun"] {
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
    assert!(completed.contains(&format!("{LAN}/app/sign-in?lang=fr")));
    assert!(!completed.contains("<form"));
    assert!(!setup_available(&fixture.store).await.unwrap());
    assert!(!fixture.code_path().exists());
    redirect(fixture.submit(&browser, "review", &[]).await, "/app/sign-in");

    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.revision, 1);
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{LAN}/"));
    assert!(settings.trusted_proxies.is_none());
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

    assert_administration(&fixture, &settings).await;
}

async fn assert_administration(fixture: &Fixture, settings: &PlatformSettings) {
    let active = fixture.source.resolve(settings).unwrap();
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
    let response = get(&app, fixture.origin, "/app/sign-in?lang=fr", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let pre = Browser::from_page(response, PRE_SESSION_COOKIE).await;
    assert!(pre.html.contains("<html lang=\"fr\">"));
    let response = post(
        &app,
        fixture.origin,
        fixture.origin,
        "/app/sign-in",
        &pre,
        &[("email", EMAIL), ("password", PASSWORD)],
    )
    .await;
    let session = cookie(&response, SESSION_COOKIE);
    redirect(response, "/app/organisations");
    let response = get(&app, fixture.origin, "/app/organisations", Some(&session)).await;
    let administration = assert_status(response, StatusCode::OK).await;
    assert!(administration.contains("<html lang=\"fr\">"));
}

#[tokio::test]
async fn rejects_an_invalid_origin_and_code() {
    let fixture = Fixture::new().await;
    let code = fixture.code();
    let first = fixture.open().await;
    let settings = [("code", code.expose()), ("lang", "en")];
    for (step, fields) in [("role", &[("role", "server")][..]), ("code", &[][..])] {
        let response = fixture.submit(&first, step, fields).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let wrong_origin = fixture.submit_from(&first, "code", &settings, PUBLIC).await;
    let wrong_origin = assert_status(wrong_origin, StatusCode::FORBIDDEN).await;
    assert!(!wrong_origin.contains("name=\"code\""));
    let wrong_code = fixture
        .submit(&first, "code", &[("code", "example-wrong-code"), ("lang", "en")])
        .await;
    let message = assert_status(wrong_code, StatusCode::FORBIDDEN).await;
    assert!(message.contains("aria-invalid=\"true\" aria-describedby=\"code-error\" autofocus"));
    assert!(!message.contains("example-wrong-code"));
    fixture.advance(&first, "code", &settings, "role").await;
    fixture.assert_not_configured().await;
}

fn assert_resume(html: &str) {
    assert!(html.contains("data-setup-step=\"resume\""));
    assert!(html.contains("name=\"step\" value=\"code\""));
    assert!(html.contains("name=\"csrf_token\""));
    assert!(html.contains("name=\"code\""));
    assert!(!html.contains("name=\"intent\" value=\"restart\""));
    for private in [EMAIL, PASSWORD, ORGANISATION, REJECTED_PAIRING_CODE] {
        assert!(!html.contains(private));
    }
}

#[tokio::test]
async fn resumes_server_and_collector_setup_in_either_browser() {
    for (origin, via_proxy) in SECURE_LISTENERS {
        for path in SetupPath::BOTH {
            let fixture = Fixture::at(origin, via_proxy).await;
            let first = fixture.open().await;
            let code = fixture.code();
            fixture.prepare_draft(&first, path).await;
            let step = path.step();
            let second = fixture.open_resume().await;
            assert_ne!(first.cookie, second.cookie);
            assert!(!second.html.contains(code.expose()));

            let rejected = fixture.submit(&second, "code", &[("code", "example-wrong-code")]).await;
            let rejected = assert_status(rejected, StatusCode::FORBIDDEN).await;
            assert_resume(&rejected);
            assert!(!rejected.contains("example-wrong-code"));
            path.assert_draft(&fixture.page(&first, step).await);
            assert!(fixture.code_path().exists());

            let values = [("code", code.expose()), ("lang", "en")];
            path.assert_draft(&fixture.advance(&second, "code", &values, step).await);
            if let SetupPath::Server = path {
                let account = fixture
                    .advance(
                        &second,
                        "review",
                        &[("intent", "edit"), ("edit_step", "account")],
                        "account",
                    )
                    .await;
                let password = input_attributes(&account, "password");
                assert!(!password.contains("value="));
                assert!(!password.contains("required"));
                assert!(!account.contains(PASSWORD));
                path.assert_draft(
                    &fixture
                        .advance(&second, "account", &[("intent", "back")], "review")
                        .await,
                );
            }
            assert_resume(&fixture.page(&first, "resume").await);
            for fields in [&[][..], &[("intent", "restart")][..]] {
                let stale = fixture.submit(&first, step, fields).await;
                assert_resume(&assert_status(stale, StatusCode::FORBIDDEN).await);
            }
            path.assert_draft(&fixture.page(&second, step).await);

            path.assert_draft(&fixture.advance(&first, "code", &values, step).await);
            assert_resume(&fixture.page(&second, "resume").await);
            fixture.finish(&first, path).await;
            for browser in [&first, &second] {
                redirect(fixture.submit(browser, "code", &values).await, path.destination());
            }
            assert!(!fixture.code_path().exists());
        }
    }
}

#[tokio::test]
async fn only_the_owner_can_restart_setup_from_the_beginning() {
    for (origin, via_proxy) in SECURE_LISTENERS {
        for path in SetupPath::BOTH {
            let fixture = Fixture::at(origin, via_proxy).await;
            let first = fixture.open().await;
            let code = fixture.code();
            fixture.prepare_draft(&first, path).await;
            let step = path.step();
            let second = fixture.open_resume().await;
            let reset = [("intent", "restart")];
            let refused = fixture.submit(&second, step, &reset).await;
            assert_resume(&assert_status(refused, StatusCode::FORBIDDEN).await);
            path.assert_draft(&fixture.page(&first, step).await);
            let role = fixture.advance(&first, step, &reset, "role").await;
            assert!(role.contains("<html lang=\"fr\">"));
            assert!(!role.contains(PASSWORD));
            assert_resume(&fixture.page(&second, "resume").await);

            let values = [("code", code.expose())];
            fixture.advance(&second, "code", &values, "role").await;
            match path {
                SetupPath::Server => {
                    let account = fixture.advance(&second, "role", &[("role", "server")], "account").await;
                    assert!(input_attributes(&account, "email").contains("value=\"\""));
                    let attributes = input_attributes(&account, "password");
                    assert!(attributes.contains("required"));
                    assert!(!attributes.contains("value="));
                    assert!(!account.contains(PASSWORD));
                    let profile = [("email", EMAIL), ("time_zone", "UTC")];
                    let refused = fixture.submit(&second, "account", &profile).await;
                    let refused = assert_status(refused, StatusCode::UNPROCESSABLE_ENTITY).await;
                    assert!(refused.contains("id=\"password-error\""));
                    let organisation = fixture
                        .advance(
                            &second,
                            "account",
                            &[profile[0], profile[1], ("password", PASSWORD)],
                            "organisation",
                        )
                        .await;
                    assert!(input_attributes(&organisation, "organisation").contains("value=\"\""));
                    assert!(!organisation.contains(PASSWORD));
                }
                SetupPath::Collector => {
                    let collector = fixture
                        .advance(&second, "role", &[("role", "collector")], "collector")
                        .await;
                    assert!(input_attributes(&collector, "server_url").contains("value=\"\""));
                    assert!(!input_attributes(&collector, "pairing_code").contains("value="));
                }
            }
            fixture.assert_not_configured().await;
        }
    }
}

#[tokio::test]
async fn keeps_the_cookie_and_form_bound_to_the_same_origin() {
    let fixture = Fixture::at(PUBLIC, false).await;
    redirect(get(&fixture.app, PUBLIC, "/", None).await, "/setup");
    let browser = fixture.open().await;
    let code = fixture.code();
    let values = [("step", "code"), ("code", code.expose()), ("lang", "en")];
    for (host, origin) in [(PUBLIC, LAN), (LAN, LAN)] {
        let response = post(&fixture.app, host, origin, "/setup", &browser, &values).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    fixture.review(&browser).await;
    let foreign = get(&fixture.app, LAN, "/setup", Some(&browser.cookie)).await;
    assert_eq!(foreign.status(), StatusCode::OK);
    let foreign = Browser::from_page(foreign, SETUP_COOKIE).await;
    assert_resume(&foreign.html);
    assert_ne!(browser.cookie, foreign.cookie);
    let response = post(&fixture.app, LAN, LAN, "/setup", &browser, &values).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    redirect(
        post(&fixture.app, LAN, LAN, "/setup", &foreign, &values).await,
        "/setup",
    );
    let review = get(&fixture.app, LAN, "/setup", Some(&foreign.cookie)).await;
    let review = assert_status(review, StatusCode::OK).await;
    assert!(review.contains(PUBLIC));
    assert!(!review.contains(LAN));
    assert_resume(&fixture.page(&browser, "resume").await);
    let completed = post(&fixture.app, LAN, LAN, "/setup", &foreign, &[("step", "review")]).await;
    let completed = assert_status(completed, StatusCode::OK).await;
    assert!(completed.contains(&format!("{PUBLIC}/app/sign-in?lang=fr")));
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{PUBLIC}/"));
    assert_administration(&fixture, &settings).await;
}

async fn assert_expired(response: Response) {
    let page = assert_status(response, StatusCode::GONE).await;
    let page = page.to_lowercase();
    assert!(page.contains("code") && page.contains("expired") && page.contains("restart"));
    assert!(!page.contains("name=\"code\""));
}

#[tokio::test]
async fn expires_unused_codes_and_redeemed_sessions() {
    for (origin, via_proxy) in SECURE_LISTENERS {
        let fixture = Fixture::at(origin, via_proxy).await;
        let browser = fixture.open().await;
        let code = fixture.code();
        fixture.now.fetch_add(30 * 60 + 1, Ordering::SeqCst);
        assert_expired(fixture.submit(&browser, "code", &[("code", code.expose())]).await).await;
        assert!(!fixture.code_path().exists());
        fixture.assert_not_configured().await;

        for path in SetupPath::BOTH {
            let fixture = Fixture::at(origin, via_proxy).await;
            let first = fixture.open().await;
            let code = fixture.code();
            fixture.prepare_draft(&first, path).await;
            fixture.now.fetch_add(30 * 60 + 1, Ordering::SeqCst);
            let second = fixture.open_resume().await;
            let values = [("code", code.expose())];
            fixture.advance(&second, "code", &values, path.step()).await;
            fixture.now.fetch_add(30 * 60, Ordering::SeqCst);
            assert_expired(fixture.submit(&first, "code", &values).await).await;
            assert_expired(fixture.submit(&second, path.step(), &[]).await).await;
            assert!(!fixture.code_path().exists());
            fixture.assert_not_configured().await;
        }
    }
}

#[tokio::test]
async fn limits_attempts_across_browsers_and_reopens_after_the_window() {
    for (origin, via_proxy) in SECURE_LISTENERS {
        for path in SetupPath::BOTH {
            let fixture = Fixture::at(origin, via_proxy).await;
            let first = fixture.open().await;
            let second = fixture.open().await;
            let code = fixture.code();
            let alternate_peer = fixture.app.clone().layer(Extension(ConnectInfo(
                "192.0.2.11:40001".parse::<SocketAddr>().unwrap(),
            )));
            let wrong_code = [("step", "code"), ("code", "example-wrong-code")];
            for (app, browser) in [
                (&fixture.app, &first),
                (&alternate_peer, &second),
                (&fixture.app, &first),
            ] {
                let response = post(app, origin, origin, "/setup", browser, &wrong_code).await;
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
            }

            fixture.prepare_draft(&first, path).await;
            let response = post(&alternate_peer, origin, origin, "/setup", &second, &wrong_code).await;
            assert_resume(&assert_status(response, StatusCode::FORBIDDEN).await);
            let third = fixture.open_resume().await;
            let values = [("code", code.expose())];
            let throttled = fixture.submit(&third, "code", &values).await;
            let seconds = throttled.headers()[header::RETRY_AFTER]
                .to_str()
                .unwrap()
                .parse::<i64>()
                .unwrap();
            assert!(seconds > 0);
            assert_resume(&assert_status(throttled, StatusCode::TOO_MANY_REQUESTS).await);
            path.assert_draft(&fixture.page(&first, path.step()).await);

            fixture.now.fetch_add(seconds, Ordering::SeqCst);
            path.assert_draft(&fixture.advance(&third, "code", &values, path.step()).await);
            fixture.assert_not_configured().await;
        }
    }
}

#[tokio::test]
async fn stops_setup_when_an_administrator_already_exists() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    let code = fixture.code();
    let identity = Identity::new(fixture.store.clone(), fixture.key.clone(), Vec::new());
    let account = identity
        .bootstrap_admin("existing@example.test", Secret::new(PASSWORD), START)
        .await
        .unwrap();
    assert!(!setup_available(&fixture.store).await.unwrap());
    let response = get(&fixture.app, LAN, "/app/sign-in", None).await;
    assert_status(response, StatusCode::OK).await;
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
            assert_eq!((id, email.as_str(), count), (account, "existing@example.test", 1));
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
async fn rejects_plain_http_and_completes_through_a_tls_terminating_proxy() {
    let fixture = Fixture::at(PUBLIC, true).await;
    for (authority, host) in [
        (PUBLIC, "status.example.test"),
        ("https://192.0.2.10:8786", "192.0.2.10"),
        ("https://[2001:db8::10]:8786", "[2001:db8::10]"),
    ] {
        let response = get(&fixture.plain, authority, "/setup", None).await;
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        let refusal = assert_status(response, StatusCode::FORBIDDEN).await;
        assert_https_refusal(&refusal, host);
    }
    for values in [&["http"][..], &["https", "http"][..], &["https, http"][..]] {
        let mut req = request(Method::GET, PUBLIC, "/setup");
        for value in values {
            req = req.header("x-forwarded-proto", *value);
        }
        let response = fixture
            .plain
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    redirect(get(&fixture.app, PUBLIC, "/app/sign-in", None).await, "/setup");

    let browser = fixture.open().await;
    let review = fixture.review(&browser).await;
    assert!(review.contains("Étape 4 sur 4"));
    let proxy_input = review
        .split_once("name=\"trusted_proxies\"")
        .unwrap()
        .1
        .split('>')
        .next()
        .unwrap();
    assert!(proxy_input.contains("value=\"192.0.2.10/32\""));
    assert!(!proxy_input.contains(" required"));
    assert!(!review.contains("192.0.2.100"));
    for text in [PUBLIC, "Modifier : Administrateur", "Modifier : Organisation"] {
        assert!(review.contains(text));
    }
    let invalid = fixture
        .submit(&browser, "review", &[("trusted_proxies", "192.0.2.10")])
        .await;
    let invalid = assert_status(invalid, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert!(invalid.contains("id=\"trusted_proxies-error\""));
    fixture.assert_not_configured().await;
    let completed = fixture
        .submit(&browser, "review", &[("trusted_proxies", "192.0.2.20/32")])
        .await;
    let completed = assert_status(completed, StatusCode::OK).await;
    assert!(completed.contains(&format!("{PUBLIC}/app/sign-in?lang=fr")));
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_eq!(settings.public_url.as_ref().unwrap().as_str(), format!("{PUBLIC}/"));
    assert_eq!(
        settings.trusted_proxies.as_deref(),
        Some(["192.0.2.20/32".parse().unwrap()].as_slice())
    );
    assert_administration(&fixture, &settings).await;
}

#[tokio::test]
async fn review_edits_reject_missing_or_wrong_csrf_and_invalid_targets() {
    let fixture = Fixture::new().await;
    let browser = fixture.open().await;
    fixture.review(&browser).await;
    for csrf in [None, Some("invalid-csrf-token")] {
        let response = post_with_csrf(
            &fixture.app,
            LAN,
            LAN,
            "/setup",
            &browser,
            &[("step", "review"), ("intent", "edit"), ("edit_step", "account")],
            csrf,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let review = body(get(&fixture.app, LAN, "/setup", Some(&browser.cookie)).await).await;
        assert!(review.contains("data-setup-step=\"review\""));
        assert!(review.contains(LAN));
    }
    for target in ["code", "review"] {
        let response = fixture
            .submit(&browser, "review", &[("intent", "edit"), ("edit_step", target)])
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let review = body(get(&fixture.app, LAN, "/setup", Some(&browser.cookie)).await).await;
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
            &[
                ("email", "updated@example.test"),
                ("time_zone", "UTC"),
                ("password", ""),
            ],
            "review",
        )
        .await;
    assert!(review.contains("updated@example.test"));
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
    assert!(review.contains("updated@example.test"));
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
    let browser = Browser::from_page(get(&app, LAN, "/app/sign-in", None).await, PRE_SESSION_COOKIE).await;
    let response = post(
        &app,
        LAN,
        LAN,
        "/app/sign-in",
        &browser,
        &[("email", "updated@example.test"), ("password", PASSWORD)],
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
        get(&fixture.app, LAN, "/setup", Some(&browser.cookie)).await,
        "/collector",
    );
    fixture.assert_not_configured().await;
}

async fn json_body(response: Response, expected: StatusCode) -> Value {
    serde_json::from_str(&assert_status(response, expected).await).unwrap()
}

async fn assert_problem(response: Response, status: StatusCode, code: &str) {
    assert_eq!(json_body(response, status).await["code"], code);
}

/// A browser opening the console's setup screen.
async fn console_open(fixture: &Fixture) -> (Browser, Value) {
    let response = get(&fixture.app, fixture.origin, SETUP_API, None).await;
    let cookie = cookie(&response, SETUP_COOKIE);
    let state = json_body(response, StatusCode::OK).await;
    let csrf = state["csrf_token"].as_str().unwrap().to_owned();
    let html = String::new();
    (Browser { cookie, csrf, html }, state)
}

async fn console_state(fixture: &Fixture, browser: &Browser) -> Value {
    let response = get(&fixture.app, fixture.origin, SETUP_API, Some(&browser.cookie)).await;
    json_body(response, StatusCode::OK).await
}

async fn console_post(fixture: &Fixture, browser: &Browser, origin: &str, step: Value) -> Response {
    let request = request(Method::POST, fixture.origin, SETUP_API)
        .header(header::ORIGIN, origin)
        .header(header::COOKIE, &browser.cookie)
        .header("x-csrf-token", &browser.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(step.to_string()))
        .unwrap();
    fixture.app.clone().oneshot(request).await.unwrap()
}

async fn console_advance(fixture: &Fixture, browser: &Browser, step: Value, next: &str) {
    let response = console_post(fixture, browser, fixture.origin, step).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(console_state(fixture, browser).await["step"], next);
}

#[tokio::test]
async fn the_first_start_leads_to_the_console_unless_turned_off() {
    let classic = Fixture::new().await;
    let response = get(&classic.app, LAN, SETUP_API, None).await;
    assert_problem(response, StatusCode::SERVICE_UNAVAILABLE, "setup_required").await;
    redirect(get(&classic.app, LAN, "/console/", None).await, "/setup");

    let fixture = Fixture::console().await;
    let page = get(&fixture.app, LAN, "/console/", None).await;
    assert_ne!(page.status(), StatusCode::SEE_OTHER);
    let other = get(&fixture.app, LAN, "/api/v1/account", None).await;
    assert_problem(other, StatusCode::SERVICE_UNAVAILABLE, "setup_required").await;
    redirect(get(&fixture.app, LAN, "/", None).await, "/console/");
    fixture.open().await;

    // Over plain HTTP, neither the console nor its route is served.
    let response = get(&fixture.plain, LAN, "/console/", None).await;
    assert_https_refusal(&assert_status(response, StatusCode::FORBIDDEN).await, "192.0.2.10");
    let response = get(&fixture.plain, LAN, SETUP_API, None).await;
    assert_problem(response, StatusCode::FORBIDDEN, "setup_https_required").await;
}

#[tokio::test]
async fn console_setup_takes_the_code_and_completes_only_once() {
    let fixture = Fixture::console().await;
    let (browser, state) = console_open(&fixture).await;
    assert_eq!(state["step"], "code");

    let code = fixture.code();
    let unlock = json!({"step": "code", "code": code.expose(), "lang": "fr"});
    let early = console_post(&fixture, &browser, LAN, json!({"step": "role", "role": "server"})).await;
    assert_problem(early, StatusCode::FORBIDDEN, "setup_forbidden").await;
    let guess = json!({"step": "code", "code": "example-wrong-code"});
    let wrong = console_post(&fixture, &browser, LAN, guess).await;
    assert_problem(wrong, StatusCode::FORBIDDEN, "setup_code_invalid").await;
    let elsewhere = console_post(&fixture, &browser, PUBLIC, unlock.clone()).await;
    assert_problem(elsewhere, StatusCode::FORBIDDEN, "setup_forbidden").await;
    let forged = Browser {
        cookie: browser.cookie.clone(),
        csrf: "example-forged-token".into(),
        html: String::new(),
    };
    let forged = console_post(&fixture, &forged, LAN, unlock.clone()).await;
    assert_problem(forged, StatusCode::FORBIDDEN, "setup_forbidden").await;
    assert_eq!(console_state(&fixture, &browser).await["step"], "code");
    fixture.assert_not_configured().await;

    console_advance(&fixture, &browser, unlock.clone(), "role").await;
    console_advance(&fixture, &browser, json!({"step": "role", "role": "server"}), "account").await;
    let short = json!({"step": "account", "email": EMAIL, "password": "short", "time_zone": "Europe/Paris"});
    let short = console_post(&fixture, &browser, LAN, short).await;
    let short = json_body(short, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(short["errors"][0]["field"], "password");
    let account = json!({"step": "account", "email": EMAIL, "password": PASSWORD, "time_zone": "Europe/Paris"});
    console_advance(&fixture, &browser, account, "organisation").await;
    let organisation = json!({"step": "organisation", "organisation": ORGANISATION});
    console_advance(&fixture, &browser, organisation, "review").await;
    let state = console_state(&fixture, &browser).await;
    assert_eq!(state["review"]["email"], EMAIL);
    assert_eq!(state["review"]["public_url"], LAN);
    assert!(!state.to_string().contains(PASSWORD));
    fixture.assert_not_configured().await;

    let response = console_post(&fixture, &browser, LAN, json!({"step": "review"})).await;
    assert_eq!(cookie(&response, SETUP_COOKIE), "__Host-sp_setup=");
    let completed = json_body(response, StatusCode::OK).await;
    assert_eq!(completed["destination"], format!("{LAN}/console/?lang=fr"));
    let settings = PlatformSettings::load(&fixture.store, &fixture.key).await.unwrap();
    assert_administration(&fixture, &settings).await;

    let configured = json!({"configured": true, "destination": "/console/"});
    let response = get(&fixture.app, LAN, SETUP_API, None).await;
    assert_eq!(json_body(response, StatusCode::OK).await, configured);
    let response = console_post(&fixture, &browser, LAN, unlock).await;
    assert_eq!(json_body(response, StatusCode::OK).await, configured);
}

#[tokio::test]
async fn console_setup_shows_nothing_entered_to_another_browser() {
    let fixture = Fixture::console().await;
    let (first, _) = console_open(&fixture).await;
    let code = fixture.code();
    let unlock = json!({"step": "code", "code": code.expose(), "lang": "fr"});
    console_advance(&fixture, &first, unlock.clone(), "role").await;
    console_advance(&fixture, &first, json!({"step": "role", "role": "server"}), "account").await;
    let account = json!({"step": "account", "email": EMAIL, "password": PASSWORD, "time_zone": "Europe/Paris"});
    console_advance(&fixture, &first, account, "organisation").await;

    let (second, state) = console_open(&fixture).await;
    assert_eq!(state["resume"], true);
    assert_eq!(state["step"], "code");
    for entered in ["values", "review", "has_password", "furthest_step"] {
        assert!(state.get(entered).is_none(), "{entered} shown to another browser");
    }
    let organisation = json!({"step": "organisation", "organisation": ORGANISATION});
    let response = console_post(&fixture, &second, LAN, organisation).await;
    assert_problem(response, StatusCode::FORBIDDEN, "setup_other_browser").await;

    console_advance(&fixture, &second, unlock, "organisation").await;
    assert_eq!(console_state(&fixture, &first).await["resume"], true);
    fixture.assert_not_configured().await;
}
