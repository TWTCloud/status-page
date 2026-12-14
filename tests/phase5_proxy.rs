use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use status_page::collector_contract::{eligibility, Capabilities, LocationKind, Transport, UnavailableReason};
use status_page::crypto::{Key, Secret};
use status_page::monitor::{BasicAuth, HttpSpec, JsonOperator, JsonSpec, KeywordSpec, ProxyScheme, ProxySpec};
use status_page::probe::{
    proxy::{self, CheckSpec},
    tls::info_from_der,
    Failure, HttpCheck, ProbeCtx, ProbeResult, TlsInfo, Verdict,
};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;

const BUDGET: Duration = Duration::from_secs(5);
const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

fn context(key: u8) -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[key; 32])).unwrap()
}

fn auth(user: &str, password: &str) -> BasicAuth {
    BasicAuth {
        username: Secret::new(user),
        password: Secret::new(password),
    }
}

fn spec(scheme: ProxyScheme, addr: SocketAddr) -> ProxySpec {
    ProxySpec {
        scheme,
        host: addr.ip().to_string(),
        port: addr.port(),
        auth: None,
    }
}

fn http(addr: SocketAddr) -> HttpSpec {
    target(&format!("http://{addr}/check"))
}

fn target(url: &str) -> HttpSpec {
    HttpSpec::new(url.parse().unwrap())
}

async fn probe(http: &HttpSpec, proxy: &ProxySpec, extra: HttpCheck<'_>) -> ProbeResult {
    proxy::check(CheckSpec { http, proxy, extra }, BUDGET, &context(1)).await
}

async fn tls_probe(http: &HttpSpec, proxy: &ProxySpec, ca: &str) -> ProbeResult {
    proxy::check_with_ca(
        CheckSpec {
            http,
            proxy,
            extra: HttpCheck::Status,
        },
        BUDGET,
        &context(1),
        Some(ca),
    )
    .await
}

fn assert_up(result: &ProbeResult) {
    assert_eq!(result.verdict, Verdict::Up, "{}", result.msg);
    assert_eq!(result.msg, "ok");
    assert!(result.ping_ms.is_some());
}

fn assert_down(result: &ProbeResult, failure: Failure) {
    assert_eq!(result.verdict, Verdict::Down);
    assert_eq!(result.msg, failure.message());
}

struct Peer<T> {
    addr: SocketAddr,
    response: JoinHandle<T>,
}

impl<T> Peer<T> {
    async fn finish(mut self) -> T {
        timeout(BUDGET, &mut self.response).await.unwrap().unwrap()
    }
}

impl<T> Drop for Peer<T> {
    fn drop(&mut self) {
        self.response.abort();
    }
}

async fn listen(ip: IpAddr) -> TcpListener {
    TcpListener::bind((ip, 0)).await.unwrap()
}

async fn peer<T, F, Fut>(ip: IpAddr, serve: F) -> Peer<T>
where
    T: Send + 'static,
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = T> + Send,
{
    let server = listen(ip).await;
    Peer {
        addr: server.local_addr().unwrap(),
        response: tokio::spawn(async move { serve(server.accept().await.unwrap().0).await }),
    }
}

async fn request(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut buffer = Vec::new();
    while !buffer.ends_with(b"\r\n\r\n") {
        assert!(buffer.len() < 8192, "oversized fixture request");
        buffer.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(buffer).unwrap()
}

fn header<'a>(head: &'a str, expected: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(expected).then(|| value.trim())
    })
}

async fn respond(stream: &mut (impl AsyncWrite + Unpin), status: &str, headers: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn http_peer(ip: IpAddr, status: &'static str, body: &'static str) -> Peer<String> {
    peer(ip, move |mut stream| async move {
        let head = request(&mut stream).await;
        respond(&mut stream, status, "", body).await;
        head
    })
    .await
}

async fn relay(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), addr: SocketAddr) {
    let mut upstream = TcpStream::connect(addr).await.unwrap();
    let _ = io::copy_bidirectional(stream, &mut upstream).await;
}

async fn connect_proxy(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), addr: SocketAddr, wait: Duration) -> String {
    let head = request(stream).await;
    sleep(wait).await;
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .unwrap();
    relay(stream, addr).await;
    head
}

