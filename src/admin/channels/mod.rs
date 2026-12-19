//! Organisation notification channels and their scoped administration routes.

mod api;
mod repo;
mod web;

pub use repo::OutboxDelivery;
pub(crate) use repo::create_initial_telegram;

use crate::http::admin::{embedded_asset, AdminState, ApiProblem, OpenApiOperation};
use axum::extract::{rejection::PathRejection, Path};
use axum::routing::{get, post};
use axum::Router;
use serde::{de::DeserializeOwned, Deserialize};

const API: &str = "/api/v1/notifications";
const API_ITEM: &str = "/api/v1/notifications/{id}";
const API_TEST: &str = "/api/v1/notifications/{id}/test";
const APP: &str = "/app/o/{slug}/notifications";
const APP_ITEM: &str = "/app/o/{slug}/notifications/{id}";

type ApiResult<T> = Result<T, ApiProblem>;
type ChannelPath = Result<Path<ChannelParams>, PathRejection>;

#[derive(Deserialize)]
struct ChannelParams {
    id: i64,
}

fn channel_id(path: ChannelPath) -> ApiResult<i64> {
    let Path(params) = path.map_err(|_| ApiProblem::not_found())?;
    if params.id < 1 {
        return Err(ApiProblem::not_found());
    }
    Ok(params.id)
}

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(API, get(api::list).post(api::create))
        .route(API_ITEM, get(api::detail).patch(api::update).delete(api::delete))
        .route(API_TEST, post(api::test))
        .route(APP, get(web::list).post(web::create))
        .route(APP_ITEM, get(web::edit).post(web::update))
        .route("/app/o/{slug}/notifications/{id}/test", post(web::test))
        .route("/app/o/{slug}/notifications/{id}/delete", post(web::delete))
        .route("/assets/admin/channels.js", get(|| async {
            embedded_asset("text/javascript; charset=utf-8", include_bytes!("../../../assets/admin/channels.js"))
        }))
}

pub fn openapi() -> Vec<OpenApiOperation> {
    api::openapi()
}

fn parse_query<T: DeserializeOwned>(query: Option<String>) -> ApiResult<T> {
    serde_urlencoded::from_str(query.as_deref().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_query"))
}
