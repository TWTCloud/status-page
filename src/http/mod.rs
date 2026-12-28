use crate::error::{Context, Error, Result};
use crate::probe::{restricted_client, tls};
use crate::store::Store;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Serialize;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

pub mod admin;
pub mod agents;
pub(crate) mod console;
mod custom_domains;
mod manage_domains;
pub mod manage_incidents;
pub mod manage_pages;
mod manage_status;
mod manage_subscribers;
mod public_pages;
mod public_subscriptions;
mod push;
pub mod setup;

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
    base_router(state).merge(admin::router(admin))
}

/// Mount Phase 3 on the same HTTP service and administration guards.
pub fn router_with_phase3(state: AppState, admin: admin::AdminState, phase3: &crate::phase3::Phase3) -> Router {
    let store = state.store.clone();
    custom_domains::sort_by_host(phase3_router(state, admin, phase3, Vec::new()), store, phase3)
}

pub(crate) fn router_with_collectors(
    state: AppState,
    admin: admin::AdminState,
    phase3: &crate::phase3::Phase3,
    collectors: Arc<crate::store::collectors::CollectorStore>,
    changed: Arc<Notify>,
) -> Result<Router> {
    let agent_routes = agents::router(
        admin.clone(),
        collectors.clone(),
        collectors.clone(),
        collectors.clone(),
    )
    .or_code("cannot initialize agent routes")?
    .merge(agents::pairing_router(collectors))
    .layer(middleware::from_fn(move |request: Request, next: Next| {
        let changed = changed.clone();
        async move {
            let reply = next.run(request).await;
            if reply.status().is_success() || reply.status() == StatusCode::NOT_MODIFIED {
                changed.notify_one();
            }
            reply
        }
    }));
    let store = state.store.clone();
    let instance = phase3_router(state, admin, phase3, agents::openapi())
        .merge(agent_routes)
        .layer(middleware::from_fn_with_state(home(console::enabled()), server_home));
    Ok(custom_domains::sort_by_host(instance, store, phase3))
}

const fn home(with_console: bool) -> &'static str {
    if with_console {
        console::HOME
    } else {
        "/app"
    }
}

async fn server_home(State(home): State<&'static str>, request: Request, next: Next) -> Response {
    let root = request.uri().path() == "/" && matches!(*request.method(), Method::GET | Method::HEAD);
    let response = next.run(request).await;
    if root && response.status() == StatusCode::NOT_FOUND {
        return Redirect::to(home).into_response();
    }
    response
}

fn phase3_router(
    state: AppState,
    admin: admin::AdminState,
    phase3: &crate::phase3::Phase3,
    mut operations: Vec<admin::OpenApiOperation>,
) -> Router {
    let management = manage_status::router(
        &admin,
        phase3.pages.clone(),
        phase3.incidents.clone(),
        phase3.public.page_origin().clone(),
        phase3.domains.clone(),
        phase3.subscribers(),
        phase3.public.suppliers.clone(),
    );
    let public = public_pages::router(
        phase3.public.clone(),
        phase3.subscribers(),
        phase3.ingress.clone(),
        phase3.snapshots.as_ref().map(|job| job.reader()),
    );
    operations.extend(manage_status::openapi());
    operations.extend(public_subscriptions::openapi());
    base_router(state)
        .merge(admin::router_with_operations(
            admin.with_status_admin(phase3),
            operations,
        ))
        .merge(management)
        .merge(public)
}

/// Serve only the revocable frozen projection from a separately routed process.
pub fn snapshot_gateway(phase3: &crate::phase3::Phase3) -> Result<Router> {
    let job = phase3
        .snapshots
        .as_ref()
        .ok_or(Error::Code("public snapshots are not configured"))?;
    Ok(public_pages::snapshot_gateway(job.reader(), phase3.ingress.clone()))
}

fn base_router(state: AppState) -> Router {
    Router::new()
        .route(HEALTH_PATH, get(healthz))
        .route(
            "/api/v1/monitors/{id}/heartbeats",
            axum::routing::post(push::heartbeat).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .with_state(state)
}

#[derive(Clone)]
pub struct ProjectionHealth {
    pub phase3: Arc<crate::phase3::Phase3>,
    pub backup: Option<Arc<crate::backup::BackupJob>>,
}

#[derive(Serialize)]
struct Health {
    database: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup: Option<crate::backup::BackupReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<crate::public_snapshot::SnapshotReport>,
}

async fn healthz(
    State(state): State<AppState>,
    projections: Option<Extension<ProjectionHealth>>,
) -> (StatusCode, Json<Health>) {
    let (status, database) = if state.store.check().await.is_ok() {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "error")
    };
    let (backup, snapshot) = projections.map_or((None, None), |Extension(projections)| {
        (
            projections.backup.as_ref().map(|job| job.report()),
            projections.phase3.snapshot_report(),
        )
    });
    (
        status,
        Json(Health {
            database,
            backup,
            snapshot,
        }),
    )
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