struct Ca {
    params: rcgen::CertificateParams,
    key: rcgen::KeyPair,
    pem: String,
}

impl Ca {
    fn new() -> Self {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(cert.der())
        );
        Self { params, key, pem }
    }

    fn server(&self, name: &str, ip: IpAddr) -> (TlsAcceptor, TlsInfo) {
        let mut params = rcgen::CertificateParams::new(vec![ip.to_string()]).unwrap();
        params.distinguished_name.push(rcgen::DnType::CommonName, name);
        let key = rcgen::KeyPair::generate().unwrap();
        let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
        let cert = params.signed_by(&key, &issuer).unwrap().der().clone();
        let info = info_from_der(&cert).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key.serialize_der().try_into().unwrap())
            .unwrap();
        (TlsAcceptor::from(Arc::new(config)), info)
    }
}

async fn tls_origin(acceptor: TlsAcceptor, addr: IpAddr, delay: Duration) -> Peer<String> {
    peer(addr, move |stream| async move {
        let mut stream = acceptor.accept(stream).await.unwrap();
        let head = request(&mut stream).await;
        sleep(delay).await;
        respond(&mut stream, "200 OK", "", "fixture").await;
        let _ = stream.shutdown().await;
        head
    })
    .await
}

#[tokio::test]
async fn http_keyword_and_json_use_forward_proxy() {
    let keyword = KeywordSpec {
        keyword: "readiness".into(),
        inverted: false,
    };
    let mut json = JsonSpec {
        path: "$.readiness".into(),
        operator: JsonOperator::Gt,
        expected: json!(5),
    };
    let mut http = target("http://origin.example.com/check");
    http.accepted_status_codes = vec!["202".into()];
    for extra in [HttpCheck::Status, HttpCheck::Keyword(&keyword), HttpCheck::Json(&json)] {
        let forward = http_peer(V4, "202 Accepted", r#"{"readiness":7}"#).await;
        let result = probe(&http, &spec(ProxyScheme::Http, forward.addr), extra).await;
        assert_up(&result);
        assert!(forward
            .finish()
            .await
            .starts_with("GET http://origin.example.com/check HTTP/1.1\r\n"));
    }

    json.expected = json!(9);
    let forward = http_peer(V4, "202 Accepted", r#"{"readiness":7}"#).await;
    let result = probe(&http, &spec(ProxyScheme::Http, forward.addr), HttpCheck::Json(&json)).await;
    assert_down(&result, Failure::ConditionMismatch);
    let forward = http_peer(V4, "201 Created", "").await;
    let result = probe(&http, &spec(ProxyScheme::Http, forward.addr), HttpCheck::Status).await;
    assert_eq!(result.verdict, Verdict::Down);
    assert_eq!(result.msg, "HTTP 201");
}

#[tokio::test]
async fn rejected_http_status_matches_direct_and_survives_sanitization() {
    let origin = http_peer(V4, "503 fixture reply", "").await;
    let forward = http_peer(V4, "503 fixture reply", "").await;
    let direct = status_page::probe::http(&http(origin.addr), HttpCheck::Status, BUDGET, &context(1)).await;
    let proxied = probe(
        &target("http://origin.example.com/"),
        &spec(ProxyScheme::Http, forward.addr),
        HttpCheck::Status,
    )
    .await;
    assert_eq!(direct.msg, "HTTP 503");
    assert_eq!(proxied.verdict, direct.verdict);
    assert_eq!(proxied.msg, direct.msg);
    assert_eq!(proxied.clone().phase5_safe().unwrap().msg, direct.msg);
    let mut unclassified = proxied;
    unclassified.msg.push_str(" peer text");
    assert_eq!(
        unclassified.phase5_safe().unwrap().msg,
        Failure::UnexpectedReply.message()
    );
    origin.finish().await;
    forward.finish().await;
}

#[tokio::test]
async fn no_cross_hop_credentials() {
    let ca = Ca::new();
    let (tls, leaf) = ca.server("origin.example.com", V4);
    let origin = tls_origin(tls, V4, Duration::ZERO).await;
    let addr = origin.addr;
    let tunnel = peer(V4, move |mut stream| async move {
        connect_proxy(&mut stream, addr, Duration::ZERO).await
    })
    .await;
    let mut http = target(&format!("https://{addr}/check"));
    http.basic_auth = Some(auth("origin", "pass"));
    http.headers
        .insert("Proxy-Authorization".into(), Secret::new("fixture-origin-header"));
    let mut proxy = spec(ProxyScheme::Http, tunnel.addr);
    proxy.auth = Some(auth("proxy", "pass"));
    let result = tls_probe(&http, &proxy, &ca.pem).await;
    assert_up(&result);
    assert_eq!(result.tls, Some(leaf));

    let forwarded = origin.finish().await;
    assert_eq!(header(&forwarded, "authorization"), Some("Basic b3JpZ2luOnBhc3M="));
    assert!(header(&forwarded, "proxy-authorization").is_none());
    let connect = tunnel.finish().await;
    assert!(connect.starts_with(&format!("CONNECT {addr} HTTP/1.1\r\n")));
    assert_eq!(header(&connect, "proxy-authorization"), Some("Basic cHJveHk6cGFzcw=="));
    assert!(header(&connect, "authorization").is_none());
}

#[tokio::test]
async fn https_proxy_reports_the_verified_target_leaf() {
    let ca = Ca::new();
    let (tls, target_leaf) = ca.server("origin.example.com", V4);
    let (proxy_tls, proxy_leaf) = ca.server("proxy.example.com", V4);
    let origin = tls_origin(tls, V4, Duration::ZERO).await;
    let addr = origin.addr;
    let tunnel = peer(V4, move |stream| async move {
        let mut stream = proxy_tls.accept(stream).await.unwrap();
        connect_proxy(&mut stream, addr, Duration::ZERO).await
    })
    .await;
    // The proxy and target deliberately share a TLS server name (the loopback IP).
    let http = target(&format!("https://{addr}/check"));
    let result = tls_probe(&http, &spec(ProxyScheme::Https, tunnel.addr), &ca.pem).await;
    assert_up(&result);
    assert_ne!(target_leaf, proxy_leaf);
    assert_eq!(result.tls, Some(target_leaf));
}

#[tokio::test]
async fn https_forward_proxy_does_not_report_its_own_certificate() {
    let ca = Ca::new();
    let (tls, _) = ca.server("proxy.example.com", V6);
    let forward = tls_origin(tls, V6, Duration::ZERO).await;
    let http = target("http://[2001:db8::1]/check");
    let result = tls_probe(&http, &spec(ProxyScheme::Https, forward.addr), &ca.pem).await;
    assert_up(&result);
    assert!(result.tls.is_none());
    assert!(forward
        .finish()
        .await
        .starts_with("GET http://[2001:db8::1]/check HTTP/1.1\r\n"));
}

#[tokio::test]
async fn ignored_origin_tls_cannot_disable_proxy_verification() {
    let ca = Ca::new();
    let unknown = Ca::new();
    let (tls, _) = unknown.server("origin.example.com", V4);
    let (proxy_tls, _) = ca.server("proxy.example.com", V4);
    let origin = tls_origin(tls, V4, Duration::ZERO).await;
    let addr = origin.addr;
    let tunnel = peer(V4, move |stream| async move {
        let mut stream = proxy_tls.accept(stream).await.unwrap();
        connect_proxy(&mut stream, addr, Duration::ZERO).await
    })
    .await;
    let mut http = target(&format!("https://{addr}/check"));
    http.ignore_tls = true;
    let result = tls_probe(&http, &spec(ProxyScheme::Https, tunnel.addr), &ca.pem).await;
    assert_up(&result);
    assert!(result.tls.is_none());

    let (unknown_proxy, _) = unknown.server("proxy.example.com", V4);
    let wrong = peer(
        V4,
        move |stream| async move { unknown_proxy.accept(stream).await.is_err() },
    )
    .await;
    let result = tls_probe(&http, &spec(ProxyScheme::Https, wrong.addr), &ca.pem).await;
    assert_down(&result, Failure::Tls);
    assert!(wrong.finish().await);
    assert!(result.tls.is_none());
}

#[tokio::test]
async fn wrong_proxy_credentials_override_accepted_status() {
    for scheme in ["http", "https"] {
        let wrong = http_peer(V4, "407 Proxy Authentication Required", "fixture-reply").await;
        let mut proxy = spec(ProxyScheme::Http, wrong.addr);
        proxy.auth = Some(auth("proxy", "wrong"));
        let mut http = target(&format!("{scheme}://origin.example.com/check"));
        http.accepted_status_codes = vec!["407".into()];
        let result = probe(&http, &proxy, HttpCheck::Status).await;
        assert_down(&result, Failure::AuthenticationFailed);
        assert!(header(&wrong.finish().await, "proxy-authorization").is_some());
    }
}

#[tokio::test]
async fn socks_routes_local_and_remote_dns_over_ipv4_and_ipv6() {
    for (scheme, proxy_ip, host, expected) in [
        (ProxyScheme::Socks5, V4, "localhost", Vec::new()),
        (
            ProxyScheme::Socks5h,
            V4,
            "origin.example.com",
            b"origin.example.com".to_vec(),
        ),
        (ProxyScheme::Socks5, V6, "[::1]", Ipv6Addr::LOCALHOST.octets().to_vec()),
        (
            ProxyScheme::Socks5h,
            V6,
            "127.0.0.1",
            Ipv4Addr::LOCALHOST.octets().to_vec(),
        ),
    ] {
        let socks = peer(proxy_ip, |mut stream| async move {
            assert_eq!(stream.read_u8().await.unwrap(), 5);
            let len = stream.read_u8().await.unwrap();
            let mut methods = vec![0; usize::from(len)];
            stream.read_exact(&mut methods).await.unwrap();
            assert!(methods.contains(&0));
            stream.write_all(&[5, 0]).await.unwrap();
            let mut head = [0; 4];
            stream.read_exact(&mut head).await.unwrap();
            assert_eq!(&head[..3], &[5, 1, 0]);
            let len = match head[3] {
                1 => 4,
                4 => 16,
                3 => usize::from(stream.read_u8().await.unwrap()),
                _ => panic!("unexpected SOCKS address type"),
            };
            let mut wire = vec![0; len];
            stream.read_exact(&mut wire).await.unwrap();
            assert_eq!(stream.read_u16().await.unwrap(), 80);
            stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]).await.unwrap();
            let head_http = request(&mut stream).await;
            respond(&mut stream, "200 OK", "", "").await;
            (head[3], wire, head_http)
        })
        .await;
        let result = probe(
            &target(&format!("http://{host}/check")),
            &spec(scheme, socks.addr),
            HttpCheck::Status,
        )
        .await;
        assert_up(&result);
        let (address_type, destination, origin_request) = socks.finish().await;
        if expected.is_empty() {
            assert!(matches!(address_type, 1 | 4), "local DNS must supply a literal address");
        } else {
            assert_eq!(destination, expected);
        }
        assert!(origin_request.starts_with("GET /check HTTP/1.1\r\n"));
        assert!(header(&origin_request, "proxy-authorization").is_none());
    }
}

