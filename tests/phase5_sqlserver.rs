use status_page::crypto::{Key, Secret};
use status_page::monitor::{SqlRead, SqlServerSpec, TlsMode};
use status_page::probe::{sqlserver, Failure, ProbeCtx, ProbeResult, Verdict};
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::TcpListener;

const BUDGET: Duration = Duration::from_secs(5);

fn spec(port: u16) -> SqlServerSpec {
    SqlServerSpec {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port,
        database: "fixture".into(),
        tls: TlsMode::Verified { ca_pem: None },
        read: None,
        username: Some(Secret::new("probe_reader")),
        password: Some(Secret::new("sample-probe-secret")),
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
    let ctx = ctx();
    for invalid in ["sample;DROP", "sample data", "[sample]", "one.two.three"] {
        for field in ["relation", "column", "where_column"] {
            let mut read = SqlRead {
                relation: "dbo.sample".into(),
                column: "value".into(),
                where_equal: None,
            };
            match field {
                "relation" => read.relation = invalid.into(),
                "column" => read.column = invalid.into(),
                _ => {
                    read.where_equal = Some(status_page::monitor::Equality {
                        column: invalid.into(),
                        value: status_page::monitor::Scalar::Null,
                    });
                }
            }
            spec.read = Some(read);
            assert!(sqlserver::validate(&spec).is_err());
            let failure = if cfg!(feature = "probe-sqlserver") {
                Failure::InvalidConfiguration
            } else {
                Failure::Unavailable
            };
            assert_down(sqlserver::check(&spec, BUDGET, &ctx).await, failure);
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept())
        .await
        .is_err());
}

#[cfg(not(feature = "probe-sqlserver"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!sqlserver::available());
    assert_down(
        sqlserver::check(&spec(1433), BUDGET, &ctx()).await,
        Failure::Unavailable,
    );
}

#[cfg(feature = "probe-sqlserver")]
mod enabled {
    use super::*;
    use rustls::{ServerConfig, ServerConnection};
    use status_page::monitor::{Equality, Scalar};
    use std::{io::Write, sync::Arc};
    use tiberius::{AuthMethod, Client, Config, EncryptionLevel};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::{timeout, Instant};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    const PRELOGIN: u8 = 0x12;
    const RESPONSE: u8 = 0x04;

