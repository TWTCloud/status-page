use super::{tls, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{FieldError, SipOptionsSpec, SipTransport};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rsipstack::sip::{Header, HeadersExt, Request, Response, SipMessage, Uri};
use rustls::pki_types::ServerName;
use std::borrow::Cow;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::{sleep, Instant};
use tokio_rustls::TlsConnector;
use tracing::instrument::WithSubscriber;

const MAX_HEADERS: usize = 8 * 1024;
const MAX_BODY: usize = 16 * 1024;
const MAX_REPLIES: usize = 32;
const T1: Duration = Duration::from_millis(500);

pub const fn available() -> bool {
    true
}

pub fn validate(spec: &SipOptionsSpec) -> Result<(), Vec<FieldError>> {
    let errors: Vec<_> = [
        (target_uri(spec).is_some(), "sip_uri"),
        (target_host(&spec.host).is_some(), "host"),
    ]
    .into_iter()
    .filter(|(valid, _)| !valid)
    .map(|(_, field)| FieldError::invalid(field))
    .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub async fn check(spec: &SipOptionsSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    check_with_ca(spec, timeout, ctx, None).await
}

#[doc(hidden)]
pub async fn check_with_ca(spec: &SipOptionsSpec, timeout: Duration, ctx: &ProbeCtx, ca: Option<&str>) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    match probe(spec, deadline, ctx, ca)
        .with_subscriber(tracing::Dispatch::none())
        .await
    {
        Ok(result) => result,
        Err(failure) => failure.result(),
    }
}

fn target_uri(spec: &SipOptionsSpec) -> Option<&str> {
    let url = &spec.uri;
    if !matches!(url.scheme(), "sip" | "sips")
        || (url.scheme() == "sips" && spec.transport != SipTransport::Tls)
        || !url.cannot_be_a_base()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path().len() > 2048
    {
        return None;
    }

    let uri = url.as_str();
    if !uri
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !b"<>\"\\".contains(&byte))
    {
        return None;
    }
    for escape in uri.split('%').skip(1) {
        let hex = escape.get(..2)?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) || u8::from_str_radix(hex, 16).ok()?.is_ascii_control() {
            return None;
        }
    }

    let parsed = Uri::try_from(uri).ok()?;
    let valid = parsed.auth.is_none_or(|auth| {
        auth.password.is_none()
            && !auth.user.is_empty()
            && auth
                .user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.!~*'()&=+$,;/%".contains(&byte))
    }) && parsed.host_with_port.port.is_none_or(|port| port.0 != 0);
    valid.then_some(uri)
}

fn target_host(host: &str) -> Option<Cow<'_, str>> {
    let host = if let Some(ip) = host.strip_prefix('[').and_then(|host| host.strip_suffix(']')) {
        ip.parse::<Ipv6Addr>().ok()?;
        Cow::Borrowed(ip)
    } else if host.is_ascii() {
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

async fn probe(
    spec: &SipOptionsSpec,
    deadline: Deadline,
    ctx: &ProbeCtx,
    ca: Option<&str>,
) -> Result<ProbeResult, Failure> {
    let uri = target_uri(spec).ok_or(Failure::UnexpectedReply)?;
    let host = target_host(&spec.host).ok_or(Failure::ConnectionRefused)?;
    let addresses = deadline.resolve(&host, spec.port).await.map_err(connection_failure)?;
    let addresses = ctx.allowed(addresses)?;

    let (status, tls) = match spec.transport {
        SipTransport::Udp => {
            let socket = connect_udp(&addresses, deadline).await?;
            let request = Transaction::new(uri, spec.transport, socket.local_addr().map_err(io_failure)?)?;
            let status = deadline.run(datagram_status(&socket, &request, deadline)).await?;
            (status, None)
        }
        SipTransport::Tcp | SipTransport::Tls => {
            let socket = deadline
                .run(TcpStream::connect(addresses.as_slice()))
                .await?
                .map_err(|error| connection_failure(io_failure(error)))?;
            let request = Transaction::new(uri, spec.transport, socket.local_addr().map_err(io_failure)?)?;
            if spec.transport == SipTransport::Tls {
                let name = ServerName::try_from(host.into_owned()).map_err(|_| Failure::Tls)?;
                let connector = TlsConnector::from(Arc::new(tls::verified_client_config(ca)?));
                let stream = deadline.run(connector.connect(name, socket)).await?.map_err(|error| {
                    if error.kind() == ErrorKind::TimedOut {
                        Failure::Timeout
                    } else {
                        Failure::Tls
                    }
                })?;
                let leaf = stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|chain| chain.first())
                    .and_then(|leaf| tls::info_from_der(leaf.as_ref()));
                (stream_status(stream, &request, deadline).await, leaf)
            } else {
                (stream_status(socket, &request, deadline).await, None)
            }
        }
    };

    let mut result = match status {
        Ok(code) if spec.statuses.contains(&code) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(deadline.elapsed_ms()),
            tls: None,
        },
        Ok(_) => Failure::ConditionMismatch.result(),
        Err(failure) => failure.result(),
    };
    result.tls = tls;
    Ok(result)
}

