use crate::error::{Context, Error, Result};
use crate::probe::{restricted_client, tls};
use crate::store::Store;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

pub mod admin;
mod push;

const HEALTH_PATH: &str = "/healthz";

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
        .route(HEALTH_PATH, get(healthz))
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

/// Check the listening server from the same network namespace.
pub async fn healthcheck(listen: SocketAddr) -> Result<()> {
    let address = match listen {
        SocketAddr::V4(address) if address.ip().is_unspecified() => (Ipv4Addr::LOCALHOST, address.port()).into(),
        SocketAddr::V6(address) if address.ip().is_unspecified() => (Ipv6Addr::LOCALHOST, address.port()).into(),
        address => address,
    };
    let client = restricted_client(tls::client_config(false)).or_code("cannot configure health check")?;
    let response = client
        .get(format!("http://{address}{HEALTH_PATH}"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .or_code("cannot reach health endpoint")?;
    if response.status() != StatusCode::OK {
        return Err(Error::Code("health endpoint returned an unhealthy status"));
    }
    Ok(())
}
