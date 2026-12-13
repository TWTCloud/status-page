use base64::{engine::general_purpose::STANDARD, Engine};
use rcgen::{date_time_ymd, CertificateParams, DnType, IsCa, KeyPair};
use status_page::crypto::Key;
use status_page::monitor::{SmtpMode, SmtpSpec};
use status_page::probe::{smtp, Failure, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};
use tokio_rustls::TlsAcceptor;

const BUDGET: Duration = Duration::from_secs(3);
const EHLO: &[u8] = b"EHLO example.com\r\n";
const BANNER: &[u8] = b"220 example.com ready\r\n";
const STARTTLS: &[u8] = b"250-example.com\r\n250-sTaRtTlS\r\n250 SIZE 1024\r\n";
const CAPABILITIES: &[u8] = b"250-example.com\r\n250-AUTH PLAIN LOGIN\r\n250 SIZE 1024\r\n";

struct Peer {
    port: u16,
    task: JoinHandle<()>,
}

impl Peer {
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

    fn spec(&self, tls: SmtpMode) -> SmtpSpec {
        SmtpSpec {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port: self.port,
            tls,
        }
    }

    async fn finish(self) {
        timeout(BUDGET, self.task).await.unwrap().unwrap();
    }
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

async fn reply(stream: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) {
    stream.write_all(bytes).await.unwrap();
    stream.flush().await.unwrap();
}

async fn expect_command(stream: &mut (impl AsyncRead + Unpin), expected: &[u8]) {
    let mut received = vec![0; expected.len()];
    stream.read_exact(&mut received).await.unwrap();
    assert!(received == expected, "unexpected SMTP command");
}

async fn expect_closed(stream: &mut (impl AsyncRead + Unpin)) {
    assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
}

async fn expect_ehlo(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), banner: &[u8], capabilities: &[u8]) {
    reply(stream, banner).await;
    expect_command(stream, EHLO).await;
    reply(stream, capabilities).await;
}

async fn expect_quit(stream: &mut (impl AsyncRead + Unpin)) {
    expect_command(stream, b"QUIT\r\n").await;
    expect_closed(stream).await;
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

struct TestTls {
    acceptor: TlsAcceptor,
    ca: String,
    leaf: TlsInfo,
}

fn test_tls(name: &str, expired: bool) -> TestTls {
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, "SMTP Test CA");
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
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
        issuer: "CN=SMTP Test CA".into(),
        subject: format!("CN={name}"),
    };
    let config = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert, ca.der().clone()], key.serialize_der().try_into().unwrap())
        .unwrap();
    let ca = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(ca.der())
    );
    TestTls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        ca,
        leaf,
    }
}

#[tokio::test]
async fn plain_accepts_complete_multiline_replies_and_quits() {
    let peer = Peer::start(|mut stream| async move {
        expect_ehlo(&mut stream, b"220-example.com\r\n220 ready\r\n", CAPABILITIES).await;
        expect_quit(&mut stream).await;
    })
    .await;
    assert_up(smtp::check(&peer.spec(SmtpMode::Plain), BUDGET, &ctx()).await, None);
    assert!(smtp::available());
    peer.finish().await;
}

#[tokio::test]
async fn starttls_requires_an_extension_keyword() {
    let peer = Peer::start(|mut stream| async move {
        let misleading = b"250-STARTTLS\r\n250-XSTARTTLS\r\n250 HELP STARTTLS\r\n";
        expect_ehlo(&mut stream, BANNER, misleading).await;
        expect_closed(&mut stream).await;
    })
    .await;
    assert_down(
        smtp::check(&peer.spec(SmtpMode::Starttls), BUDGET, &ctx()).await,
        Failure::UnexpectedReply,
    );
    peer.finish().await;
}

