use super::session::{is_https, setup_origin, SetupTls};
use crate::http::admin::{admin_headers, asset_handler, Locale, Shell, Zone};
use askama::Template;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{middleware, Extension, Router};
use std::sync::{Arc, Mutex};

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

pub fn collector_status_routes(
    server: Option<String>,
    locale: Option<Locale>,
    contact: Contact,
    error: Option<CollectorSetupError>,
) -> Router {
    Router::new()
        .route("/", get(show_status))
        .route("/collector", get(show_status))
        .route("/setup", get(|| async { Redirect::to("/collector") }))
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/assets/admin/{*asset}", get(asset_handler))
        .route_layer(middleware::from_fn(admin_headers))
        .with_state(Status {
            server,
            locale,
            contact,
            error,
        })
}

async fn show_status(
    State(status): State<Status>,
    tls: Option<Extension<SetupTls>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !is_https(tls.is_some(), &headers) || setup_origin(&uri, &headers).is_err() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let locale = status.locale.unwrap_or_else(|| Locale::from_accept_language(&headers));
    let report = status
        .contact
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let page = StatusPage {
        shell: Shell {
            title: locale.text("setup.collector.title"),
            locale,
            home_href: "/collector",
            csrf_token: None,
        },
        server: status.server.as_deref().unwrap_or("—"),
        last_contact: report.last_contact.and_then(|at| locale.format_datetime(at, Zone::UTC)),
        monitors: locale.format_count(report.monitors as u64),
        error: status
            .error
            .map(CollectorSetupError::message)
            .or_else(|| report.issue.map(ContactIssue::message)),
    };
    match page.render() {
        Ok(html) => Html(html).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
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
}
