use super::session::{is_https, setup_origin, SetupTls};
use crate::http::admin::{admin_headers, asset_handler, Locale, Shell, Zone};
use crate::http::console;
use askama::Template;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{middleware, Extension, Json, Router};
use serde::Serialize;
use std::sync::{Arc, Mutex};

/// The console's reading of the status page, which tells no more than the page does.
const REPORT_PATH: &str = "/api/v1/collector";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectorSetupError {
    Address,
    Code,
    Connection,
    Storage,
}

impl CollectorSetupError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Address => "setup.error.server_url",
            Self::Code => "setup.error.pairing_code",
            Self::Connection => "setup.error.collector_connection",
            Self::Storage => "setup.error.collector_storage",
        }
    }
}

#[derive(Clone, Copy)]
pub enum ContactIssue {
    Refused,
    Unreachable,
    Failed,
}

impl ContactIssue {
    fn message(self) -> &'static str {
        match self {
            Self::Refused => "setup.collector.key_refused",
            Self::Unreachable => "setup.error.collector_connection",
            Self::Failed => "setup.collector.failed",
        }
    }
}

#[derive(Clone, Default)]
pub struct Contact(Arc<Mutex<ContactReport>>);

#[derive(Clone, Default)]
struct ContactReport {
    last_contact: Option<i64>,
    monitors: usize,
    issue: Option<ContactIssue>,
}

impl Contact {
    pub fn received(&self, now: i64, monitors: Option<usize>) {
        let mut report = self.0.lock().unwrap_or_else(|error| error.into_inner());
        report.last_contact = Some(now);
        report.issue = None;
        if let Some(monitors) = monitors {
            report.monitors = monitors;
        }
    }

    pub fn failed(&self, issue: ContactIssue) {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).issue = Some(issue);
    }
}

#[derive(Clone)]
struct Status {
    server: Option<String>,
    locale: Option<Locale>,
    contact: Contact,
    error: Option<CollectorSetupError>,
}

#[derive(Template)]
#[template(path = "admin/collector_status.html")]
struct StatusPage<'a> {
    shell: Shell<'a>,
    server: &'a str,
    last_contact: Option<String>,
    monitors: String,
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct ConsoleReport {
    locale: &'static str,
    server: Option<String>,
    last_contact: Option<String>,
    monitors: usize,
    /// Already in the language of `locale`.
    error: Option<String>,
}

/// What the page and the console both tell, in the collector's language or else the browser's.
struct Reading {
    locale: Locale,
    last_contact: Option<String>,
    monitors: usize,
    error: Option<&'static str>,
}

impl Status {
    fn read(&self, headers: &HeaderMap) -> Reading {
        let locale = self.locale.unwrap_or_else(|| Locale::from_accept_language(headers));
        let report = self.contact.0.lock().unwrap_or_else(|error| error.into_inner()).clone();
        Reading {
            locale,
            last_contact: report.last_contact.and_then(|at| locale.format_datetime(at, Zone::UTC)),
            monitors: report.monitors,
            error: self
                .error
                .map(CollectorSetupError::message)
                .or_else(|| report.issue.map(ContactIssue::message)),
        }
    }
}

pub fn collector_status_routes(
    server: Option<String>,
    locale: Option<Locale>,
    contact: Contact,
    error: Option<CollectorSetupError>,
) -> Router {
    let status = Status {
        server,
        locale,
        contact,
        error,
    };
    routes(status, console::enabled(), console::FILES)
}

fn routes(status: Status, with_console: bool, files: &'static [(&'static str, &'static [u8])]) -> Router {
    let mut https_only = Router::new().route("/collector", get(show_status));
    if !with_console {
        https_only = https_only.route("/", get(show_status));
    } else {
        https_only = https_only
            .route("/", get(|| async { Redirect::to(console::HOME) }))
            .route(REPORT_PATH, get(console_report))
            .merge(console::routes(true, files));
    }
    https_only
        .route_layer(middleware::from_fn(require_https))
        .route("/setup", get(|| async { Redirect::to("/collector") }))
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/assets/admin/{*asset}", get(asset_handler))
        .route_layer(middleware::from_fn(admin_headers))
        .with_state(status)
}

