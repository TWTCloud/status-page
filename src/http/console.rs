//! The React administration console, embedded from `console/dist` and served under `/console/`.
//! It is where `/`, the first start and account mail lead. `TWT_STATUS_CONSOLE=0` leaves only the
//! server-rendered administration, which stays under `/app` either way.

use super::admin::embedded_asset;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;

include!(concat!(env!("OUT_DIR"), "/console_files.rs"));

const ENABLE_ENV: &str = "TWT_STATUS_CONSOLE";
const VERSION_SLOT: &str = "__TWT_STATUS_VERSION__";
const SOURCE_SLOT: &str = "__TWT_STATUS_SOURCE__";
pub(crate) const HOME: &str = "/console/";

/// Whether this build has the console and the operator kept it.
pub(crate) fn enabled() -> bool {
    !FILES.is_empty() && !turned_off(crate::former_name::var(ENABLE_ENV).ok().as_deref())
}

fn turned_off(value: Option<&str>) -> bool {
    matches!(value, Some("0" | "false"))
}

/// No routes at all unless enabled and built.
pub(super) fn routes<S>(enabled: bool, files: &'static [(&'static str, &'static [u8])]) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    if !enabled || files.is_empty() {
        return Router::new();
    }
    Router::new()
        .route("/console", get(|| async { Redirect::permanent(HOME) }))
        .route(HOME, get(move || async move { file(files, "index.html") }))
        .route(
            "/console/{*path}",
            get(move |Path(path): Path<String>| async move { file(files, &path) }),
        )
}

fn file(files: &'static [(&'static str, &'static [u8])], path: &str) -> Response {
    let Some((name, bytes)) = files.iter().copied().find(|(name, _)| *name == path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if name == "index.html" {
        // The signature under the sign-in screen shows both before there is a session.
        let page = String::from_utf8_lossy(bytes)
            .replace(VERSION_SLOT, crate::updates::installed_version())
            .replace(SOURCE_SLOT, crate::updates::SOURCE_URL);
        return ([(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")], page).into_response();
    }
    let content_type = match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };
    embedded_asset(content_type, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request};
    use tower::ServiceExt;

    const BUILT: &[(&str, &[u8])] = &[
        ("assets/app.js", b"export {}"),
        (
            "index.html",
            b"<meta content=\"__TWT_STATUS_VERSION__\"><meta content=\"__TWT_STATUS_SOURCE__\">",
        ),
    ];

    async fn get(router: Router, path: &str) -> Response {
        router
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[test]
    fn only_the_operator_turns_it_off() {
        for (value, off) in [
            (None, false),
            (Some("1"), false),
            (Some("0"), true),
            (Some("false"), true),
        ] {
            assert_eq!(turned_off(value), off, "{value:?}");
        }
    }

    #[tokio::test]
    async fn serves_nothing_until_enabled() {
        for router in [routes(false, BUILT), routes(true, &[])] {
            assert_eq!(get(router, "/console/").await.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn serves_the_page_with_the_version_the_source_and_its_assets() {
        let page = get(routes(true, BUILT), "/console/").await;
        assert_eq!(page.status(), StatusCode::OK);
        let body = to_bytes(page.into_body(), 4096).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains(crate::updates::installed_version()), "{body}");
        assert!(body.contains(crate::updates::SOURCE_URL), "{body}");
        assert!(!body.contains("__TWT_STATUS"));

        let script = get(routes(true, BUILT), "/console/assets/app.js").await;
        assert_eq!(script.headers()[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
        let missing = get(routes(true, BUILT), "/console/assets/other.js").await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
