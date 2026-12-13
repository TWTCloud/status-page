use status_page::monitor::{RedisSpec, TlsMode};
use status_page::probe::redis;

fn spec(port: u16) -> RedisSpec {
    RedisSpec {
        host: "127.0.0.1".into(),
        port,
        tls: TlsMode::Plain,
        database: 0,
        key: None,
        username: None,
        password: None,
    }
}

#[test]
fn validates_the_redis_key() {
    let mut spec = spec(6379);
    for key in [
        "".into(),
        "x".repeat(4097),
        "probe\r\nkey".into(),
        "probe\u{85}key".into(),
    ] {
        spec.key = Some(key);
        assert!(redis::validate(&spec).is_err());
    }
    for key in ["probe:key with spaces".into(), "x".repeat(4096)] {
        spec.key = Some(key);
        assert!(redis::validate(&spec).is_ok());
    }
}

#[cfg(not(feature = "probe-redis"))]
#[tokio::test]
async fn redis_is_unavailable_without_the_feature() {
    use status_page::{
        crypto::Key,
        probe::{Failure, ProbeCtx},
    };
    use std::time::Duration;

    let ctx = ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap();
    assert!(!redis::available());
    let result = redis::check(&spec(6379), Duration::from_secs(1), &ctx).await;
    assert_eq!(result.msg, Failure::Unavailable.message());
}

#[cfg(feature = "probe-redis")]
mod enabled {
    use super::{redis, spec, RedisSpec, TlsMode};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use status_page::crypto::{Key, Secret};
    use status_page::probe::{Failure, ProbeCtx, ProbeResult, Verdict};
    use std::{future::Future, sync::Arc, time::Duration};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;
    use tokio::time::{timeout, Instant};
    use tokio_rustls::TlsAcceptor;

    const BUDGET: Duration = Duration::from_secs(3);
    const SHORT_BUDGET: Duration = Duration::from_millis(500);
    const FIXTURE_KEY: &str = "probe:present";
    const FIXTURE_USERNAME: &str = "monitor";

    fn ctx() -> ProbeCtx {
        ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
    }

    struct Peer {
        port: u16,
        task: JoinHandle<()>,
    }

