use base64::{engine::general_purpose::STANDARD, Engine};
use rcgen::{date_time_ymd, CertificateParams, DnType, IsCa, KeyPair};
use status_page::crypto::Key;
use status_page::monitor::{SipOptionsSpec, SipTransport};
use status_page::probe::{sip_options, Failure, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};
use tokio_rustls::TlsAcceptor;

const BUDGET: Duration = Duration::from_secs(3);
const TEST_URI: &str = "sip:probe@example.com";
const FAKE_SECRET: &str = "fixture-secret-phrase";

fn spec(port: u16, transport: SipTransport) -> SipOptionsSpec {
    SipOptionsSpec {
        uri: TEST_URI.parse().unwrap(),
        host: "127.0.0.1".into(),
        port,
        transport,
        statuses: vec![200],
    }
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn assert_up(result: ProbeResult, tls: Option<TlsInfo>) {
    assert_eq!(result.verdict, Verdict::Up);
    assert!(result.msg == "ok", "expected the fixed success message");
    assert!(result.ping_ms.is_some());
    assert_eq!(result.tls, tls);
}

fn assert_down(result: ProbeResult, failure: Failure) {
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == failure.message(), "unexpected failure classification");
    assert_eq!(result.ping_ms, None);
    assert_eq!(result.tls, None);
}

struct StreamPeer {
    port: u16,
    task: JoinHandle<()>,
}

impl StreamPeer {
    async fn start<F: Future<Output = ()> + Send + 'static>(
        serve: impl FnOnce(TcpStream) -> F + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(listener);
            serve(socket).await;
        });
        Self { port, task }
    }

    async fn finish(self) {
        timeout(BUDGET, self.task).await.unwrap().unwrap();
    }
}

async fn udp_peer() -> UdpSocket {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut request = Vec::new();
    while request.len() < 8192 {
        request.push(stream.read_u8().await.unwrap());
        if request.ends_with(b"\r\n\r\n") {
            return request;
        }
    }
    panic!("expected a bounded SIP request");
}

async fn write_reply(stream: &mut (impl AsyncWrite + Unpin), reply: &[u8]) {
    stream.write_all(reply).await.unwrap();
    stream.flush().await.unwrap();
}

struct Transaction<'a> {
    via: &'a str,
    from: &'a str,
    to: &'a str,
    call_id: &'a str,
    cseq: &'a str,
}

impl<'a> Transaction<'a> {
    fn from_request(request: &'a [u8], transport: &str, uri: &str) -> Self {
        let request = std::str::from_utf8(request).unwrap();
        let mut lines = request.strip_suffix("\r\n\r\n").unwrap().split("\r\n");
        assert!(lines.next() == Some(format!("OPTIONS {uri} SIP/2.0").as_str()));
        let header = |name| {
            request
                .split("\r\n")
                .filter_map(|line| line.split_once(':'))
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.trim())
                .unwrap()
        };
        assert_eq!(lines.count(), 8);
        assert!(header("Via").starts_with(&format!("SIP/2.0/{transport} ")));
        assert!(header("Via").contains(";branch=z9hG4bK"));
        assert!(header("From").contains(";tag="));
        assert!(header("To") == format!("<{uri}>"));
        assert!(!header("Call-ID").is_empty());
        assert!(header("CSeq") == "1 OPTIONS");
        assert!(header("Max-Forwards") == "70");
        assert!(header("User-Agent") == "status-page");
        assert!(header("Content-Length") == "0");
        Self {
            via: header("Via"),
            from: header("From"),
            to: header("To"),
            call_id: header("Call-ID"),
            cseq: header("CSeq"),
        }
    }

    fn reply(&self, code: u16, extra_headers: &str, body: &[u8]) -> Vec<u8> {
        let headers = format!("Content-Length: {}\r\n{extra_headers}", body.len());
        let mut reply = self.head(code, &headers);
        reply.extend_from_slice(body);
        reply
    }

    fn head(&self, code: u16, headers: &str) -> Vec<u8> {
        format!(
            "SIP/2.0 {code} {FAKE_SECRET}\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=fixture\r\n\
             Call-ID: {}\r\nCSeq: {}\r\n{headers}\r\n",
            self.via, self.from, self.to, self.call_id, self.cseq
        )
        .into_bytes()
    }
}

