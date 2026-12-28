//! The example page with an option turned on. It has its own path, so the other captures keep
//! their content.

use super::{body, Fixture, PUBLIC, PUBLIC_HOST};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::Value;
use tower::ServiceExt;

/// Serves `files` of the example page under `path`, with `edit` applied to its JSON documents.
pub(super) async fn copy(fixture: &mut Fixture, path: &str, files: &[&str], edit: impl Fn(&str, &mut Value)) {
    for &file in files {
        let mut request = fixture
            .request(Method::GET, &format!("{PUBLIC}/{file}"), None)
            .body(Body::empty())
            .unwrap();
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static(PUBLIC_HOST));
        let response = fixture.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{file}");
        let content_type = response.headers()[header::CONTENT_TYPE].clone();
        let mut content = body(response).await.to_vec();
        if file.ends_with(".json") {
            let mut document = serde_json::from_slice(&content).unwrap();
            edit(file, &mut document);
            content = serde_json::to_vec(&document).unwrap();
        }
        serve(fixture, &format!("{path}/{file}"), content_type, content);
    }
}

pub(super) fn serve(fixture: &mut Fixture, path: &str, content_type: HeaderValue, content: Vec<u8>) {
    let headers = HeaderMap::from_iter([(header::CONTENT_TYPE, content_type)]);
    let route = get(move || {
        let answer = (headers.clone(), content.clone());
        async move { answer.into_response() }
    });
    fixture.prepared = std::mem::take(&mut fixture.prepared).route(path, route);
}
