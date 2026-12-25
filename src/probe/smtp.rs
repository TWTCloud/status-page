use super::{tls, Deadline, Failure, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use crate::monitor::{FieldError, SmtpMode, SmtpSpec};
use rustls::pki_types::ServerName;
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tracing::instrument::WithSubscriber;

const MAX_LINE_BYTES: usize = 512;
const MAX_REPLY_BYTES: usize = 16 * 1024;
const MAX_REPLY_LINES: usize = 64;

pub const fn available() -> bool {
    true
}

pub fn validate(spec: &SmtpSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    if target_host(&spec.host).is_none() {
        errors.push(FieldError::invalid("host"));
    }
    if spec.port == 0 {
        errors.push(FieldError::invalid("port"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub async fn check(spec: &SmtpSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    check_with_ca(spec, timeout, ctx, None).await
}

#[doc(hidden)]
pub async fn check_with_ca(spec: &SmtpSpec, timeout: Duration, ctx: &ProbeCtx, ca: Option<&str>) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    // Rustls can log the target when its logging feature is enabled by another driver.
    match dialogue(spec, deadline, ctx, ca)
        .with_subscriber(tracing::Dispatch::none())
        .await
    {
        Ok((ping_ms, tls)) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls,
        },
        Err(failure) => failure.result(),
    }
}

fn target_host(host: &str) -> Option<Cow<'_, str>> {
    if let Some(ip) = host.strip_prefix('[').and_then(|host| host.strip_suffix(']')) {
        ip.parse::<Ipv6Addr>().ok()?;
        return Some(Cow::Borrowed(ip));
    }
    let host = if host.is_ascii() {
        Cow::Borrowed(host)
    } else {
        if host.contains('%') || host.contains(char::is_whitespace) {
            return None;
        }
        let url::Host::Domain(domain) = url::Host::parse(host).ok()? else {
            return None;
        };
        Cow::Owned(domain)
    };
    ServerName::try_from(host.as_ref()).ok()?;
    Some(host)
}

async fn dialogue(
    spec: &SmtpSpec,
    deadline: Deadline,
    ctx: &ProbeCtx,
    ca: Option<&str>,
) -> Result<(u32, Option<TlsInfo>), Failure> {
    let host = target_host(&spec.host).ok_or(Failure::InvalidConfiguration)?;
    let addresses = ctx.resolve(deadline, &host, spec.port).await?;
    let socket = deadline
        .run(TcpStream::connect(addresses.as_slice()))
        .await?
        .map_err(|error| io_failure(error, Failure::ConnectionRefused))?;

    let socket = if spec.tls == SmtpMode::ImplicitTls {
        socket
    } else {
        let mut stream = BufReader::with_capacity(MAX_LINE_BYTES, socket);
        read_reply(&mut stream, deadline, b"220").await?;
        if spec.tls == SmtpMode::Plain {
            return finish_dialogue(&mut stream, deadline)
                .await
                .map(|ping_ms| (ping_ms, None));
        }
        if !ehlo(&mut stream, deadline).await? {
            return Err(Failure::UnexpectedReply);
        }
        command(&mut stream, deadline, b"STARTTLS\r\n").await?;
        read_reply(&mut stream, deadline, b"220").await?;
        // The server cannot send TLS data before ClientHello. Reject extra cleartext.
        if !stream.buffer().is_empty() {
            return Err(Failure::UnexpectedReply);
        }
        stream.into_inner()
    };

    let name = ServerName::try_from(host.into_owned()).map_err(|_| Failure::Tls)?;
    let config = tls::verified_client_config(ca).map_err(|_| Failure::Tls)?;
    let connector = TlsConnector::from(Arc::new(config));
    let stream = deadline
        .run(connector.connect(name, socket))
        .await?
        .map_err(|error| io_failure(error, Failure::Tls))?;
    let tls = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .and_then(|leaf| tls::info_from_der(leaf.as_ref()));
    let mut stream = BufReader::with_capacity(MAX_LINE_BYTES, stream);
    if spec.tls == SmtpMode::ImplicitTls {
        read_reply(&mut stream, deadline, b"220").await?;
    }
    let ping_ms = finish_dialogue(&mut stream, deadline).await?;
    Ok((ping_ms, tls))
}

async fn finish_dialogue(
    stream: &mut (impl AsyncBufRead + AsyncWrite + Unpin),
    deadline: Deadline,
) -> Result<u32, Failure> {
    ehlo(stream, deadline).await?;
    let ping_ms = deadline.elapsed_ms();
    command(stream, deadline, b"QUIT\r\n").await?;
    deadline
        .run(stream.shutdown())
        .await?
        .map_err(|error| io_failure(error, Failure::UnexpectedReply))?;
    Ok(ping_ms)
}

async fn ehlo(stream: &mut (impl AsyncBufRead + AsyncWrite + Unpin), deadline: Deadline) -> Result<bool, Failure> {
    command(stream, deadline, b"EHLO example.com\r\n").await?;
    read_reply(stream, deadline, b"250").await
}

async fn command(
    stream: &mut (impl AsyncWrite + Unpin),
    deadline: Deadline,
    bytes: &'static [u8],
) -> Result<(), Failure> {
    deadline
        .run(async {
            stream.write_all(bytes).await?;
            stream.flush().await
        })
        .await?
        .map_err(|error| io_failure(error, Failure::UnexpectedReply))
}

/// Consume a complete reply and record whether a 250 reply advertises STARTTLS.
async fn read_reply(
    stream: &mut (impl AsyncBufRead + Unpin),
    deadline: Deadline,
    code: &[u8; 3],
) -> Result<bool, Failure> {
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut remaining = MAX_REPLY_BYTES;
    let mut starttls = false;
    for index in 0..MAX_REPLY_LINES {
        line.clear();
        let mut bounded = (&mut *stream).take(remaining.min(MAX_LINE_BYTES) as u64);
        let bytes = deadline
            .run(bounded.read_until(b'\n', &mut line))
            .await?
            .map_err(|error| io_failure(error, Failure::UnexpectedReply))?;
        remaining -= bytes;
        let rest = line
            .strip_suffix(b"\r\n")
            .and_then(|line| line.strip_prefix(code.as_slice()))
            .ok_or(Failure::UnexpectedReply)?;
        let (continued, text) = match rest {
            [b'-', text @ ..] => (true, text),
            [b' ', text @ ..] => (false, text),
            [] => (false, rest),
            _ => return Err(Failure::UnexpectedReply),
        };
        if text.contains(&b'\r') {
            return Err(Failure::UnexpectedReply);
        }
        // The first EHLO line is the greeting, even when it looks like an extension.
        starttls |= code == b"250" && index != 0 && text.eq_ignore_ascii_case(b"STARTTLS");
        if !continued {
            return Ok(starttls);
        }
    }
    Err(Failure::UnexpectedReply)
}

fn io_failure(error: io::Error, fallback: Failure) -> Failure {
    match error.kind() {
        ErrorKind::TimedOut => Failure::Timeout,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;

    #[tokio::test]
    async fn unresolved_host_is_a_dns_failure() {
        let spec = SmtpSpec {
            host: "smtp.invalid".into(),
            port: 25,
            tls: SmtpMode::Plain,
        };
        let ctx = ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap();
        assert_eq!(
            check(&spec, Duration::from_secs(5), &ctx).await,
            Failure::ResolutionFailed.result()
        );
    }
}
