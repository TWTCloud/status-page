//! The public page with its subscription form, and with the question that follows a link.

use super::{body, Fixture, Screen, KEY, PUBLIC, PUBLIC_HOST};
use aws_lc_rs::aead::{Aad, RandomizedNonceKey, AES_256_GCM};
use axum::body::Body;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use tower::ServiceExt;
use twt_status::store::Store;

const SUBSCRIPTIONS: &str = "/p/followed-services";

/// The same page as the overview. Only the offer differs, so the other captures keep their content.
pub(super) async fn prepare(fixture: &mut Fixture, store: &Store) {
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
        Screen::new("public-unsubscribe", leave_link(store).await).ready("form button"),
    ]);
}

/// The link of a message, sealed like the server seals it with the key of the fixture.
async fn leave_link(store: &Store) -> String {
    let (id, public_id): (i64, String) = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id, public_id FROM status_page WHERE org_id = 1 AND slug = ?1",
                [PUBLIC.trim_start_matches("/p/")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let key = RandomizedNonceKey::new(&AES_256_GCM, &KEY).unwrap();
    let mut subscriber = b"1".to_vec();
    let purpose = format!("page-subscriber:leave:v1:1:{id}");
    let nonce = key
        .seal_in_place_append_tag(Aad::from(purpose.as_bytes()), &mut subscriber)
        .unwrap();
    let token = URL_SAFE_NO_PAD.encode([nonce.as_ref().as_slice(), subscriber.as_slice()].concat());
    format!("/p/{public_id}/unsubscribe/{token}")
}