async fn c_string(stream: &mut TcpStream) -> Vec<u8> {
    let mut value = Vec::new();
    for _ in 0..256 {
        let byte = stream.read_u8().await.unwrap();
        if byte == 0 {
            return value;
        }
        value.push(byte);
    }
    panic!("oversized fixture field");
}

#[tokio::test]
async fn socks4_and_socks4a_do_not_send_credentials() {
    for scheme in [ProxyScheme::Socks4, ProxyScheme::Socks4a] {
        let socks = peer(V4, move |mut stream| async move {
            let mut head = [0; 8];
            stream.read_exact(&mut head).await.unwrap();
            assert_eq!(&head[..4], &[4, 1, 0, 80]);
            assert!(c_string(&mut stream).await.is_empty());
            if scheme == ProxyScheme::Socks4a {
                assert_eq!(&head[4..7], &[0, 0, 0]);
                assert_ne!(head[7], 0);
                assert_eq!(c_string(&mut stream).await, b"origin.example.com");
            } else {
                assert_eq!(&head[4..], &[127, 0, 0, 1]);
            }
            stream.write_all(&[0, 90, 0, 80, 127, 0, 0, 1]).await.unwrap();
            let origin = request(&mut stream).await;
            assert!(header(&origin, "proxy-authorization").is_none());
            respond(&mut stream, "200 OK", "", "").await;
        })
        .await;
        let host = if scheme == ProxyScheme::Socks4a {
            "origin.example.com"
        } else {
            "127.0.0.1"
        };
        let http = target(&format!("http://{host}/check"));
        assert_up(&probe(&http, &spec(scheme, socks.addr), HttpCheck::Status).await);
        socks.finish().await;
    }
}

