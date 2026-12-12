use crate::store::Store;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

mod push;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route(
            "/api/v1/monitors/{id}/heartbeats",
            axum::routing::post(push::heartbeat).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .with_state(state)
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
