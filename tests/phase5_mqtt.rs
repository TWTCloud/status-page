use status_page::monitor::{MqttSpec, MqttSubscription, TlsMode};
use status_page::probe::mqtt;

fn spec(port: u16) -> MqttSpec {
    MqttSpec {
        host: "127.0.0.1".into(),
        port,
        tls: TlsMode::Plain,
        subscription: None,
        username: None,
        password: None,
    }
}

#[test]
fn validates_exact_topics_and_payload_limits() {
    let mut spec = spec(1883);
    for topic in ["", "checks/+", "checks/#", "checks/\0", &"é".repeat(2049)] {
        spec.subscription = Some(MqttSubscription {
            topic: topic.into(),
            payload: String::new(),
        });
        assert!(mqtt::validate(&spec)
            .unwrap_err()
            .iter()
            .any(|error| error.field == "topic"));
    }
    spec.subscription = Some(MqttSubscription {
        topic: "é".repeat(2048),
        payload: "x".repeat(65536),
    });
    assert!(mqtt::validate(&spec).is_ok());
    spec.subscription.as_mut().unwrap().payload.push('x');
    assert!(mqtt::validate(&spec)
        .unwrap_err()
        .iter()
        .any(|error| error.field == "payload"));
}

#[cfg(not(feature = "probe-mqtt"))]
#[tokio::test]
async fn mqtt_is_unavailable_without_feature() {
    use status_page::crypto::Key;
    use status_page::probe::{Failure, ProbeCtx, Verdict};
    use std::time::Duration;

    let ctx = ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap();
    let result = mqtt::check(&spec(1883), Duration::from_secs(1), &ctx).await;
    assert!(!mqtt::available());
    assert_eq!(result.verdict, Verdict::Down);
    assert_eq!(result.msg, Failure::Unavailable.message());
}

#[cfg(feature = "probe-mqtt")]
mod enabled {
    use super::*;
    use rumqttc::{Connect, Packet, Protocol, QoS};
    use status_page::crypto::{Key, Secret};
    use status_page::probe::{tls, Failure, ProbeCtx, ProbeResult, Verdict};
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{timeout, Instant};
    use tokio_rustls::TlsAcceptor;

    const BUDGET: Duration = Duration::from_secs(2);
    const SHORT_BUDGET: Duration = Duration::from_millis(200);
    const TOPIC: &str = "checks/fixture-topic-secret";
    const PAYLOAD: &str = "fixture-expected-secret";
    const USERNAME: &str = "fixture-user";
    const PASSWORD: &str = "fixture-password";

    async fn attempt(mut spec: MqttSpec, budget: Duration, broker: impl AsyncFnOnce(TcpStream)) -> ProbeResult {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        spec.port = listener.local_addr().unwrap().port();
        let ctx = ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap();
        let (result, ()) = tokio::join!(mqtt::check(&spec, budget, &ctx), async {
            timeout(BUDGET, async {
                let (socket, _) = listener.accept().await.unwrap();
                broker(socket).await;
            })
            .await
            .expect("broker did not complete its one connection");
            assert!(
                timeout(Duration::from_millis(35), listener.accept()).await.is_err(),
                "probe opened a second connection"
            );
        },);
        result
    }

    fn assert_down(result: &ProbeResult, failure: Failure) {
        assert_eq!(result.verdict, Verdict::Down);
        assert!(result.msg == failure.message(), "unexpected failure classification");
        assert_eq!(result.ping_ms, None);
        assert_eq!(result.tls, None);
    }

