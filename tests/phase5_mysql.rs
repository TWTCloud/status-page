use status_page::crypto::Key;
use status_page::monitor::{MysqlSpec, SqlRead, TlsMode};
use status_page::probe::{mysql, Failure, ProbeCtx, Verdict};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::time::timeout;

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn spec(port: u16, tls: TlsMode) -> MysqlSpec {
    MysqlSpec {
        host: "127.0.0.1".into(),
        port,
        database: "probe_test".into(),
        tls,
        read: None,
        username: None,
        password: None,
    }
}

#[tokio::test]
async fn read_shape_rejects_writes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = spec(listener.local_addr().unwrap().port(), TlsMode::Plain);
    let budget = Duration::from_millis(200);
    let ctx = ctx();
    for value in ["x;DELETE", "x y", "x`y", "a.b.c"] {
        for (relation, column) in [(value, "value"), ("sample", value)] {
            input.read = Some(SqlRead {
                relation: relation.into(),
                column: column.into(),
                where_equal: None,
            });
            assert!(mysql::validate(&input).is_err(), "unsafe SQL identifier accepted");
            let result = mysql::check(&input, budget, &ctx).await;
            let expected = if cfg!(feature = "probe-mysql") {
                Failure::InvalidConfiguration
            } else {
                Failure::Unavailable
            };
            assert_eq!(result.verdict, Verdict::Down);
            assert!(result.msg == expected.message());
        }
    }
    assert!(timeout(Duration::from_millis(50), listener.accept()).await.is_err());
}

#[cfg(not(feature = "probe-mysql"))]
#[tokio::test]
async fn disabled_probe_is_unavailable() {
    assert!(!mysql::available());
    let result = mysql::check(&spec(3306, TlsMode::Plain), Duration::from_secs(1), &ctx()).await;
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == Failure::Unavailable.message());
}

#[cfg(feature = "probe-mysql")]
mod enabled {
    use super::*;
    use mysql_async::{prelude::Queryable, Conn, Error, OptsBuilder, SslOpts};
    use status_page::crypto::Secret;
    use status_page::monitor::{Equality, Scalar};
    use status_page::probe::ProbeResult;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::Instant;

    const BUDGET: Duration = Duration::from_secs(3);
    const STALL: Duration = Duration::from_millis(300);
    const SSL_CAPABILITY: u32 = 0x0800;
    const OK: &[u8] = &[0, 0, 0, 2, 0, 0, 0];
    const MATCHING_VALUE: &str = "row; 'one'";

    fn verified(ca_pem: Option<String>) -> TlsMode {
        TlsMode::Verified { ca_pem }
    }

    fn assert_down(result: ProbeResult, failure: Failure) {
        assert_eq!(result.verdict, Verdict::Down);
        assert!(result.msg == failure.message(), "unexpected failure classification");
        assert!(result.ping_ms.is_none());
        assert!(result.tls.is_none());
    }

