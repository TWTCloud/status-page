use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::ServerConfig;
use status_page::crypto::{Key, Secret};
use status_page::monitor::WebSocketUpgradeSpec;
use status_page::probe::{tls, websocket_upgrade, Failure, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::{timeout, Instant};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

const BUDGET: Duration = Duration::from_secs(3);

fn context() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn spec(scheme: &str, host: &str, port: u16) -> WebSocketUpgradeSpec {
    WebSocketUpgradeSpec {
        url: format!("{scheme}://{host}:{port}/health").parse().unwrap(),
        subprotocol: None,
        authorization: None,
        query: None,
    }
}

async fn listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut request = Vec::new();
    while request.len() < 8192 {
        request.push(stream.read_u8().await.unwrap());
        if request.ends_with(b"\r\n\r\n") {
            return String::from_utf8(request).expect("fixture expected an HTTP request");
        }
    }
    panic!("fixture request exceeded its byte limit");
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then(|| value.trim()))
}

fn accept_key(request: &str) -> String {
    derive_accept_key(
        header(request, "sec-websocket-key")
            .expect("missing WebSocket key")
            .as_bytes(),
    )
}

async fn respond_upgrade(stream: &mut (impl AsyncWrite + Unpin), accept: &str, extra_headers: &str) {
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Accept: {accept}\r\n{extra_headers}\r\n"
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
}

async fn assert_closed_without_frames(stream: &mut (impl AsyncRead + Unpin)) {
    let mut byte = [0];
    let end = timeout(BUDGET, stream.read(&mut byte)).await.unwrap();
    // A dropped rustls connection can report EOF without a TLS close_notify.
    assert!(matches!(end, Ok(0)) || end.is_err_and(|error| error.kind() == std::io::ErrorKind::UnexpectedEof));
}

async fn fake_peer<F, Fut>(respond: F) -> ProbeResult
where
    F: FnOnce(tokio::net::TcpStream, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (listener, addr) = listener().await;
    let peer = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_request(&mut stream).await;
        respond(stream, request).await;
    };
    let spec = spec("ws", "127.0.0.1", addr.port());
    run_with_peer(websocket_upgrade::check(&spec, BUDGET, &context()), peer).await
}

fn assert_up(result: &ProbeResult) {
    assert_eq!(result.verdict, Verdict::Up);
    assert_eq!(result.msg, "ok");
    assert!(result.ping_ms.is_some_and(|ping| u128::from(ping) < BUDGET.as_millis()));
}

fn assert_down(result: &ProbeResult, failure: Failure) {
    assert_eq!(*result, failure.result());
}

#[test]
fn validates_url_and_request_fields() {
    let mut valid = spec("ws", "example.com", 80);
    valid.subprotocol = Some("fixture.v1+upgrade".into());
    valid.authorization = Some(Secret::new("Bearer fixture"));
    valid.query = Some(Secret::new("token=fixture%2Fvalue"));
    assert!(websocket_upgrade::validate(&valid).is_ok());

    let invalid = WebSocketUpgradeSpec {
        url: "http://example.com/health?token=fixture".parse().unwrap(),
        subprotocol: Some("first, second".into()),
        authorization: Some(Secret::new("Bearer fixture\r\nInjected: yes")),
        query: Some(Secret::new("")),
    };
    let errors = websocket_upgrade::validate(&invalid).unwrap_err();
    let fields: Vec<_> = errors.iter().map(|error| error.field).collect();
    for field in ["websocket_url", "subprotocol", "authorization", "query"] {
        assert!(fields.contains(&field));
    }
}

#[tokio::test]
async fn plain_upgrade_succeeds_and_closes_without_frames() {
    const REPLY_DELAY_MS: u32 = 25;
    let result = fake_peer(|mut stream, request| async move {
        assert!(request.starts_with("GET /health HTTP/1.1\r\n"));
        tokio::time::sleep(Duration::from_millis(u64::from(REPLY_DELAY_MS))).await;
        respond_upgrade(&mut stream, &accept_key(&request), "").await;
        assert_closed_without_frames(&mut stream).await;
    })
    .await;
    assert!(websocket_upgrade::available());
    assert_up(&result);
    assert!(result.ping_ms.is_some_and(|ping| ping >= REPLY_DELAY_MS));
    assert!(result.tls.is_none());
}

