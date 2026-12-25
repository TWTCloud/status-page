//! One-shot SQL Server checks over a caller-owned, verified TDS connection.

use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, SqlDialect, SqlServerSpec, SqlStatement};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-sqlserver")
}

pub fn validate(spec: &SqlServerSpec) -> Result<(), Vec<FieldError>> {
    statement(spec).map(|_| ()).map_err(|error| vec![error])
}

fn statement(spec: &SqlServerSpec) -> Result<Option<SqlStatement<'_>>, FieldError> {
    // LOGIN7 limits these fields to 128 UTF-16 code units.
    for (field, value) in [
        ("database", Some(spec.database.as_str())),
        ("username", spec.username.as_ref().map(crate::crypto::Secret::expose)),
        ("password", spec.password.as_ref().map(crate::crypto::Secret::expose)),
    ] {
        if !value.is_some_and(|value| {
            !value.is_empty() && value.encode_utf16().take(129).count() <= 128 && !value.contains('\0')
        }) {
            return Err(FieldError::invalid(field));
        }
    }
    if !spec.tls.is_verified() {
        return Err(FieldError::invalid("tls_mode"));
    }
    spec.read
        .as_ref()
        .map(|read| read.statement(SqlDialect::SqlServer))
        .transpose()
}

#[cfg(not(feature = "probe-sqlserver"))]
pub async fn check(_spec: &SqlServerSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-sqlserver")]
pub async fn check(spec: &SqlServerSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    use tracing::instrument::WithSubscriber;

    let deadline = super::Deadline::new(timeout);
    // Tiberius traces diagnostics from the server at multiple log levels.
    match enabled::probe(spec, deadline, ctx)
        .with_subscriber(tracing::Dispatch::none())
        .await
    {
        Ok(ping_ms) => ProbeResult {
            verdict: super::Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            // Tiberius 0.13 does not expose the verified leaf for this session.
            tls: None,
        },
        Err(failure) => failure.result(),
    }
}

#[cfg(feature = "probe-sqlserver")]
mod enabled {
    use super::{statement, Failure, SqlServerSpec};
    use crate::monitor::Scalar;
    use crate::probe::{Deadline, ProbeCtx};
    use futures_util::TryStreamExt;
    use std::{future::Future, io, task::Poll};
    use tiberius::{error::Error, numeric::Numeric, AuthMethod, Client, Config, EncryptionLevel, Query, QueryItem};
    use tokio::{io::AsyncReadExt, net::TcpStream};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    const MAX_REPLY_BYTES: u64 = 1024 * 1024;

    pub(super) async fn probe(spec: &SqlServerSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<u32, Failure> {
        let read = statement(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let (Some(username), Some(password)) = (&spec.username, &spec.password) else {
            return Err(Failure::InvalidConfiguration);
        };
        let host = spec.host.trim_start_matches('[').trim_end_matches(']');
        let mut config = Config::new();
        config.host(host);
        config.port(spec.port);
        config.database(&spec.database);
        config.authentication(AuthMethod::sql_server(username.expose(), password.expose()));
        config.encryption(EncryptionLevel::Required);
        config.trust_webpki_roots();
        if let Some(ca) = spec.tls.ca_pem() {
            config.trust_cert_ca_bundle(ca.as_bytes());
        }
        // The probe owns the end-to-end timer, including the driver's response reads.
        config.command_timeout(None);

        let addresses = ctx.resolve(deadline, host, spec.port).await?;
        let socket = run(deadline, TcpStream::connect(addresses.as_slice()))
            .await?
            .map_err(|error| Failure::from_io(&error))?;
        let (reader, writer) = socket.into_split();
        let socket = tokio::io::join(reader.take(MAX_REPLY_BYTES), writer);
        let mut client = run(deadline, Client::connect(config, socket.compat()))
            .await?
            .map_err(|error| classify(error, true))?;

        let requires_row = read.is_some();
        let query = if let Some(read) = read {
            let mut query = Query::new(read.sql);
            if let Some(value) = read.parameter {
                bind_scalar(&mut query, value)?;
            }
            query
        } else {
            Query::new("SELECT 1")
        };

        let result = async {
            let mut rows = run(deadline, query.query(&mut client))
                .await?
                .map_err(|error| classify(error, false))?;
            let mut first_set = false;
            let mut found = false;
            // The convenience methods gather all result sets. Stop at the next
            // metadata boundary and hold at most one row at a time.
            while let Some(item) = run(deadline, rows.try_next())
                .await?
                .map_err(|error| classify(error, false))?
            {
                match item {
                    QueryItem::Metadata(_) if first_set => break,
                    QueryItem::Metadata(_) => first_set = true,
                    QueryItem::Row(_) if found => return Err(Failure::UnexpectedReply),
                    QueryItem::Row(_) => found = true,
                }
            }
            match (first_set, found) {
                (true, true) => Ok(deadline.elapsed_ms()),
                (true, false) if requires_row => Err(Failure::ConditionMismatch),
                _ => Err(Failure::UnexpectedReply),
            }
        }
        .await;

        // A timeout drops the driver and its socket in this task. Closing a
        // completed operation can only write within the remaining budget.
        if result != Err(Failure::Timeout) {
            let _ = run(deadline, client.close()).await?;
        }
        result
    }

    async fn run<T>(deadline: Deadline, operation: impl Future<Output = T>) -> Result<T, Failure> {
        let mut operation = std::pin::pin!(operation);
        deadline
            .run(std::future::poll_fn(|cx| {
                if deadline.remaining().is_zero() {
                    return Poll::Ready(Err(Failure::Timeout));
                }
                operation.as_mut().poll(cx).map(Ok)
            }))
            .await?
    }

    fn bind_scalar<'a>(query: &mut Query<'a>, value: &'a Scalar) -> Result<(), Failure> {
        match value {
            Scalar::Null => query.bind(None::<&str>),
            Scalar::Boolean(value) => query.bind(*value),
            Scalar::Text(value) => query.bind(value.as_str()),
            Scalar::Number(value) => {
                if let Some(integer) = value.as_i64() {
                    query.bind(integer);
                } else if let Some(integer) = value.as_u64() {
                    query.bind(Numeric::new_with_scale(i128::from(integer), 0));
                } else {
                    query.bind(value.as_f64().ok_or(Failure::InvalidConfiguration)?);
                }
            }
        }
        Ok(())
    }

    fn classify(error: Error, connecting: bool) -> Failure {
        match error {
            Error::Server(ref server) if server.code() == 18456 => Failure::AuthenticationFailed,
            Error::Tls(_) => Failure::Tls,
            // Tiberius 0.13 encodes pre-login encryption refusal as this fixed
            // driver diagnostic instead of a dedicated variant.
            Error::Protocol(reason)
                if connecting && reason == "Server does not allow the requested encryption level." =>
            {
                Failure::Tls
            }
            Error::Io {
                kind: io::ErrorKind::InvalidData,
                ..
            } if connecting => Failure::Tls,
            Error::Io { kind, .. } => Failure::from_io(&io::Error::from(kind)),
            _ => Failure::UnexpectedReply,
        }
    }
}
