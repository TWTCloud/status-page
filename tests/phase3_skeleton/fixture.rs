use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{routing::get, Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

pub const SECOND_PAGE: &str = "second+page/=?";
pub const COPY: &str = "<strong data-public-canary>Public copy & text</strong>";
pub const LOGO: &str = "/p/exemple/branding/logo/example";

pub struct Fixture {
    pub data: Value,
    pub summary_status: AtomicU16,
    published_summary: Mutex<Option<Value>>,
    pub history_status: u16,
    pub hold_summary: bool,
    pub summary_gate: Notify,
    pub frozen_at: Option<&'static str>,
    embed_id: &'static str,
    embed: Value,
    requests: Mutex<Vec<(String, bool)>>,
    /// Serves page files that read their data from this origin.
    data_origin: Option<String>,
    /// The page shown at the root of page files hosted away from their data.
    root_page: Option<&'static str>,
    /// Lets pages on other origins read every response, as the server does.
    pub cross_origin: bool,
    unlisted: AtomicBool,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            data: serde_json::from_str(include_str!("../../docs/mockups/status/data/example.json")).unwrap(),
            summary_status: AtomicU16::new(200),
            published_summary: Mutex::default(),
            history_status: 200,
            hold_summary: false,
            summary_gate: Notify::new(),
            frozen_at: None,
            embed_id: "produit",
            embed: serde_json::from_str(include_str!("../../docs/mockups/status/data/group.json")).unwrap(),
            requests: Mutex::default(),
            data_origin: None,
            root_page: None,
            cross_origin: false,
            unlisted: AtomicBool::new(false),
        }
    }
}

impl Fixture {
    pub fn with_history_status(history_status: u16) -> Self {
        Self {
            history_status,
            ..Self::default()
        }
    }

    pub fn with_held_summary() -> Self {
        Self {
            hold_summary: true,
            ..Self::default()
        }
    }

    pub fn with_snapshot(at: &'static str) -> Self {
        Self {
            frozen_at: Some(at),
            ..Self::default()
        }
    }

    /// The `index.html` that `export-shell` writes, with its data on `data_origin`.
    pub fn page_files_for(data_origin: &str, root_page: Option<&'static str>) -> Self {
        Self {
            data_origin: Some(data_origin.to_owned()),
            root_page,
            ..Self::default()
        }
    }