#[tokio::test]
async fn socks5_authentication_stays_on_the_socks_hop() {
    for accepted in [true, false] {
        let socks = peer(V4, move |mut stream| async move {
            let mut methods = [0; 3];
            stream.read_exact(&mut methods).await.unwrap();
            assert_eq!(methods, [5, 1, 2]);
            stream.write_all(&[5, 2]).await.unwrap();
            let mut credentials = [0; 12];
            stream.read_exact(&mut credentials).await.unwrap();
            assert_eq!(&credentials, b"\x01\x05proxy\x04pass");
            stream.write_all(&[1, u8::from(!accepted)]).await.unwrap();
            if accepted {
                let mut connect = [0; 10];
                stream.read_exact(&mut connect).await.unwrap();
                assert_eq!(connect, [5, 1, 0, 1, 127, 0, 0, 1, 0, 80]);
                stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 80]).await.unwrap();
                let origin = request(&mut stream).await;
                assert!(header(&origin, "proxy-authorization").is_none());
                respond(&mut stream, "200 OK", "", "").await;
            }
        })
        .await;
        let mut proxy = spec(ProxyScheme::Socks5, socks.addr);
        proxy.auth = Some(auth("proxy", "pass"));
        let http = target("http://127.0.0.1/check");
        let result = probe(&http, &proxy, HttpCheck::Status).await;
        if accepted {
            assert_up(&result);
        } else {
            assert_down(&result, Failure::AuthenticationFailed);
        }
        socks.finish().await;
    }
}