fn connection_failure(failure: Failure) -> Failure {
    match failure {
        Failure::Timeout => Failure::Timeout,
        _ => Failure::ConnectionRefused,
    }
}

fn io_failure(error: io::Error) -> Failure {
    match error.kind() {
        ErrorKind::TimedOut => Failure::Timeout,
        ErrorKind::ConnectionRefused => Failure::ConnectionRefused,
        _ => Failure::UnexpectedReply,
    }
}

struct Transaction {
    wire: String,
    branch: String,
    call_id: String,
}

impl Transaction {
    fn new(uri: &str, transport: SipTransport, local: SocketAddr) -> Result<Self, Failure> {
        let mut random = [0; 48];
        aws_lc_rs::rand::fill(&mut random).map_err(|_| Failure::UnexpectedReply)?;
        let branch = format!("z9hG4bK{}", URL_SAFE_NO_PAD.encode(&random[..16]));
        let tag = URL_SAFE_NO_PAD.encode(&random[16..32]);
        let call_id = URL_SAFE_NO_PAD.encode(&random[32..]);
        let (transport, rport) = match transport {
            SipTransport::Udp => ("UDP", ";rport"),
            SipTransport::Tcp => ("TCP", ""),
            SipTransport::Tls => ("TLS", ""),
        };
        let wire = format!(
            "OPTIONS {uri} SIP/2.0\r\nVia: SIP/2.0/{transport} {local};branch={branch}{rport}\r\n\
             From: <sip:status-page@localhost>;tag={tag}\r\nTo: <{uri}>\r\nCall-ID: {call_id}\r\n\
             CSeq: 1 OPTIONS\r\nMax-Forwards: 70\r\nUser-Agent: status-page\r\nContent-Length: 0\r\n\r\n"
        );
        // Validate the request while preserving the configured URI spelling on the wire.
        Request::try_from(wire.as_str()).map_err(|_| Failure::UnexpectedReply)?;
        Ok(Self { wire, branch, call_id })
    }

    fn matches(&self, reply: &Response) -> bool {
        let mut call_ids = reply.headers.iter().filter_map(|header| match header {
            Header::CallId(value) => Some(value.value()),
            _ => None,
        });
        let mut cseqs = reply.headers.iter().filter_map(|header| match header {
            Header::CSeq(value) => Some(value.value()),
            _ => None,
        });
        call_ids.next() == Some(self.call_id.as_str())
            && call_ids.next().is_none()
            && cseqs.next().is_some_and(matches_cseq)
            && cseqs.next().is_none()
            && reply
                .transaction_id()
                .is_ok_and(|branch| branch.is_some_and(|branch| branch.value() == self.branch))
    }
}

fn matches_cseq(value: &str) -> bool {
    let mut fields = value.split_ascii_whitespace();
    fields
        .next()
        .is_some_and(|seq| seq.bytes().all(|digit| digit.is_ascii_digit()) && seq.parse::<u32>() == Ok(1))
        && fields.next() == Some("OPTIONS")
        && fields.next().is_none()
}

fn matched_status(wire: &[u8], request: &Transaction) -> Result<Option<u16>, Failure> {
    let message = SipMessage::try_from(wire).map_err(|_| Failure::UnexpectedReply)?;
    let SipMessage::Response(reply) = message else {
        return Ok(None);
    };
    let code = reply.status_code().code();
    let code_text = wire
        .split(|byte| matches!(byte, b' ' | b'\t'))
        .nth(1)
        .ok_or(Failure::UnexpectedReply)?;
    if !(100..=699).contains(&code) || code_text.len() != 3 || !code_text.iter().all(u8::is_ascii_digit) {
        return Err(Failure::UnexpectedReply);
    }
    Ok(request.matches(&reply).then_some(code))
}

async fn connect_udp(addresses: &[SocketAddr], deadline: Deadline) -> Result<UdpSocket, Failure> {
    for &peer in addresses {
        let local = if peer.is_ipv4() {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        };
        if let Ok(socket) = deadline.run(UdpSocket::bind(local)).await? {
            if deadline.run(socket.connect(peer)).await?.is_ok() {
                return Ok(socket);
            }
        }
    }
    Err(Failure::ConnectionRefused)
}

async fn send_datagram(socket: &UdpSocket, request: &Transaction, deadline: Deadline) -> Result<(), Failure> {
    let wire = request.wire.as_bytes();
    if deadline.run(socket.send(wire)).await?.map_err(io_failure)? != wire.len() {
        return Err(Failure::UnexpectedReply);
    }
    Ok(())
}

