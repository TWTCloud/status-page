use status_page::crypto::Key;
use status_page::monitor::{PostgresSpec, SqlRead, TlsMode};
use status_page::probe::{postgres, Failure, ProbeCtx, ProbeResult, Verdict};
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::TcpListener;

const BUDGET: Duration = Duration::from_secs(3);

fn spec(port: u16) -> PostgresSpec {
    PostgresSpec {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port,
        database: "fixture".into(),
        tls: TlsMode::Plain,
        read: None,
        username: None,
        password: None,
    }
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn assert_down(result: ProbeResult, failure: Failure) {
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == failure.message(), "unexpected failure classification");
    assert_eq!(result.ping_ms, None);
    assert_eq!(result.tls, None);
}

#[tokio::test]
async fn read_shape_rejects_writes() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut spec = spec(listener.local_addr().unwrap().port());
    for name in ["sample;DROP", "sample data", "sample\"data", "one.two.three"] {
        for field in ["relation", "column"] {
            let mut read = SqlRead {
                relation: "checks.sample".into(),
                column: "value".into(),
                where_equal: None,
            };
            if field == "relation" {
                read.relation = name.into();
            } else {
                read.column = name.into();
            }
            spec.read = Some(read);
            assert!(postgres::validate(&spec)
                .unwrap_err()
                .iter()
                .any(|error| error.field == field));
            let failure = if cfg!(feature = "probe-postgres") {
                Failure::InvalidConfiguration
            } else {
                Failure::Unavailable
            };
            assert_down(postgres::check(&spec, BUDGET, &ctx()).await, failure);
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept())
        .await
        .is_err());
}

#[cfg(not(feature = "probe-postgres"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!postgres::available());
    assert_down(postgres::check(&spec(5432), BUDGET, &ctx()).await, Failure::Unavailable);
}

#[cfg(feature = "probe-postgres")]
mod enabled {
    use super::*;
    use status_page::crypto::Secret;
    use status_page::monitor::{Equality, Scalar};
    use status_page::probe::{tls, TlsInfo};
    use std::{future::Future, sync::Arc};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::task::JoinHandle;
    use tokio::time::{sleep, timeout, Instant};
    use tokio_postgres::config::SslMode;
    use tokio_postgres::error::SqlState;
    use tokio_postgres::{Client, Config};
    use tokio_postgres_rustls::MakeRustlsConnect;
    use tokio_rustls::TlsAcceptor;

