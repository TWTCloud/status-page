use super::{Failure, ProbeCtx, ProbeResult};
use crate::crypto::Secret;
use crate::monitor::{FieldError, RabbitMqSpec};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-rabbitmq")
}

const MIN_FRAME_SIZE: usize = 4096;
// Client properties with RabbitMQ's explicit authentication refusal extension,
// followed by the PLAIN mechanism name.
const START_OK_PREFIX: &[u8] = b"\0\0\0\x31\x0ccapabilitiesF\0\0\0\x1f\x1cauthentication_failure_closet\x01\x05PLAIN";
const LOCALE: &[u8] = b"\x05en_US";
const START_OK_OVERHEAD: usize = START_OK_PREFIX.len() + 4 /* long string length */ + 2 /* SASL separators */
    + LOCALE.len() + 12 /* method frame */;

pub fn validate(spec: &RabbitMqSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut check = |valid: bool, field: &'static str| {
        if !valid {
            errors.push(FieldError::invalid(field));
        }
    };
    let valid_string = |value: &str, max| !value.is_empty() && value.len() <= max && !value.contains('\0');
    let valid_secret = |value: &Option<Secret>| value.as_ref().is_none_or(|value| valid_string(value.expose(), 4096));
    let username = spec.username.as_ref().map_or("", Secret::expose);
    let password = spec.password.as_ref().map_or("", Secret::expose);

    check(valid_string(&spec.virtual_host, usize::from(u8::MAX)), "virtual_host");
    check(
        valid_secret(&spec.username) && (spec.password.is_none() || spec.username.is_some()),
        "username",
    );
    check(
        valid_secret(&spec.password)
            && (spec.username.is_none() || spec.password.is_some())
            && username.len().saturating_add(password.len()) <= MIN_FRAME_SIZE - START_OK_OVERHEAD,
        "password",
    );
    check(
        spec.username.is_none() && spec.password.is_none() || spec.tls.is_verified(),
        "tls_mode",
    );
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(not(feature = "probe-rabbitmq"))]
pub async fn check(_spec: &RabbitMqSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-rabbitmq")]
pub async fn check(spec: &RabbitMqSpec, timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    use super::{Deadline, Verdict};
    use tracing::instrument::WithSubscriber;

    let deadline = Deadline::new(timeout);
    match deadline
        .run(enabled::probe(spec, deadline))
        .with_subscriber(tracing::Dispatch::none())
        .await
        .flatten()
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

#[cfg(feature = "probe-rabbitmq")]
mod enabled {
    use super::{validate, Failure, RabbitMqSpec, Secret, LOCALE, MIN_FRAME_SIZE, START_OK_PREFIX};
    use crate::probe::{tls, Deadline, TlsInfo};
    use amqprs::ShortStr;
    use rustls::pki_types::ServerName;
    use std::{io, sync::Arc, time::Duration};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
    use tokio::net::TcpStream;
    use tokio::time::{interval_at, Instant, Interval, MissedTickBehavior};
    use tokio_rustls::TlsConnector;
    use zeroize::Zeroizing;

    const MAX_FRAME_SIZE: usize = 16 * 1024;
    const FRAME_HEADER_SIZE: usize = 7;
    const FRAME_OVERHEAD: usize = FRAME_HEADER_SIZE + 1;
    const FRAME_END: u8 = 0xce;
    const METHOD_FRAME: u8 = 1;
    const HEARTBEAT_FRAME: u8 = 8;
    const ACCESS_REFUSED: u16 = 403;
    const NOT_ALLOWED: u16 = 530;

    type Method = [u8; 4];
    const CONNECTION_START: Method = [0, 10, 0, 10];
    const CONNECTION_START_OK: Method = [0, 10, 0, 11];
    const CONNECTION_TUNE: Method = [0, 10, 0, 30];
    const CONNECTION_TUNE_OK: Method = [0, 10, 0, 31];
    const CONNECTION_OPEN: Method = [0, 10, 0, 40];
    const CONNECTION_OPEN_OK: Method = [0, 10, 0, 41];
    const CONNECTION_CLOSE: Method = [0, 10, 0, 50];
    const CONNECTION_CLOSE_OK: Method = [0, 10, 0, 51];
    const CHANNEL_OPEN: Method = [0, 20, 0, 10];
    const CHANNEL_OPEN_OK: Method = [0, 20, 0, 11];
    const CHANNEL_CLOSE: Method = [0, 20, 0, 40];
    const CHANNEL_CLOSE_OK: Method = [0, 20, 0, 41];
    const NORMAL_CLOSE: &[u8] = &[0, 200, 0, 0, 0, 0, 0];

    struct OpenArguments<'a> {
        virtual_host: ShortStr,
        username: &'a str,
        password: &'a str,
    }

    pub(super) async fn probe(spec: &RabbitMqSpec, deadline: Deadline) -> Result<(u32, Option<TlsInfo>), Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let host = spec
            .host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(&spec.host);
        let args = OpenArguments {
            virtual_host: ShortStr::try_from(spec.virtual_host.as_str()).map_err(|_| Failure::InvalidConfiguration)?,
            username: spec.username.as_ref().map_or("", Secret::expose),
            password: spec.password.as_ref().map_or("", Secret::expose),
        };
        let addresses = deadline.resolve(host, spec.port).await?;
        let socket = TcpStream::connect(addresses.as_slice())
            .await
            .map_err(|error| Failure::from_io(&error))?;
        socket.set_nodelay(true).map_err(|error| Failure::from_io(&error))?;

        // amqprs 2.1.5 owns its dial, flattens connection.close into text
        // during startup, and assumes types in peer-supplied server properties.
        // Own this small exchange so reply codes stay typed and cancelling the
        // session drops both halves of the socket without any spawned workers.
        if spec.tls.is_verified() {
            let name = ServerName::try_from(host.to_owned()).map_err(|_| Failure::Tls)?;
            let (config, leaf) = tls::recording_client_config(spec.tls.ca_pem())?;
            let socket = TlsConnector::from(Arc::new(config))
                .connect(name, socket)
                .await
                .map_err(|_| Failure::Tls)?;
            let ping_ms = session(socket, args, deadline).await?;
            Ok((ping_ms, leaf.info()))
        } else {
            let ping_ms = session(socket, args, deadline).await?;
            Ok((ping_ms, None))
        }
    }

    async fn session(
        mut socket: impl AsyncRead + AsyncWrite + Unpin,
        args: OpenArguments<'_>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        socket.write_all(b"AMQP\0\0\x09\x01").await.map_err(transport_failure)?;
        socket.flush().await.map_err(transport_failure)?;
        let (reader, writer) = tokio::io::split(socket);
        let mut connection = Connection {
            reader,
            writer,
            frame_max: MAX_FRAME_SIZE,
            heartbeat: None,
        };
        let start = connection.expect(0, CONNECTION_START).await?;
        let mut start = start.strip_prefix(&[0, 9]).ok_or(Failure::UnexpectedReply)?;
        take_longstr(&mut start).ok_or(Failure::UnexpectedReply)?; // Server properties are opaque.
        let mechanisms = take_longstr(&mut start).ok_or(Failure::UnexpectedReply)?;
        let locales = take_longstr(&mut start).ok_or(Failure::UnexpectedReply)?;
        if !start.is_empty() || !offers(locales, b"en_US") {
            return Err(Failure::UnexpectedReply);
        }
        if !offers(mechanisms, b"PLAIN") {
            return Err(Failure::AuthenticationFailed);
        }

        {
            let mut start_ok = Zeroizing::new(Vec::new());
            start_ok.extend_from_slice(START_OK_PREFIX);
            let sasl_len = (2 + args.username.len() + args.password.len()) as u32;
            start_ok.extend_from_slice(&sasl_len.to_be_bytes());
            start_ok.push(0);
            start_ok.extend_from_slice(args.username.as_bytes());
            start_ok.push(0);
            start_ok.extend_from_slice(args.password.as_bytes());
            start_ok.extend_from_slice(LOCALE);
            connection.send(0, CONNECTION_START_OK, &start_ok).await?;
        }

        let tune = connection.expect(0, CONNECTION_TUNE).await?;
        let [_, _, a, b, c, d, heartbeat_hi, heartbeat_lo] = tune.as_slice() else {
            return Err(Failure::UnexpectedReply);
        };
        let offered = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        connection.frame_max = match offered {
            0 => MAX_FRAME_SIZE,
            MIN_FRAME_SIZE.. => offered.min(MAX_FRAME_SIZE),
            _ => return Err(Failure::UnexpectedReply),
        };
        let mut tune_ok = [0, 1, 0, 0, 0, 0, *heartbeat_hi, *heartbeat_lo];
        // Channel 1 is sufficient regardless of the broker's channel-max.
        tune_ok[2..6].copy_from_slice(&(connection.frame_max as u32).to_be_bytes());
        connection.send(0, CONNECTION_TUNE_OK, &tune_ok).await?;
        let heartbeat = u16::from_be_bytes([*heartbeat_hi, *heartbeat_lo]);
        if heartbeat != 0 {
            let period = Duration::from_millis(u64::from(heartbeat) * 500);
            let mut ticker = interval_at(Instant::now() + period, period);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            connection.heartbeat = Some(ticker);
        }

        let vhost = args.virtual_host.as_ref().as_bytes();
        let mut open = Vec::with_capacity(vhost.len() + 3);
        open.push(vhost.len() as u8);
        open.extend_from_slice(vhost);
        open.extend_from_slice(&[0, 0]); // Reserved short string and bits.
        connection.send(0, CONNECTION_OPEN, &open).await?;
        let reply = connection.expect(0, CONNECTION_OPEN_OK).await?;
        let [len, reserved @ ..] = reply.as_slice() else {
            return Err(Failure::UnexpectedReply);
        };
        if usize::from(*len) != reserved.len() {
            return Err(Failure::UnexpectedReply);
        }
        connection.send(1, CHANNEL_OPEN, &[0]).await?;
        let reply = connection.expect(1, CHANNEL_OPEN_OK).await?;
        let mut reply = reply.as_slice();
        take_longstr(&mut reply).ok_or(Failure::UnexpectedReply)?;
        if !reply.is_empty() {
            return Err(Failure::UnexpectedReply);
        }

        let ping_ms = deadline.elapsed_ms();
        for (channel, close, ack) in [
            (1, CHANNEL_CLOSE, CHANNEL_CLOSE_OK),
            (0, CONNECTION_CLOSE, CONNECTION_CLOSE_OK),
        ] {
            connection.send(channel, close, NORMAL_CLOSE).await?;
            if !connection.expect(channel, ack).await?.is_empty() {
                return Err(Failure::UnexpectedReply);
            }
        }
        Ok(ping_ms)
    }

    fn take_longstr<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (len, rest) = input.split_first_chunk::<4>()?;
        let (value, remaining) = rest.split_at_checked(u32::from_be_bytes(*len) as usize)?;
        *input = remaining;
        Some(value)
    }

    fn offers(list: &[u8], value: &[u8]) -> bool {
        list.split(|byte| *byte == b' ').any(|item| item == value)
    }

    struct Connection<S> {
        reader: ReadHalf<S>,
        writer: WriteHalf<S>,
        frame_max: usize,
        heartbeat: Option<Interval>,
    }

    impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
        async fn send(&mut self, channel: u16, method: Method, args: &[u8]) -> Result<(), Failure> {
            let mut header = [METHOD_FRAME, 0, 0, 0, 0, 0, 0];
            header[1..3].copy_from_slice(&channel.to_be_bytes());
            header[3..].copy_from_slice(&((method.len() + args.len()) as u32).to_be_bytes());
            for slice in [header.as_slice(), &method, args, &[FRAME_END]] {
                self.writer.write_all(slice).await.map_err(transport_failure)?;
            }
            self.writer.flush().await.map_err(transport_failure)
        }

        async fn expect(&mut self, channel: u16, method: Method) -> Result<Vec<u8>, Failure> {
            let (reply_channel, payload) = self.receive().await?;
            let (reply, args) = payload.split_first_chunk::<4>().ok_or(Failure::UnexpectedReply)?;
            match *reply {
                CONNECTION_CLOSE if reply_channel == 0 => {
                    let failure = classify_close(args, method)?;
                    let _ = self.send(0, CONNECTION_CLOSE_OK, &[]).await;
                    Err(failure)
                }
                CHANNEL_CLOSE if channel != 0 && reply_channel == channel => {
                    let failure = classify_close(args, method)?;
                    let _ = self.send(channel, CHANNEL_CLOSE_OK, &[]).await;
                    Err(failure)
                }
                _ if reply_channel == channel && *reply == method => Ok(args.to_vec()),
                _ => Err(Failure::UnexpectedReply),
            }
        }

        async fn receive(&mut self) -> Result<(u16, Vec<u8>), Failure> {
            let Some(ticker) = &mut self.heartbeat else {
                return read_method(&mut self.reader, self.frame_max, false).await;
            };
            // Keep the frame read in place across heartbeat ticks. Both I/O
            // directions still share the outer deadline and socket lifetime.
            let mut reply = std::pin::pin!(read_method(&mut self.reader, self.frame_max, true));
            loop {
                tokio::select! {
                    result = &mut reply => return result,
                    _ = ticker.tick() => {
                        self.writer.write_all(&[HEARTBEAT_FRAME, 0, 0, 0, 0, 0, 0, FRAME_END])
                            .await.map_err(transport_failure)?;
                        self.writer.flush().await.map_err(transport_failure)?;
                    }
                }
            }
        }
    }

    async fn read_method(
        reader: &mut (impl AsyncRead + Unpin),
        frame_max: usize,
        heartbeat: bool,
    ) -> Result<(u16, Vec<u8>), Failure> {
        loop {
            let mut header = [0; FRAME_HEADER_SIZE];
            reader.read_exact(&mut header).await.map_err(read_failure)?;
            let [kind, hi, lo, a, b, c, d] = header;
            let channel = u16::from_be_bytes([hi, lo]);
            let size = u32::from_be_bytes([a, b, c, d]) as usize;
            if heartbeat && kind == HEARTBEAT_FRAME && channel == 0 && size == 0 {
                if reader.read_u8().await.map_err(read_failure)? != FRAME_END {
                    return Err(Failure::UnexpectedReply);
                }
                continue;
            }
            if kind != METHOD_FRAME || !(4..=frame_max - FRAME_OVERHEAD).contains(&size) {
                return Err(Failure::UnexpectedReply);
            }
            let mut payload = vec![0; size];
            reader.read_exact(&mut payload).await.map_err(read_failure)?;
            if reader.read_u8().await.map_err(read_failure)? != FRAME_END {
                return Err(Failure::UnexpectedReply);
            }
            return Ok((channel, payload));
        }
    }

    fn classify_close(args: &[u8], expected: Method) -> Result<Failure, Failure> {
        let [hi, lo, len, rest @ ..] = args else {
            return Err(Failure::UnexpectedReply);
        };
        // Ignore the peer's reply text and use only the numeric AMQP code.
        if rest.len() != usize::from(*len) + 4 {
            return Err(Failure::UnexpectedReply);
        }
        Ok(match u16::from_be_bytes([*hi, *lo]) {
            ACCESS_REFUSED => Failure::AuthenticationFailed,
            NOT_ALLOWED if expected == CONNECTION_OPEN_OK => Failure::AuthenticationFailed,
            _ => Failure::UnexpectedReply,
        })
    }

    fn read_failure(error: io::Error) -> Failure {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => Failure::UnexpectedReply,
            _ => transport_failure(error),
        }
    }

    fn transport_failure(error: io::Error) -> Failure {
        if error.get_ref().is_some_and(|source| source.is::<rustls::Error>()) {
            Failure::Tls
        } else {
            Failure::from_io(&error)
        }
    }
}
