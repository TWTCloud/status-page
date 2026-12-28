//! The subscribers of a page. Their addresses are personal: reading them takes the right to
//! manage the page.

use super::manage_pages::{no_store, ApiResult, Input, Problem, ReadAccess, WriteAccess};
use crate::store::pages::{SubscriberList, SubscriptionSettings, SubscriptionView};
use crate::subscribers::Subscribers;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::routing::{delete, get};
use axum::{middleware, Json, Router};
use serde::Deserialize;

const PAGE_SIZE: usize = 100;

pub(super) fn router(subscribers: Subscribers) -> Router {
    Router::new()
        .route("/api/v1/pages/{page}/subscriptions", get(read).put(update))
        .route("/api/v1/pages/{page}/subscribers", get(list))
        .route("/api/v1/pages/{page}/subscribers/{subscriber}", delete(erase))
        .layer(middleware::from_fn(no_store))
        .with_state(subscribers)
}

async fn read(
    ReadAccess(scope): ReadAccess,
    State(subscribers): State<Subscribers>,
    Path(page): Path<i64>,
) -> ApiResult<Json<SubscriptionView>> {
    Ok(Json(subscribers.settings(&scope, page).await?))
}

async fn update(
    WriteAccess(scope, actor): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path(page): Path<i64>,
    Input(settings): Input<SubscriptionSettings>,
) -> ApiResult<Json<SubscriptionView>> {
    Ok(Json(subscribers.set_settings(&scope, actor, page, settings).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    cursor: Option<i64>,
    limit: Option<usize>,
}

async fn list(
    WriteAccess(scope, _): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path(page): Path<i64>,
    uri: Uri,
) -> ApiResult<Json<SubscriberList>> {
    let Cursor { cursor, limit } = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| Problem::status(StatusCode::UNPROCESSABLE_ENTITY))?;
    let limit = limit.unwrap_or(PAGE_SIZE).clamp(1, PAGE_SIZE);
    Ok(Json(subscribers.list(&scope, page, cursor.unwrap_or(0), limit).await?))
}

async fn erase(
    WriteAccess(scope, actor): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path((page, subscriber)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    subscribers.remove(&scope, actor, page, subscriber).await?;
    Ok(StatusCode::NO_CONTENT)
}
