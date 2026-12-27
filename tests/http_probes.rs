use axum::body::{to_bytes, Body, Bytes};
use axum::extract::Request;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::routing::{any, get};
use axum::serve::Listener;
use axum::Router;
use futures_util::{stream, StreamExt};
use serde_json::json;
use status_page::crypto::{Key, Secret};
use status_page::monitor::{BasicAuth, HttpSpec, JsonOperator, JsonSpec, KeywordSpec};
use status_page::probe::{http, HttpCheck, ProbeCtx, ProbeResult, Verdict};
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

const TIMEOUT: Duration = Duration::from_secs(5);
const BODY_LIMIT: usize = 2 * 1024 * 1024;

struct Server {
    scheme: &'static str,
    address: SocketAddr,
    task: JoinHandle<()>,
}

impl Server {
    fn serve(scheme: &'static str, listener: impl Listener<Addr = SocketAddr>, router: Router) -> Self {
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { scheme, address, task }
    }

    async fn http(router: Router) -> Self {
        Self::serve("http", listen().await, router)
    }

    fn url(&self, path: &str) -> String {
        format!("{}://{}{path}", self.scheme, self.address)
    }

    fn spec(&self, path: &str) -> HttpSpec {
        HttpSpec::new(self.url(path).parse().unwrap())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn listen() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[0; 32])).unwrap()
}

fn expect(result: ProbeResult, verdict: Verdict, message: &str) {
    assert_eq!(result.verdict, verdict);
    assert_eq!(result.msg, message);
    assert!(result.msg.chars().count() <= 200);
}

#[tokio::test]
async fn accepted_codes() {
    let server = Server::http(
        Router::new()
            .route("/range", get(|| async { StatusCode::MULTI_STATUS }))
            .route("/exact", get(|| async { StatusCode::IM_A_TEAPOT }))
            .route("/rejected", get(|| async { StatusCode::BAD_REQUEST })),
    )
    .await;
    let ctx = ctx();
    for (path, status, verdict) in [
        ("/range", 207, Verdict::Up),
        ("/exact", 418, Verdict::Up),
        ("/rejected", 400, Verdict::Down),
    ] {
        let mut spec = server.spec(path);
        spec.accepted_status_codes = vec!["200-299".into(), "418".into()];
        let result = http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await;
        assert!(result.ping_ms.is_some());
        expect(result, verdict, &format!("HTTP {status}"));
    }
}

#[tokio::test]
async fn redirects_followed_up_to_limit() {
    let server = Server::http(
        Router::new()
            .route(
                "/start",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "step")]) }),
            )
            .route(
                "/step",
                get(|| async { (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/end#fragment")]) }),
            )
            .route("/end", get(|| async { StatusCode::NO_CONTENT })),
    )
    .await;
    let ctx = ctx();
    let mut spec = server.spec("/start");
    spec.max_redirects = 2;
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await,
        Verdict::Up,
        "HTTP 204",
    );
    spec.max_redirects = 1;
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await,
        Verdict::Down,
        "too many redirects",
    );
    spec.max_redirects = 0;
    spec.accepted_status_codes = vec!["302".into()];
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await,
        Verdict::Up,
        "HTTP 302",
    );
}

#[tokio::test]
async fn authorization_dropped_on_cross_origin_redirect() {
    let destination = Server::http(Router::new().route(
        "/end",
        get(|headers: HeaderMap| async move {
            assert!(!headers.contains_key(header::AUTHORIZATION));
            assert!(!headers.contains_key(header::REFERER));
            assert!(!headers.contains_key("x-private"));
            StatusCode::NO_CONTENT
        }),
    ))
    .await;
    let destination_url = destination.url("/end");
    let source = Server::http(
        Router::new()
            .route(
                "/start",
                get(|request: Request| async move {
                    assert_eq!(request.uri().query(), Some("private=fixture-query"));
                    assert!(request.headers()[header::AUTHORIZATION]
                        .to_str()
                        .unwrap()
                        .starts_with("Basic "));
                    (StatusCode::FOUND, [(header::LOCATION, "/same-origin")])
                }),
            )
            .route(
                "/same-origin",
                get(move |headers: HeaderMap| async move {
                    assert!(headers.contains_key(header::AUTHORIZATION));
                    assert!(headers.contains_key("x-private"));
                    assert!(!headers.contains_key(header::REFERER));
                    (StatusCode::FOUND, [(header::LOCATION, destination_url)])
                }),
            ),
    )
    .await;
    let mut spec = source.spec("/start?private=fixture-query");
    spec.headers.insert("x-private".into(), Secret::new("fixture-header"));
    spec.basic_auth = Some(BasicAuth {
        username: Secret::new("fixture-user"),
        password: Secret::new("fixture-password"),
    });
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx()).await,
        Verdict::Up,
        "HTTP 204",
    );
}