async fn datagram_status(socket: &UdpSocket, request: &Transaction, deadline: Deadline) -> Result<u16, Failure> {
    send_datagram(socket, request, deadline).await?;
    let mut interval = T1;
    let retry = sleep(interval);
    tokio::pin!(retry);
    let mut awaiting_first_reply = true;
    // The extra byte detects truncation before a clipped datagram reaches the codec.
    let mut buffer = vec![0; MAX_HEADERS + MAX_BODY + 1];

    for _ in 0..MAX_REPLIES {
        let size = loop {
            tokio::select! {
                biased;
                received = socket.recv(&mut buffer) => break received.map_err(io_failure)?,
                () = &mut retry, if awaiting_first_reply => {
                    // Timer A doubles from T1 until a matching response arrives.
                    send_datagram(socket, request, deadline).await?;
                    interval = interval.saturating_mul(2);
                    retry.as_mut().reset(Instant::now() + interval.min(deadline.remaining()));
                }
            }
        };
        if size == buffer.len() {
            return Err(Failure::UnexpectedReply);
        }
        let datagram = &buffer[..size];
        let head_end = datagram[..size.min(MAX_HEADERS)]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|end| end + 4)
            .ok_or(Failure::UnexpectedReply)?;
        let available = size - head_end;
        let length = content_length(&datagram[..head_end])?.unwrap_or(available);
        if length > MAX_BODY || length > available {
            return Err(Failure::UnexpectedReply);
        }
        if let Some(code) = matched_status(&datagram[..head_end + length], request)? {
            if code >= 200 {
                return Ok(code);
            }
            awaiting_first_reply = false;
        }
    }
    Err(Failure::UnexpectedReply)
}

async fn stream_status(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    request: &Transaction,
    deadline: Deadline,
) -> Result<u16, Failure> {
    deadline
        .run(async {
            stream.write_all(request.wire.as_bytes()).await.map_err(io_failure)?;
            stream.flush().await.map_err(io_failure)?;
            let mut reader = BufReader::new(&mut stream);
            let mut frame = Vec::new();
            for _ in 0..MAX_REPLIES {
                let start = read_frame(&mut reader, &mut frame).await?;
                if let Some(code) = matched_status(&frame[start..], request)?.filter(|code| *code >= 200) {
                    return Ok(code);
                }
            }
            Err(Failure::UnexpectedReply)
        })
        .await?
}

async fn read_frame(stream: &mut (impl AsyncBufRead + Unpin), frame: &mut Vec<u8>) -> Result<usize, Failure> {
    frame.clear();
    let mut start = 0;
    loop {
        let offset = frame.len();
        let limit = (MAX_HEADERS - offset) as u64;
        (&mut *stream)
            .take(limit)
            .read_until(b'\n', frame)
            .await
            .map_err(io_failure)?;
        let line = &frame[offset..];
        if !line.ends_with(b"\r\n") {
            return Err(Failure::UnexpectedReply);
        }
        if line == b"\r\n" {
            if offset != start {
                break;
            }
            // Stream transports may carry CRLF keepalives before the start line.
            start = frame.len();
        }
    }
    let head_end = frame.len();
    let length = content_length(&frame[start..])?
        .filter(|length| *length <= MAX_BODY)
        .ok_or(Failure::UnexpectedReply)?;
    frame.resize(head_end + length, 0);
    stream.read_exact(&mut frame[head_end..]).await.map_err(io_failure)?;
    Ok(start)
}

fn content_length(head: &[u8]) -> Result<Option<usize>, Failure> {
    let head = std::str::from_utf8(head.strip_suffix(b"\r\n\r\n").ok_or(Failure::UnexpectedReply)?)
        .map_err(|_| Failure::UnexpectedReply)?;
    let mut lines = head.split("\r\n");
    let start_line = lines
        .next()
        .filter(|line| !line.is_empty())
        .ok_or(Failure::UnexpectedReply)?;
    if start_line.bytes().any(invalid_header_byte) {
        return Err(Failure::UnexpectedReply);
    }
    let mut length = None;
    let mut previous_is_length = None;
    for line in lines {
        if line.bytes().any(invalid_header_byte) {
            return Err(Failure::UnexpectedReply);
        }
        if line.starts_with([' ', '\t']) {
            let value = line.trim_ascii();
            match previous_is_length {
                None => return Err(Failure::UnexpectedReply),
                Some(true) if !value.is_empty() => {
                    if length != Some("") {
                        return Err(Failure::UnexpectedReply);
                    }
                    length = Some(value);
                }
                _ => {}
            }
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(Failure::UnexpectedReply)?;
        let name = name.trim_end_matches([' ', '\t']);
        if http::HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(Failure::UnexpectedReply);
        }
        let is_length = name.eq_ignore_ascii_case("Content-Length") || name.eq_ignore_ascii_case("l");
        if is_length && length.replace(value.trim_ascii()).is_some() {
            return Err(Failure::UnexpectedReply);
        }
        previous_is_length = Some(is_length);
    }
    length
        .map(|value| {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Failure::UnexpectedReply);
            }
            value.parse().map_err(|_| Failure::UnexpectedReply)
        })
        .transpose()
}

fn invalid_header_byte(byte: u8) -> bool {
    byte.is_ascii_control() && byte != b'\t'
}
