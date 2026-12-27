//! Reachability of a machine in the tailnet of this host, asked to the local `tailscaled`.

use super::{limited_body, operator_socket, socket_client, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{FieldError, TailscalePingSpec};
use reqwest::StatusCode;
use serde::Deserialize;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Duration;
use url::Url;

pub const SOCKET_ENV: &str = "STATUS_PAGE_TAILSCALE_SOCKET";
/// The daemon refuses any other host name on its socket.
const PING: &str = "http://local-tailscaled.sock/localapi/v0/ping";
const BODY_LIMIT: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Pong {
    #[serde(default)]
    err: String,
    latency_seconds: f64,
}

pub const fn available() -> bool {
    true
}

pub fn validate(_spec: &TailscalePingSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

/// 100.64.0.0/10 and fd7a:115c:a1e0::/48.
pub(crate) fn is_tailscale_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.to_bits() >> 22 == Ipv4Addr::new(100, 64, 0, 0).to_bits() >> 22,
        IpAddr::V6(address) => {
            address.to_bits() >> 80 == Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0).to_bits() >> 80
        }
    }
}

pub async fn check(spec: &TailscalePingSpec, timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    check_with_socket(spec, timeout, operator_socket(SOCKET_ENV).as_deref()).await
}

#[doc(hidden)]
pub async fn check_with_socket(spec: &TailscalePingSpec, timeout: Duration, socket: Option<&Path>) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    match deadline.run(probe(spec, deadline, socket)).await {
        Ok(Ok(ping_ms)) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls: None,
        },
        Ok(Err(failure)) | Err(failure) => failure.result(),
    }
}

async fn probe(spec: &TailscalePingSpec, deadline: Deadline, socket: Option<&Path>) -> Result<u32, Failure> {
    let client = socket_client(socket.ok_or(Failure::InvalidConfiguration)?)?;
    let address = deadline
        .resolve(&spec.host, 0)
        .await?
        .into_iter()
        .map(|address| address.ip())
        .find(|address| is_tailscale_address(*address))
        .ok_or(Failure::InvalidConfiguration)?;
    let mut url = Url::parse(PING).expect("constant URL");
    url.query_pairs_mut()
        .append_pair("ip", &address.to_string())
        .append_pair("type", "disco");
    let response = client.post(url).send().await.map_err(|_| Failure::ConnectionFailed)?;
    if response.status() != StatusCode::OK {
        return Err(Failure::UnexpectedReply);
    }
    let pong: Pong =
        serde_json::from_slice(&limited_body(response, BODY_LIMIT).await?).map_err(|_| Failure::UnexpectedReply)?;
    if pong.err.is_empty() {
        Ok((pong.latency_seconds * 1000.0).round() as u32)
    } else {
        Err(Failure::ConnectionFailed)
    }
}
