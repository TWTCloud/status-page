use super::{tls, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{FieldError, WebSocketUpgradeSpec};
use http::header::{AUTHORIZATION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderName, HeaderValue, Request, Uri};
use rustls::pki_types::ServerName;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tracing::instrument::WithSubscriber;

const REPLY_LIMIT: u64 = 16 * 1024;
const SECRET_LIMIT: usize = 4096;

pub const fn available() -> bool {
    true
}

pub fn validate(spec: &WebSocketUpgradeSpec) -> Result<(), Vec<FieldError>> {
    let url = &spec.url;
    let valid_url = matches!(url.scheme(), "ws" | "wss")
        && url.host().is_some()
        && url.port_or_known_default().is_some_and(|port| port != 0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.as_str().parse::<Uri>().is_ok();
    let valid_authorization = spec.authorization.as_ref().is_none_or(|value| {
        let value = value.expose();
        !value.is_empty() && value.len() <= SECRET_LIMIT && HeaderValue::from_str(value).is_ok()
    });
    let valid_query = spec.query.as_ref().is_none_or(|value| {
        let value = value.expose();
        !value.is_empty() && value.len() <= SECRET_LIMIT && !value.contains('\0')
    });
    let valid_subprotocol = spec
        .subprotocol
        .as_ref()
        .is_none_or(|value| value.len() <= 255 && HeaderName::from_bytes(value.as_bytes()).is_ok());
    let errors: Vec<_> = [
        ("websocket_url", valid_url),
        ("authorization", valid_authorization),
        ("query", valid_query),
        ("subprotocol", valid_subprotocol),
    ]
    .into_iter()
    .filter(|(_, valid)| !valid)
    .map(|(field, _)| FieldError::invalid(field))
    .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub async fn check(spec: &WebSocketUpgradeSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    check_with_ca(spec, timeout, ctx, None).await
}

/// Run the probe with optional additional trust roots for a local test peer.
#[doc(hidden)]
pub async fn check_with_ca(
    spec: &WebSocketUpgradeSpec,
    timeout: Duration,
    ctx: &ProbeCtx,
    ca: Option<&str>,
) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    // Tungstenite can trace the complete request, including credentials.
    attempt(spec, deadline, ctx, ca)
        .with_subscriber(tracing::Dispatch::none())
        .await
        .unwrap_or_else(Failure::result)
}

async fn attempt(
    spec: &WebSocketUpgradeSpec,
    deadline: Deadline,
    ctx: &ProbeCtx,
    ca: Option<&str>,
) -> Result<ProbeResult, Failure> {
    validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
    let request = build_request(spec)?;
    let host = spec.url.host_str().ok_or(Failure::InvalidConfiguration)?;
    let port = spec.url.port_or_known_default().ok_or(Failure::InvalidConfiguration)?;
    let addresses = ctx.resolve(deadline, host, port).await?;
    let stream = deadline
        .run(TcpStream::connect(addresses.as_slice()))
        .await?
        .map_err(|error| Failure::from_io(&error))?;
    let (upgrade, tls) = if spec.url.scheme() == "wss" {
        let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned()).map_err(|_| Failure::Tls)?;
        let connector = TlsConnector::from(Arc::new(tls::verified_client_config(ca)?));
        let stream = deadline
            .run(connector.connect(name, stream))
            .await?
            .map_err(|_| Failure::Tls)?;
        let tls = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(|leaf| tls::info_from_der(leaf.as_ref()));
        (upgrade(stream, request, deadline).await, tls)
    } else {
        (upgrade(stream, request, deadline).await, None)
    };
    let mut result = upgrade.map_or_else(Failure::result, |ping_ms| ProbeResult {
        verdict: Verdict::Up,
        msg: "ok".into(),
        ping_ms: Some(ping_ms),
        tls: None,
    });
    result.tls = tls;
    Ok(result)
}

fn build_request(spec: &WebSocketUpgradeSpec) -> Result<Request<()>, Failure> {
    let mut request = spec
        .request_url()
        .as_str()
        .into_client_request()
        .map_err(|_| Failure::InvalidConfiguration)?;
    if let Some(authorization) = &spec.authorization {
        let mut value = HeaderValue::from_str(authorization.expose()).map_err(|_| Failure::InvalidConfiguration)?;
        value.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, value);
    }
    if let Some(subprotocol) = &spec.subprotocol {
        let value = HeaderValue::from_str(subprotocol).map_err(|_| Failure::InvalidConfiguration)?;
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);
    }
    Ok(request)
}

async fn upgrade(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    request: Request<()>,
    deadline: Deadline,
) -> Result<u32, Failure> {
    let expects_subprotocol = request.headers().contains_key(SEC_WEBSOCKET_PROTOCOL);
    let (reader, writer) = io::split(stream);
    let stream = io::join(reader.take(REPLY_LIMIT), writer);
    deadline
        .run(async {
            // The driver verifies the 101, accept key and selection of the offered protocol.
            // At the byte limit an incomplete reply looks like EOF and fails immediately.
            let (socket, response) = tokio_tungstenite::client_async(request, stream)
                .await
                .map_err(|_| Failure::UnexpectedReply)?;
            let headers = response.headers();
            if headers.get_all(SEC_WEBSOCKET_ACCEPT).iter().count() != 1
                || (expects_subprotocol && headers.get_all(SEC_WEBSOCKET_PROTOCOL).iter().count() != 1)
            {
                return Err(Failure::UnexpectedReply);
            }
            let ping_ms = deadline.elapsed_ms();
            drop(socket);
            Ok(ping_ms)
        })
        .await?
}