    impl Peer {
        async fn start<F: Future<Output = ()> + Send + 'static>(
            serve: impl FnOnce(TcpStream) -> F + Send + 'static,
        ) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                serve(stream).await;
                assert!(
                    timeout(Duration::from_millis(100), listener.accept()).await.is_err(),
                    "probe connected again"
                );
            });
            Self { port, task }
        }

        async fn finish(self) {
            timeout(BUDGET, self.task).await.unwrap().unwrap();
        }
    }

    async fn expect_command(stream: &mut (impl AsyncRead + Unpin), command: &::redis::Cmd) {
        let expected = command.get_packed_command();
        let mut received = vec![0; expected.len()];
        assert!(
            stream.read_exact(&mut received).await.is_ok(),
            "incomplete Redis command"
        );
        assert!(received == expected, "unexpected Redis command");
    }

    fn assert_down(result: ProbeResult, failure: Failure) {
        assert_eq!(result.verdict, Verdict::Down);
        assert!(result.msg == failure.message(), "unexpected probe message");
        assert!(result.ping_ms.is_none());
        assert!(result.tls.is_none());
    }

    fn assert_up(result: &ProbeResult, budget: Duration) {
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.msg == "ok", "unexpected probe message");
        assert!(result.ping_ms.is_some_and(|ms| u128::from(ms) <= budget.as_millis()));
    }

    #[tokio::test]
    async fn pong_is_up() {
        let peer = Peer::start(|mut stream| async move {
            expect_command(&mut stream, &::redis::cmd("PING")).await;
            stream.write_all(b"+PONG\r\n").await.unwrap();
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        })
        .await;
        assert!(redis::available());
        let result = redis::check(&spec(peer.port), BUDGET, &ctx()).await;
        assert_up(&result, BUDGET);
        assert!(result.tls.is_none());
        peer.finish().await;
    }

    #[tokio::test]
    async fn missing_key_is_a_condition_mismatch() {
        let peer = Peer::start(|mut stream| async move {
            expect_command(&mut stream, &::redis::cmd("PING")).await;
            stream.write_all(b"+PONG\r\n").await.unwrap();
            expect_command(&mut stream, ::redis::cmd("EXISTS").arg(FIXTURE_KEY)).await;
            stream.write_all(b":0\r\n").await.unwrap();
        })
        .await;
        let mut spec = spec(peer.port);
        spec.key = Some(FIXTURE_KEY.into());
        assert_down(redis::check(&spec, BUDGET, &ctx()).await, Failure::ConditionMismatch);
        peer.finish().await;
    }

    #[tokio::test]
    async fn malformed_and_wrong_pong_replies_are_unexpected() {
        for reply in [b":not-an-integer\r\n".as_slice(), b"+OK\r\n", b"+PONG extra\r\n"] {
            let peer = Peer::start(move |mut stream| async move {
                expect_command(&mut stream, &::redis::cmd("PING")).await;
                stream.write_all(reply).await.unwrap();
            })
            .await;
            assert_down(
                redis::check(&spec(peer.port), BUDGET, &ctx()).await,
                Failure::UnexpectedReply,
            );
            peer.finish().await;
        }
    }

    #[tokio::test]
    async fn peer_errors_hide_secrets_and_keys() {
        for (reply, class) in [
            (
                b"-ERR fixture-only-marker probe:present\r\n".as_slice(),
                Failure::UnexpectedReply,
            ),
            (
                b"-NOAUTH fixture-only-marker probe:present\r\n",
                Failure::AuthenticationFailed,
            ),
        ] {
            let peer = Peer::start(move |mut stream| async move {
                expect_command(&mut stream, &::redis::cmd("PING")).await;
                stream.write_all(b"+PONG\r\n").await.unwrap();
                expect_command(&mut stream, ::redis::cmd("EXISTS").arg(FIXTURE_KEY)).await;
                stream.write_all(reply).await.unwrap();
            })
            .await;
            let mut spec = spec(peer.port);
            spec.key = Some(FIXTURE_KEY.into());
            assert_down(redis::check(&spec, BUDGET, &ctx()).await, class);
            peer.finish().await;
        }
    }

    fn fake_tls(expired: bool) -> (TlsAcceptor, String) {
        use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
        use rustls::ServerConfig;

        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.distinguished_name.push(DnType::CommonName, "Redis Test CA");
        let ca_key = KeyPair::generate().unwrap();
        let ca_cert = params.self_signed(&ca_key).unwrap();
        let ca_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca_cert.der())
        );
        let ca = rcgen::Issuer::new(params, ca_key);
        let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        if expired {
            params.not_after = date_time_ymd(2000, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &ca).unwrap();
        let config = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        (TlsAcceptor::from(Arc::new(config)), ca_pem)
    }

    #[tokio::test]
    async fn stalled_authentication_times_out_and_closes_without_retry() {
        let (acceptor, ca) = fake_tls(false);
        let mut random = [0; 24];
        aws_lc_rs::rand::fill(&mut random).unwrap();
        let password = Secret::new(STANDARD.encode(random));
        let expected_password = password.clone();
        let peer = Peer::start(move |stream| async move {
            let mut stream = acceptor.accept(stream).await.unwrap();
            expect_command(
                &mut stream,
                ::redis::cmd("AUTH")
                    .arg(FIXTURE_USERNAME)
                    .arg(expected_password.expose()),
            )
            .await;
            // A dropped rustls stream can close the transport without close_notify.
            let read = stream.read(&mut [0]).await;
            assert!(matches!(read, Ok(0)) || read.is_err_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof));
        })
        .await;
        let mut spec = spec(peer.port);
        spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
        spec.username = Some(Secret::new(FIXTURE_USERNAME));
        spec.password = Some(password);
        let ctx = ctx();
        let start = Instant::now();
        assert_down(redis::check(&spec, SHORT_BUDGET, &ctx).await, Failure::Timeout);
        assert!(start.elapsed() < SHORT_BUDGET + Duration::from_millis(200));
        peer.finish().await;
    }

    #[tokio::test]
    async fn expired_leaf_is_rejected_without_reporting_metadata() {
        let (acceptor, ca) = fake_tls(true);
        let peer = Peer::start(move |stream| async move {
            assert!(
                acceptor.accept(stream).await.is_err(),
                "expired TLS handshake succeeded"
            );
        })
        .await;
        let mut spec = spec(peer.port);
        spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
        assert_down(redis::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
        peer.finish().await;
    }
    fn fixture_file(name: &str) -> Vec<u8> {
        std::fs::read(std::env::var_os(name).expect("missing Redis fixture path"))
            .expect("could not read Redis fixture file")
    }

    fn fixture_ca(name: &str) -> TlsMode {
        TlsMode::Verified {
            ca_pem: Some(String::from_utf8(fixture_file(name)).expect("expected a PEM fixture CA")),
        }
    }

    fn fixture_spec() -> RedisSpec {
        let port = std::env::var("PHASE5_REDIS_PORT").unwrap().parse().unwrap();
        let mut spec = spec(port);
        spec.tls = fixture_ca("PHASE5_REDIS_CA");
        spec.database = 1;
        spec.username = Some(Secret::new(FIXTURE_USERNAME));
        spec.password = Some(Secret::new(std::env::var("PHASE5_REDIS_PASSWORD").unwrap()));
        spec
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn fixture_ping_reports_the_verified_leaf() {
        use status_page::probe::tls::info_from_der;

        let result = redis::check(&fixture_spec(), BUDGET, &ctx()).await;
        assert_up(&result, BUDGET);
        let leaf = info_from_der(&fixture_file("PHASE5_REDIS_LEAF")).expect("expected a fixture leaf");
        assert_eq!(result.tls, Some(leaf));
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn fixture_exists_uses_the_selected_database() {
        let mut spec = fixture_spec();
        let ctx = ctx();
        spec.key = Some(FIXTURE_KEY.into());
        assert_up(&redis::check(&spec, BUDGET, &ctx).await, BUDGET);
        spec.key = Some("probe:missing".into());
        assert_down(redis::check(&spec, BUDGET, &ctx).await, Failure::ConditionMismatch);
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn fixture_wrong_password_is_an_authentication_failure() {
        let mut spec = fixture_spec();
        spec.password = Some(Secret::new(std::env::var("PHASE5_REDIS_WRONG_PASSWORD").unwrap()));
        assert_down(redis::check(&spec, BUDGET, &ctx()).await, Failure::AuthenticationFailed);
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn fixture_wrong_ca_is_a_tls_error() {
        let mut spec = fixture_spec();
        spec.tls = fixture_ca("PHASE5_REDIS_WRONG_CA");
        assert_down(redis::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn probe_principal_cannot_write_or_read_outside_the_key_scope() {
        use ::redis::{aio::MultiplexedConnection, RedisConnectionInfo, RedisResult, Value};
        use status_page::probe::tls::verified_client_config;
        use tokio_rustls::TlsConnector;

        let spec = fixture_spec();
        let config = verified_client_config(spec.tls.ca_pem()).unwrap();
        let denied_commands = async {
            let stream = TcpStream::connect((spec.host.as_str(), spec.port)).await.unwrap();
            let name = rustls::pki_types::ServerName::try_from(spec.host).unwrap();
            let stream = TlsConnector::from(Arc::new(config))
                .connect(name, stream)
                .await
                .unwrap();
            let info = RedisConnectionInfo::default()
                .set_db(i64::from(spec.database))
                .set_username(spec.username.unwrap().expose())
                .set_password(spec.password.unwrap().expose())
                .set_skip_set_lib_name();
            let Ok((mut connection, driver)) = MultiplexedConnection::new(&info, stream).await else {
                panic!("expected authenticated fixture connection");
            };
            let commands = async {
                let replies: [RedisResult<Value>; 2] = [
                    ::redis::cmd("SET")
                        .arg(FIXTURE_KEY)
                        .arg("denied")
                        .query_async(&mut connection)
                        .await,
                    ::redis::cmd("EXISTS")
                        .arg("outside:probe")
                        .query_async(&mut connection)
                        .await,
                ];
                for reply in replies {
                    assert!(
                        reply.is_err_and(|error| error.code() == Some("NOPERM")),
                        "expected ACL denial"
                    );
                }
            };
            tokio::select! {
                () = driver => panic!("fixture driver stopped early"),
                () = commands => {}
            }
        };
        timeout(BUDGET, denied_commands).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires the redis CI fixture"]
    async fn fixture_stalled_tls_closes_without_retry() {
        let mut spec = fixture_spec();
        let fixture_port = spec.port;
        let peer = Peer::start(move |mut client| async move {
            let mut upstream = TcpStream::connect(("127.0.0.1", fixture_port)).await.unwrap();
            let (mut client_read, _client_write) = client.split();
            let (mut upstream_read, mut upstream_write) = upstream.split();
            // Forward ClientHello to Redis and withhold its TLS response from the probe.
            let mut server_byte = [0];
            let (forwarded, reply) = tokio::join!(
                tokio::io::copy(&mut client_read, &mut upstream_write),
                upstream_read.read_exact(&mut server_byte),
            );
            assert!(
                forwarded.is_ok_and(|bytes| bytes > 0),
                "expected a closed client socket"
            );
            assert!(reply.is_ok(), "fixture never replied to ClientHello");
        })
        .await;
        spec.port = peer.port;
        assert_down(redis::check(&spec, SHORT_BUDGET, &ctx()).await, Failure::Timeout);
        peer.finish().await;
    }
}