    pub fn with_embed(embed_id: &'static str, embed: Value) -> Self {
        Self {
            embed_id,
            embed,
            ..Self::default()
        }
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn has_credentials(&self, path: &str) -> bool {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .any(|(uri, has)| uri == path && *has)
    }

    /// Marks every later response as data of an unlisted page.
    pub fn unlist(&self) {
        self.unlisted.store(true, Ordering::Relaxed);
    }

    pub fn summary_fails(&self, status: u16) {
        self.summary_status.store(status, Ordering::Relaxed);
    }

    /// Replaces the live overview while frozen copies keep serving `data`.
    pub fn publish_summary(&self, summary: Value) {
        *self.published_summary.lock().unwrap() = Some(summary);
    }

    fn live_summary(&self) -> Value {
        let published = self.published_summary.lock().unwrap();
        published.clone().unwrap_or_else(|| self.data["summary"].clone())
    }

    fn detail(&self, id: &str) -> Response {
        for document in ["summary", "incidents"] {
            for collection in ["incidents", "scheduled_maintenances"] {
                for event in self.data[document][collection].as_array().unwrap() {
                    if event["id"] == id {
                        return Json(json!({ "page": self.data[document]["page"], "incident": event })).into_response();
                    }
                }
            }
        }
        StatusCode::NOT_FOUND.into_response()
    }

    async fn index(&self) -> Response {
        match &self.data_origin {
            Some(api) => {
                let html = twt_status::page_files::index_html(api, self.root_page).unwrap();
                ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
            }
            None => asset("index.html").await,
        }
    }

    fn archive(&self, uri: &Uri) -> Response {
        let query = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
        let params: std::collections::HashMap<_, _> = query.into_owned().collect();
        let month = params.get("month").map(String::as_str).unwrap_or_default();
        let mut list = self.data["incidents"].clone();
        for (collection, field) in [("incidents", "created_at"), ("scheduled_maintenances", "scheduled_for")] {
            list[collection]
                .as_array_mut()
                .unwrap()
                .retain(|event| event[field].as_str().unwrap().starts_with(month));
        }
        if month == "2026-11" {
            if params.get("cursor").is_some_and(|cursor| cursor == SECOND_PAGE) {
                list["incidents"] = json!([]);
            } else {
                list["scheduled_maintenances"] = json!([]);
                list["next_cursor"] = json!(SECOND_PAGE);
            }
        }
        Json(list).into_response()
    }
}

pub struct Site {
    pub origin: String,
    pub fixture: Arc<Fixture>,
    server: JoinHandle<()>,
}

impl Site {
    pub async fn start(fixture: Fixture) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let fixture = Arc::new(fixture);
        let router = Router::new().fallback(get(serve)).with_state(fixture.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            origin,
            fixture,
            server,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(State(fixture): State<Arc<Fixture>>, uri: Uri, headers: HeaderMap) -> Response {
    fixture.requests.lock().unwrap().push((
        uri.to_string(),
        headers.contains_key(header::COOKIE) || headers.contains_key(header::AUTHORIZATION),
    ));
    let mut response = respond(&fixture, &uri).await;
    let headers = response.headers_mut();
    if fixture.cross_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("x-robots-tag"),
        );
    }
    if fixture.unlisted.load(Ordering::Relaxed) {
        headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    }
    response
}

async fn respond(fixture: &Fixture, uri: &Uri) -> Response {
    let path = uri.path();
    if let Some(name) = path.strip_prefix("/public-status/") {
        return asset(name).await;
    }
    let path = path.strip_prefix("/p/exemple").unwrap_or(path);
    match path {
        "/summary.json" => {
            if fixture.hold_summary {
                fixture.summary_gate.notified().await;
            }
            let status = StatusCode::from_u16(fixture.summary_status.load(Ordering::Relaxed)).unwrap();
            (status, Json(fixture.live_summary())).into_response()
        }
        "/history.json" => {
            let status = StatusCode::from_u16(fixture.history_status).unwrap();
            (status, Json(fixture.data["history"].clone())).into_response()
        }
        "/branding/logo/example" => (
            [(header::CONTENT_TYPE, "image/png")],
            STANDARD
                .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNQSOgDAAGyAQ9IFK7eAAAAAElFTkSuQmCC")
                .unwrap(),
        )
            .into_response(),
        "/incidents.json" => fixture.archive(uri),
        "/snapshot/manifest.json" => match fixture.frozen_at {
            Some(at) => {
                let generated = at.parse::<jiff::Timestamp>().unwrap();
                let expires_at = (generated + jiff::SignedDuration::from_hours(24))
                    .strftime("%Y-%m-%dT%H:%M:%SZ")
                    .to_string();
                Json(json!({
                    "generation": "00000000-0000-4000-8000-000000000001",
                    "generated_at": at,
                    "expires_at": expires_at,
                }))
                .into_response()
            }
            None => StatusCode::NOT_FOUND.into_response(),
        },
        "/snapshot/00000000-0000-4000-8000-000000000001/summary.json" => {
            Json(fixture.data["summary"].clone()).into_response()
        }
        "/snapshot/00000000-0000-4000-8000-000000000001/history.json" => {
            Json(fixture.data["history"].clone()).into_response()
        }
        "/response-times.json" | "/snapshot/00000000-0000-4000-8000-000000000001/response-times.json" => {
            let key = if path.starts_with("/snapshot/") {
                "frozen_response_times"
            } else {
                "response_times"
            };
            fixture.data.get(key).map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |document| Json(document.clone()).into_response(),
            )
        }
        "/components/produit.json" | "/components/api.json" => (
            [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
            Json(fixture.embed.clone()),
        )
            .into_response(),
        "/seed" => axum::response::Html("<!doctype html><title>Fixture</title>").into_response(),
        "/embed" => axum::response::Html(format!(
            r#"<!doctype html><html lang="fr"><head><title>Footer fixture</title>
            <script src="/public-status/widget.js" defer></script></head><body>
            <footer><a href="/p/exemple/" data-status-widget="/p/exemple/components/{}.json">
            <span data-widget-label>Consulter l’état des services</span></a></footer>
            </body></html>"#,
            fixture.embed_id
        ))
        .into_response(),
        "" | "/" | "/history" | "/history/" => fixture.index().await,
        path if path.starts_with("/incidents/") => {
            if let Some(id) = path.trim_start_matches("/incidents/").strip_suffix(".json") {
                fixture.detail(id)
            } else {
                fixture.index().await
            }
        }
        // Static hosting answers every other path with the page files.
        _ if fixture.data_origin.is_some() => fixture.index().await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn asset(name: &str) -> Response {
    let content_type = match name {
        "index.html" => "text/html; charset=utf-8",
        "status.css" | "ui-tokens.css" => "text/css; charset=utf-8",
        "hanken-grotesk-latin.woff2" => "font/woff2",
        "status.js" | "i18n.js" | "source.js" | "subscribe.js" | "widget.js" | "theme.js" | "appearance.js" => {
            "text/javascript; charset=utf-8"
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let directory = if name.ends_with(".woff2") {
        "web/fonts"
    } else {
        "web/public-status"
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory).join(name);
    match tokio::fs::read(path).await {
        Ok(content) => ([(header::CONTENT_TYPE, content_type)], content).into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND.into_response(),
        Err(error) => panic!("read skeleton asset {name}: {error}"),
    }
}
