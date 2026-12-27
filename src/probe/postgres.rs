use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, PostgresSpec, Scalar, SqlDialect};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-postgres")
}

pub fn validate(spec: &PostgresSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut check = |valid: bool, field: &'static str| {
        if !valid {
            errors.push(FieldError::invalid(field));
        }
    };
    check(spec.password.is_none() || spec.tls.is_verified(), "tls_mode");
    if let Some(read) = &spec.read {
        let dialect = SqlDialect::Postgres;
        check(
            read.relation.len() <= 127 && dialect.quote_relation(&read.relation).is_ok(),
            "relation",
        );
        check(dialect.quote_identifier(&read.column).is_ok(), "column");
        if let Some(filter) = &read.where_equal {
            check(dialect.quote_identifier(&filter.column).is_ok(), "where_column");
            check(
                !matches!(&filter.value, Scalar::Text(text) if text.len() > 4096 || text.contains('\0')),
                "where_value",
            );
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(not(feature = "probe-postgres"))]
pub async fn check(_spec: &PostgresSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-postgres")]
pub async fn check(spec: &PostgresSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    use super::{Deadline, Verdict};
    use tracing::instrument::WithSubscriber;

    let deadline = Deadline::new(timeout);
    // The binary has no log-to-tracing bridge. Disable tracing for the entire dialogue,
    // including the driver task, since other dependency features may enable TLS diagnostics.
    match enabled::probe(spec, deadline, ctx)
        .with_subscriber(tracing::Dispatch::none())
        .await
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

#[cfg(feature = "probe-postgres")]
mod enabled {
    use super::{validate, Failure, PostgresSpec, Scalar, SqlDialect};
    use crate::crypto::Secret;
    use crate::monitor::SqlStatement;
    use crate::probe::{tls, Deadline, ProbeCtx, TlsInfo};
    use std::{error::Error as _, fmt, io, time::Duration};
    use tokio::io::{AsyncReadExt, Join, Take};
    use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
    use tokio::net::TcpStream;
    use tokio::task::JoinHandle;
    use tokio_postgres::config::SslMode;
    use tokio_postgres::error::SqlState;
    use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
    use tokio_postgres::types::{private::BytesMut, to_sql_checked, Format, IsNull, ToSql, Type};
    use tokio_postgres::{Client, Config, NoTls, Transaction};
    use tokio_postgres_rustls::MakeRustlsConnect;
    use tracing::instrument::WithSubscriber;

    const MAX_REPLY_BYTES: u64 = 1024 * 1024;
    type BoundedSocket = Join<Take<OwnedReadHalf>, OwnedWriteHalf>;

    pub(super) async fn probe(
        spec: &PostgresSpec,
        deadline: Deadline,
        ctx: &ProbeCtx,
    ) -> Result<(u32, Option<TlsInfo>), Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let read = spec
            .read
            .as_ref()
            .map(|read| read.statement(SqlDialect::Postgres))
            .transpose()
            .map_err(|_| Failure::InvalidConfiguration)?;
        let host = spec
            .host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(&spec.host);
        let verified = spec.tls.is_verified();
        let tls = if verified {
            let (tls_config, leaf) = tls::recording_client_config(spec.tls.ca_pem())?;
            let connector = <MakeRustlsConnect as MakeTlsConnect<BoundedSocket>>::make_tls_connect(
                &mut MakeRustlsConnect::new(tls_config),
                host,
            )
            .map_err(|_| Failure::Tls)?;
            Some((connector, leaf))
        } else {
            None
        };
        let addresses = ctx.resolve(deadline, host, spec.port).await?;
        let mut config = Config::new();
        config
            .host(host)
            .port(spec.port)
            .dbname(&spec.database)
            .user(spec.username.as_ref().map_or("monitor", Secret::expose))
            .application_name("status-page")
            .connect_timeout(deadline.remaining())
            .ssl_mode(if verified { SslMode::Require } else { SslMode::Disable });
        if let Some(password) = &spec.password {
            config.password(password.expose());
        }

        // Own the dial so the driver never does a second lookup or opens a socket
        // outside the probe's deadline. Cap bytes before they reach the wire decoder.
        let socket = deadline
            .run(TcpStream::connect(addresses.as_slice()))
            .await?
            .map_err(|error| Failure::from_io(&error))?;
        socket.set_nodelay(true).map_err(|error| Failure::from_io(&error))?;
        let (reader, writer) = socket.into_split();
        let socket = tokio::io::join(reader.take(MAX_REPLY_BYTES), writer);

        if let Some((connector, leaf)) = tls {
            let ping_ms = session(config, socket, connector, Failure::Tls, read.as_ref(), deadline).await?;
            Ok((ping_ms, leaf.info()))
        } else {
            let ping_ms = session(config, socket, NoTls, Failure::UnexpectedReply, read.as_ref(), deadline).await?;
            Ok((ping_ms, None))
        }
    }

    async fn session<T: TlsConnect<BoundedSocket>>(
        config: Config,
        socket: BoundedSocket,
        tls: T,
        startup_failure: Failure,
        read: Option<&SqlStatement<'_>>,
        deadline: Deadline,
    ) -> Result<u32, Failure>
    where
        T::Stream: Send + 'static,
    {
        let (mut client, connection) = deadline
            .run(config.connect_raw(socket, tls))
            .await?
            .map_err(|error| classify(error, startup_failure))?;
        drop(config);

        let cleanup = cleanup_margin(deadline);
        let rollback = deadline.reserve_cleanup(cleanup / 4)?;
        let work = rollback.reserve_cleanup(cleanup)?;
        let mut driver = DriverTask(tokio::spawn(
            async move {
                let _ = connection.await;
            }
            .with_subscriber(tracing::Dispatch::none()),
        ));
        let outcome = read_transaction(&mut client, read, work, rollback).await;
        drop(client);
        driver.0.abort();
        let _ = (&mut driver.0).await;
        if deadline.remaining().is_zero() {
            return Err(Failure::Timeout);
        }
        outcome
    }

    fn cleanup_margin(deadline: Deadline) -> Duration {
        (deadline.remaining() / 4).min(Duration::from_millis(100))
    }

    struct DriverTask(JoinHandle<()>);

    impl Drop for DriverTask {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn read_transaction(
        client: &mut Client,
        read: Option<&SqlStatement<'_>>,
        work: Deadline,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        let transaction = work
            .run(client.build_transaction().read_only(true).start())
            .await?
            .map_err(|error| classify(error, Failure::UnexpectedReply))?;
        let outcome = work.run(query(&transaction, read, work)).await?;
        // A server-side timeout leaves the transaction aborted and ready for rollback.
        // On client timeout the driver is closed by the caller instead.
        let _ = deadline.run(transaction.rollback()).await?;
        outcome
    }

    async fn query(
        transaction: &Transaction<'_>,
        read: Option<&SqlStatement<'_>>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        // Leave time for the server to return its cancellation before closing the socket.
        // Zero would disable PostgreSQL's timeout. The setting is an int32 in milliseconds.
        let millis = deadline
            .remaining()
            .saturating_sub(cleanup_margin(deadline))
            .as_millis()
            .min(i32::MAX as u128);
        if millis == 0 {
            return Err(Failure::Timeout);
        }
        let timeout = format!("{millis}ms");
        transaction
            .execute_typed(
                "SELECT pg_catalog.set_config('statement_timeout', $1, true)",
                &[(&timeout, Type::TEXT)],
            )
            .await
            .map_err(|error| classify(error, Failure::UnexpectedReply))?;

        let statement = read.map_or("SELECT 1", |read| read.sql.as_str());
        let value = read.and_then(|read| read.parameter).map(TextParameter);
        let params = value
            .as_ref()
            .map(|value| (value as &(dyn ToSql + Sync), Type::UNKNOWN));
        let row = transaction
            .query_typed_opt(statement, params.as_slice())
            .await
            .map_err(|error| classify(error, Failure::UnexpectedReply))?;
        if row.is_some() {
            Ok(deadline.elapsed_ms())
        } else {
            Err(read.map_or(Failure::UnexpectedReply, |_| Failure::ConditionMismatch))
        }
    }

    fn classify(error: tokio_postgres::Error, fallback: Failure) -> Failure {
        match error.code() {
            Some(&SqlState::INVALID_PASSWORD | &SqlState::INVALID_AUTHORIZATION_SPECIFICATION) => {
                Failure::AuthenticationFailed
            }
            Some(&SqlState::QUERY_CANCELED) => Failure::Timeout,
            Some(_) => Failure::UnexpectedReply,
            None if error
                .source()
                .and_then(|source| source.downcast_ref::<io::Error>())
                .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut) =>
            {
                Failure::Timeout
            }
            None => fallback,
        }
    }

    // PostgreSQL infers the type from the filter column. The extended protocol
    // passes the scalar as a text parameter (or SQL NULL) to that type's input routine.
    struct TextParameter<'a>(&'a Scalar);

    impl fmt::Debug for TextParameter<'_> {
        fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("[redacted]")
        }
    }

    impl ToSql for TextParameter<'_> {
        fn to_sql(&self, _: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
            match self.0 {
                Scalar::Null => return Ok(IsNull::Yes),
                Scalar::Boolean(value) => out.extend_from_slice(if *value { b"true" } else { b"false" }),
                Scalar::Number(value) => out.extend_from_slice(value.to_string().as_bytes()),
                Scalar::Text(value) => out.extend_from_slice(value.as_bytes()),
            }
            Ok(IsNull::No)
        }

        fn accepts(_: &Type) -> bool {
            true
        }

        fn encode_format(&self, _: &Type) -> Format {
            Format::Text
        }

        to_sql_checked!();
    }
}
