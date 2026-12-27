use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MqttSpec};
use std::time::Duration;

const MAX_TOPIC_BYTES: usize = 4096;
const MAX_PAYLOAD_BYTES: usize = 65_536;

pub const fn available() -> bool {
    cfg!(feature = "probe-mqtt")
}

pub fn validate(spec: &MqttSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    if let Some(sub) = &spec.subscription {
        if sub.topic.is_empty() || sub.topic.len() > MAX_TOPIC_BYTES || sub.topic.contains(['+', '#', '\0']) {
            errors.push(FieldError::invalid("topic"));
        }
        if sub.payload.len() > MAX_PAYLOAD_BYTES {
            errors.push(FieldError::invalid("payload"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(not(feature = "probe-mqtt"))]
pub async fn check(_spec: &MqttSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-mqtt")]
pub async fn check(spec: &MqttSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    use super::{Deadline, Verdict};
    use tracing::instrument::WithSubscriber;

    let deadline = Deadline::new(timeout);
    match deadline
        .run(enabled::probe(spec, deadline, ctx).with_subscriber(tracing::Dispatch::none()))
        .await
        .and_then(std::convert::identity)
    {
        Ok((ping_ms, tls)) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls,
        },
        Err(failure) => failure.result(),
    }
}

#[cfg(feature = "probe-mqtt")]
mod enabled {
    use super::{validate, Failure, MqttSpec, MAX_PAYLOAD_BYTES, MAX_TOPIC_BYTES};
    use crate::crypto::Secret;
    use crate::monitor::MqttSubscription;
    use crate::probe::{tls, Deadline, ProbeCtx, TlsInfo};
    use rumqttc::{Connect, ConnectReturnCode, Error, Packet, QoS, Subscribe, SubscribeReasonCode};
    use rustls::pki_types::ServerName;
    use std::sync::Arc;
    use std::time::Duration;
    use std::{io, net::IpAddr};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::{interval_at, Instant, MissedTickBehavior};
    use tokio_rustls::TlsConnector;
    use uuid::Uuid;

    const MAX_CREDENTIAL_BYTES: usize = 4096;
    const MAX_PACKET_BODY: usize = 2 + MAX_TOPIC_BYTES + MAX_PAYLOAD_BYTES;
    const MAX_OUTGOING_PACKET: usize = 2 * MAX_CREDENTIAL_BYTES + 64;
    const MAX_PUBLICATIONS: usize = 16;
    const SUBSCRIBE_ID: u16 = 1;

    pub(super) async fn probe(
        spec: &MqttSpec,
        deadline: Deadline,
        ctx: &ProbeCtx,
    ) -> Result<(u32, Option<TlsInfo>), Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let username = spec.username.as_ref().map(Secret::expose);
        let password = spec.password.as_ref().map(Secret::expose);
        if (!spec.tls.is_verified() && (username.is_some() || password.is_some()))
            || (username.is_none() && password.is_some())
            || username
                .into_iter()
                .chain(password)
                .any(|value| value.is_empty() || value.len() > MAX_CREDENTIAL_BYTES || value.contains('\0'))
        {
            return Err(Failure::InvalidConfiguration);
        }

        let host = match spec.host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => match url::Host::parse(&spec.host).map_err(|_| Failure::InvalidConfiguration)? {
                url::Host::Ipv6(ip) => ip.to_string(),
                host => host.to_string(),
            },
        };
        let tls = if spec.tls.is_verified() {
            let name = ServerName::try_from(host.clone()).map_err(|_| Failure::Tls)?;
            let (config, leaf) = tls::recording_client_config(spec.tls.ca_pem())?;
            Some((name, TlsConnector::from(Arc::new(config)), leaf))
        } else {
            None
        };

        // rumqttc's EventLoop owns name resolution and uses the dial string for
        // TLS identity. Its packet codec lets this probe dial the resolved IPs
        // under Deadline while passing the original name to rustls.
        let addresses = ctx.resolve(deadline, &host, spec.port).await?;
        let socket = TcpStream::connect(addresses.as_slice())
            .await
            .map_err(|error| Failure::from_io(&error))?;
        socket.set_nodelay(true).map_err(|error| Failure::from_io(&error))?;

        // MQTT 3.1.1 requires brokers to accept up to 23 alphanumeric bytes.
        let mut connect = Connect::new(Uuid::new_v4().simple().to_string()[..23].to_owned());
        connect.clean_session = true;
        if let Some(username) = username {
            connect.set_login(username, password.unwrap_or_default());
        }

        if let Some((name, connector, leaf)) = tls {
            let socket = connector.connect(name, socket).await.map_err(|_| Failure::Tls)?;
            let ping_ms = dialogue(socket, connect, spec.subscription.as_ref(), deadline).await?;
            Ok((ping_ms, leaf.info()))
        } else {
            let ping_ms = dialogue(socket, connect, spec.subscription.as_ref(), deadline).await?;
            Ok((ping_ms, None))
        }
    }

    async fn dialogue(
        mut socket: impl AsyncRead + AsyncWrite + Unpin,
        mut connect: Connect,
        subscription: Option<&MqttSubscription>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        connect.keep_alive = deadline.remaining().as_secs().saturating_add(1).min(30) as u16;
        let keep_alive = Duration::from_secs(u64::from(connect.keep_alive));
        write_packet(&mut socket, Packet::Connect(connect)).await?;
        match read_packet(&mut socket).await? {
            Packet::ConnAck(ack) => match ack.code {
                ConnectReturnCode::Success if !ack.session_present => {}
                ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized => {
                    return Err(Failure::AuthenticationFailed);
                }
                _ => return Err(Failure::UnexpectedReply),
            },
            _ => return Err(Failure::UnexpectedReply),
        }

        if let Some(subscription) = subscription {
            let mut subscribe = Subscribe::new(&subscription.topic, QoS::AtMostOnce);
            subscribe.pkid = SUBSCRIBE_ID;
            write_packet(&mut socket, Packet::Subscribe(subscribe)).await?;
            wait_for_match(socket, subscription, keep_alive, deadline).await
        } else {
            Ok(deadline.elapsed_ms())
        }
    }

    async fn wait_for_match(
        socket: impl AsyncRead + AsyncWrite + Unpin,
        subscription: &MqttSubscription,
        keep_alive: Duration,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        let (mut reader, mut writer) = tokio::io::split(socket);
        let mut pings = interval_at(Instant::now() + keep_alive, keep_alive);
        pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut awaiting_pong = false;
        let mut subscribed = false;
        let mut matched = false;
        let mut examined = 0;
        loop {
            let packet = read_packet(&mut reader);
            tokio::pin!(packet);
            // Keep a partial read alive while sending a keep-alive packet.
            let packet = loop {
                tokio::select! {
                    packet = &mut packet => break packet?,
                    _ = pings.tick() => {
                        if awaiting_pong {
                            return Err(Failure::Timeout);
                        }
                        write_packet(&mut writer, Packet::PingReq).await?;
                        awaiting_pong = true;
                    }
                }
            };
            match packet {
                Packet::SubAck(ack) if !subscribed && ack.pkid == SUBSCRIBE_ID => match ack.return_codes.as_slice() {
                    [SubscribeReasonCode::Success(QoS::AtMostOnce)] => subscribed = true,
                    [SubscribeReasonCode::Failure] => return Err(Failure::AuthenticationFailed),
                    _ => return Err(Failure::UnexpectedReply),
                },
                Packet::Publish(publication) => {
                    examined += 1;
                    // Equal bytes to this UTF-8 string imply a valid, exact UTF-8 match.
                    matched |= publication.topic == subscription.topic
                        && publication.payload.as_ref() == subscription.payload.as_bytes();
                }
                Packet::PingResp if awaiting_pong => awaiting_pong = false,
                _ => return Err(Failure::UnexpectedReply),
            }
            // MQTT allows a retained PUBLISH before SUBACK. Both must succeed.
            if subscribed && matched {
                return Ok(deadline.elapsed_ms());
            }
            if examined == MAX_PUBLICATIONS {
                return Err(Failure::ConditionMismatch);
            }
        }
    }

    async fn read_packet(socket: &mut (impl AsyncRead + Unpin)) -> Result<Packet, Failure> {
        let mut bytes = Default::default();
        loop {
            match Packet::read(&mut bytes, MAX_PACKET_BODY) {
                Ok(packet) => return Ok(packet),
                Err(Error::InsufficientBytes(missing)) => {
                    let start = bytes.len();
                    bytes.resize(start + missing, 0);
                    socket.read_exact(&mut bytes[start..]).await.map_err(io_failure)?;
                    // Only decode packet types and flags used by this QoS 0 dialogue.
                    match bytes.as_ref() {
                        [0x20, 2] | [0x20, 2, 0..=1, _] | [0x90, 3, ..] | [0xd0, 0] | [0x30 | 0x31, ..] => {}
                        _ => return Err(Failure::UnexpectedReply),
                    }
                }
                Err(_) => return Err(Failure::UnexpectedReply),
            }
        }
    }

    async fn write_packet(socket: &mut (impl AsyncWrite + Unpin), packet: Packet) -> Result<(), Failure> {
        let mut bytes = Default::default();
        packet
            .write(&mut bytes, MAX_OUTGOING_PACKET)
            .map_err(|_| Failure::InvalidConfiguration)?;
        socket.write_all(&bytes).await.map_err(io_failure)?;
        socket.flush().await.map_err(io_failure)
    }

    fn io_failure(error: io::Error) -> Failure {
        if error.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()) {
            Failure::Tls
        } else {
            Failure::from_io(&error)
        }
    }
}