#[tokio::test]
async fn matched_udp_200_is_up() {
    let peer = udp_peer().await;
    let spec = spec(peer.local_addr().unwrap().port(), SipTransport::Udp);
    let task = tokio::spawn(async move {
        let mut request = [0; 8192];
        let (size, client) = peer.recv_from(&mut request).await.unwrap();
        let txn = Transaction::from_request(&request[..size], "UDP", TEST_URI);
        peer.send_to(&txn.head(200, ""), client).await.unwrap();
    });
    assert_up(sip_options::check(&spec, BUDGET, &ctx()).await, None);
    timeout(BUDGET, task).await.unwrap().unwrap();
}

#[test]
fn implemented_probe_is_available() {
    assert!(sip_options::available());
}

#[tokio::test]
async fn wrong_branch_call_id_cseq_number_and_method_are_ignored_until_timeout() {
    const LIMIT: Duration = Duration::from_millis(300);
    for field in 0..5 {
        let peer = udp_peer().await;
        let spec = spec(peer.local_addr().unwrap().port(), SipTransport::Udp);
        let task = tokio::spawn(async move {
            let mut request = [0; 8192];
            let (size, client) = peer.recv_from(&mut request).await.unwrap();
            let mut txn = Transaction::from_request(&request[..size], "UDP", TEST_URI);
            match field {
                0 => txn.via = "SIP/2.0/UDP localhost;branch=z9hG4bKwrong",
                1 => txn.call_id = "wrong@example.com",
                2 => txn.cseq = "2 OPTIONS",
                3 => txn.cseq = "1 MESSAGE",
                _ => txn.cseq = "1 options",
            }
            peer.send_to(&txn.reply(200, "", b""), client).await.unwrap();
            peer
        });
        let ctx = ctx();
        let start = Instant::now();
        assert_down(sip_options::check(&spec, LIMIT, &ctx).await, Failure::Timeout);
        assert!(start.elapsed() >= LIMIT && start.elapsed() < BUDGET);
        timeout(BUDGET, task).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn discards_provisional_udp_response() {
    let peer = udp_peer().await;
    let spec = spec(peer.local_addr().unwrap().port(), SipTransport::Udp);
    let task = tokio::spawn(async move {
        let mut request = [0; 8192];
        let (size, client) = peer.recv_from(&mut request).await.unwrap();
        let txn = Transaction::from_request(&request[..size], "UDP", TEST_URI);
        peer.send_to(&txn.reply(100, "", b""), client).await.unwrap();
        peer.send_to(&txn.reply(200, "", b""), client).await.unwrap();
    });
    assert_up(sip_options::check(&spec, BUDGET, &ctx()).await, None);
    timeout(BUDGET, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn udp_retransmits_the_same_request_with_exponential_backoff() {
    let peer = udp_peer().await;
    let spec = spec(peer.local_addr().unwrap().port(), SipTransport::Udp);
    let task = tokio::spawn(async move {
        let mut first = [0; 8192];
        let mut retry = [0; 8192];
        let (size, client) = peer.recv_from(&mut first).await.unwrap();
        let start = Instant::now();
        for minimum in [400, 1300] {
            let (again, sender) = peer.recv_from(&mut retry).await.unwrap();
            assert_eq!(sender, client);
            assert!(first[..size] == retry[..again], "retransmit the same OPTIONS bytes");
            assert!(start.elapsed() >= Duration::from_millis(minimum));
        }
        let txn = Transaction::from_request(&first[..size], "UDP", TEST_URI);
        peer.send_to(&txn.reply(200, "", b""), client).await.unwrap();
    });
    let result = sip_options::check(&spec, BUDGET, &ctx()).await;
    assert!(result.ping_ms.is_some_and(|ms| ms >= 1300));
    assert_up(result, None);
    timeout(BUDGET, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn checks_allowed_final_codes_without_exposing_reason_headers_or_body() {
    for accepted in [false, true] {
        let peer = StreamPeer::start(|mut stream| async move {
            let request = read_request(&mut stream).await;
            let txn = Transaction::from_request(&request, "TCP", TEST_URI);
            let body = [FAKE_SECRET.as_bytes(), b"\0\xff"].concat();
            let headers = format!("Content-Type: application/octet-stream\r\nX-Test: {FAKE_SECRET}\r\n");
            write_reply(&mut stream, &txn.reply(404, &headers, &body)).await;
        })
        .await;
        let mut spec = spec(peer.port, SipTransport::Tcp);
        if accepted {
            spec.statuses.push(404);
        }
        let result = sip_options::check(&spec, BUDGET, &ctx()).await;
        if accepted {
            assert_up(result, None);
        } else {
            assert_down(result, Failure::ConditionMismatch);
        }
        peer.finish().await;
    }
}

#[tokio::test]
async fn a_challenge_or_redirect_does_not_send_another_request() {
    for (code, headers) in [
        (
            401,
            "WWW-Authenticate: Digest realm=\"example.com\", nonce=\"fixture\"\r\n",
        ),
        (302, "Contact: <sip:other@example.com>\r\n"),
    ] {
        let peer = udp_peer().await;
        let spec = spec(peer.local_addr().unwrap().port(), SipTransport::Udp);
        let task = tokio::spawn(async move {
            let mut request = [0; 8192];
            let (size, client) = peer.recv_from(&mut request).await.unwrap();
            let txn = Transaction::from_request(&request[..size], "UDP", TEST_URI);
            peer.send_to(&txn.reply(code, headers, b""), client).await.unwrap();
            assert!(timeout(Duration::from_millis(650), peer.recv_from(&mut request))
                .await
                .is_err());
        });
        assert_down(
            sip_options::check(&spec, BUDGET, &ctx()).await,
            Failure::ConditionMismatch,
        );
        timeout(BUDGET, task).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn tcp_consumes_a_body_before_the_next_response() {
    let peer = StreamPeer::start(|mut stream| async move {
        let request = read_request(&mut stream).await;
        let txn = Transaction::from_request(&request, "TCP", TEST_URI);
        let mut responses = b"\r\n".to_vec();
        responses.extend(txn.reply(100, "Content-Type: application/octet-stream\r\n", b"a\r\n\r\nb"));
        responses.extend(txn.head(200, "l:\r\n 0\r\n"));
        write_reply(&mut stream, &responses).await;
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
    })
    .await;
    assert_up(
        sip_options::check(&spec(peer.port, SipTransport::Tcp), BUDGET, &ctx()).await,
        None,
    );
    peer.finish().await;
}

#[tokio::test]
async fn invalid_stream_framing_is_unexpected() {
    let long_header = format!("X-Test: {}\r\nContent-Length: 0\r\n", "a".repeat(8192));
    for headers in [
        long_header.as_str(),
        "",
        "Content-Length: 16385\r\n",
        "Content-Length: 0\r\nl: 1\r\n",
        "Content-Length: +0\r\n",
    ] {
        let headers = headers.to_owned();
        let peer = StreamPeer::start(move |mut stream| async move {
            let request = read_request(&mut stream).await;
            let txn = Transaction::from_request(&request, "TCP", TEST_URI);
            write_reply(&mut stream, &txn.head(200, &headers)).await;
        })
        .await;
        assert_down(
            sip_options::check(&spec(peer.port, SipTransport::Tcp), BUDGET, &ctx()).await,
            Failure::UnexpectedReply,
        );
        peer.finish().await;
    }
}

#[tokio::test]
async fn incomplete_stream_response_times_out_and_closes() {
    const LIMIT: Duration = Duration::from_millis(300);
    let peer = StreamPeer::start(|mut stream| async move {
        let request = read_request(&mut stream).await;
        let txn = Transaction::from_request(&request, "TCP", TEST_URI);
        write_reply(&mut stream, &txn.head(200, "Content-Length: 30\r\n")).await;
        write_reply(&mut stream, b"partial body").await;
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
    })
    .await;
    let ctx = ctx();
    let start = Instant::now();
    assert_down(
        sip_options::check(&spec(peer.port, SipTransport::Tcp), LIMIT, &ctx).await,
        Failure::Timeout,
    );
    assert!(start.elapsed() >= LIMIT && start.elapsed() < BUDGET);
    peer.finish().await;
}

struct TestTls {
    acceptor: TlsAcceptor,
    ca: String,
    leaf: TlsInfo,
}

fn test_tls(name: &str, expired: bool) -> TestTls {
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "SIP Test CA");
    let ca_key = KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
    let ca = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(ca_cert.der())
    );
    let mut params = CertificateParams::new(vec![name.into()]).unwrap();
    params.distinguished_name.push(DnType::CommonName, name);
    params.not_after = if expired {
        date_time_ymd(2000, 1, 1)
    } else {
        date_time_ymd(2099, 1, 1)
    };
    let key = KeyPair::generate().unwrap();
    let cert = params.signed_by(&key, &issuer).unwrap().der().clone();
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &cert);
    let leaf = TlsInfo {
        not_after: params.not_after.unix_timestamp(),
        fingerprint_sha256: digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect(),
        issuer: "CN=SIP Test CA".into(),
        subject: format!("CN={name}"),
    };
    let config = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert, ca_cert.der().clone()],
            key.serialize_der().try_into().unwrap(),
        )
        .unwrap();
    TestTls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        ca,
        leaf,
    }
}

#[tokio::test]
async fn tls_uses_sni_and_reports_the_verified_target_leaf() {
    const URI: &str = "sips:probe@example.com";
    let TestTls { acceptor, ca, leaf } = test_tls("localhost", false);
    for code in [200, 404] {
        let acceptor = acceptor.clone();
        let peer = StreamPeer::start(move |socket| async move {
            let mut stream = acceptor.accept(socket).await.unwrap();
            assert_eq!(stream.get_ref().1.server_name(), Some("localhost"));
            let request = read_request(&mut stream).await;
            let txn = Transaction::from_request(&request, "TLS", URI);
            write_reply(&mut stream, &txn.reply(code, "", b"")).await;
        })
        .await;
        let mut spec = spec(peer.port, SipTransport::Tls);
        spec.host = "localhost".into();
        spec.uri = URI.parse().unwrap();
        let mut result = sip_options::check_with_ca(&spec, BUDGET, &ctx(), Some(&ca)).await;
        if code == 200 {
            assert_up(result, Some(leaf.clone()));
        } else {
            assert_eq!(result.tls.take(), Some(leaf.clone()));
            assert_down(result, Failure::ConditionMismatch);
        }
        peer.finish().await;
    }
}

#[tokio::test]
async fn tls_rejects_an_untrusted_ca_wrong_name_and_expired_leaf() {
    for (name, expired, trust_ca) in [
        ("127.0.0.1", false, false),
        ("example.com", false, true),
        ("127.0.0.1", true, true),
    ] {
        let TestTls { acceptor, ca, .. } = test_tls(name, expired);
        let peer = StreamPeer::start(move |socket| async move {
            assert!(
                acceptor.accept(socket).await.is_err(),
                "expected TLS verification to fail"
            );
        })
        .await;
        let spec = spec(peer.port, SipTransport::Tls);
        let result = if trust_ca {
            sip_options::check_with_ca(&spec, BUDGET, &ctx(), Some(&ca)).await
        } else {
            sip_options::check(&spec, BUDGET, &ctx()).await
        };
        assert_down(result, Failure::Tls);
        peer.finish().await;
    }
}

#[test]
fn validates_sip_target_before_building_the_request() {
    let mut spec = spec(5060, SipTransport::Udp);
    assert!(sip_options::validate(&spec).is_ok());
    for uri in [
        "sip:user:password@example.com",
        "sip:probe@example.com?Subject=header",
        "sip:probe@example.com:invalid-port",
        "sip:probe@example.com>From:spoof",
        "sip:probe@example.com%0D%0A",
        "sips:probe@example.com",
    ] {
        spec.uri = uri.parse().unwrap();
        let errors = sip_options::validate(&spec).unwrap_err();
        assert!(errors.iter().any(|error| error.field == "sip_uri"));
    }
}