#[tokio::test]
async fn proxy_failure_never_dials_origin() {
    let origin = listen(V4).await;
    let unavailable = listen(V4).await;
    let addr = unavailable.local_addr().unwrap();
    drop(unavailable);
    let http = http(origin.local_addr().unwrap());
    assert_down(
        &probe(&http, &spec(ProxyScheme::Http, addr), HttpCheck::Status).await,
        Failure::ConnectionRefused,
    );
    assert!(timeout(Duration::from_millis(100), origin.accept()).await.is_err());
}

#[tokio::test]
async fn redirects_strip_origin_credentials_and_keep_proxy_auth() {
    let forward = listen(V4).await;
    let addr = forward.local_addr().unwrap();
    let hops = tokio::spawn(async move {
        let (mut first, _) = forward.accept().await.unwrap();
        let first_head = request(&mut first).await;
        respond(
            &mut first,
            "302 Found",
            "Location: http://second.example.com/next\r\n",
            "",
        )
        .await;
        drop(first);
        let (mut second, _) = forward.accept().await.unwrap();
        let second_head = request(&mut second).await;
        respond(&mut second, "200 OK", "", "").await;
        (first_head, second_head)
    });
    let mut http = target("http://first.example.com/check");
    http.basic_auth = Some(auth("origin", "pass"));
    http.headers
        .insert("x-fixture-secret".into(), Secret::new("fixture-header"));
    let mut proxy = spec(ProxyScheme::Http, addr);
    proxy.auth = Some(auth("proxy", "pass"));
    assert_up(&probe(&http, &proxy, HttpCheck::Status).await);
    let (first, second) = timeout(BUDGET, hops).await.unwrap().unwrap();
    assert!(second.starts_with("GET http://second.example.com/next HTTP/1.1\r\n"));
    assert!(header(&first, "authorization").is_some());
    assert!(header(&first, "x-fixture-secret").is_some());
    assert!(header(&second, "authorization").is_none());
    assert!(header(&second, "x-fixture-secret").is_none());
    assert_eq!(header(&first, "proxy-authorization"), Some("Basic cHJveHk6cGFzcw=="));
    assert_eq!(header(&second, "proxy-authorization"), Some("Basic cHJveHk6cGFzcw=="));
}