#[tokio::test]
async fn starttls_refusal_closes_the_connection() {
    let peer = Peer::start(|mut stream| async move {
        expect_ehlo(&mut stream, BANNER, STARTTLS).await;
        expect_command(&mut stream, b"STARTTLS\r\n").await;
        reply(&mut stream, b"454 fixture refusal\r\n").await;
        expect_closed(&mut stream).await;
    })
    .await;
    assert_down(
        smtp::check(&peer.spec(SmtpMode::Starttls), BUDGET, &ctx()).await,
        Failure::UnexpectedReply,
    );
    peer.finish().await;
}

#[tokio::test]
async fn starttls_repeats_ehlo_and_reports_the_verified_leaf() {
    let TestTls { acceptor, ca, leaf } = test_tls("localhost", false);
    let peer = Peer::start(|mut stream| async move {
        expect_ehlo(&mut stream, BANNER, STARTTLS).await;
        expect_command(&mut stream, b"STARTTLS\r\n").await;
        reply(&mut stream, b"220-ready\r\n220 proceed\r\n").await;
        let mut stream = acceptor.accept(stream).await.unwrap();
        assert_eq!(stream.get_ref().1.server_name(), Some("localhost"));
        expect_command(&mut stream, EHLO).await;
        reply(&mut stream, CAPABILITIES).await;
        expect_quit(&mut stream).await;
    })
    .await;
    let mut spec = peer.spec(SmtpMode::Starttls);
    spec.host = "localhost".into();
    assert_up(smtp::check_with_ca(&spec, BUDGET, &ctx(), Some(&ca)).await, Some(leaf));
    peer.finish().await;
}

#[tokio::test]
async fn implicit_tls_reports_the_verified_leaf() {
    let TestTls { acceptor, ca, leaf } = test_tls("127.0.0.1", false);
    let peer = Peer::start(|stream| async move {
        let mut stream = acceptor.accept(stream).await.unwrap();
        expect_ehlo(&mut stream, BANNER, CAPABILITIES).await;
        expect_quit(&mut stream).await;
    })
    .await;
    let spec = peer.spec(SmtpMode::ImplicitTls);
    assert_up(smtp::check_with_ca(&spec, BUDGET, &ctx(), Some(&ca)).await, Some(leaf));
    peer.finish().await;
}

#[tokio::test]
async fn invalid_tls_certificates_never_report_leaf_metadata() {
    for (name, expired, trust_ca) in [
        ("127.0.0.1", false, false),
        ("example.com", false, true),
        ("127.0.0.1", true, true),
    ] {
        let TestTls { acceptor, ca, .. } = test_tls(name, expired);
        let peer = Peer::start(|stream| async move {
            assert!(acceptor.accept(stream).await.is_err(), "expected TLS rejection");
        })
        .await;
        let spec = peer.spec(SmtpMode::ImplicitTls);
        let result = if trust_ca {
            smtp::check_with_ca(&spec, BUDGET, &ctx(), Some(&ca)).await
        } else {
            smtp::check(&spec, BUDGET, &ctx()).await
        };
        assert_down(result, Failure::Tls);
        peer.finish().await;
    }
}

#[tokio::test]
async fn trickled_reply_expires_under_the_original_budget_and_closes() {
    const TIMEOUT: Duration = Duration::from_millis(300);
    let peer = Peer::start(|mut stream| async move {
        sleep(Duration::from_millis(100)).await;
        reply(&mut stream, BANNER).await;
        expect_command(&mut stream, EHLO).await;
        for bytes in [b"250".as_slice(), b"-", b"p"] {
            reply(&mut stream, bytes).await;
            sleep(Duration::from_millis(40)).await;
        }
        expect_closed(&mut stream).await;
    })
    .await;
    let ctx = ctx();
    let start = Instant::now();
    let result = smtp::check(&peer.spec(SmtpMode::Plain), TIMEOUT, &ctx).await;
    let elapsed = start.elapsed();
    assert_down(result, Failure::Timeout);
    assert!(elapsed >= TIMEOUT && elapsed < TIMEOUT + Duration::from_millis(85));
    peer.finish().await;

    let healthy = Peer::start(|mut stream| async move {
        expect_ehlo(&mut stream, BANNER, CAPABILITIES).await;
        expect_quit(&mut stream).await;
    })
    .await;
    assert_up(smtp::check(&healthy.spec(SmtpMode::Plain), BUDGET, &ctx).await, None);
    healthy.finish().await;
}

