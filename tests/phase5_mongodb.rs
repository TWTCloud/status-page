use status_page::crypto::{Key, Secret};
use status_page::monitor::{MongoEquality, MongoRead, MongodbSpec, Scalar, TlsMode};
use status_page::probe::{mongodb, Failure, ProbeCtx, Verdict};
use std::time::Duration;
use tokio::{net::TcpListener, time::timeout};

const USER: &str = "probe_reader";
const DATABASE: &str = "fixture";
const MATCH: &str = "ready";
const BUDGET: Duration = Duration::from_secs(3);

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn spec(port: u16, ca_pem: Option<String>) -> MongodbSpec {
    MongodbSpec {
        host: "127.0.0.1".into(),
        port,
        database: DATABASE.into(),
        auth_database: "credentials".into(),
        tls: TlsMode::Verified { ca_pem },
        read: None,
        username: Some(Secret::new(USER)),
        password: Some(Secret::new(uuid::Uuid::new_v4().simple().to_string())),
    }
}

fn read(collection: &str, field: &str, value: &str) -> MongoRead {
    MongoRead {
        collection: collection.into(),
        where_equal: MongoEquality {
            field: field.into(),
            value: Scalar::Text(value.into()),
        },
    }
}

#[tokio::test]
async fn read_shape_rejects_operators_and_non_scalar_values_before_connecting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = spec(listener.local_addr().unwrap().port(), None);
    let ctx = ctx();
    for (collection, field) in [
        ("sample", "$where"),
        ("sample", "a.$operator"),
        ("sample", "a..b"),
        ("sample", "a\0b"),
        ("sample", &"f".repeat(256)),
        ("$cmd", "state"),
        ("system.profile", "state"),
        ("sample\0", "state"),
    ] {
        input.read = Some(read(collection, field, MATCH));
        assert!(mongodb::validate(&input).is_err(), "invalid read was accepted");
        let result = mongodb::check(&input, BUDGET, &ctx).await;
        let failure = if cfg!(all(feature = "probe-mongodb", unix)) {
            Failure::InvalidConfiguration
        } else {
            Failure::Unavailable
        };
        assert_eq!(result.verdict, Verdict::Down);
        assert!(result.msg == failure.message());
    }
    for value in [serde_json::json!({"$ne": null}), serde_json::json!([1])] {
        let input = serde_json::json!({
            "collection": "sample",
            "where_equal": {"field": "state", "value": value}
        });
        assert!(serde_json::from_value::<MongoRead>(input).is_err());
    }
    assert!(timeout(Duration::from_millis(40), listener.accept()).await.is_err());
}

#[cfg(not(all(feature = "probe-mongodb", unix)))]
#[tokio::test]
async fn disabled_probe_is_unavailable() {
    assert!(!mongodb::available());
    let result = mongodb::check(&spec(27017, None), BUDGET, &ctx()).await;
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == Failure::Unavailable.message());
}