/// A collector has no accounts: what it says about itself is told over HTTPS only, and at an
/// address it can have.
async fn require_https(tls: Option<Extension<SetupTls>>, request: Request, next: Next) -> Response {
    if !is_https(tls.is_some(), request.headers()) || setup_origin(request.uri(), request.headers()).is_err() {
        return StatusCode::NOT_FOUND.into_response();
    }
    next.run(request).await
}

async fn show_status(State(status): State<Status>, headers: HeaderMap) -> Response {
    let reading = status.read(&headers);
    let locale = reading.locale;
    let page = StatusPage {
        shell: Shell {
            title: locale.text("setup.collector.title"),
            locale,
            home_href: "/collector",
            csrf_token: None,
        },
        server: status
            .server
            .as_deref()
            .unwrap_or_else(|| locale.text("common.unknown")),
        last_contact: reading.last_contact,
        monitors: locale.format_count(reading.monitors as u64),
        error: reading.error,
    };
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn console_report(State(status): State<Status>, headers: HeaderMap) -> Json<ConsoleReport> {
    let reading = status.read(&headers);
    Json(ConsoleReport {
        locale: reading.locale.code(),
        server: status.server,
        last_contact: reading.last_contact,
        monitors: reading.monitors,
        error: reading.error.map(|key| reading.locale.text(key).to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn last_contact_uses_the_admin_datetime_format() {
        const NOW: i64 = 1_797_242_400;
        let contact = Contact::default();
        contact.received(NOW, Some(3));
        let app = collector_status_routes(Some("https://status.example.com".into()), None, contact, None)
            .layer(Extension(SetupTls));

        for locale in [Locale::Fr, Locale::En] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/collector")
                        .header(header::HOST, "127.0.0.1:8787")
                        .header(header::ACCEPT_LANGUAGE, locale.code())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let html = std::str::from_utf8(&body).unwrap();
            let label = locale.text("setup.collector.contact");
            let (_, details) = html.split_once(&format!("<dt>{label}</dt><dd>")).unwrap();
            let (last_contact, _) = details.split_once("</dd>").unwrap();
            assert_eq!(last_contact.trim(), locale.format_datetime(NOW, Zone::UTC).unwrap());
        }
    }

    #[tokio::test]
    async fn the_console_reads_the_same_status_over_https_only() {
        const BUILT: &[(&str, &[u8])] = &[("index.html", b"console")];
        let contact = Contact::default();
        contact.received(1_797_242_400, Some(3));
        contact.failed(ContactIssue::Refused);
        let status = Status {
            server: Some("https://status.example.com".into()),
            locale: Some(Locale::Fr),
            contact,
            error: None,
        };
        let get = |app: &Router, path: &str| {
            let request = Request::builder()
                .uri(path)
                .header(header::HOST, "127.0.0.1:8787")
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(request)
        };

        let app = routes(status.clone(), true, BUILT);
        for path in [REPORT_PATH, "/console/"] {
            assert_eq!(get(&app, path).await.unwrap().status(), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(get(&app, "/healthz").await.unwrap().status(), StatusCode::OK);

        let app = app.layer(Extension(SetupTls));
        assert_eq!(get(&app, "/console/").await.unwrap().status(), StatusCode::OK);
        assert_eq!(get(&app, "/").await.unwrap().headers()[header::LOCATION], "/console/");
        assert_eq!(get(&app, "/collector").await.unwrap().status(), StatusCode::OK);
        let response = get(&app, REPORT_PATH).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            report,
            serde_json::json!({
                "locale": "fr",
                "server": "https://status.example.com",
                "last_contact": Locale::Fr.format_datetime(1_797_242_400, Zone::UTC),
                "monitors": 3,
                "error": Locale::Fr.text("setup.collector.key_refused"),
            })
        );

        let app = routes(status, false, BUILT).layer(Extension(SetupTls));
        for path in [REPORT_PATH, "/console/"] {
            assert_eq!(get(&app, path).await.unwrap().status(), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(get(&app, "/").await.unwrap().status(), StatusCode::OK);
    }
}