#[tokio::test]
async fn the_body_stays_on_the_origin_it_was_entered_for() {
    let destination = Server::http(Router::new().route(
        "/end",
        any(|request: Request| async move {
            assert_ne!(request.method(), Method::GET);
            assert!(to_bytes(request.into_body(), 64).await.unwrap().is_empty());
            StatusCode::NO_CONTENT
        }),
    ))
    .await;
    for (method, status) in [
        ("POST", StatusCode::TEMPORARY_REDIRECT),
        ("POST", StatusCode::PERMANENT_REDIRECT),
        ("PUT", StatusCode::FOUND),
    ] {
        let destination_url = destination.url("/end");
        let source = Server::http(Router::new().route(
            "/start",
            any(move |request: Request| async move {
                assert_eq!(to_bytes(request.into_body(), 64).await.unwrap(), "fixture-payload");
                (status, [(header::LOCATION, destination_url)])
            }),
        ))
        .await;
        let mut spec = source.spec("/start");
        spec.method = method.into();
        spec.body = Some(Secret::new("fixture-payload"));
        expect(
            http(&spec, HttpCheck::Status, TIMEOUT, &ctx()).await,
            Verdict::Up,
            "HTTP 204",
        );
    }
}

#[tokio::test]
async fn redirect_method_and_body_follow_http_semantics() {
    let server = Server::http(
        Router::new()
            .route(
                "/preserve",
                any(|| async { (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, "/rewrite")]) }),
            )
            .route(
                "/rewrite",
                any(|request: Request| async move {
                    assert_eq!(request.method(), Method::POST);
                    assert!(request.headers().contains_key(header::CONTENT_TYPE));
                    assert_eq!(to_bytes(request.into_body(), 64).await.unwrap(), "fixture-payload");
                    (StatusCode::SEE_OTHER, [(header::LOCATION, "/end")])
                }),
            )
            .route(
                "/end",
                get(|request: Request| async move {
                    assert!(!request.headers().contains_key(header::CONTENT_TYPE));
                    assert!(to_bytes(request.into_body(), 64).await.unwrap().is_empty());
                    StatusCode::NO_CONTENT
                }),
            ),
    )
    .await;
    let mut spec = server.spec("/preserve");
    spec.method = "POST".into();
    spec.headers.insert("content-type".into(), Secret::new("text/plain"));
    spec.body = Some(Secret::new("fixture-payload"));
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx()).await,
        Verdict::Up,
        "HTTP 204",
    );
}

#[tokio::test]
async fn keyword_found_missing_inverted() {
    let server = Server::http(Router::new().route("/", get(|| async { "Service ready ✓" }))).await;
    let spec = server.spec("/");
    let ctx = ctx();
    for (keyword, inverted, verdict, message) in [
        ("ready ✓", false, Verdict::Up, "HTTP 200"),
        ("absent", false, Verdict::Down, "keyword not found"),
        ("ready ✓", true, Verdict::Down, "keyword found"),
        ("absent", true, Verdict::Up, "HTTP 200"),
    ] {
        let check = KeywordSpec {
            keyword: keyword.into(),
            inverted,
        };
        expect(
            http(&spec, HttpCheck::Keyword(&check), TIMEOUT, &ctx).await,
            verdict,
            message,
        );
    }
}