#[cfg(all(feature = "probe-mongodb", unix))]
mod enabled {
    use super::*;
    use ::mongodb::{
        bson::{self, doc, spec::BinarySubtype, Binary, Document},
        error::ErrorKind,
        options::{AuthMechanism, ClientOptions, Credential, ServerAddress, Tls, TlsOptions},
        Client,
    };
    use aws_lc_rs::{hmac, pbkdf2};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use status_page::probe::ProbeResult;
    use std::{io::ErrorKind as IoError, num::NonZeroU32, sync::Arc};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        time::{timeout_at, Instant},
    };
    use tokio_rustls::{server::TlsStream, TlsAcceptor};

    type PeerStream = TlsStream<TcpStream>;

    fn certificate(expired: bool) -> (String, rustls::pki_types::CertificateDer<'static>, TlsAcceptor) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};

        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&ca_key).unwrap();
        let ca_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let issuer = Issuer::new(params, ca_key);
        let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        if expired {
            params.not_after = rcgen::date_time_ymd(2000, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &issuer).unwrap().der().clone();
        let tls = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        (ca_pem, leaf, TlsAcceptor::from(Arc::new(tls)))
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
    }

    #[tokio::test]
    async fn stalled_peer_times_out_and_closes_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let input = spec(listener.local_addr().unwrap().port(), None);
        let budget = Duration::from_secs(1);
        let ctx = ctx();
        let end = Instant::now() + budget;
        let (result, ()) = tokio::join!(assert_completes(&input, budget, &ctx), async {
            timeout_at(end, async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut hello = [0; 5];
                socket.read_exact(&mut hello).await.unwrap();
                assert_eq!(hello[0], 22, "expected a TLS ClientHello");
                let size = usize::from(u16::from_be_bytes([hello[3], hello[4]]));
                assert!(size <= 16_384);
                socket.read_exact(&mut vec![0; size]).await.unwrap();
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            })
            .await
            .expect("silent peer connection outlived the deadline");
        });
        assert_down(result, Failure::Timeout);
    }

    async fn assert_completes(input: &MongodbSpec, budget: Duration, ctx: &ProbeCtx) -> ProbeResult {
        timeout(budget, mongodb::check(input, budget, ctx))
            .await
            .expect("probe task outlived its budget")
    }

    async fn receive(stream: &mut PeerStream) -> (i32, i32, Document) {
        let size = stream.read_i32_le().await.unwrap();
        assert!((21..=16_384).contains(&size));
        let id = stream.read_i32_le().await.unwrap();
        let _response_to = stream.read_i32_le().await.unwrap();
        let opcode = stream.read_i32_le().await.unwrap();
        let mut body = vec![0; usize::try_from(size - 16).unwrap()];
        stream.read_exact(&mut body).await.unwrap();
        let payload = match opcode {
            2004 => {
                let end = 4 + body[4..].iter().position(|byte| *byte == 0).unwrap();
                &body[end + 9..]
            }
            2013 => {
                assert_eq!(body[4], 0);
                &body[5..]
            }
            _ => panic!("unexpected MongoDB opcode"),
        };
        (id, opcode, bson::deserialize_from_slice(payload).unwrap())
    }

    fn reply(id: i32, opcode: i32, document: Document) -> Vec<u8> {
        let bson = document.to_vec().unwrap();
        let (opcode, mut body) = if opcode == 2004 {
            let mut body = vec![0; 20];
            body[16] = 1;
            (1_i32, body)
        } else {
            (2013, vec![0; 5])
        };
        body.extend(bson);
        let mut frame = i32::try_from(16 + body.len()).unwrap().to_le_bytes().to_vec();
        frame.extend(1_i32.to_le_bytes());
        frame.extend(id.to_le_bytes());
        frame.extend(opcode.to_le_bytes());
        frame.extend(body);
        frame
    }

    async fn hello(stream: &mut PeerStream) {
        let (id, opcode, request) = receive(stream).await;
        assert!(request.contains_key("isMaster") || request.contains_key("hello") || request.contains_key("ismaster"));
        let response = doc! {
            "ok": 1.0, "isWritablePrimary": true, "ismaster": true, "helloOk": true,
            "minWireVersion": 0, "maxWireVersion": 25,
            "maxBsonObjectSize": 16_777_216_i64, "maxMessageSizeBytes": 48_000_000,
        };
        stream.write_all(&reply(id, opcode, response)).await.unwrap();
    }

    async fn authenticate(stream: &mut PeerStream, password: &str) {
        hello(stream).await;
        let (id, opcode, start) = receive(stream).await;
        assert_eq!(start.get_i32("saslStart").ok(), Some(1));
        assert!(start.get_str("$db").ok() == Some("credentials"));
        assert!(start.get_str("mechanism").ok() == Some("SCRAM-SHA-256"));
        let start = std::str::from_utf8(start.get_binary_generic("payload").unwrap()).unwrap();
        let bare = start.strip_prefix("n,,").unwrap();
        let (user, nonce) = bare.split_once(",r=").unwrap();
        assert!(user == "n=probe_reader");

        let salt = b"fixture-scram-salt";
        let server_first = format!("r={nonce}server,s={},i=4096", STANDARD.encode(salt));
        let response = sasl_reply(server_first.clone(), false);
        stream.write_all(&reply(id, opcode, response)).await.unwrap();

        let (id, opcode, next) = receive(stream).await;
        assert_eq!(next.get_i32("saslContinue").ok(), Some(1));
        assert!(next.get_str("$db").ok() == Some("credentials"));
        let next = std::str::from_utf8(next.get_binary_generic("payload").unwrap()).unwrap();
        let (without_proof, proof) = next.rsplit_once(",p=").unwrap();
        let auth_message = format!("{bare},{server_first},{without_proof}");
        let mut salted = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(4096).unwrap(),
            salt,
            password.as_bytes(),
            &mut salted,
        );
        let key = hmac::Key::new(hmac::HMAC_SHA256, &salted);
        let client_key = hmac::sign(&key, b"Client Key");
        let stored_key = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, client_key.as_ref());
        let client_signature = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, stored_key.as_ref()),
            auth_message.as_bytes(),
        );
        let expected_proof: Vec<_> = client_key
            .as_ref()
            .iter()
            .zip(client_signature.as_ref())
            .map(|(a, b)| a ^ b)
            .collect();
        assert!(STANDARD.decode(proof).unwrap() == expected_proof, "invalid SCRAM proof");

        let server_key = hmac::sign(&key, b"Server Key");
        let signature = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, server_key.as_ref()),
            auth_message.as_bytes(),
        );
        let response = sasl_reply(format!("v={}", STANDARD.encode(signature.as_ref())), true);
        stream.write_all(&reply(id, opcode, response)).await.unwrap();
    }

    fn sasl_reply(payload: String, done: bool) -> Document {
        doc! {
            "ok": 1.0, "conversationId": 1, "done": done,
            "payload": Binary { subtype: BinarySubtype::Generic, bytes: payload.into_bytes() },
        }
    }

    async fn expect_close(stream: &mut PeerStream, allowed_bytes: usize) {
        let mut total = 0;
        loop {
            match stream.read(&mut [0; 256]).await {
                Ok(0) => break,
                // A cancelled TLS stream can close without sending close_notify.
                Err(error) if matches!(error.kind(), IoError::UnexpectedEof | IoError::ConnectionReset) => break,
                Ok(read) => {
                    total += read;
                    assert!(total <= allowed_bytes, "unexpected data from the stopped probe");
                }
                Err(_) => panic!("unexpected fake peer I/O failure"),
            }
        }
    }

    #[derive(Clone, Copy)]
    enum Scenario {
        AfterAuthentication,
        PartialFindReply,
        SecretError,
        OversizedReply,
        Success,
    }

    async fn exchange(scenario: Scenario) -> (ProbeResult, rustls::pki_types::CertificateDer<'static>) {
        let (ca, leaf, accept) = certificate(false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut input = spec(listener.local_addr().unwrap().port(), Some(ca));
        if matches!(scenario, Scenario::PartialFindReply) {
            input.read = Some(read("sample", "state", MATCH));
        }
        let password = input.password.as_ref().unwrap().expose();
        let ctx = ctx();
        let end = Instant::now() + BUDGET;
        let (result, ()) = tokio::join!(assert_completes(&input, BUDGET, &ctx), async {
            timeout_at(end, async {
                let mut monitor = accept.accept(listener.accept().await.unwrap().0).await.unwrap();
                hello(&mut monitor).await;
                let mut operation = accept.accept(listener.accept().await.unwrap().0).await.unwrap();
                authenticate(&mut operation, password).await;
                if let Scenario::AfterAuthentication = scenario {
                    // The peer stops serving immediately after completing SCRAM.
                    // Drain any pipelined ping solely to detect closure.
                    tokio::join!(expect_close(&mut monitor, 0), expect_close(&mut operation, 256));
                    return;
                }
                let (id, opcode, request) = receive(&mut operation).await;
                assert_eq!(request.get_i32("ping").ok(), Some(1));
                if let Scenario::SecretError = scenario {
                    let response = doc! {"ok": 0.0, "code": 2, "errmsg": "synthetic-peer-secret"};
                    operation.write_all(&reply(id, opcode, response)).await.unwrap();
                } else if let Scenario::OversizedReply = scenario {
                    operation.write_i32_le(i32::MAX).await.unwrap();
                } else {
                    operation.write_all(&reply(id, opcode, doc! {"ok": 1.0})).await.unwrap();
                    if let Scenario::PartialFindReply = scenario {
                        let (id, opcode, request) = receive(&mut operation).await;
                        assert!(request.get_str("find").ok() == Some("sample"));
                        assert!(request.get_document("filter").unwrap() == &doc! {"state": MATCH});
                        assert!(request.get_document("projection").unwrap() == &doc! {"_id": 1});
                        let max_time = request
                            .get_i64("maxTimeMS")
                            .or_else(|_| request.get_i32("maxTimeMS").map(i64::from))
                            .unwrap();
                        assert!((1..BUDGET.as_millis() as i64).contains(&max_time));
                        let response = reply(id, opcode, doc! {"ok": 1.0});
                        operation.write_all(&response[..20]).await.unwrap();
                    }
                }
                tokio::join!(expect_close(&mut monitor, 0), expect_close(&mut operation, 0));
            })
            .await
            .expect("fake MongoDB exchange and socket closure exceeded the deadline");
        });
        assert!(timeout(Duration::from_millis(40), listener.accept()).await.is_err());
        (result, leaf)
    }

    #[tokio::test]
    #[ignore = "fixture for the read-only container qualification"]
    async fn image_mongodb() {
        // The live service job also runs ignored protocol tests.
        let Some(dir) = std::env::var_os("PHASE5_IMAGE_FIXTURES").map(std::path::PathBuf::from) else {
            return;
        };
        let (ca, _, accept) = certificate(false);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let input = spec(listener.local_addr().unwrap().port(), Some(ca));
        let password = input.password.as_ref().unwrap().expose();
        let temporary = dir.join("mongo.json.tmp");
        let body = serde_json::json!({
            "host": input.host, "port": input.port, "database": input.database,
            "auth_database": input.auth_database, "tls": input.tls, "username": USER, "password": password
        });
        std::fs::write(&temporary, body.to_string()).unwrap();
        std::fs::rename(temporary, dir.join("mongo.json")).unwrap();
        loop {
            let mut monitor = accept.accept(listener.accept().await.unwrap().0).await.unwrap();
            hello(&mut monitor).await;
            let mut operation = accept.accept(listener.accept().await.unwrap().0).await.unwrap();
            authenticate(&mut operation, password).await;
            let (id, opcode, request) = receive(&mut operation).await;
            assert_eq!(request.get_i32("ping").ok(), Some(1));
            operation.write_all(&reply(id, opcode, doc! {"ok": 1.0})).await.unwrap();
            timeout(BUDGET, async {
                tokio::join!(expect_close(&mut monitor, 0), expect_close(&mut operation, 0));
            })
            .await
            .expect("container left a MongoDB fixture connection open");
        }
    }

    #[tokio::test]
    async fn mongodb_connections_close_by_deadline() {
        for scenario in [Scenario::AfterAuthentication, Scenario::PartialFindReply] {
            let (result, _) = exchange(scenario).await;
            assert_down(result, Failure::Timeout);
        }
        // A fresh attempt still works after both interrupted driver runtimes.
        assert_up(exchange(Scenario::Success).await.0);
    }

    #[tokio::test]
    async fn driver_diagnostics_are_redacted() {
        let (result, _) = exchange(Scenario::SecretError).await;
        assert!(!result.msg.contains("synthetic-peer-secret"));
        assert_down(result, Failure::UnexpectedReply);
    }

    #[tokio::test]
    async fn rejects_an_oversized_reply_before_waiting_for_its_body() {
        let (result, _) = exchange(Scenario::OversizedReply).await;
        assert_down(result, Failure::UnexpectedReply);
    }

    #[tokio::test]
    async fn reports_only_a_verified_leaf_and_rejects_expired_tls() {
        let (result, leaf) = exchange(Scenario::Success).await;
        assert_up(result.clone());
        let expected = status_page::probe::tls::info_from_der(leaf.as_ref()).expect("valid fake leaf");
        assert_eq!(result.tls, Some(expected));

        let (ca, _, accept) = certificate(true);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let input = spec(listener.local_addr().unwrap().port(), Some(ca));
        let ctx = ctx();
        let (result, ()) = tokio::join!(assert_completes(&input, BUDGET, &ctx), async {
            timeout(BUDGET, async {
                assert!(accept.accept(listener.accept().await.unwrap().0).await.is_err());
            })
            .await
            .expect("probe did not attempt TLS");
        });
        assert_down(result, Failure::Tls);
    }

    fn fixture_spec() -> MongodbSpec {
        let port = std::env::var("MONGO_FIXTURE_PORT").unwrap().parse().unwrap();
        let ca = std::fs::read_to_string(std::env::var_os("MONGO_FIXTURE_CA").unwrap()).unwrap();
        let mut input = spec(port, Some(ca));
        input.auth_database = DATABASE.into();
        input.password = Some(Secret::new(std::env::var("MONGO_FIXTURE_PASSWORD").unwrap()));
        input
    }

    #[tokio::test]
    #[ignore = "requires the mongodb CI fixture"]
    async fn authenticated_ping_succeeds() {
        let mut input = fixture_spec();
        input.host = "localhost".into();
        let result = mongodb::check(&input, BUDGET, &ctx()).await;
        assert_up(result.clone());
        let leaf = std::fs::read(std::env::var_os("MONGO_FIXTURE_LEAF").unwrap()).unwrap();
        let expected = status_page::probe::tls::info_from_der(&leaf).expect("valid fixture leaf");
        assert_eq!(result.tls, Some(expected));
    }

    #[tokio::test]
    #[ignore = "requires the mongodb CI fixture"]
    async fn find_requires_a_matching_document() {
        let mut input = fixture_spec();
        let ctx = ctx();
        input.read = Some(read("sample", "state", MATCH));
        assert_up(mongodb::check(&input, BUDGET, &ctx).await);
        input.read = Some(read("sample", "state", "missing"));
        assert_down(mongodb::check(&input, BUDGET, &ctx).await, Failure::ConditionMismatch);
    }

    #[tokio::test]
    #[ignore = "requires the mongodb CI fixture"]
    async fn rejects_bad_password() {
        let mut input = fixture_spec();
        input.password = Some(Secret::new(std::env::var("MONGO_FIXTURE_WRONG_PASSWORD").unwrap()));
        assert_down(
            mongodb::check(&input, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }

    #[tokio::test]
    #[ignore = "requires the mongodb CI fixture"]
    async fn rejects_untrusted_ca() {
        let mut input = fixture_spec();
        input.tls = TlsMode::Verified {
            ca_pem: Some(certificate(false).0),
        };
        assert_down(mongodb::check(&input, BUDGET, &ctx()).await, Failure::Tls);
    }

    #[tokio::test]
    #[ignore = "requires the mongodb CI fixture"]
    async fn probe_principal_cannot_write() {
        let input = fixture_spec();
        let options = ClientOptions::builder()
            .hosts(vec![ServerAddress::Tcp {
                host: input.host,
                port: Some(input.port),
            }])
            .direct_connection(true)
            .credential(
                Credential::builder()
                    .username(USER.to_string())
                    .password(input.password.unwrap().expose().to_string())
                    .source(input.auth_database)
                    .mechanism(AuthMechanism::ScramSha256)
                    .build(),
            )
            .tls(Tls::Enabled(
                TlsOptions::builder()
                    .ca_file_path(std::path::PathBuf::from(std::env::var_os("MONGO_FIXTURE_CA").unwrap()))
                    .build(),
            ))
            .server_selection_timeout(BUDGET)
            .connect_timeout(BUDGET)
            .retry_writes(false)
            .build();
        let client = Client::with_options(options).unwrap_or_else(|_| panic!("invalid fixture options"));
        let collection = client.database(DATABASE).collection::<Document>("sample");
        let outcome = timeout(BUDGET, collection.insert_one(doc! {"state": "forbidden"}))
            .await
            .expect("fixture write did not finish");
        let Err(error) = outcome else {
            panic!("the fixture reader was allowed to write");
        };
        assert!(matches!(error.kind.as_ref(), ErrorKind::Command(error) if error.code == 13));
        timeout(BUDGET, client.shutdown().immediate(true))
            .await
            .expect("fixture client did not shut down");
    }
}
