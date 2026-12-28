//! The public page with its subscription form, and with the question that follows a link.

use super::{body, Fixture, Screen, PUBLIC, PUBLIC_HOST};
use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::Value;
use tower::ServiceExt;

const SUBSCRIPTIONS: &str = "/p/followed-services";

/// The same page as the overview. Only the offer differs, so the other captures keep their content.
pub(super) async fn prepare(fixture: &mut Fixture) {
    for file in ["", "summary.json", "history.json"] {
        let mut request = fixture
            .request(Method::GET, &format!("{PUBLIC}/{file}"), None)
            .body(Body::empty())
            .unwrap();
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static(PUBLIC_HOST));
        let response = fixture.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{file}");
        let headers = [(header::CONTENT_TYPE, response.headers()[header::CONTENT_TYPE].clone())];
        let mut content = body(response).await.to_vec();
        if file == "summary.json" {
            let mut summary: Value = serde_json::from_slice(&content).unwrap();
            summary["page"]["email_subscriptions"] = true.into();
            content = serde_json::to_vec(&summary).unwrap();
        }
        let route = get(move || {
            let answer = (headers.clone(), content.clone());
            async move { answer.into_response() }
        });
        fixture.prepared = std::mem::take(&mut fixture.prepared).route(&format!("{SUBSCRIPTIONS}/{file}"), route);
    }
    fixture.screens.extend([
        Screen::new("public-subscribe", format!("{SUBSCRIPTIONS}/")).ready("#email-subscription form"),
        Screen::new(
            "public-subscribe-confirm",
            format!("{SUBSCRIPTIONS}/#subscribe=example-confirmation"),
        )
        .ready("#subscription-link button"),
        Screen::new(
            "public-unsubscribe",
            format!("{SUBSCRIPTIONS}/#unsubscribe=example-confirmation"),
        )
        .ready("#subscription-link button"),
    ]);
}
