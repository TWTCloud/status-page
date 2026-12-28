//! The requests a visitor of a status page may send. Each answers the same whether or not the
//! address is known, and nothing here responds to a GET: mail software opens the links it receives.

use super::public_pages::Admitted;
use crate::error::Error;
use crate::public_json::error_response;
use crate::subscribers::{Request as Subscription, Subscribers, Visit};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{post, MethodRouter};
use axum::{Json, Router};
use serde::Deserialize;
use std::collections::HashMap;

const MAX_BODY: usize = 8 * 1024;

#[derive(Clone)]
struct Visitors {
    subscribers: Subscribers,
    /// The one other origin that may show the form: the static host of the page files.
    origin: HeaderValue,
}

pub(super) fn router(subscribers: Subscribers) -> Router {
    let origin = subscribers.page_origin().origin().ascii_serialization();
    let visitors = Visitors {
        subscribers,
        origin: HeaderValue::from_str(&origin).expect("an ASCII origin"),
    };
    let mut router = Router::new();
    for prefix in ["", "/p/{slug}"] {
        router = router
            .route(&format!("{prefix}/subscriptions"), visitor_route(post(request)))
            .route(&format!("{prefix}/subscriptions/confirm"), visitor_route(post(confirm)))
            .route(
                &format!("{prefix}/subscriptions/{{token}}/leave"),
                visitor_route(post(leave)),
            );
    }
    router.layer(DefaultBodyLimit::max(MAX_BODY)).with_state(visitors)
}

fn visitor_route(route: MethodRouter<Visitors>) -> MethodRouter<Visitors> {
    route
        .options(preflight)
        .fallback(|| async { crate::public_json::method_not_allowed() })
}

type Params = Path<HashMap<String, String>>;

fn visit(input: Admitted, params: &HashMap<String, String>) -> Visit {
    Visit {
        host: input.host,
        slug: params.get("slug").cloned(),
        client: input.client,
    }
}

async fn request(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(params): Params,
    body: Result<Json<Subscription>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return visitors.answer(Err(Error::Validation(Vec::new())), StatusCode::ACCEPTED);
    };
    let result = visitors.subscribers.request(visit(input, &params), body).await;
    visitors.answer(result, StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    token: String,
}

async fn confirm(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(params): Params,
    body: Result<Json<Confirmation>, JsonRejection>,
) -> Response {
    let Ok(Json(Confirmation { token })) = body else {
        return visitors.answer(Err(Error::Validation(Vec::new())), StatusCode::NO_CONTENT);
    };
    let result = visitors.subscribers.confirm(visit(input, &params), token).await;
    visitors.answer(result, StatusCode::NO_CONTENT)
}

/// Mail clients call this address themselves (RFC 8058). The body they send adds nothing.
async fn leave(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(mut params): Params,
) -> Response {
    let token = params.remove("token").unwrap_or_default();
    let result = visitors.subscribers.leave(visit(input, &params), token).await;
    visitors.answer(result, StatusCode::NO_CONTENT)
}

async fn preflight(State(visitors): State<Visitors>) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    visitors.allow(headers);
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("POST"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    response
}

impl Visitors {
    fn answer(&self, result: crate::error::Result<()>, success: StatusCode) -> Response {
        let mut response = match result {
            Ok(()) => success.into_response(),
            Err(error) => error_response(error),
        };
        let headers = response.headers_mut();
        self.allow(headers);
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
        response
    }

    fn allow(&self, headers: &mut HeaderMap) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, self.origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("origin"));
    }
}