    const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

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
                serve(socket).await;
            });
            Self { port, task }
        }

        async fn finish(self, by: Instant) {
            tokio::time::timeout_at(by, self.task).await.unwrap().unwrap();
        }
    }

    async fn expect_ssl_request(socket: &mut TcpStream) {
        let mut request = [0; 8];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(request, SSL_REQUEST);
    }

    async fn read_startup(socket: &mut TcpStream) {
        let len = socket.read_u32().await.unwrap();
        assert!((8..=1024).contains(&len));
        assert_eq!(socket.read_u32().await.unwrap(), 196_608);
        socket.read_exact(&mut vec![0; len as usize - 8]).await.unwrap();
    }

    async fn expect_closed(socket: &mut TcpStream) {
        assert_eq!(
            socket.read(&mut [0]).await.unwrap(),
            0,
            "data sent after the SSL or startup exchange"
        );
    }

    #[tokio::test]
    async fn silent_peer_times_out_and_socket_closes() {
        const DEADLINE: Duration = Duration::from_millis(250);
        let peer = Peer::start(|mut socket| async move {
            read_startup(&mut socket).await;
            expect_closed(&mut socket).await;
        })
        .await;
        let ctx = ctx();
        let start = Instant::now();
        let by = start + DEADLINE + Duration::from_millis(150);
        assert!(postgres::available());
        assert_down(
            postgres::check(&spec(peer.port), DEADLINE, &ctx).await,
            Failure::Timeout,
        );
        assert!(Instant::now() >= start + DEADLINE);
        peer.finish(by).await;
        assert!(Instant::now() < by);
    }

    #[tokio::test]
    async fn ssl_refusal_never_sends_plaintext_startup() {
        let peer = Peer::start(|mut socket| async move {
            expect_ssl_request(&mut socket).await;
            socket.write_all(b"N").await.unwrap();
            expect_closed(&mut socket).await;
        })
        .await;
        let mut spec = spec(peer.port);
        spec.tls = TlsMode::Verified { ca_pem: None };
        assert_down(postgres::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
        peer.finish(Instant::now() + BUDGET).await;
    }

    #[tokio::test]
    async fn driver_error_uses_sqlstate_and_never_exposes_peer_text() {
        for (code, failure) in [
            (b"28P01", Failure::AuthenticationFailed),
            (b"28000", Failure::AuthenticationFailed),
            (b"42000", Failure::UnexpectedReply),
        ] {
            let peer = Peer::start(move |mut socket| async move {
                read_startup(&mut socket).await;
                let mut fields = b"SFATAL\0C".to_vec();
                fields.extend_from_slice(code);
                fields.extend_from_slice(b"\0Mfixture-secret-phrase\0\0");
                socket.write_u8(b'E').await.unwrap();
                socket.write_u32(fields.len() as u32 + 4).await.unwrap();
                socket.write_all(&fields).await.unwrap();
                expect_closed(&mut socket).await;
            })
            .await;
            assert_down(postgres::check(&spec(peer.port), BUDGET, &ctx()).await, failure);
            peer.finish(Instant::now() + BUDGET).await;
        }
    }

    fn test_ca() -> (String, rcgen::Issuer<'static, rcgen::KeyPair>) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        use base64::{engine::general_purpose::STANDARD, Engine};
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        (pem, Issuer::new(params, key))
    }

    #[tokio::test]
    async fn rejects_expired_or_mismatched_leaves_without_reporting_expiry() {
        for (host, expired) in [("127.0.0.1", true), ("example.com", false)] {
            let (ca, issuer) = test_ca();
            let mut params = rcgen::CertificateParams::new(vec![host.into()]).unwrap();
            if expired {
                params.not_after = rcgen::date_time_ymd(2000, 1, 1);
            }
            let key = rcgen::KeyPair::generate().unwrap();
            let leaf = params.signed_by(&key, &issuer).unwrap();
            let tls = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
                .unwrap();
            let peer = Peer::start(move |mut socket| async move {
                expect_ssl_request(&mut socket).await;
                socket.write_all(b"S").await.unwrap();
                assert!(TlsAcceptor::from(Arc::new(tls)).accept(socket).await.is_err());
            })
            .await;
            let mut spec = spec(peer.port);
            spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
            assert_down(postgres::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
            peer.finish(Instant::now() + BUDGET).await;
        }
    }

    // The fixture uses one role, so only one test at a time may inspect its sessions.
    static FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn fixture_env(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("missing fixture environment variable {name}"))
    }

    fn fixture_spec() -> PostgresSpec {
        let mut spec = spec(fixture_env("POSTGRES_FIXTURE_PORT").parse().unwrap());
        spec.tls = TlsMode::Verified {
            ca_pem: Some(std::fs::read_to_string(fixture_env("POSTGRES_FIXTURE_CA")).unwrap()),
        };
        spec.username = Some(Secret::new("probe_reader"));
        spec.password = Some(Secret::new(fixture_env("POSTGRES_FIXTURE_PASSWORD")));
        spec
    }

    async fn fixture_connect(spec: &PostgresSpec) -> (Client, JoinHandle<()>) {
        let config = tls::verified_client_config(spec.tls.ca_pem()).unwrap();
        let mut pg = Config::new();
        pg.host(&spec.host)
            .port(spec.port)
            .dbname(&spec.database)
            .user(spec.username.as_ref().unwrap().expose())
            .password(spec.password.as_ref().unwrap().expose())
            .application_name("fixture-inspector")
            .ssl_mode(SslMode::Require);
        let (client, connection) = timeout(BUDGET, pg.connect(MakeRustlsConnect::new(config)))
            .await
            .unwrap()
            .unwrap_or_else(|_| panic!("fixture connection failed"));
        (
            client,
            tokio::spawn(async move {
                let _ = connection.await;
            }),
        )
    }

    async fn inspector(spec: &PostgresSpec) -> (Client, JoinHandle<()>) {
        let mut admin = spec.clone();
        admin.username = Some(Secret::new("postgres"));
        admin.password = Some(Secret::new(fixture_env("POSTGRES_FIXTURE_ADMIN_PASSWORD")));
        fixture_connect(&admin).await
    }

    async fn disconnect(client: Client, task: JoinHandle<()>) {
        drop(client);
        timeout(BUDGET, task).await.unwrap().unwrap();
    }

    async fn expect_activity(admin: &Client, sql: &str, expected: bool, budget: Duration) {
        timeout(budget, async {
            loop {
                let found: bool = admin
                    .query_one(sql, &[])
                    .await
                    .unwrap_or_else(|_| panic!("could not inspect fixture sessions"))
                    .get(0);
                if found == expected {
                    return;
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("fixture activity did not reach the expected state");
    }

    async fn assert_no_probe_session(admin: &Client, tasks_before: usize) {
        assert_eq!(
            tokio::runtime::Handle::current().metrics().num_alive_tasks(),
            tasks_before
        );
        expect_activity(
            admin,
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE usename = 'probe_reader')",
            false,
            Duration::from_secs(1),
        )
        .await;
    }

    fn assert_up(result: ProbeResult, expected: &TlsInfo) {
        assert_eq!(result.verdict, Verdict::Up, "expected successful probe");
        assert!(result.msg == "ok");
        assert!(result.ping_ms.is_some());
        assert_eq!(result.tls.as_ref(), Some(expected));
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn verified_select_one_reports_the_server_leaf() {
        let _fixture = FIXTURE.lock().await;
        let spec = fixture_spec();
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let der = std::fs::read(fixture_env("POSTGRES_FIXTURE_LEAF_DER")).unwrap();
        let leaf = tls::info_from_der(&der).unwrap();
        assert_up(postgres::check(&spec, BUDGET, &ctx()).await, &leaf);
        assert_no_probe_session(&admin, tasks_before).await;
        disconnect(admin, driver).await;
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn bound_read_requires_a_row() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let der = std::fs::read(fixture_env("POSTGRES_FIXTURE_LEAF_DER")).unwrap();
        let leaf = tls::info_from_der(&der).unwrap();
        for (column, value, matches) in [
            ("value", Scalar::Text("sample'; --".into()), true),
            ("id", Scalar::Number(1.into()), true),
            ("active", Scalar::Boolean(true), true),
            ("optional", Scalar::Null, true),
            ("value", Scalar::Text("missing".into()), false),
        ] {
            spec.read = Some(SqlRead {
                relation: "checks.sample".into(),
                column: "value".into(),
                where_equal: Some(Equality {
                    column: column.into(),
                    value,
                }),
            });
            let result = postgres::check(&spec, BUDGET, &ctx()).await;
            if matches {
                assert_up(result, &leaf);
            } else {
                assert_down(result, Failure::ConditionMismatch);
            }
            assert_no_probe_session(&admin, tasks_before).await;
        }
        disconnect(admin, driver).await;
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn wrong_password_is_authentication_failure() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let wrong = format!("wrong-{}", spec.password.as_ref().unwrap().expose());
        spec.password = Some(Secret::new(wrong));
        assert_down(
            postgres::check(&spec, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
        assert_no_probe_session(&admin, tasks_before).await;
        disconnect(admin, driver).await;
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn wrong_ca_is_tls_failure() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let (ca, _) = test_ca();
        spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
        assert_down(postgres::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
        assert_no_probe_session(&admin, tasks_before).await;
        disconnect(admin, driver).await;
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn probe_principal_cannot_write() {
        let _fixture = FIXTURE.lock().await;
        let spec = fixture_spec();
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let (client, probe_driver) = fixture_connect(&spec).await;
        let error = timeout(BUDGET, client.execute("INSERT INTO checks.sample (id) VALUES (2)", &[]))
            .await
            .unwrap()
            .expect_err("the fixture role could write");
        assert_eq!(error.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
        disconnect(client, probe_driver).await;
        assert_no_probe_session(&admin, tasks_before).await;
        disconnect(admin, driver).await;
    }

    #[tokio::test]
    #[ignore = "requires the postgres CI fixture"]
    async fn slow_read_times_out_and_stops_on_the_server() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        spec.read = Some(SqlRead {
            relation: "checks.slow_sample".into(),
            column: "value".into(),
            where_equal: None,
        });
        let (admin, driver) = inspector(&spec).await;
        let tasks_before = tokio::runtime::Handle::current().metrics().num_alive_tasks();
        let ctx = ctx();
        let budget = Duration::from_millis(1500);
        let start = Instant::now();
        let (result, ()) = tokio::join!(
            postgres::check(&spec, budget, &ctx),
            expect_activity(
                &admin,
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                  WHERE usename = 'probe_reader' AND wait_event = 'PgSleep')",
                true,
                budget,
            ),
        );
        assert_down(result, Failure::Timeout);
        assert!(start.elapsed() < budget + Duration::from_millis(150));
        assert_no_probe_session(&admin, tasks_before).await;
        disconnect(admin, driver).await;
    }
}
