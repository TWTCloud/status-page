//! The subscribers of a page. Their addresses are personal: reading them takes the right to
//! manage the page.

use super::manage_pages::{no_store, ApiResult, Input, Problem, ReadAccess, WriteAccess};
use crate::store::pages::{SubscriberList, SubscriptionSettings, SubscriptionView};
use crate::subscribers::sms::{GatewayInput, GatewayView, Invitation};
use crate::subscribers::Subscribers;
use crate::target_policy::Targets;
use axum::extract::{Extension, Path, State};
use axum::http::{StatusCode, Uri};
use axum::routing::{delete, get};
use axum::{middleware, Json, Router};
use serde::Deserialize;

const PAGE_SIZE: usize = 100;

pub(super) fn router(subscribers: Subscribers) -> Router {
    Router::new()
        .route("/api/v1/pages/{page}/subscriptions", get(read).put(update))
        .route("/api/v1/pages/{page}/subscribers", get(list).post(invite))
        .route("/api/v1/pages/{page}/subscribers/{subscriber}", delete(erase))
        .route("/api/v1/sms-gateway", get(gateway).put(set_gateway))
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
    kind: Option<Kind>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Email,
    Sms,
}

async fn list(
    WriteAccess(scope, _): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path(page): Path<i64>,
    uri: Uri,
) -> ApiResult<Json<SubscriberList>> {
    let Cursor { cursor, limit, kind } = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| Problem::status(StatusCode::UNPROCESSABLE_ENTITY))?;
    let limit = limit.unwrap_or(PAGE_SIZE).clamp(1, PAGE_SIZE);
    Ok(Json(
        subscribers
            .list(
                &scope,
                page,
                cursor.unwrap_or(0),
                limit,
                matches!(kind, Some(Kind::Sms)),
            )
            .await?,
    ))
}

async fn invite(
    WriteAccess(scope, actor): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path(page): Path<i64>,
    Input(invitation): Input<Invitation>,
) -> ApiResult<StatusCode> {
    let queued = subscribers.invite_sms(scope, actor, page, invitation).await?;
    Ok(if queued {
        StatusCode::ACCEPTED
    } else {
        StatusCode::TOO_MANY_REQUESTS
    })
}

async fn gateway(
    ReadAccess(scope): ReadAccess,
    State(subscribers): State<Subscribers>,
) -> ApiResult<Json<Option<GatewayView>>> {
    Ok(Json(subscribers.sms_gateway(scope).await?))
}

async fn set_gateway(
    ReadAccess(scope): ReadAccess,
    State(subscribers): State<Subscribers>,
    Extension(targets): Extension<Targets>,
    Input(input): Input<GatewayInput>,
) -> ApiResult<StatusCode> {
    subscribers.set_sms_gateway(scope, input, targets).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn erase(
    WriteAccess(scope, actor): WriteAccess,
    State(subscribers): State<Subscribers>,
    Path((page, subscriber)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    subscribers.remove(&scope, actor, page, subscriber).await?;
    Ok(StatusCode::NO_CONTENT)
}
