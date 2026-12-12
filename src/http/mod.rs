use crate::store::Store;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

pub mod admin;
mod push;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
}

pub fn router(state: AppState) -> Router {
    let admin = admin::AdminState::new(state.store.clone());
    router_with_admin(state, admin)
}

/// Assemble the service with configured administration adapters.
pub fn router_with_admin(state: AppState, admin: admin::AdminState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route(
            "/api/v1/monitors/{id}/heartbeats",
            axum::routing::post(push::heartbeat).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .with_state(state)
        .merge(admin::router(admin))
}

#[derive(Serialize)]
struct Health {
    database: &'static str,
}

async fn healthz(State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    if state.store.check().await.is_ok() {
        (StatusCode::OK, Json(Health { database: "ok" }))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(Health { database: "error" }))
    }
}