    fn assert_up(result: &ProbeResult) {
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.msg == "ok", "unexpected success message");
        assert!(result.ping_ms.is_some_and(|ms| u128::from(ms) < BUDGET.as_millis()));
    }

    fn subscribed_spec() -> MqttSpec {
        let mut spec = spec(0);
        spec.subscription = Some(MqttSubscription {
            topic: TOPIC.into(),
            payload: PAYLOAD.into(),
        });
        spec
    }

    async fn read_packet(socket: &mut (impl AsyncRead + Unpin)) -> Packet {
        let mut bytes = Default::default();
        loop {
            match Packet::read(&mut bytes, 8192) {
                Ok(packet) => return packet,
                Err(rumqttc::Error::InsufficientBytes(_)) => {
                    let read = socket.read_buf(&mut bytes).await.unwrap();
                    assert!(read > 0, "client closed before sending the expected packet");
                }
                Err(_) => panic!("invalid client packet"),
            }
        }
    }

    async fn expect_connect(socket: &mut (impl AsyncRead + Unpin)) -> Connect {
        let Packet::Connect(connect) = read_packet(socket).await else {
            panic!("expected CONNECT as the first client packet");
        };
        assert_eq!(connect.protocol, Protocol::V4);
        assert!(connect.clean_session);
        assert_eq!(connect.last_will, None);
        assert!((1..=60).contains(&connect.keep_alive));
        assert!((1..=23).contains(&connect.client_id.len()));
        assert!(connect.client_id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        connect
    }

    async fn connack(socket: &mut (impl AsyncWrite + Unpin), code: u8) {
        socket.write_all(&[0x20, 2, 0, code]).await.unwrap();
        socket.flush().await.unwrap();
    }

    async fn expect_subscribe(socket: &mut (impl AsyncRead + Unpin)) -> u16 {
        let Packet::Subscribe(sub) = read_packet(socket).await else {
            panic!("expected SUBSCRIBE after CONNACK");
        };
        assert_eq!(sub.filters.len(), 1);
        assert!(sub.filters[0].path == TOPIC, "incorrect subscription topic");
        assert_eq!(sub.filters[0].qos, QoS::AtMostOnce);
        assert_ne!(sub.pkid, 0);
        sub.pkid
    }

    async fn suback(socket: &mut (impl AsyncWrite + Unpin), id: u16, code: u8) {
        let [high, low] = id.to_be_bytes();
        socket.write_all(&[0x90, 3, high, low, code]).await.unwrap();
        socket.flush().await.unwrap();
    }

    async fn publish(socket: &mut (impl AsyncWrite + Unpin), topic: &str, payload: &[u8], qos: QoS) {
        let mut publication = rumqttc::Publish::new(topic, qos, payload.to_vec());
        publication.retain = true;
        publication.pkid = u16::from(qos != QoS::AtMostOnce);
        let mut bytes = Default::default();
        Packet::Publish(publication).write(&mut bytes, 8192).unwrap();
        socket.write_all(&bytes).await.unwrap();
        socket.flush().await.unwrap();
    }

    async fn expect_closed(socket: &mut (impl AsyncRead + Unpin)) {
        let result = socket.read_u8().await;
        assert!(
            matches!(
                result,
                Err(error) if matches!(error.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset)
            ),
            "client sent another packet or did not close the socket"
        );
    }

    async fn subscription(budget: Duration, respond: impl for<'a> AsyncFnOnce(&'a mut TcpStream)) -> ProbeResult {
        attempt(subscribed_spec(), budget, async |mut socket| {
            assert!(expect_connect(&mut socket).await.login.is_none());
            connack(&mut socket, 0).await;
            let id = expect_subscribe(&mut socket).await;
            suback(&mut socket, id, 0).await;
            respond(&mut socket).await;
            expect_closed(&mut socket).await;
        })
        .await
    }

    #[tokio::test]
    async fn classifies_refused_connack() {
        for (code, failure) in [
            (4, Failure::AuthenticationFailed),
            (5, Failure::AuthenticationFailed),
            (3, Failure::UnexpectedReply),
        ] {
            let result = attempt(spec(0), BUDGET, async |mut socket| {
                expect_connect(&mut socket).await;
                connack(&mut socket, code).await;
                expect_closed(&mut socket).await;
            })
            .await;
            assert_down(&result, failure);
        }
    }

    #[tokio::test]
    async fn connection_check_finishes_at_connack_with_a_fresh_client_id() {
        let mut previous = None;
        for _ in 0..2 {
            let result = attempt(spec(0), BUDGET, async |mut socket| {
                let connect = expect_connect(&mut socket).await;
                assert!(connect.login.is_none());
                assert!(previous.as_ref() != Some(&connect.client_id));
                previous = Some(connect.client_id);
                connack(&mut socket, 0).await;
                expect_closed(&mut socket).await;
            })
            .await;
            assert_up(&result);
            assert_eq!(result.tls, None);
        }
        assert!(mqtt::available());
    }

    #[tokio::test]
    async fn broker_disconnect_does_not_trigger_a_second_connection() {
        let result = attempt(spec(0), BUDGET, async |mut socket| {
            expect_connect(&mut socket).await;
        })
        .await;
        assert_down(&result, Failure::ConnectionFailed);
    }

    #[tokio::test]
    async fn rejects_plain_credentials_before_dialing() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut spec = spec(listener.local_addr().unwrap().port());
        spec.username = Some(Secret::new(USERNAME));
        spec.password = Some(Secret::new(PASSWORD));
        let ctx = ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap();
        let result = mqtt::check(&spec, SHORT_BUDGET, &ctx).await;
        assert_down(&result, Failure::InvalidConfiguration);
        assert!(timeout(Duration::from_millis(35), listener.accept()).await.is_err());
    }

    #[tokio::test]
    async fn requires_a_suback_for_the_requested_packet_and_qos() {
        for (wrong_id, code, failure) in [
            (false, 0x80, Failure::AuthenticationFailed),
            (true, 0, Failure::UnexpectedReply),
            (false, 1, Failure::UnexpectedReply),
        ] {
            let result = attempt(subscribed_spec(), BUDGET, async |mut socket| {
                expect_connect(&mut socket).await;
                connack(&mut socket, 0).await;
                let id = expect_subscribe(&mut socket).await;
                suback(&mut socket, if wrong_id { id ^ 2 } else { id }, code).await;
                expect_closed(&mut socket).await;
            })
            .await;
            assert_down(&result, failure);
        }
    }

    #[tokio::test]
    async fn retained_match_succeeds_after_other_publications() {
        let result = subscription(BUDGET, async |socket| {
            publish(socket, "checks/other", PAYLOAD.as_bytes(), QoS::AtMostOnce).await;
            publish(socket, TOPIC, b"wrong", QoS::AtMostOnce).await;
            publish(socket, TOPIC, PAYLOAD.as_bytes(), QoS::AtMostOnce).await;
        })
        .await;
        assert_up(&result);
        assert_eq!(result.tls, None);
    }

    #[tokio::test]
    async fn waits_for_suback_when_a_retained_match_arrives_first() {
        let result = attempt(subscribed_spec(), BUDGET, async |mut socket| {
            expect_connect(&mut socket).await;
            connack(&mut socket, 0).await;
            let id = expect_subscribe(&mut socket).await;
            publish(&mut socket, TOPIC, PAYLOAD.as_bytes(), QoS::AtMostOnce).await;
            suback(&mut socket, id, 0x80).await;
            expect_closed(&mut socket).await;
        })
        .await;
        assert_down(&result, Failure::AuthenticationFailed);
    }

    #[tokio::test]
    async fn requires_both_exact_topic_and_utf8_payload_without_echoing_them() {
        for (topic, payload) in [
            ("checks/fixture-peer-topic-secret", PAYLOAD.as_bytes()),
            (TOPIC, b"fixture-peer-payload-secret"),
            (TOPIC, b"\xff"),
        ] {
            let result = subscription(SHORT_BUDGET, async |socket| {
                publish(socket, topic, payload, QoS::AtMostOnce).await;
            })
            .await;
            assert_down(&result, Failure::Timeout);
            for secret in [TOPIC, PAYLOAD, topic, std::str::from_utf8(payload).unwrap_or(TOPIC)] {
                assert!(!result.msg.contains(secret), "reply contained fixture data");
            }
        }
    }

    #[tokio::test]
    async fn caps_examined_messages() {
        let result = subscription(BUDGET, async |socket| {
            let mut publication = rumqttc::Publish::new(TOPIC, QoS::AtMostOnce, b"wrong".to_vec());
            publication.retain = true;
            let mut bytes = Default::default();
            Packet::Publish(publication).write(&mut bytes, 8192).unwrap();
            socket.write_all(&bytes.repeat(32)).await.unwrap();
        })
        .await;
        assert_down(&result, Failure::ConditionMismatch);
    }

    #[tokio::test]
    async fn rejects_qos_one_without_acknowledging_it() {
        let result = subscription(BUDGET, async |socket| {
            publish(socket, TOPIC, PAYLOAD.as_bytes(), QoS::AtLeastOnce).await;
        })
        .await;
        assert_down(&result, Failure::UnexpectedReply);
    }

    #[tokio::test]
    async fn rejects_oversized_packet_before_reading_its_body() {
        let result = subscription(BUDGET, async |socket| {
            // PUBLISH declares a 1 MiB body. A client must reject the header alone.
            socket.write_all(&[0x30, 0x80, 0x80, 0x40]).await.unwrap();
        })
        .await;
        assert_down(&result, Failure::UnexpectedReply);
    }

    #[tokio::test]
    async fn stalled_broker_closes_by_the_same_deadline() {
        let started = Instant::now();
        let result = subscription(SHORT_BUDGET, async |_| {}).await;
        assert_down(&result, Failure::Timeout);
        assert!(started.elapsed() < SHORT_BUDGET + Duration::from_millis(400));
    }

    fn broker_tls(name: &str, expired: bool) -> (String, TlsAcceptor, status_page::probe::TlsInfo) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};

        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let ca_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let mut params = CertificateParams::new(vec![name.into()]).unwrap();
        params.not_after = rcgen::date_time_ymd(if expired { 2000 } else { 2099 }, 1, 1);
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &issuer).unwrap();
        let info = tls::info_from_der(leaf.der().as_ref()).unwrap();
        let server = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        (ca_pem, TlsAcceptor::from(Arc::new(server)), info)
    }

    #[tokio::test]
    async fn verified_tls_uses_the_host_for_sni_and_reports_the_target_leaf() {
        let (ca, acceptor, expected) = broker_tls("localhost", false);
        let mut spec = spec(0);
        spec.host = "localhost".into();
        spec.tls = TlsMode::Verified { ca_pem: Some(ca) };
        spec.username = Some(Secret::new(USERNAME));
        spec.password = Some(Secret::new(PASSWORD));

        let result = attempt(spec, BUDGET, async move |socket| {
            let mut socket = acceptor.accept(socket).await.unwrap();
            assert!(socket.get_ref().1.server_name() == Some("localhost"), "wrong SNI");
            let login = expect_connect(&mut socket).await.login.expect("missing credentials");
            assert!(login.username == USERNAME && login.password == PASSWORD, "wrong login");
            connack(&mut socket, 0).await;
            expect_closed(&mut socket).await;
        })
        .await;
        assert_up(&result);
        assert_eq!(result.tls, Some(expected));
    }

    #[tokio::test]
    async fn invalid_tls_never_falls_back_to_plain_or_reports_certificate_details() {
        for (name, expired, trusted) in [
            ("example.com", false, true),
            ("127.0.0.1", true, true),
            ("127.0.0.1", false, false),
        ] {
            let (ca, acceptor, _) = broker_tls(name, expired);
            let mut spec = spec(0);
            spec.tls = TlsMode::Verified {
                ca_pem: trusted.then_some(ca),
            };
            let result = attempt(spec, BUDGET, async move |socket| {
                assert!(
                    acceptor.accept(socket).await.is_err(),
                    "unexpected successful TLS handshake"
                );
            })
            .await;
            assert_down(&result, Failure::Tls);
        }
    }
}