struct TestCertificate {
    acceptor: TlsAcceptor,
    ca: String,
    leaf: TlsInfo,
}

fn certificate(name: &str, expired: bool) -> TestCertificate {
    let mut ca_params = CertificateParams::default();
    ca_params.distinguished_name.push(DnType::CommonName, "Fixture CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let issuer = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    // rcgen's PEM feature is disabled in this build.
    let ca_der = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, issuer.der().as_ref());
    let ca = format!("-----BEGIN CERTIFICATE-----\n{ca_der}\n-----END CERTIFICATE-----\n");

    let mut leaf_params = CertificateParams::new(vec![name.into()]).unwrap();
    leaf_params.distinguished_name.push(DnType::CommonName, name);
    leaf_params.not_after = if expired {
        date_time_ymd(2000, 1, 1)
    } else {
        date_time_ymd(2040, 1, 1)
    };
    let key = KeyPair::generate().unwrap();
    let leaf = leaf_params.signed_by(&key, &issuer).unwrap();
    let info = tls::info_from_der(leaf.der().as_ref()).unwrap();
    assert_eq!(info.not_after, leaf_params.not_after.unix_timestamp());
    let config = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    TestCertificate {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        ca,
        leaf: info,
    }
}

#[tokio::test]
async fn wss_returns_verified_target_leaf_and_sends_sni() {
    let (listener, addr) = listener().await;
    let TestCertificate { acceptor, ca, leaf } = certificate("localhost", false);
    let peer = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(stream).await.unwrap();
        assert_eq!(stream.get_ref().1.server_name(), Some("localhost"));
        let request = read_request(&mut stream).await;
        respond_upgrade(&mut stream, &accept_key(&request), "").await;
        assert_closed_without_frames(&mut stream).await;
    };
    let spec = spec("wss", "localhost", addr.port());
    let ctx = context();
    let probe = websocket_upgrade::check_with_ca(&spec, BUDGET, &ctx, Some(&ca));
    let result = run_with_peer(probe, peer).await;
    assert_up(&result);
    assert_eq!(result.tls, Some(leaf));
}

#[tokio::test]
async fn invalid_or_duplicate_accept_is_rejected() {
    for duplicate in [false, true] {
        let result = fake_peer(move |mut stream, request| async move {
            if duplicate {
                respond_upgrade(&mut stream, &accept_key(&request), "Sec-WebSocket-Accept: wrong\r\n").await;
            } else {
                respond_upgrade(&mut stream, "wrong", "").await;
            }
        })
        .await;
        assert_down(&result, Failure::UnexpectedReply);
    }
}

#[tokio::test]
async fn subprotocol_must_be_selected_exactly_once_and_match_case() {
    for (response, expected) in [
        ("Sec-WebSocket-Protocol: fixture.v1\r\n", true),
        ("Sec-WebSocket-Protocol: fixture.V1\r\n", false),
        ("Sec-WebSocket-Protocol: fixture.v2\r\n", false),
        (
            "Sec-WebSocket-Protocol: fixture.v1\r\nSec-WebSocket-Protocol: fixture.v2\r\n",
            false,
        ),
        ("", false),
    ] {
        let (listener, addr) = listener().await;
        let peer = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert_eq!(header(&request, "sec-websocket-protocol"), Some("fixture.v1"));
            respond_upgrade(&mut stream, &accept_key(&request), response).await;
        };
        let mut spec = spec("ws", "127.0.0.1", addr.port());
        spec.subprotocol = Some("fixture.v1".into());
        let ctx = context();
        let result = run_with_peer(websocket_upgrade::check(&spec, BUDGET, &ctx), peer).await;
        if expected {
            assert_up(&result);
        } else {
            assert_down(&result, Failure::UnexpectedReply);
        }
    }
}