    fn assert_up(result: ProbeResult) {
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.msg == "ok");
        assert!(result.ping_ms.is_some());
        assert!(result.tls.is_none());
    }

    async fn exchange(tls: TlsMode, budget: Duration, serve: impl AsyncFnOnce(TcpStream)) -> ProbeResult {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let input = spec(listener.local_addr().unwrap().port(), tls);
        let ctx = ctx();
        let started = Instant::now();
        let (result, ()) = tokio::join!(mysql::check(&input, budget, &ctx), async {
            timeout(BUDGET, async {
                let (socket, _) = listener.accept().await.unwrap();
                serve(socket).await;
            })
            .await
            .expect("fake peer exchange exceeded its budget");
        });
        assert!(started.elapsed() < budget + Duration::from_secs(1));
        result
    }

    async fn send(stream: &mut TcpStream, sequence: u8, payload: &[u8]) {
        let mut header = u32::try_from(payload.len()).unwrap().to_le_bytes();
        header[3] = sequence;
        stream.write_all(&header).await.unwrap();
        stream.write_all(payload).await.unwrap();
    }

    async fn receive(stream: &mut TcpStream) -> Vec<u8> {
        let mut header = [0; 4];
        stream.read_exact(&mut header).await.unwrap();
        header[3] = 0;
        let size = u32::from_le_bytes(header) as usize;
        assert!(size <= 4096);
        let mut payload = vec![0; size];
        stream.read_exact(&mut payload).await.unwrap();
        payload
    }

    async fn greeting(stream: &mut TcpStream, ssl: bool) {
        // Protocol 10 with PROTOCOL_41, SECURE_CONNECTION and PLUGIN_AUTH.
        let capabilities = 0x0008_a209_u32 | if ssl { SSL_CAPABILITY } else { 0 };
        let capabilities = capabilities.to_le_bytes();
        let mut payload = b"\x0a8.4.0\0\x01\0\0\0abcdefgh\0".to_vec();
        payload.extend_from_slice(&capabilities[..2]);
        payload.extend_from_slice(&[45, 2, 0]);
        payload.extend_from_slice(&capabilities[2..]);
        payload.extend_from_slice(&[21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        payload.extend_from_slice(b"ijklmnopqrst\0mysql_native_password\0");
        send(stream, 0, &payload).await;
    }

    async fn expect_closed(stream: &mut TcpStream) {
        assert_eq!(
            stream.read(&mut [0]).await.unwrap(),
            0,
            "client wrote after cancellation"
        );
    }

    #[tokio::test]
    async fn stalled_greeting_times_out_and_closes_socket() {
        let result = exchange(TlsMode::Plain, STALL, async |mut stream| {
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::Timeout);
    }

    #[tokio::test]
    async fn stalled_tls_handshake_times_out_and_closes_socket() {
        let result = exchange(verified(None), STALL, async |mut stream| {
            greeting(&mut stream, true).await;
            let request = receive(&mut stream).await;
            assert_eq!(request.len(), 32, "expected SSLRequest without credentials");
            let flags = u32::from_le_bytes(request[..4].try_into().unwrap());
            assert_ne!(flags & SSL_CAPABILITY, 0);
            let mut record = [0_u8; 5];
            stream.read_exact(&mut record).await.unwrap();
            assert_eq!(record[0], 22, "expected a TLS handshake record");
            let size = u16::from_be_bytes([record[3], record[4]]);
            assert!(size <= 4096);
            stream.read_exact(&mut vec![0; usize::from(size)]).await.unwrap();
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::Timeout);
    }

    #[tokio::test]
    async fn verified_without_ssl_capability_sends_no_authentication() {
        let result = exchange(verified(None), BUDGET, async |mut stream| {
            greeting(&mut stream, false).await;
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::Tls);
    }

    #[tokio::test]
    async fn stalled_authentication_times_out_and_closes_socket() {
        let result = exchange(TlsMode::Plain, STALL, async |mut stream| {
            greeting(&mut stream, false).await;
            assert!(receive(&mut stream).await.len() > 32);
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::Timeout);
    }

    #[tokio::test]
    async fn stalled_query_times_out_and_closes_socket() {
        let result = exchange(TlsMode::Plain, STALL, async |mut stream| {
            greeting(&mut stream, false).await;
            assert!(receive(&mut stream).await.len() > 32);
            send(&mut stream, 2, OK).await;
            assert!(receive(&mut stream).await == b"\x03START TRANSACTION READ ONLY");
            send(&mut stream, 1, OK).await;
            assert!(receive(&mut stream).await == b"\x03SELECT 1");
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::Timeout);
    }

    #[tokio::test]
    async fn server_error_does_not_expose_reply_text() {
        let result = exchange(TlsMode::Plain, BUDGET, async |mut stream| {
            greeting(&mut stream, false).await;
            assert!(receive(&mut stream).await.len() > 32);
            send(&mut stream, 2, b"\xff\x15\x04#28000fake-secret-in-the-reply").await;
            expect_closed(&mut stream).await;
        })
        .await;
        assert_down(result, Failure::AuthenticationFailed);
    }

    fn fixture_var(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("missing fixture environment variable {name}"))
    }

    fn fixture_spec() -> MysqlSpec {
        let mut input = spec(
            fixture_var("PHASE5_MYSQL_PORT").parse().expect("fixture port"),
            verified(Some(fixture_var("PHASE5_MYSQL_CA"))),
        );
        input.username = Some(Secret::new("probe"));
        input.password = Some(Secret::new(fixture_var("PHASE5_MYSQL_PASSWORD")));
        input
    }

    fn filtered_read(value: &str) -> SqlRead {
        SqlRead {
            relation: "probe_test.sample".into(),
            column: "value".into(),
            where_equal: Some(Equality {
                column: "value".into(),
                value: Scalar::Text(value.into()),
            }),
        }
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn select_one_is_up() {
        assert!(mysql::available());
        assert_up(mysql::check(&fixture_spec(), BUDGET, &ctx()).await);
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn filtered_read_with_row_is_up() {
        let mut input = fixture_spec();
        input.read = Some(filtered_read(MATCHING_VALUE));
        assert_up(mysql::check(&input, BUDGET, &ctx()).await);
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn filtered_read_without_row_is_condition_mismatch() {
        let mut input = fixture_spec();
        input.read = Some(filtered_read("a different value"));
        assert_down(mysql::check(&input, BUDGET, &ctx()).await, Failure::ConditionMismatch);
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn wrong_password_is_authentication_failure() {
        let mut input = fixture_spec();
        input.password = Some(Secret::new(fixture_var("PHASE5_MYSQL_WRONG_PASSWORD")));
        assert_down(
            mysql::check(&input, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn wrong_ca_is_tls_failure() {
        let mut input = fixture_spec();
        input.tls = verified(Some(fixture_var("PHASE5_MYSQL_WRONG_CA")));
        assert_down(mysql::check(&input, BUDGET, &ctx()).await, Failure::Tls);
    }

    #[tokio::test]
    #[ignore = "requires the mysql CI fixture"]
    async fn probe_principal_cannot_write() {
        let input = fixture_spec();
        let ca = input.tls.ca_pem().unwrap().as_bytes().to_vec();
        let opts = OptsBuilder::default()
            .ip_or_hostname(input.host)
            .tcp_port(input.port)
            .db_name(Some(input.database))
            .user(input.username.as_ref().map(Secret::expose))
            .pass(input.password.as_ref().map(Secret::expose))
            .prefer_socket(false)
            .ssl_opts(SslOpts::default().with_root_certs(vec![ca.into()]));
        let connected = timeout(BUDGET, Conn::new(opts)).await.expect("connect timed out");
        let Ok(mut conn) = connected else {
            panic!("fixture probe principal could not connect");
        };
        let attempted = timeout(BUDGET, conn.query_drop("INSERT INTO sample (value) VALUES ('denied')"))
            .await
            .expect("insert timed out");
        assert!(matches!(attempted, Err(Error::Server(error)) if error.code == 1142));
        assert!(matches!(timeout(BUDGET, conn.disconnect()).await, Ok(Ok(()))));
    }
}