#[tokio::test]
async fn proxy_and_origin_share_one_deadline() {
    let ca = Ca::new();
    let (tls, _) = ca.server("origin.example.com", V4);
    let delay = Duration::from_millis(300);
    let origin = peer(V4, move |stream| async move {
        let mut stream = tls.accept(stream).await.unwrap();
        let head = request(&mut stream).await;
        let closed_before_reply = tokio::select! {
            outcome = stream.read_u8() => outcome.is_err(),
            _ = sleep(delay) => false,
        };
        (head, closed_before_reply)
    })
    .await;
    let addr = origin.addr;
    let tunnel = peer(V4, move |mut stream| async move {
        connect_proxy(&mut stream, addr, delay).await
    })
    .await;
    let http = target(&format!("https://{addr}/check"));
    let proxy = spec(ProxyScheme::Http, tunnel.addr);
    let result = proxy::check_with_ca(
        CheckSpec {
            http: &http,
            proxy: &proxy,
            extra: HttpCheck::Status,
        },
        Duration::from_millis(500),
        &context(1),
        Some(&ca.pem),
    )
    .await;
    assert_down(&result, Failure::Timeout);
    let (head, closed_before_reply) = origin.finish().await;
    assert!(head.starts_with("GET /check HTTP/1.1\r\n"));
    assert!(closed_before_reply);

    let subsequent = http_peer(V4, "200 OK", "").await;
    assert_up(
        &probe(
            &target("http://origin.example.com/check"),
            &spec(ProxyScheme::Http, subsequent.addr),
            HttpCheck::Status,
        )
        .await,
    );
}

#[tokio::test]
async fn simultaneous_monitors_keep_clients_and_credentials_isolated() {
    let a = http_peer(V4, "200 OK", "").await;
    let b = http_peer(V4, "200 OK", "").await;
    let mut a_proxy = spec(ProxyScheme::Http, a.addr);
    a_proxy.auth = Some(auth("proxy", "one"));
    let mut b_proxy = spec(ProxyScheme::Http, b.addr);
    b_proxy.auth = Some(auth("proxy", "two"));
    let http = target("http://origin.example.com/check");
    let a_ctx = context(1);
    let b_ctx = context(2);
    let (first, second) = tokio::join!(
        proxy::check(
            CheckSpec {
                http: &http,
                proxy: &a_proxy,
                extra: HttpCheck::Status
            },
            BUDGET,
            &a_ctx
        ),
        proxy::check(
            CheckSpec {
                http: &http,
                proxy: &b_proxy,
                extra: HttpCheck::Status
            },
            BUDGET,
            &b_ctx
        ),
    );
    assert_up(&first);
    assert_up(&second);
    assert_eq!(
        header(&a.finish().await, "proxy-authorization"),
        Some("Basic cHJveHk6b25l")
    );
    assert_eq!(
        header(&b.finish().await, "proxy-authorization"),
        Some("Basic cHJveHk6dHdv")
    );
}

#[tokio::test]
async fn explicit_proxy_ignores_environment() {
    const CHILD: &str = "PHASE5_PROXY_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let forward = http_peer(V4, "200 OK", "").await;
        let http = target("http://origin.example.com/check");
        assert_up(&probe(&http, &spec(ProxyScheme::Http, forward.addr), HttpCheck::Status).await);
        assert!(forward.finish().await.starts_with("GET http://origin.example.com/"));
        return;
    }
    let unexpected = listen(V4).await;
    let url = format!("http://{}", unexpected.local_addr().unwrap());
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "explicit_proxy_ignores_environment"])
        .env(CHILD, "1")
        .env("HTTP_PROXY", &url)
        .env("http_proxy", &url)
        .env("ALL_PROXY", &url)
        .env("all_proxy", &url)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    assert!(timeout(Duration::from_millis(100), unexpected.accept()).await.is_err());
}

#[test]
fn compiled_proxy_capability_still_excludes_shared_collectors() {
    let caps = Capabilities::compiled();
    assert!(caps.options.iter().any(|option| option == "proxy"));
    for kind in ["http", "keyword", "json-query"] {
        assert_eq!(eligibility(&LocationKind::Local, &caps, kind, Transport::Proxy), Ok(()));
        assert_eq!(
            eligibility(
                &LocationKind::Shared {
                    region: "Fixture".into()
                },
                &caps,
                kind,
                Transport::Proxy
            ),
            Err(UnavailableReason::LocationPolicy)
        );
    }
}