#[tokio::test]
async fn peer_text_is_absent_from_success_and_failure_messages() {
    let banner = b"220 example.com fixture-secret-phrase\r\n";
    for last_reply in [b"250 example.com\r\n".as_slice(), b"550 fixture-secret-phrase\r\n"] {
        let peer = Peer::start(move |mut stream| async move {
            expect_ehlo(&mut stream, banner, last_reply).await;
            if last_reply.starts_with(b"250") {
                expect_quit(&mut stream).await;
            } else {
                expect_closed(&mut stream).await;
            }
        })
        .await;
        let result = smtp::check(&peer.spec(SmtpMode::Plain), BUDGET, &ctx()).await;
        if last_reply.starts_with(b"250") {
            assert_up(result, None);
        } else {
            assert_down(result, Failure::UnexpectedReply);
        }
        peer.finish().await;
    }
}

#[tokio::test]
async fn malformed_replies_are_unexpected() {
    for banner in [
        b"220-first\r\n250 mismatched code\r\n".as_slice(),
        b"220 missing CR\n",
        b"220?wrong separator\r\n",
        b"220 embedded\rCR\r\n",
        b"220-unterminated continuation\r\n",
    ] {
        let peer = Peer::start(move |mut stream| async move {
            reply(&mut stream, banner).await;
            stream.shutdown().await.unwrap();
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(
            smtp::check(&peer.spec(SmtpMode::Plain), BUDGET, &ctx()).await,
            Failure::UnexpectedReply,
        );
        peer.finish().await;
    }
}

#[tokio::test]
async fn an_overlong_unterminated_line_is_unexpected() {
    let peer = Peer::start(|mut stream| async move {
        let mut line = b"220 ".to_vec();
        line.resize(1024, b'x');
        reply(&mut stream, &line).await;
        // A close with unread bytes can reset the socket on Linux.
        let close = stream.read(&mut [0]).await;
        assert!(
            matches!(close, Ok(0)) || close.is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionReset)
        );
    })
    .await;
    assert_down(
        smtp::check(&peer.spec(SmtpMode::Plain), BUDGET, &ctx()).await,
        Failure::UnexpectedReply,
    );
    peer.finish().await;
}

#[tokio::test]
async fn too_many_reply_lines_or_bytes_are_unexpected() {
    for (lines, line_size) in [(65, 16), (40, 500)] {
        let peer = Peer::start(move |mut stream| async move {
            let mut line = b"220-".to_vec();
            line.resize(line_size - 2, b'x');
            line.extend_from_slice(b"\r\n");
            let mut banner = line.repeat(lines);
            banner.extend_from_slice(b"220 ready\r\n");
            reply(&mut stream, &banner).await;
        })
        .await;
        assert_down(
            smtp::check(&peer.spec(SmtpMode::Plain), BUDGET, &ctx()).await,
            Failure::UnexpectedReply,
        );
        peer.finish().await;
    }
}

#[tokio::test]
async fn closed_port_is_connection_refused() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let spec = SmtpSpec {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: listener.local_addr().unwrap().port(),
        tls: SmtpMode::Plain,
    };
    drop(listener);
    assert_down(smtp::check(&spec, BUDGET, &ctx()).await, Failure::ConnectionRefused);
}

#[test]
fn validates_hostname_and_port() {
    let mut spec = SmtpSpec {
        host: "https://example.com".into(),
        port: 0,
        tls: SmtpMode::Starttls,
    };
    let errors = smtp::validate(&spec).unwrap_err();
    assert!(errors.iter().any(|error| error.field == "host"));
    assert!(errors.iter().any(|error| error.field == "port"));
    spec.port = 587;
    for host in ["example.com", "localhost", "192.0.2.1", "2001:db8::1", "[2001:db8::1]"] {
        spec.host = host.into();
        assert!(smtp::validate(&spec).is_ok());
    }
}
