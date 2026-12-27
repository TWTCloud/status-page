//! State of one container, read from the Docker Engine API.

use super::{restricted_builder, tls, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{DockerSpec, FieldError};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

/// The socket gives control of the host, so only the operator can name it, never a monitor.
pub const SOCKET_ENV: &str = "STATUS_PAGE_DOCKER_SOCKET";
const BODY_LIMIT: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    state: State,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct State {
    running: bool,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    restarting: bool,
    health: Option<Health>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Health {
    status: String,
}

pub const fn available() -> bool {
    true
}

pub fn validate(_spec: &DockerSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(spec: &DockerSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let socket = std::env::var_os(SOCKET_ENV).filter(|path| !path.is_empty());
    check_with_socket(spec, timeout, ctx, socket.map(PathBuf::from).as_deref()).await
}

#[doc(hidden)]
pub async fn check_with_socket(
    spec: &DockerSpec,
    timeout: Duration,
    ctx: &ProbeCtx,
    socket: Option<&Path>,
) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    match deadline.run(probe(spec, ctx, socket)).await {
        Ok(Ok(())) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(deadline.elapsed_ms()),
            tls: None,
        },
        Ok(Err(failure)) | Err(failure) => failure.result(),
    }
}

async fn probe(spec: &DockerSpec, ctx: &ProbeCtx, socket: Option<&Path>) -> Result<(), Failure> {
    let (client, mut url) = match (&spec.url, socket) {
        (Some(url), _) => (ctx.client.clone(), url.clone()),
        (None, Some(socket)) => (
            socket_client(socket)?,
            Url::parse("http://localhost").expect("constant URL"),
        ),
        (None, None) => return Err(Failure::InvalidConfiguration),
    };
    url.path_segments_mut()
        .map_err(|()| Failure::InvalidConfiguration)?
        .pop_if_empty()
        .extend(["containers", spec.container.as_str(), "json"]);
    let response = client.get(url).send().await.map_err(|_| Failure::ConnectionFailed)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Err(Failure::ContainerMissing),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::AuthenticationFailed),
        _ => return Err(Failure::UnexpectedReply),
    }
    let container: Container = serde_json::from_slice(&body(response).await?).map_err(|_| Failure::UnexpectedReply)?;
    let state = container.state;
    // A container that is still starting has not failed yet.
    let unhealthy = state.health.is_some_and(|health| health.status == "unhealthy");
    if state.running && !state.paused && !state.restarting && !unhealthy {
        Ok(())
    } else {
        Err(Failure::ContainerDown)
    }
}

fn socket_client(socket: &Path) -> Result<Client, Failure> {
    restricted_builder(tls::client_config(false))
        .unix_socket(socket)
        .build()
        .map_err(|_| Failure::InvalidConfiguration)
}

async fn body(mut response: Response) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::ConnectionFailed)? {
        if body.len() + chunk.len() > BODY_LIMIT {
            return Err(Failure::UnexpectedReply);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
