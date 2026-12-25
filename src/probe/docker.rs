//! State of one container, read from the Docker Engine API.

use super::{
    limited_body, operator_socket, send_failure, socket_client, Deadline, Failure, ProbeCtx, ProbeResult, Verdict,
};
use crate::monitor::{DockerSpec, FieldError};
use reqwest::StatusCode;
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use url::Url;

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
    check_with_socket(spec, timeout, ctx, operator_socket(SOCKET_ENV).as_deref()).await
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
        (Some(url), _) => (ctx.client_for(url)?, url.clone()),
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
    let response = client.get(url).send().await.map_err(send_failure)?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Err(Failure::ContainerMissing),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::AuthenticationFailed),
        _ => return Err(Failure::UnexpectedReply),
    }
    let container: Container =
        serde_json::from_slice(&limited_body(response, BODY_LIMIT).await?).map_err(|_| Failure::UnexpectedReply)?;
    let state = container.state;
    // A container that is still starting has not failed yet.
    let unhealthy = state.health.is_some_and(|health| health.status == "unhealthy");
    if state.running && !state.paused && !state.restarting && !unhealthy {
        Ok(())
    } else {
        Err(Failure::ContainerDown)
    }
}
