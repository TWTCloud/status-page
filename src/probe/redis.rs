use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, RedisSpec};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-redis")
}

pub fn validate(spec: &RedisSpec) -> Result<(), Vec<FieldError>> {
    if spec.key.as_ref().is_some_and(|key| !valid_key(key)) {
        return Err(vec![FieldError::invalid("key")]);
    }
    Ok(())
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 4096 && !key.contains(char::is_control)
}

#[cfg(not(feature = "probe-redis"))]
pub async fn check(_spec: &RedisSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-redis")]
pub use enabled::check;

#[cfg(feature = "probe-redis")]
mod enabled {
    use super::{valid_key, Duration, Failure, ProbeCtx, ProbeResult, RedisSpec};
    use crate::probe::{tls, Deadline, Verdict};
    use redis::{aio::MultiplexedConnection, cmd, Cmd, ErrorKind, RedisConnectionInfo, RedisError, Value};
    use rustls::pki_types::ServerName;
    use std::{net::IpAddr, sync::Arc};
    use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite};
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;
    use tracing::instrument::WithSubscriber;

    // RESP2 AUTH, SELECT, PING and EXISTS replies are short. Bound even an unterminated frame.
    const MAX_REPLY_BYTES: u64 = 8 * 1024;

    pub async fn check(spec: &RedisSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
        let deadline = Deadline::new(timeout);
        match deadline
            .run(probe(spec, deadline, ctx))
            .with_subscriber(tracing::Dispatch::none())
            .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(failure)) | Err(failure) => failure.result(),
        }
    }

    async fn probe(spec: &RedisSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<ProbeResult, Failure> {
        let verified = spec.tls.is_verified();
        if spec.key.as_ref().is_some_and(|key| !valid_key(key))
            || (spec.password.is_some() && !verified)
            || (spec.username.is_some() && spec.password.is_none())
        {
            return Err(Failure::InvalidConfiguration);
        }

        let mut info = RedisConnectionInfo::default().set_db(i64::from(spec.database));
        if let Some(username) = &spec.username {
            info = info.set_username(username.expose());
        }
        if let Some(password) = &spec.password {
            info = info.set_password(password.expose());
        }

        let host = match spec.host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => match url::Host::parse(&spec.host).map_err(|_| Failure::InvalidConfiguration)? {
                url::Host::Ipv6(ip) => ip.to_string(),
                host => host.to_string(),
            },
        };
        let addresses = ctx.resolve(deadline, &host, spec.port).await?;
        let socket = dial(&addresses, deadline).await?;
        let (ping_ms, tls) = if verified {
            let name = ServerName::try_from(host).map_err(|_| Failure::Tls)?;
            let config = tls::verified_client_config(spec.tls.ca_pem()).map_err(|_| Failure::Tls)?;
            let connector = TlsConnector::from(Arc::new(config));
            let stream = deadline
                .run(connector.connect(name, socket))
                .await?
                .map_err(|error| match error.kind() {
                    std::io::ErrorKind::TimedOut => Failure::Timeout,
                    _ => Failure::Tls,
                })?;
            let leaf = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                .and_then(|cert| tls::info_from_der(cert.as_ref()));
            (dialogue(stream, &info, spec.key.as_deref(), deadline).await?, leaf)
        } else {
            (dialogue(socket, &info, spec.key.as_deref(), deadline).await?, None)
        };
        Ok(ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls,
        })
    }

    async fn dial(addresses: &[std::net::SocketAddr], deadline: Deadline) -> Result<TcpStream, Failure> {
        deadline
            .run(TcpStream::connect(addresses))
            .await?
            .map_err(|error| Failure::from_io(&error))
    }

    async fn dialogue(
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        info: &RedisConnectionInfo,
        key: Option<&str>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        let (reader, writer) = io::split(stream);
        let stream = io::join(reader.take(MAX_REPLY_BYTES), writer);
        // Start in RESP2 on database zero. The automatic handshake can pipeline AUTH/SELECT,
        // retry AUTH without the username, and send CLIENT SETINFO. Drive each command below.
        let settings = RedisConnectionInfo::default().set_skip_set_lib_name();
        let (mut connection, driver) = MultiplexedConnection::new(&settings, stream)
            .await
            .map_err(driver_failure)?;
        let exchange = exchange(&mut connection, info, key, deadline);
        tokio::pin!(exchange);
        // The driver is a future owned here. Returning or dropping the probe drops the socket.
        // A driver that has finished may already have delivered the last response.
        tokio::select! {
            result = &mut exchange => result,
            () = driver => exchange.await,
        }
    }

    async fn exchange(
        connection: &mut MultiplexedConnection,
        info: &RedisConnectionInfo,
        key: Option<&str>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        if let Some(password) = info.password() {
            let mut auth = cmd("AUTH");
            if let Some(username) = info.username() {
                auth.arg(username);
            }
            auth.arg(password);
            if !matches!(command(connection, &auth, deadline).await?, Value::Okay) {
                return Err(Failure::UnexpectedReply);
            }
        }
        if info.db() != 0
            && !matches!(
                command(connection, cmd("SELECT").arg(info.db()), deadline).await?,
                Value::Okay
            )
        {
            return Err(Failure::UnexpectedReply);
        }
        if !matches!(command(connection, &cmd("PING"), deadline).await?, Value::SimpleString(value) if value == "PONG")
        {
            return Err(Failure::UnexpectedReply);
        }
        if let Some(key) = key {
            match command(connection, cmd("EXISTS").arg(key), deadline).await? {
                Value::Int(1) => (),
                Value::Int(0) => return Err(Failure::ConditionMismatch),
                _ => return Err(Failure::UnexpectedReply),
            }
        }
        Ok(deadline.elapsed_ms())
    }

    async fn command(connection: &mut MultiplexedConnection, cmd: &Cmd, deadline: Deadline) -> Result<Value, Failure> {
        connection.set_response_timeout(deadline.remaining());
        match deadline
            .run(connection.send_packed_command(cmd))
            .await?
            .map_err(driver_failure)?
        {
            Value::ServerError(error) => Err(driver_failure(error.into())),
            reply => Ok(reply),
        }
    }

    fn driver_failure(error: RedisError) -> Failure {
        match error.kind() {
            ErrorKind::Io if error.is_timeout() => Failure::Timeout,
            ErrorKind::AuthenticationFailed => Failure::AuthenticationFailed,
            // Redis 1.8 exposes these two protocol codes as extension errors.
            ErrorKind::Extension if matches!(error.code(), Some("WRONGPASS" | "NOAUTH")) => {
                Failure::AuthenticationFailed
            }
            _ => Failure::UnexpectedReply,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::net::Ipv4Addr;
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        #[tokio::test]
        async fn dials_the_next_address_in_the_same_attempt() {
            let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let open = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let addresses = [closed.local_addr().unwrap(), open.local_addr().unwrap()];
            drop(closed);
            let peer = tokio::spawn(async move {
                let (mut stream, _) = open.accept().await.unwrap();
                let mut request = [0; 14];
                stream.read_exact(&mut request).await.unwrap();
                assert_eq!(&request, b"*1\r\n$4\r\nPING\r\n");
                stream.write_all(b"+PONG\r\n").await.unwrap();
            });
            let deadline = Deadline::new(Duration::from_secs(3));
            let stream = dial(&addresses, deadline).await.unwrap();
            let info = RedisConnectionInfo::default();
            assert!(dialogue(stream, &info, None, deadline).await.is_ok());
            peer.await.unwrap();
        }
    }
}