async fn run_with_peer(
    probe: impl std::future::Future<Output = ProbeResult>,
    peer: impl std::future::Future<Output = ()>,
) -> ProbeResult {
    let (result, ()) = timeout(BUDGET + Duration::from_secs(1), async { tokio::join!(probe, peer) })
        .await
        .expect("fixture did not finish");
    result
}

#[tokio::test]
async fn redirects_are_rejected_without_dialing_the_location() {
    for status in [301, 302] {
        let (target, redirect_addr) = listener().await;
        let result = fake_peer(move |mut stream, _| async move {
            let reply = format!(
                "HTTP/1.1 {status} Redirect\r\nLocation: ws://{redirect_addr}/next\r\nContent-Length: 0\r\n\r\n"
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
            assert_closed_without_frames(&mut stream).await;
        })
        .await;
        assert_down(&result, Failure::UnexpectedReply);
        assert!(timeout(Duration::from_millis(50), target.accept()).await.is_err());
    }
}

#[tokio::test]
async fn wss_rejects_untrusted_wrong_name_and_expired_certificates() {
    for (name, expired, trust_ca) in [
        ("localhost", false, false),
        ("example.com", false, true),
        ("localhost", true, true),
    ] {
        let (listener, addr) = listener().await;
        let TestCertificate { acceptor, ca, .. } = certificate(name, expired);
        let peer = async {
            let (stream, _) = listener.accept().await.unwrap();
            assert!(acceptor.accept(stream).await.is_err());
        };
        let spec = spec("wss", "localhost", addr.port());
        let ctx = context();
        let result = run_with_peer(
            websocket_upgrade::check_with_ca(&spec, BUDGET, &ctx, trust_ca.then_some(ca.as_str())),
            peer,
        )
        .await;
        assert_down(&result, Failure::Tls);
    }
}

#[tokio::test]
async fn oversized_reply_is_rejected_while_the_peer_is_still_open() {
    let result = fake_peer(|mut stream, request| async move {
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Accept: {}\r\nX-Padding: {}",
            accept_key(&request),
            "x".repeat(32 * 1024),
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        // A probe that waits for the end of the headers will time out.
        let mut byte = [0];
        let _ = timeout(BUDGET, stream.read(&mut byte)).await.unwrap();
    })
    .await;
    assert_down(&result, Failure::UnexpectedReply);
}

#[tokio::test]
async fn stalled_upgrade_times_out_and_disconnects() {
    let (listener, addr) = listener().await;
    let peer = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_request(&mut stream).await;
        stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\n").await.unwrap();
        assert_closed_without_frames(&mut stream).await;
    };
    let budget = Duration::from_millis(250);
    let started = Instant::now();
    let spec = spec("ws", "127.0.0.1", addr.port());
    let ctx = context();
    let result = run_with_peer(websocket_upgrade::check(&spec, budget, &ctx), peer).await;
    assert_down(&result, Failure::Timeout);
    assert!(started.elapsed() >= budget);
    assert!(started.elapsed() < budget + Duration::from_secs(1));
}

#[tokio::test]
async fn query_and_authorization_reach_only_the_peer() {
    const AUTHORIZATION: &str = "Bearer fixture-authorization";
    const QUERY: &str = "token=fixture-query%2Fvalue";
    let (listener, addr) = listener().await;
    let peer = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_request(&mut stream).await;
        assert!(request.starts_with(&format!("GET /health?{QUERY} HTTP/1.1\r\n")));
        assert!(header(&request, "authorization") == Some(AUTHORIZATION));
        let reply = format!(
            "HTTP/1.1 401 Unauthorized\r\nX-Fixture-Authorization: {AUTHORIZATION}\r\nX-Fixture-Query: {QUERY}\r\n\r\n"
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
    };
    let mut spec = spec("ws", "127.0.0.1", addr.port());
    spec.authorization = Some(Secret::new(AUTHORIZATION));
    spec.query = Some(Secret::new(QUERY));
    let ctx = context();
    let result = run_with_peer(websocket_upgrade::check(&spec, BUDGET, &ctx), peer).await;
    assert!(result == Failure::UnexpectedReply.result());
}