#[tokio::test]
async fn json_query_each_operator() {
    use JsonOperator::{Contains, Eq, Ge, Gt, Le, Lt, Ne};

    let server = Server::http(Router::new().route(
        "/",
        get(|| async {
            axum::Json(json!({
                "components": [{"id": "y", "status": "down"}, {"id": "x", "status": "operational"}],
                "count": 3, "large": 9_007_199_254_740_993_u64, "values": [1, 2, 3], "label": "ready now"
            }))
        }),
    ))
    .await;
    let spec = server.spec("/");
    let ctx = ctx();
    for (path, operator, expected, matched) in [
        ("$.components[?@.id=='x'].status", Eq, json!("operational"), true),
        ("$.components[*].status", Eq, json!("operational"), true),
        ("$.count", Eq, json!(3.0), true),
        ("$.count", Ne, json!(4), true),
        ("$.count", Ne, json!(3), false),
        ("$.count", Lt, json!(4), true),
        ("$.count", Le, json!(3), true),
        ("$.count", Gt, json!(2), true),
        ("$.count", Ge, json!(3), true),
        ("$.count", Lt, json!("4"), false),
        ("$.large", Gt, json!(9_007_199_254_740_992_u64), true),
        ("$.large", Gt, json!(9_007_199_254_740_992.0), true),
        ("$.label", Contains, json!("ready"), true),
        ("$.values", Contains, json!(2), true),
        ("$.values", Contains, json!(4), false),
        ("$.missing", Ne, json!(null), false),
    ] {
        let check = JsonSpec {
            path: path.into(),
            operator,
            expected,
        };
        let result = http(&spec, HttpCheck::Json(&check), TIMEOUT, &ctx).await;
        assert_eq!(
            result.verdict,
            if matched { Verdict::Up } else { Verdict::Down },
            "{path} {operator:?}"
        );
    }
}

#[tokio::test]
async fn a_saved_json_query_never_stops_the_probe() {
    let levels = 22;
    let nested = (0..levels).fold(json!([1]), |inner, _| json!([inner]));
    let server = Server::http(Router::new().route("/", get(move || async move { axum::Json(nested) }))).await;
    let ctx = ctx();
    for (path, message) in [
        (
            format!("${}", "[0,0]".repeat(levels)),
            "JSON query takes too many steps",
        ),
        (format!("$[?{}@.id", "(".repeat(10_000)), "invalid JSONPath"),
    ] {
        let check = JsonSpec {
            path,
            operator: JsonOperator::Eq,
            expected: json!(2),
        };
        expect(
            http(&server.spec("/"), HttpCheck::Json(&check), TIMEOUT, &ctx).await,
            Verdict::Down,
            message,
        );
    }
}

#[tokio::test]
async fn message_never_contains_the_body() {
    let payload = "fixture-value-".repeat(80);
    let server = Server::http(
        Router::new()
            .route(
                "/json",
                get({
                    let payload = payload.clone();
                    move || async move { axum::Json(json!({"value": payload})) }
                }),
            )
            .route("/malformed", get(|| async { "fixture-raw-body" })),
    )
    .await;
    let ctx = ctx();
    let mut check = JsonSpec {
        path: "$.value".into(),
        operator: JsonOperator::Eq,
        expected: json!(payload),
    };
    expect(
        http(&server.spec("/json"), HttpCheck::Json(&check), TIMEOUT, &ctx).await,
        Verdict::Up,
        "JSON query matched",
    );
    check.expected = json!("fixture-expected");
    expect(
        http(&server.spec("/json"), HttpCheck::Json(&check), TIMEOUT, &ctx).await,
        Verdict::Down,
        "JSON query did not match",
    );
    expect(
        http(&server.spec("/malformed"), HttpCheck::Json(&check), TIMEOUT, &ctx).await,
        Verdict::Down,
        "invalid JSON response",
    );
    let listener = listen().await;
    let address = listener.local_addr().unwrap();
    drop(listener);
    let spec = HttpSpec::new(format!("http://{address}/?private=fixture-query").parse().unwrap());
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await,
        Verdict::Down,
        "connection refused",
    );
}

#[tokio::test]
async fn body_read_stops_at_two_mib() {
    let server = Server::http(
        Router::new()
            .route("/fits", get(|| async { Body::from(vec![b'x'; BODY_LIMIT]) }))
            .route("/oversized", get(|| async { Body::from(vec![b'x'; BODY_LIMIT + 1]) }))
            .route(
                "/stream",
                get(|| async {
                    Body::from_stream(
                        stream::once(async { Ok::<_, Infallible>(Bytes::from(vec![b'x'; BODY_LIMIT])) })
                            .chain(stream::pending()),
                    )
                }),
            ),
    )
    .await;
    let ctx = ctx();
    let check = KeywordSpec {
        keyword: "x".into(),
        inverted: false,
    };
    expect(
        http(&server.spec("/fits"), HttpCheck::Keyword(&check), TIMEOUT, &ctx).await,
        Verdict::Up,
        "HTTP 200",
    );
    for path in ["/oversized", "/stream"] {
        let spec = server.spec(path);
        expect(
            http(&spec, HttpCheck::Keyword(&check), TIMEOUT, &ctx).await,
            Verdict::Down,
            "response body limit reached (2 MiB)",
        );
        expect(
            http(&spec, HttpCheck::Status, TIMEOUT, &ctx).await,
            Verdict::Up,
            "HTTP 200",
        );
    }
}

