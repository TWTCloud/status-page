use status_page::crypto::{Key, Secret};
use status_page::monitor::{RabbitMqSpec, TlsMode};
use status_page::probe::{rabbitmq, Failure, ProbeCtx, ProbeResult, Verdict};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(3);
const VHOST: &str = "/fixture vhost#1";
const PASSWORD: &str = "fake secret:@/";

fn spec(port: u16) -> RabbitMqSpec {
    RabbitMqSpec {
        host: "127.0.0.1".into(),
        port,
        virtual_host: VHOST.into(),
        tls: TlsMode::Verified { ca_pem: None },
        username: Some(Secret::new("probe")),
        password: Some(Secret::new(PASSWORD)),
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
fn validates_vhost_length_in_bytes_and_sasl_credentials() {
    let mut spec = spec(5672);
    spec.virtual_host = "é".repeat(127) + "/";
    assert!(rabbitmq::validate(&spec).is_ok());
    for name in [String::new(), "é".repeat(128), "a\0b".into()] {
        spec.virtual_host = name;
        assert!(rabbitmq::validate(&spec)
            .unwrap_err()
            .iter()
            .any(|e| e.field == "virtual_host"));
    }
    spec.virtual_host = VHOST.into();
    spec.tls = TlsMode::Plain;
    assert!(rabbitmq::validate(&spec)
        .unwrap_err()
        .iter()
        .any(|e| e.field == "tls_mode"));
    spec.tls = TlsMode::Verified { ca_pem: None };
    spec.username = Some(Secret::new("bad\0username"));
    assert!(rabbitmq::validate(&spec)
        .unwrap_err()
        .iter()
        .any(|e| e.field == "username"));
}

#[cfg(not(feature = "probe-rabbitmq"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!rabbitmq::available());
    assert_down(rabbitmq::check(&spec(5672), BUDGET, &ctx()).await, Failure::Unavailable);
}

#[cfg(feature = "probe-rabbitmq")]
mod enabled {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use status_page::probe::{tls, TlsInfo};
    use std::{future::Future, io::ErrorKind, sync::Arc};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{timeout, timeout_at, Instant};
    use tokio_rustls::{server::TlsStream, TlsAcceptor};

    const TUNE: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0];
    const STALL_BUDGET: Duration = Duration::from_millis(350);

    async fn pair<F: Future<Output = ()> + Send + 'static>(
        serve: impl FnOnce(TcpStream) -> F + Send + 'static,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            serve(socket).await;
        });
        (port, task)
    }

    async fn verified_pair<F: Future<Output = ()> + Send + 'static>(
        serve: impl FnOnce(TlsStream<TcpStream>) -> F + Send + 'static,
    ) -> (RabbitMqSpec, TlsInfo, tokio::task::JoinHandle<()>) {
        let ServerTls { acceptor, ca, leaf } = server_tls("127.0.0.1", false);
        let (port, task) = pair(move |socket| async move {
            let mut socket = acceptor.accept(socket).await.unwrap();
            started(&mut socket).await;
            serve(socket).await;
        })
        .await;
        let mut config = spec(port);
        config.tls = TlsMode::Verified { ca_pem: Some(ca) };
        (config, leaf, task)
    }

    async fn send(socket: &mut (impl AsyncWriteExt + Unpin), channel: u16, method: [u8; 4], body: &[u8]) {
        socket.write_u8(1).await.unwrap();
        socket.write_u16(channel).await.unwrap();
        socket.write_u32((method.len() + body.len()) as u32).await.unwrap();
        socket.write_all(&method).await.unwrap();
        socket.write_all(body).await.unwrap();
        socket.write_u8(0xce).await.unwrap();
        socket.flush().await.unwrap();
    }

    async fn receive(socket: &mut (impl AsyncReadExt + Unpin), channel: u16, method: [u8; 4]) -> Vec<u8> {
        assert_eq!(socket.read_u8().await.unwrap(), 1);
        assert_eq!(socket.read_u16().await.unwrap(), channel);
        let size = socket.read_u32().await.unwrap() as usize;
        assert!((4..=16384).contains(&size));
        let mut payload = vec![0; size];
        socket.read_exact(&mut payload).await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 0xce);
        assert_eq!(&payload[..4], method);
        payload.split_off(4)
    }

    async fn started(socket: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) {
        let mut header = [0; 8];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(&header, b"AMQP\0\0\x09\x01");
        send(
            socket,
            0,
            [0, 10, 0, 10],
            b"\0\x09\0\0\0\0\0\0\0\x05PLAIN\0\0\0\x05en_US",
        )
        .await;
        let reply = receive(socket, 0, [0, 10, 0, 11]).await;
        let properties_len = u32::from_be_bytes(reply[..4].try_into().unwrap()) as usize;
        let (properties, fields) = reply[4..].split_at(properties_len);
        assert!(properties
            .windows(b"authentication_failure_close".len())
            .any(|bytes| bytes == b"authentication_failure_close"));
        let credentials = format!("\0probe\0{PASSWORD}");
        let mut expected = b"\x05PLAIN".to_vec();
        expected.extend((credentials.len() as u32).to_be_bytes());
        expected.extend(credentials.as_bytes());
        expected.extend(b"\x05en_US");
        assert!(fields == expected, "incorrect SASL PLAIN start-ok");
    }

    async fn opening_vhost(socket: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) {
        send(socket, 0, [0, 10, 0, 30], TUNE).await;
        receive(socket, 0, [0, 10, 0, 31]).await;
        let request = receive(socket, 0, [0, 10, 0, 40]).await;
        assert_eq!(usize::from(request[0]), VHOST.len());
        assert_eq!(&request[1..=VHOST.len()], VHOST.as_bytes());
        assert_eq!(&request[1 + VHOST.len()..], &[0, 0]);
    }

    async fn opened_channel(socket: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) {
        send(socket, 0, [0, 10, 0, 41], &[0]).await;
        assert_eq!(receive(socket, 1, [0, 20, 0, 10]).await, [0]);
        send(socket, 1, [0, 20, 0, 11], &[0; 4]).await;
    }

    async fn done(socket: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) {
        receive(socket, 1, [0, 20, 0, 40]).await;
        send(socket, 1, [0, 20, 0, 41], &[]).await;
        receive(socket, 0, [0, 10, 0, 50]).await;
        send(socket, 0, [0, 10, 0, 51], &[]).await;
    }

    async fn expect_eof(socket: &mut (impl AsyncReadExt + Unpin)) {
        match socket.read(&mut [0]).await {
            Ok(0) => (),
            // A dropped TLS socket can reach TCP EOF before TLS close_notify.
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => (),
            _ => panic!("expected a closed peer socket"),
        }
    }

    fn assert_up(result: ProbeResult, leaf: TlsInfo) {
        assert_eq!(result.verdict, Verdict::Up);
        assert_eq!(result.msg, "ok");
        assert!(result.ping_ms.is_some_and(|ms| ms < BUDGET.as_millis() as u32));
        assert_eq!(result.tls, Some(leaf));
    }

    #[tokio::test]
    async fn authenticates_opens_and_closes_without_exercising_resources() {
        let (config, leaf, peer) = verified_pair(|mut socket| async move {
            opening_vhost(&mut socket).await;
            opened_channel(&mut socket).await;
            done(&mut socket).await;
            expect_eof(&mut socket).await;
        })
        .await;
        assert!(rabbitmq::available());
        assert_up(rabbitmq::check(&config, BUDGET, &ctx()).await, leaf);
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    async fn refused(after_auth: bool, code: u16) {
        let (config, _, peer) = verified_pair(move |mut socket| async move {
            if after_auth {
                opening_vhost(&mut socket).await;
            }
            let reason = format!("{PASSWORD} denied on {VHOST}");
            let mut fields = code.to_be_bytes().to_vec();
            fields.push(reason.len() as u8);
            fields.extend(reason.as_bytes());
            fields.extend([0, 10, 0, if after_auth { 40 } else { 11 }]);
            send(&mut socket, 0, [0, 10, 0, 50], &fields).await;
            assert!(receive(&mut socket, 0, [0, 10, 0, 51]).await.is_empty());
            expect_eof(&mut socket).await;
        })
        .await;
        assert_down(
            rabbitmq::check(&config, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn reports_authentication_refusal_without_peer_text() {
        refused(false, 403).await;
    }

    #[tokio::test]
    async fn reports_both_vhost_refusal_codes_without_peer_text() {
        refused(true, 403).await;
        refused(true, 530).await;
    }

    #[tokio::test]
    async fn unexpected_frame_is_not_an_authentication_error() {
        let (config, _, peer) = verified_pair(|mut socket| async move {
            send(&mut socket, 0, [0, 10, 0, 41], &[0]).await;
            expect_eof(&mut socket).await;
        })
        .await;
        assert_down(rabbitmq::check(&config, BUDGET, &ctx()).await, Failure::UnexpectedReply);
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_frame_before_waiting_for_its_body() {
        let (config, _, peer) = verified_pair(|mut socket| async move {
            socket.write_all(&[1, 0, 0, 0, 0, 0x80, 0]).await.unwrap();
            socket.flush().await.unwrap();
            expect_eof(&mut socket).await;
        })
        .await;
        assert_down(rabbitmq::check(&config, BUDGET, &ctx()).await, Failure::UnexpectedReply);
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn heartbeat_does_not_interrupt_a_partial_method_frame() {
        const HEARTBEAT: [u8; 8] = [8, 0, 0, 0, 0, 0, 0, 0xce];
        let (config, leaf, peer) = verified_pair(|mut socket| async move {
            send(&mut socket, 0, [0, 10, 0, 30], &[0, 0, 0, 0, 0, 0, 0, 1]).await;
            let tune = receive(&mut socket, 0, [0, 10, 0, 31]).await;
            assert_eq!(tune[6..], [0, 1]);
            receive(&mut socket, 0, [0, 10, 0, 40]).await;
            socket.write_all(&[1, 0, 0, 0]).await.unwrap();
            socket.flush().await.unwrap();
            let mut heartbeat = [0; 8];
            socket.read_exact(&mut heartbeat).await.unwrap();
            assert_eq!(heartbeat, HEARTBEAT);
            socket.write_all(&[0, 0, 5, 0, 10, 0, 41, 0, 0xce]).await.unwrap();
            socket.write_all(&HEARTBEAT).await.unwrap();
            receive(&mut socket, 1, [0, 20, 0, 10]).await;
            send(&mut socket, 1, [0, 20, 0, 11], &[0; 4]).await;
            done(&mut socket).await;
        })
        .await;
        assert_up(rabbitmq::check(&config, BUDGET, &ctx()).await, leaf);
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    #[derive(PartialEq, Eq)]
    enum Stall {
        Vhost,
        Channel,
        ChannelClose,
        ConnectionClose,
    }

    async fn stalled(at: Stall) {
        let (config, _, peer) = verified_pair(move |mut socket| async move {
            opening_vhost(&mut socket).await;
            if at != Stall::Vhost {
                send(&mut socket, 0, [0, 10, 0, 41], &[0]).await;
                receive(&mut socket, 1, [0, 20, 0, 10]).await;
                if at != Stall::Channel {
                    send(&mut socket, 1, [0, 20, 0, 11], &[0; 4]).await;
                    receive(&mut socket, 1, [0, 20, 0, 40]).await;
                    if at == Stall::ConnectionClose {
                        send(&mut socket, 1, [0, 20, 0, 41], &[]).await;
                        receive(&mut socket, 0, [0, 10, 0, 50]).await;
                    }
                }
            }
            expect_eof(&mut socket).await;
        })
        .await;
        let start = Instant::now();
        let by = start + STALL_BUDGET + Duration::from_millis(250);
        let ctx = ctx();
        let result = timeout_at(by, rabbitmq::check(&config, STALL_BUDGET, &ctx))
            .await
            .unwrap();
        assert_down(result, Failure::Timeout);
        timeout_at(by, peer).await.unwrap().unwrap();
        assert!(Instant::now() >= start + STALL_BUDGET);
    }

    #[tokio::test]
    async fn stalled_connection_open_closes_the_socket() {
        stalled(Stall::Vhost).await;
    }

    #[tokio::test]
    async fn stalled_channel_open_closes_the_socket() {
        stalled(Stall::Channel).await;
    }

    #[tokio::test]
    async fn stalled_channel_or_connection_close_releases_the_socket() {
        stalled(Stall::ChannelClose).await;
        stalled(Stall::ConnectionClose).await;
    }

    struct ServerTls {
        acceptor: TlsAcceptor,
        ca: String,
        leaf: TlsInfo,
    }

    fn server_tls(name: &str, expired: bool) -> ServerTls {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let issuer = Issuer::new(params, key);
        let mut params = CertificateParams::new(vec![name.into()]).unwrap();
        if expired {
            params.not_after = rcgen::date_time_ymd(2000, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &issuer).unwrap();
        let leaf = tls::info_from_der(certificate.der()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        ServerTls {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            ca: pem,
            leaf,
        }
    }

    #[tokio::test]
    async fn verifies_sni_and_reports_the_exact_verified_leaf() {
        let ServerTls { acceptor, ca, leaf } = server_tls("localhost", false);
        let (port, peer) = pair(move |socket| async move {
            let mut socket = acceptor.accept(socket).await.unwrap();
            assert_eq!(socket.get_ref().1.server_name(), Some("localhost"));
            started(&mut socket).await;
            opening_vhost(&mut socket).await;
            opened_channel(&mut socket).await;
            done(&mut socket).await;
        })
        .await;
        let mut config = spec(port);
        config.host = "localhost".into();
        config.tls = TlsMode::Verified { ca_pem: Some(ca) };
        assert_up(rabbitmq::check(&config, BUDGET, &ctx()).await, leaf);
        timeout(BUDGET, peer).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn rejects_untrusted_mismatched_and_expired_leaves() {
        for (name, expired, trusted) in [
            ("localhost", false, false),
            ("example.com", false, true),
            ("localhost", true, true),
        ] {
            let ServerTls { acceptor, ca, .. } = server_tls(name, expired);
            let (port, peer) = pair(move |socket| async move {
                assert!(acceptor.accept(socket).await.is_err(), "unexpected TLS acceptance");
            })
            .await;
            let mut config = spec(port);
            config.host = "localhost".into();
            config.tls = TlsMode::Verified {
                ca_pem: trusted.then_some(ca),
            };
            assert_down(rabbitmq::check(&config, BUDGET, &ctx()).await, Failure::Tls);
            timeout(BUDGET, peer).await.unwrap().unwrap();
        }
    }

    fn live_spec(password_var: &str) -> RabbitMqSpec {
        let port = std::env::var("PHASE5_RABBITMQ_PORT").unwrap().parse().unwrap();
        let mut config = spec(port);
        config.virtual_host = "probe-fixture".into();
        config.tls = TlsMode::Verified {
            ca_pem: Some(std::fs::read_to_string(std::env::var_os("PHASE5_RABBITMQ_CA").unwrap()).unwrap()),
        };
        config.password = Some(Secret::new(std::env::var(password_var).unwrap()));
        config
    }

    #[tokio::test]
    #[ignore = "requires the rabbitmq CI fixture"]
    async fn live_probe_opens_channel_and_reports_the_leaf() {
        let config = live_spec("PHASE5_RABBITMQ_PASSWORD");
        let der = std::fs::read(std::env::var_os("PHASE5_RABBITMQ_LEAF").unwrap()).unwrap();
        assert_up(
            rabbitmq::check(&config, BUDGET, &ctx()).await,
            tls::info_from_der(&der).unwrap(),
        );
    }

    #[tokio::test]
    #[ignore = "requires the rabbitmq CI fixture"]
    async fn live_probe_rejects_bad_password() {
        let config = live_spec("PHASE5_RABBITMQ_WRONG_PASSWORD");
        assert_down(
            rabbitmq::check(&config, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }

    #[tokio::test]
    #[ignore = "requires the rabbitmq CI fixture"]
    async fn live_probe_rejects_vhost_without_permission() {
        let mut config = live_spec("PHASE5_RABBITMQ_PASSWORD");
        config.virtual_host = "/".into();
        assert_down(
            rabbitmq::check(&config, BUDGET, &ctx()).await,
            Failure::AuthenticationFailed,
        );
    }
}

#[test]
fn monitor_and_probe_require_credentials_and_verified_tls() {
    use status_page::monitor::{validate, Kind, Monitor, Timing};

    let config = spec(5671);
    let mut monitor = Monitor {
        id: 1,
        org_id: 1,
        name: "RabbitMQ fixture".into(),
        description: None,
        active: true,
        location_id: 1,
        kind: Kind::RabbitMq(config.clone()),
        timing: Timing::default(),
        parent: None,
        upside_down: false,
        expiry_notification: false,
        notifications: Vec::new(),
    };
    assert!(rabbitmq::validate(&config).is_ok());
    assert!(validate(&monitor).is_ok(), "verified monitor with credentials rejected");

    let invalid = [
        (
            RabbitMqSpec {
                username: None,
                password: None,
                ..config.clone()
            },
            &["username", "password"][..],
        ),
        (
            RabbitMqSpec {
                username: None,
                ..config.clone()
            },
            &["username"][..],
        ),
        (
            RabbitMqSpec {
                password: None,
                ..config.clone()
            },
            &["password"][..],
        ),
        (
            RabbitMqSpec {
                tls: TlsMode::Plain,
                ..config
            },
            &["tls_mode"][..],
        ),
    ];
    for (spec, fields) in invalid {
        let probe_errors = rabbitmq::validate(&spec).unwrap_err();
        monitor.kind = Kind::RabbitMq(spec);
        let monitor_errors = validate(&monitor).unwrap_err();
        for field in fields {
            assert!(probe_errors.iter().any(|error| error.field == *field));
            assert!(monitor_errors.iter().any(|error| error.field == *field));
        }
    }
}
