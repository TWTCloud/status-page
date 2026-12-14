use status_page::crypto::{Key, Secret};
use status_page::monitor::{Endpoint, KafkaProducerSpec, TlsMode};
use status_page::probe::{kafka_producer, Failure, ProbeCtx, ProbeResult, Verdict};
use std::net::Ipv4Addr;
use std::time::Duration;

fn spec(port: u16) -> KafkaProducerSpec {
    KafkaProducerSpec {
        bootstrap: vec![Endpoint {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port,
        }],
        topic: "probe-topic-canary".into(),
        partition: 0,
        tls: TlsMode::Plain,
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

#[test]
fn rejects_ambiguous_bootstrap_addresses_and_plain_credentials() {
    let mut invalid = spec(9092);
    invalid.bootstrap[0].host = "example.com,localhost".into();
    invalid.username = Some(Secret::new("probe-user"));
    invalid.password = Some(Secret::new("probe-password"));

    let fields = kafka_producer::validate(&invalid).unwrap_err();
    for field in ["bootstrap", "tls_mode"] {
        assert!(fields.iter().any(|error| error.field == field));
    }

    invalid.bootstrap[0].host = "2001:db8::1".into();
    invalid.tls = TlsMode::Verified { ca_pem: None };
    assert!(kafka_producer::validate(&invalid).is_ok());
}

#[cfg(not(feature = "probe-kafka-producer"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!kafka_producer::available());
    assert_down(
        kafka_producer::check(&spec(9092), Duration::from_secs(1), &ctx()).await,
        Failure::Unavailable,
    );
}

#[cfg(feature = "probe-kafka-producer")]
mod enabled {
    use super::*;
    use std::io;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;
    use tokio::task::{JoinHandle, JoinSet};
    use tokio::time::{sleep_until, timeout, Instant};

    async fn check(spec: &KafkaProducerSpec, timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
        let executable = std::path::Path::new(env!("CARGO_BIN_EXE_status-page"));
        kafka_producer::check_with_executable(spec, status_page::probe::Deadline::new(timeout), executable).await
    }

    const PRODUCE: i16 = 0;
    const METADATA: i16 = 3;
    const API_VERSIONS: i16 = 18;
    const INIT_PRODUCER_ID: i16 = 22;
    const CANARY: &str = "fake-peer-password";

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Behavior {
        StallMetadata,
        StallProduce,
        DenyProduce,
        MissingOffset,
        Acknowledge,
    }

    #[derive(Clone, Copy)]
    enum Event {
        Connected,
        Request(i16),
        TargetMetadata,
        Closed,
    }

    struct FakeBroker {
        port: u16,
        events: mpsc::UnboundedReceiver<(Instant, Event)>,
        server: JoinHandle<()>,
    }

    impl FakeBroker {
        async fn start(behavior: Behavior, topic: String) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (events, rx) = mpsc::unbounded_channel();
            let server = tokio::spawn(async move {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        joined = connections.join_next(), if !connections.is_empty() => {
                            joined.unwrap().unwrap();
                        }
                        accepted = listener.accept() => {
                            let (stream, _) = accepted.unwrap();
                            let events = events.clone();
                            let topic = topic.clone();
                            events.send((Instant::now(), Event::Connected)).unwrap();
                            connections.spawn(async move {
                                match exchange(stream, port, behavior, &topic, &events).await {
                                    Ok(()) => (),
                                    Err(error) if matches!(error.kind(),
                                        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset |
                                        io::ErrorKind::BrokenPipe) => (),
                                    Err(_) => panic!("fake Kafka broker I/O failed"),
                                }
                                events.send((Instant::now(), Event::Closed)).unwrap();
                            });
                        }
                    }
                }
            });
            Self {
                port,
                events: rx,
                server,
            }
        }
    }

    impl Drop for FakeBroker {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    trait KafkaInt {
        fn append_to(self, buffer: &mut Vec<u8>);
    }

    macro_rules! kafka_int {
        ($($ty:ty),+) => {$(
            impl KafkaInt for $ty {
                fn append_to(self, buffer: &mut Vec<u8>) {
                    buffer.extend_from_slice(&self.to_be_bytes());
                }
            }
        )+};
    }

    kafka_int!(i16, i32, i64);

    fn put(buffer: &mut Vec<u8>, value: impl KafkaInt) {
        value.append_to(buffer);
    }

    fn take<const N: usize>(data: &mut &[u8]) -> [u8; N] {
        let (head, rest) = data.split_at(N);
        *data = rest;
        head.try_into().unwrap()
    }

    fn put_string(body: &mut Vec<u8>, value: &str) {
        put(body, i16::try_from(value.len()).unwrap());
        body.extend_from_slice(value.as_bytes());
    }

    fn metadata(port: u16, topic: Option<&str>, body: &mut Vec<u8>) {
        put(body, 0i32); // throttle
        put(body, 1i32); // brokers
        put(body, 1i32); // broker id
        put_string(body, "127.0.0.1");
        put(body, i32::from(port));
        put(body, -1i16); // rack
        put(body, -1i16); // cluster id
        put(body, 1i32); // controller
        put(body, i32::from(topic.is_some()));
        if let Some(topic) = topic {
            put(body, 0i16); // topic error
            put_string(body, topic);
            body.push(0); // internal
            put(body, 1i32); // partitions
            put(body, 0i16); // partition error
            put(body, 0i32); // partition
            put(body, 1i32); // leader
            put(body, 1i32); // replicas
            put(body, 1i32); // replica id
            put(body, 1i32); // ISR
            put(body, 1i32); // ISR id
        }
    }

    async fn exchange(
        mut socket: TcpStream,
        port: u16,
        behavior: Behavior,
        topic: &str,
        events: &mpsc::UnboundedSender<(Instant, Event)>,
    ) -> io::Result<()> {
        loop {
            let len = socket.read_u32().await? as usize;
            assert!((8..=4096).contains(&len));
            let mut request = vec![0; len];
            socket.read_exact(&mut request).await?;
            let mut request = request.as_slice();
            let api = i16::from_be_bytes(take(&mut request));
            let version = i16::from_be_bytes(take(&mut request));
            let correlation = i32::from_be_bytes(take(&mut request));
            events.send((Instant::now(), Event::Request(api))).unwrap();

            let mut body = Vec::new();
            put(&mut body, correlation);
            match api {
                API_VERSIONS => {
                    // A legacy broker answers unsupported versions in v0 format.
                    put(&mut body, if version == 0 { 0i16 } else { 35 });
                    put(&mut body, 4i32);
                    for (key, min, max) in [
                        (PRODUCE, 3i16, 8i16),
                        (METADATA, 1, 4),
                        (API_VERSIONS, 0, 0),
                        (INIT_PRODUCER_ID, 0, 0),
                    ] {
                        put(&mut body, key);
                        put(&mut body, min);
                        put(&mut body, max);
                    }
                }
                METADATA => {
                    assert_eq!(version, 4);
                    let client_id_len = u16::from_be_bytes(take(&mut request)) as usize;
                    request = &request[client_id_len..];
                    let targeted = i32::from_be_bytes(take(&mut request)) == 1;
                    if targeted {
                        let topic_len = u16::from_be_bytes(take(&mut request)) as usize;
                        assert!(request[..topic_len] == *topic.as_bytes());
                        request = &request[topic_len..];
                        assert_eq!(
                            u8::from_be_bytes(take(&mut request)),
                            0,
                            "client allowed topic creation"
                        );
                        events.send((Instant::now(), Event::TargetMetadata)).unwrap();
                        if behavior == Behavior::StallMetadata {
                            continue;
                        }
                    }
                    metadata(port, targeted.then_some(topic), &mut body);
                }
                INIT_PRODUCER_ID => {
                    assert_eq!(version, 0);
                    put(&mut body, 0i32);
                    put(&mut body, 0i16);
                    put(&mut body, 42i64);
                    put(&mut body, 0i16);
                }
                PRODUCE => {
                    assert_eq!(version, 8);
                    let client_id_len = u16::from_be_bytes(take(&mut request)) as usize;
                    request = &request[client_id_len..];
                    assert_eq!(
                        i16::from_be_bytes(take(&mut request)),
                        -1,
                        "unexpected transactional ID"
                    );
                    assert_eq!(
                        i16::from_be_bytes(take(&mut request)),
                        -1,
                        "producer did not request all acknowledgements"
                    );
                    if behavior == Behavior::StallProduce {
                        continue;
                    }
                    put(&mut body, 1i32);
                    put_string(&mut body, topic);
                    put(&mut body, 1i32);
                    put(&mut body, 0i32);
                    put(&mut body, if behavior == Behavior::DenyProduce { 29i16 } else { 0 });
                    let offset = if behavior == Behavior::Acknowledge { 42i64 } else { -1 };
                    put(&mut body, offset);
                    put(&mut body, -1i64); // log append time
                    put(&mut body, 0i64); // log start offset
                    put(&mut body, 0i32); // record errors
                    put_string(&mut body, &format!("{CANARY} {topic}"));
                    put(&mut body, 0i32); // throttle
                }
                _ => panic!("unexpected Kafka request"),
            }
            socket.write_u32(u32::try_from(body.len()).unwrap()).await?;
            socket.write_all(&body).await?;
        }
    }

    #[tokio::test]
    async fn kafka_producer_stops_by_deadline() {
        const BUDGET: Duration = Duration::from_secs(2);
        const OBSERVATION: Duration = Duration::from_millis(400);
        let ctx = ctx();
        for behavior in [Behavior::StallMetadata, Behavior::StallProduce] {
            let mut spec = spec(0);
            let mut broker = FakeBroker::start(behavior, spec.topic.clone()).await;
            spec.bootstrap[0].port = broker.port;
            let deadline = Instant::now() + BUDGET;
            let result = timeout(BUDGET + OBSERVATION, check(&spec, BUDGET, &ctx))
                .await
                .expect("Kafka check did not return");
            assert!(Instant::now() <= deadline, "Kafka check exceeded its budget");
            assert_down(result, Failure::Timeout);

            sleep_until(deadline + OBSERVATION).await;
            let mut connections = 0;
            let mut closed = 0;
            let mut requests = 0;
            let mut api_keys = Vec::new();
            while let Ok((at, event)) = broker.events.try_recv() {
                match event {
                    Event::Connected => {
                        assert!(at <= deadline, "broker saw a connection after the deadline");
                        connections += 1;
                    }
                    Event::Request(api) => {
                        api_keys.push(api);
                        assert!(at <= deadline, "broker saw a request after the deadline");
                        if api == PRODUCE && behavior == Behavior::StallProduce {
                            requests += 1;
                        }
                    }
                    Event::TargetMetadata => {
                        assert!(at <= deadline, "broker saw metadata after the deadline");
                        if behavior == Behavior::StallMetadata {
                            requests += 1;
                        }
                    }
                    Event::Closed => {
                        assert!(at <= deadline, "broker connection outlived the deadline");
                        closed += 1;
                    }
                }
            }
            assert!(
                requests > 0,
                "check did not reach the stalled request, received API keys {api_keys:?}"
            );
            assert_eq!(closed, connections, "probe left a connection open");
        }
        assert!(kafka_producer::available());
    }

    #[tokio::test]
    async fn broker_error_does_not_expose_topic_or_peer_text() {
        let mut spec = spec(0);
        let broker = FakeBroker::start(Behavior::DenyProduce, spec.topic.clone()).await;
        spec.bootstrap[0].port = broker.port;
        let result = check(&spec, Duration::from_secs(3), &ctx()).await;
        assert!(!result.msg.contains(CANARY));
        assert!(!result.msg.contains(&spec.topic));
        assert_down(result, Failure::AuthenticationFailed);
    }

    #[tokio::test]
    async fn an_acknowledgement_without_offset_is_down() {
        let mut spec = spec(0);
        let broker = FakeBroker::start(Behavior::MissingOffset, spec.topic.clone()).await;
        spec.bootstrap[0].port = broker.port;
        assert_down(
            check(&spec, Duration::from_secs(3), &ctx()).await,
            Failure::UnexpectedReply,
        );
    }
    #[tokio::test]
    async fn rejects_an_unknown_partition() {
        let mut spec = spec(0);
        let broker = FakeBroker::start(Behavior::DenyProduce, spec.topic.clone()).await;
        spec.bootstrap[0].port = broker.port;
        spec.partition = 1;
        assert_down(
            check(&spec, Duration::from_secs(3), &ctx()).await,
            Failure::ConditionMismatch,
        );
    }

    #[tokio::test]
    async fn accepts_an_acknowledged_record_with_an_offset() {
        let mut spec = spec(0);
        let broker = FakeBroker::start(Behavior::Acknowledge, spec.topic.clone()).await;
        spec.bootstrap[0].port = broker.port;
        let result = check(&spec, Duration::from_secs(3), &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up);
        assert_eq!(result.msg, "ok");
    }

    #[tokio::test]
    #[ignore = "fixture for the read-only container qualification"]
    async fn image_brokers() {
        // The live service job also runs ignored protocol tests.
        let Some(dir) = std::env::var_os("PHASE5_IMAGE_FIXTURES").map(std::path::PathBuf::from) else {
            return;
        };
        let topic = spec(0).topic;
        let success = FakeBroker::start(Behavior::Acknowledge, topic.clone()).await;
        std::fs::write(dir.join("kafka-ok.port"), success.port.to_string()).unwrap();
        tokio::join!(
            record_image_stall(&dir, "server", &topic),
            record_image_stall(&dir, "agent", &topic)
        );
    }

    async fn record_image_stall(dir: &std::path::Path, role: &str, topic: &str) {
        let mut broker = FakeBroker::start(Behavior::StallMetadata, topic.into()).await;
        std::fs::write(dir.join(format!("kafka-stall-{role}.port")), broker.port.to_string()).unwrap();
        let mut started = false;
        let mut active = 0;
        while let Some((_, event)) = broker.events.recv().await {
            match event {
                Event::Connected => active += 1,
                Event::TargetMetadata if !started => {
                    started = true;
                    std::fs::File::create(dir.join(format!("kafka-stalled-{role}"))).unwrap();
                }
                Event::Closed => {
                    active -= 1;
                    if started && active == 0 {
                        std::fs::File::create(dir.join(format!("kafka-closed-{role}"))).unwrap();
                    }
                }
                _ => {}
            }
        }
        panic!("fake Kafka broker stopped");
    }

    #[test]
    fn pem_roots_match_the_locked_webpki_roots() {
        use rustls::pki_types::{pem::PemObject, CertificateDer};
        let pem = include_bytes!("../src/probe/kafka_producer/webpki-roots.pem");
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(pem) {
            roots.add(cert.unwrap()).unwrap();
        }
        assert!(
            roots.roots == webpki_roots::TLS_SERVER_ROOTS,
            "Kafka and application trust anchors differ"
        );
    }

    #[tokio::test]
    async fn rejects_an_expired_leaf_signed_by_the_configured_ca() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        use std::sync::Arc;
        use tokio_rustls::TlsAcceptor;

        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let ca_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.not_after = rcgen::date_time_ymd(2000, 1, 1);
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &issuer).unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut spec = spec(listener.local_addr().unwrap().port());
        spec.tls = TlsMode::Verified { ca_pem: Some(ca_pem) };
        let peer = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            assert!(TlsAcceptor::from(Arc::new(tls)).accept(socket).await.is_err());
        });
        let result = check(&spec, Duration::from_secs(3), &ctx()).await;
        assert_down(result, Failure::Tls);
        timeout(Duration::from_secs(1), peer).await.unwrap().unwrap();
    }

    fn fixture_env(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| panic!("missing Kafka fixture variable {name}"))
    }

    fn fixture_ca() -> String {
        std::fs::read_to_string(fixture_env("KAFKA_FIXTURE_CA"))
            .unwrap_or_else(|_| panic!("could not read Kafka fixture CA"))
    }

    fn fixture_port() -> u16 {
        fixture_env("KAFKA_FIXTURE_PORT").parse().unwrap()
    }

    fn fixture_spec(username: &str, password_var: &str) -> KafkaProducerSpec {
        let mut spec = spec(fixture_port());
        spec.topic = fixture_env("KAFKA_FIXTURE_TOPIC");
        spec.tls = TlsMode::Verified {
            ca_pem: Some(fixture_ca()),
        };
        spec.username = Some(Secret::new(username));
        spec.password = Some(Secret::new(fixture_env(password_var)));
        spec
    }

    const FIXTURE_BUDGET: Duration = Duration::from_secs(8);

    async fn reader() -> krafka::Kafka {
        use krafka::auth::{AuthConfig, TlsConfig};

        let security = AuthConfig::sasl_scram_sha256("fixture-reader", fixture_env("KAFKA_FIXTURE_READER_PASSWORD"))
            .with_tls(TlsConfig::new().with_ca_cert_pem(fixture_ca()));
        krafka::Kafka::builder(format!("127.0.0.1:{}", fixture_port()))
            .security(security)
            .connect_timeout(Duration::from_secs(3))
            .request_timeout(FIXTURE_BUDGET)
            .allow_auto_create_topics(false)
            .connect()
            .await
            .unwrap_or_else(|_| panic!("Kafka fixture reader could not connect"))
    }

    #[tokio::test]
    #[ignore = "requires the kafka_producer CI fixture"]
    async fn kafka_producer_writes_an_acknowledged_record_over_verified_scram() {
        use krafka::consumer::AutoOffsetReset;

        let spec = fixture_spec("fixture-writer", "KAFKA_FIXTURE_WRITER_PASSWORD");
        let result = check(&spec, FIXTURE_BUDGET, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up, "Kafka fixture production failed");
        assert!(result.msg == "ok");
        assert!(result.ping_ms.is_some());
        assert_eq!(result.tls, None);

        let consumer = reader()
            .await
            .consumer_without_group()
            .auto_offset_reset(AutoOffsetReset::Earliest)
            .build()
            .await
            .unwrap_or_else(|_| panic!("Kafka fixture consumer could not start"));
        consumer
            .assign(&spec.topic, vec![0])
            .await
            .unwrap_or_else(|_| panic!("Kafka fixture consumer could not assign the partition"));
        let records = consumer
            .poll(FIXTURE_BUDGET)
            .await
            .unwrap_or_else(|_| panic!("Kafka fixture consumer could not read the record"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].partition, 0);
        assert_eq!(records[0].offset, 0);
        assert!(records[0].value.as_deref() == Some(b"status-page probe"));
        assert!(consumer.close().await.is_ok());
    }

    #[tokio::test]
    #[ignore = "requires the kafka_producer CI fixture"]
    async fn kafka_producer_rejects_wrong_scram_password() {
        let spec = fixture_spec("fixture-writer", "KAFKA_FIXTURE_WRONG_PASSWORD");
        assert_down(
            check(&spec, FIXTURE_BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }

    #[tokio::test]
    #[ignore = "requires the kafka_producer CI fixture"]
    async fn kafka_producer_does_not_create_a_missing_topic() {
        use krafka::admin::ListTopicsOptions;

        // This principal can describe the absent topic but has no write or create ACL there.
        let mut spec = fixture_spec("fixture-reader", "KAFKA_FIXTURE_READER_PASSWORD");
        spec.topic = fixture_env("KAFKA_FIXTURE_MISSING_TOPIC");
        assert_down(check(&spec, FIXTURE_BUDGET, &ctx()).await, Failure::ConditionMismatch);
        let names = reader()
            .await
            .admin()
            .list_topics(ListTopicsOptions::default())
            .await
            .unwrap_or_else(|_| panic!("could not list Kafka fixture topics"));
        assert!(!names.contains(&spec.topic));
    }

    #[tokio::test]
    #[ignore = "requires the kafka_producer CI fixture"]
    async fn kafka_producer_rejects_the_fixture_without_its_ca() {
        let mut spec = fixture_spec("fixture-writer", "KAFKA_FIXTURE_WRITER_PASSWORD");
        spec.tls = TlsMode::Verified { ca_pem: None };
        assert_down(check(&spec, FIXTURE_BUDGET, &ctx()).await, Failure::Tls);
    }
}