#[tokio::test]
async fn slow_body_hits_the_timeout() {
    let server = Server::http(Router::new().route(
        "/",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(1300)).await;
            Body::from_stream(stream::unfold(0, |index| async move {
                match index {
                    0 => Some((Ok::<_, Infallible>(Bytes::from_static(b"a")), 1)),
                    1 => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        Some((Ok(Bytes::from_static(b"b")), 2))
                    }
                    _ => None,
                }
            }))
        }),
    ))
    .await;
    let spec = server.spec("/");
    let ctx = ctx();
    let check = KeywordSpec {
        keyword: "ab".into(),
        inverted: false,
    };
    let timeout = Duration::from_secs(2);
    let (status, keyword) = tokio::join!(
        http(&spec, HttpCheck::Status, timeout, &ctx),
        http(&spec, HttpCheck::Keyword(&check), timeout, &ctx),
    );
    expect(status, Verdict::Up, "HTTP 200");
    assert!(keyword.ping_ms.is_none());
    expect(keyword, Verdict::Down, "timeout");
}

struct TlsListener {
    tcp: TcpListener,
    tls: TlsAcceptor,
    connections: Arc<AtomicUsize>,
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, peer) = Listener::accept(&mut self.tcp).await;
            self.connections.fetch_add(1, Ordering::Relaxed);
            if let Ok(stream) = self.tls.accept(stream).await {
                return (stream, peer);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

#[tokio::test]
async fn tls_info_read_from_rcgen_certificate() {
    let mut params = rcgen::CertificateParams::new(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
    params.distinguished_name.push(rcgen::DnType::CommonName, "example.com");
    let expiry = params.not_after.unix_timestamp();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap().der().clone();
    let fingerprint: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &cert)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let config = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.serialize_der().try_into().unwrap())
        .unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let https = Server::serve(
        "https",
        TlsListener {
            tcp: listen().await,
            tls: TlsAcceptor::from(Arc::new(config)),
            connections: connections.clone(),
        },
        Router::new().route(
            "/",
            get(|| async { (StatusCode::NO_CONTENT, [(header::CONNECTION, "close")]) }),
        ),
    );
    let https_url = https.url("/");
    let http_server = Server::http(Router::new().route(
        "/",
        get(move || async move { (StatusCode::FOUND, [(header::LOCATION, https_url)]) }),
    ))
    .await;
    let mut spec = http_server.spec("/");
    let shared = ctx();
    let strict = shared.for_monitor();
    expect(
        http(&spec, HttpCheck::Status, TIMEOUT, &strict).await,
        Verdict::Down,
        "TLS error",
    );
    spec.ignore_tls = true;
    let monitor = shared.for_monitor();
    let before = connections.load(Ordering::Relaxed);
    let result = http(&spec, HttpCheck::Status, TIMEOUT, &monitor).await;
    let info = result.tls.clone().expect("final HTTPS certificate");
    expect(result, Verdict::Up, "HTTP 204");
    assert_eq!(info.not_after, expiry);
    assert_eq!(info.fingerprint_sha256, fingerprint);
    assert_eq!(info.subject, "CN=example.com");
    assert_eq!(info.issuer, "CN=example.com");
    assert_eq!(connections.load(Ordering::Relaxed) - before, 2);

    let cached = http(&spec, HttpCheck::Status, TIMEOUT, &monitor).await;
    assert_eq!(cached.tls.as_ref(), Some(&info));
    assert_eq!(connections.load(Ordering::Relaxed) - before, 3);

    let other = http(&spec, HttpCheck::Status, TIMEOUT, &shared.for_monitor()).await;
    assert_eq!(other.tls.as_ref(), Some(&info));
    assert_eq!(connections.load(Ordering::Relaxed) - before, 5);
}