    async fn pair() -> (TcpListener, SqlServerSpec) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = spec(listener.local_addr().unwrap().port());
        (listener, spec)
    }

    fn tds_packet(kind: u8, body: &[u8]) -> Vec<u8> {
        let length = u16::try_from(body.len() + 8).unwrap().to_be_bytes();
        let mut packet = vec![kind, 1, length[0], length[1], 0, 0, 1, 0];
        packet.extend_from_slice(body);
        packet
    }

    async fn read_prelogin(socket: &mut TcpStream) -> Option<Vec<u8>> {
        let mut header = [0; 8];
        if socket.read(&mut header[..1]).await.unwrap() == 0 {
            return None;
        }
        socket.read_exact(&mut header[1..]).await.unwrap();
        assert_eq!(header[0], PRELOGIN);
        let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
        assert!((8..=16384).contains(&len));
        let mut body = vec![0; len - 8];
        socket.read_exact(&mut body).await.unwrap();
        Some(body)
    }

    async fn reply_prelogin(socket: &mut TcpStream, encryption: u8) {
        // ENCRYPTION option (offset 6, length 1), then the option terminator.
        let reply = tds_packet(RESPONSE, &[1, 0, 6, 0, 1, 0xff, encryption]);
        socket.write_all(&reply).await.unwrap();
    }

    async fn expect_eof(socket: &mut TcpStream) {
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0, "peer received additional data");
    }

    #[tokio::test]
    async fn silent_prelogin_times_out_and_closes_the_socket() {
        let (listener, spec) = pair().await;
        let ctx = ctx();
        let budget = Duration::from_millis(300);
        let start = Instant::now();
        let peer = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_prelogin(&mut socket).await.unwrap();
            expect_eof(&mut socket).await;
        };
        let (result, ()) = timeout(budget + Duration::from_millis(500), async {
            tokio::join!(sqlserver::check(&spec, budget, &ctx), peer)
        })
        .await
        .expect("pre-login and socket cleanup exceeded the budget");
        assert!(start.elapsed() >= budget);
        assert!(sqlserver::available());
        assert_down(result, Failure::Timeout);
    }

    #[tokio::test]
    async fn prelogin_refusal_never_sends_login() {
        for encryption in [0, 2] {
            let (listener, spec) = pair().await;
            let ctx = ctx();
            let peer = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_prelogin(&mut socket).await.unwrap();
                reply_prelogin(&mut socket, encryption).await;
                expect_eof(&mut socket).await;
            };
            let (result, ()) = timeout(BUDGET, async {
                tokio::join!(sqlserver::check(&spec, BUDGET, &ctx), peer)
            })
            .await
            .expect("encryption refusal did not close the socket");
            assert_down(result, Failure::Tls);
        }
    }

    fn test_cert(expired: bool) -> (String, ServerConnection) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};

        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let issuer = Issuer::new(params, key);
        let mut params = CertificateParams::new(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
        if expired {
            params.not_after = rcgen::date_time_ymd(2000, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &issuer).unwrap();
        let config = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        (pem, ServerConnection::new(Arc::new(config)).unwrap())
    }

    async fn handshake(socket: &mut TcpStream, tls: &mut ServerConnection) -> bool {
        read_prelogin(socket).await.unwrap();
        reply_prelogin(socket, 3).await;
        // TDS wraps TLS handshake records in packets. After the handshake,
        // TLS app data carries the TDS packets instead.
        while tls.is_handshaking() {
            let Some(body) = read_prelogin(socket).await else {
                return false;
            };
            tls.read_tls(&mut body.as_slice()).unwrap();
            if tls.process_new_packets().is_err() {
                return false;
            }
            if tls.wants_write() {
                let mut records = Vec::new();
                tls.write_tls(&mut records).unwrap();
                socket.write_all(&tds_packet(PRELOGIN, &records)).await.unwrap();
            }
        }
        true
    }

    fn login_error(code: u32) -> Vec<u8> {
        let message = "sample-probe-secret";
        let mut body = code.to_le_bytes().to_vec();
        body.extend([1, 14]); // state, severity
        body.extend((message.len() as u16).to_le_bytes());
        body.extend(message.encode_utf16().flat_map(u16::to_le_bytes));
        body.extend([0; 6]); // empty server and procedure names, then the line number
        let mut token = vec![0xaa];
        token.extend((body.len() as u16).to_le_bytes());
        token.extend(body);
        token.extend([0xfd, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // DONE with DONE_ERROR
        tds_packet(RESPONSE, &token)
    }

    #[tokio::test]
    async fn error_message_uses_only_the_server_code() {
        for (code, failure) in [
            (18456, Failure::AuthenticationFailed),
            (50000, Failure::UnexpectedReply),
        ] {
            let (listener, mut spec) = pair().await;
            let (ca, mut tls) = test_cert(false);
            spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
            let peer = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert!(handshake(&mut socket, &mut tls).await);
                // The first encrypted application record carries Login7.
                let mut header = [0; 5];
                socket.read_exact(&mut header).await.unwrap();
                assert_eq!(header[0], 23);
                let mut record = header.to_vec();
                let len = usize::from(u16::from_be_bytes([header[3], header[4]]));
                record.resize(5 + len, 0);
                socket.read_exact(&mut record[5..]).await.unwrap();
                tls.read_tls(&mut record.as_slice()).unwrap();
                tls.process_new_packets().unwrap();
                let mut kind = [0];
                std::io::Read::read_exact(&mut tls.reader(), &mut kind).unwrap();
                assert_eq!(kind[0], 0x10);
                tls.writer().write_all(&login_error(code)).unwrap();
                let mut records = Vec::new();
                tls.write_tls(&mut records).unwrap();
                socket.write_all(&records).await.unwrap();
                expect_eof(&mut socket).await;
            };
            let ctx = ctx();
            let (result, ()) = timeout(BUDGET, async {
                tokio::join!(sqlserver::check(&spec, BUDGET, &ctx), peer)
            })
            .await
            .expect("login error did not close the socket");
            assert!(!result.msg.contains("sample-probe-secret"));
            assert_down(result, failure);
        }
    }

    #[tokio::test]
    async fn expired_leaf_is_rejected() {
        let (listener, mut spec) = pair().await;
        let (ca, mut tls) = test_cert(true);
        spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
        let peer = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(!handshake(&mut socket, &mut tls).await);
            expect_eof(&mut socket).await;
        };
        let ctx = ctx();
        let (result, ()) = timeout(BUDGET, async {
            tokio::join!(sqlserver::check(&spec, BUDGET, &ctx), peer)
        })
        .await
        .expect("expired leaf did not close the socket");
        assert_down(result, Failure::Tls);
    }

    static FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn fixture_env(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("missing fixture environment variable {name}"))
    }

    fn fixture_spec() -> SqlServerSpec {
        let mut spec = spec(
            fixture_env("SQLSERVER_FIXTURE_PORT")
                .parse()
                .expect("invalid fixture port"),
        );
        spec.tls = TlsMode::Verified {
            ca_pem: Some(std::fs::read_to_string(fixture_env("SQLSERVER_FIXTURE_CA")).expect("cannot read fixture CA")),
        };
        spec.password = Some(Secret::new(fixture_env("SQLSERVER_FIXTURE_PASSWORD")));
        spec
    }

    async fn fixture_connect(spec: &SqlServerSpec) -> Client<tokio_util::compat::Compat<TcpStream>> {
        let mut config = Config::new();
        config.host(&spec.host);
        config.port(spec.port);
        config.database(&spec.database);
        config.encryption(EncryptionLevel::Required);
        config.trust_webpki_roots();
        config.trust_cert_ca_bundle(spec.tls.ca_pem().unwrap().as_bytes());
        config.authentication(AuthMethod::sql_server(
            spec.username.as_ref().unwrap().expose(),
            spec.password.as_ref().unwrap().expose(),
        ));
        timeout(BUDGET, async {
            let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, spec.port)).await.unwrap();
            Client::connect(config, socket.compat())
                .await
                .unwrap_or_else(|_| panic!("verified fixture login failed"))
        })
        .await
        .expect("fixture login timed out")
    }

    fn assert_up(result: ProbeResult) {
        assert_eq!(result.verdict, Verdict::Up, "expected successful probe");
        assert!(result.msg == "ok");
        assert!(result.ping_ms.is_some());
        assert_eq!(result.tls, None);
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn verified_select_one() {
        let _fixture = FIXTURE.lock().await;
        assert_up(sqlserver::check(&fixture_spec(), BUDGET, &ctx()).await);
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn bound_read_requires_a_row() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        let ctx = ctx();
        for (column, value, matches) in [
            ("value", Scalar::Text("row'; --".into()), true),
            ("id", Scalar::Number(1.into()), true),
            ("wide", Scalar::Number(u64::MAX.into()), true),
            (
                "fraction",
                Scalar::Number(serde_json::Number::from_f64(1.5).unwrap()),
                true,
            ),
            ("active", Scalar::Boolean(true), true),
            ("optional", Scalar::Null, true),
            ("value", Scalar::Text("missing".into()), false),
        ] {
            spec.read = Some(SqlRead {
                relation: "dbo.sample".into(),
                column: "value".into(),
                where_equal: Some(Equality {
                    column: column.into(),
                    value,
                }),
            });
            let result = sqlserver::check(&spec, BUDGET, &ctx).await;
            if matches {
                assert_up(result);
            } else {
                assert_down(result, Failure::ConditionMismatch);
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn wrong_password_is_authentication_failure() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        spec.password = Some(Secret::new(fixture_env("SQLSERVER_FIXTURE_WRONG_PASSWORD")));
        assert_down(
            sqlserver::check(&spec, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn wrong_ca_is_tls_failure() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        spec.tls = TlsMode::Verified {
            ca_pem: Some(
                std::fs::read_to_string(fixture_env("SQLSERVER_FIXTURE_WRONG_CA")).expect("cannot read fixture CA"),
            ),
        };
        assert_down(sqlserver::check(&spec, BUDGET, &ctx()).await, Failure::Tls);
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn probe_principal_cannot_write() {
        let _fixture = FIXTURE.lock().await;
        let mut client = fixture_connect(&fixture_spec()).await;
        timeout(BUDGET, async {
            let error = client
                .execute("INSERT INTO dbo.sample (id, value) VALUES (2, N'denied')", &[])
                .await
                .expect_err("the fixture login could write");
            assert_eq!(error.code(), Some(229)); // Permission denied.
            assert!(client.close().await.is_ok(), "fixture connection did not close");
        })
        .await
        .expect("fixture write check timed out");
    }

    #[tokio::test]
    #[ignore = "requires the sqlserver CI fixture"]
    async fn locked_read_times_out() {
        let _fixture = FIXTURE.lock().await;
        let mut spec = fixture_spec();
        let mut client = fixture_connect(&spec).await;
        timeout(BUDGET, async {
            assert!(client.begin_transaction().await.is_ok());
            let rows = client
                .simple_query("SELECT value FROM dbo.sample WITH (TABLOCKX, HOLDLOCK)")
                .await
                .unwrap_or_else(|_| panic!("could not acquire the fixture table lock"))
                .into_first_result()
                .await
                .unwrap_or_else(|_| panic!("could not read the locked fixture table"));
            assert_eq!(rows.len(), 1);
        })
        .await
        .expect("fixture lock timed out");

        spec.read = Some(SqlRead {
            relation: "dbo.sample".into(),
            column: "value".into(),
            where_equal: None,
        });
        let budget = Duration::from_millis(500);
        let start = Instant::now();
        assert_down(sqlserver::check(&spec, budget, &ctx()).await, Failure::Timeout);
        assert!(start.elapsed() < budget + Duration::from_millis(500));
        timeout(BUDGET, async {
            assert!(client.rollback_transaction().await.is_ok());
            assert!(client.close().await.is_ok(), "fixture connection did not close");
        })
        .await
        .expect("releasing the fixture lock timed out");
        assert_up(sqlserver::check(&spec, BUDGET, &ctx()).await);
    }
}
