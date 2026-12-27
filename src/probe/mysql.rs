//! One-shot MySQL and MariaDB checks over TCP.

use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MysqlSpec, SqlDialect};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-mysql")
}

pub fn validate(spec: &MysqlSpec) -> Result<(), Vec<FieldError>> {
    if let Some(read) = &spec.read {
        read.statement(SqlDialect::Mysql).map_err(|error| vec![error])?;
    }
    Ok(())
}

#[cfg(not(feature = "probe-mysql"))]
pub async fn check(_spec: &MysqlSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-mysql")]
pub async fn check(spec: &MysqlSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let deadline = super::Deadline::new(timeout);
    match enabled::probe(spec, deadline, ctx).await {
        Ok(ping_ms) => ProbeResult {
            verdict: super::Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            // mysql_async 0.37.1 does not expose the verified peer leaf.
            tls: None,
        },
        Err(failure) => failure.result(),
    }
}

#[cfg(feature = "probe-mysql")]
mod enabled {
    use super::{Failure, MysqlSpec, SqlDialect};
    use crate::crypto::Secret;
    use crate::monitor::Scalar;
    use crate::probe::{Deadline, ProbeCtx};
    use mysql_async::{
        prelude::Queryable, Conn, DriverError, Error, IoError, OptsBuilder, Params, Row, SslOpts, Value,
    };
    use std::{future::Future, net::SocketAddr, task::Poll, time::Duration};
    use tokio::{runtime::Builder, sync::oneshot};
    use tracing::instrument::WithSubscriber;

    const MAX_PACKET_BYTES: usize = 1024 * 1024;

    pub(super) async fn probe(spec: &MysqlSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<u32, Failure> {
        // Validate and generate the statement before any network I/O, including DNS.
        let read = spec
            .read
            .as_ref()
            .map(|read| read.statement(SqlDialect::Mysql))
            .transpose()
            .map_err(|_| Failure::InvalidConfiguration)?;
        let verified = spec.tls.is_verified();
        if !verified && (spec.username.is_some() || spec.password.is_some()) {
            return Err(Failure::InvalidConfiguration);
        }
        let ssl = verified.then(|| {
            let certs = spec.tls.ca_pem().map(|pem| pem.as_bytes().to_vec().into());
            SslOpts::default().with_root_certs(certs.into_iter().collect())
        });
        let ips: Vec<_> = ctx
            .resolve(deadline, &spec.host, spec.port)
            .await?
            .iter()
            .map(SocketAddr::ip)
            .collect();
        let opts = OptsBuilder::default()
            .ip_or_hostname(spec.host.trim_start_matches('[').trim_end_matches(']'))
            .resolved_ips(Some(ips))
            .tcp_port(spec.port)
            .db_name(Some(&spec.database))
            .user(spec.username.as_ref().map(Secret::expose))
            .pass(spec.password.as_ref().map(Secret::expose))
            .prefer_socket(false)
            .ssl_opts(ssl)
            // Supplying these options also skips the driver's settings SELECT.
            .max_allowed_packet(Some(MAX_PACKET_BYTES))
            .wait_timeout(Some(0));
        let read = read.map(|statement| (statement.sql, params(statement.parameter)));

        // The driver can spawn a cleanup task from Conn::drop, even during a
        // failed or cancelled Conn::new. Give it a current-thread runtime so
        // such tasks cannot run once the operation returns or is cancelled.
        // Drop the runtime on its blocking thread before reporting completion.
        let (cancel, mut cancelled) = oneshot::channel::<()>();
        let cutoff = deadline.reserve_cleanup((deadline.remaining() / 20).min(Duration::from_millis(10)))?;
        let worker = tokio::task::spawn_blocking(move || {
            if cutoff.remaining().is_zero() || !matches!(cancelled.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            {
                return Err(Failure::Timeout);
            }
            let runtime = Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Failure::ConnectionFailed)?;
            let result = runtime.block_on(
                async move {
                    tokio::select! {
                        biased;
                        _ = &mut cancelled => Err(Failure::Timeout),
                        result = cutoff.run(session(opts, verified, read, cutoff)) => result?,
                    }
                }
                .with_subscriber(tracing::Dispatch::none()),
            );
            drop(runtime);
            result
        });
        // Keep the sender alive while waiting. Dropping the outer future
        // closes it and wakes the isolated runtime, including during connect.
        let result = deadline.run(worker).await;
        drop(cancel);
        result?.map_err(|_| Failure::UnexpectedReply)?
    }

    async fn session(
        opts: OptsBuilder,
        verified: bool,
        read: Option<(String, Params)>,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        let mut conn = run(deadline, Conn::new(opts))
            .await?
            .map_err(|error| classify(&error, verified))?;
        run(deadline, conn.query_drop("START TRANSACTION READ ONLY"))
            .await?
            .map_err(|error| classify(&error, false))?;

        let requires_row = read.is_some();
        let row = if let Some((sql, params)) = read {
            set_read_limit(&mut conn, deadline).await?;
            // The driver always advertises multi-statements and LOCAL INFILE.
            // The options supply no file handler. The SQL has validated
            // identifiers and the scalar is a separate binary parameter.
            run(deadline, conn.exec_first::<Row, _, _>(sql, params)).await?
        } else {
            run(deadline, conn.query_first::<Row, _>("SELECT 1")).await?
        };
        let result = match row {
            Ok(Some(_)) => Ok(deadline.elapsed_ms()),
            Ok(None) if requires_row => Err(Failure::ConditionMismatch),
            Ok(None) => Err(Failure::UnexpectedReply),
            Err(ref error) => Err(classify(error, false)),
        };

        // A cancelled or fatally failed operation can leave the protocol out
        // of sync. The isolated runtime closes that connection on drop.
        if !conn.is_disconnected() {
            run(deadline, conn.query_drop("ROLLBACK"))
                .await?
                .map_err(|error| classify(&error, false))?;
            run(deadline, conn.disconnect())
                .await?
                .map_err(|error| classify(&error, false))?;
        }
        result
    }

    async fn set_read_limit(conn: &mut Conn, deadline: Deadline) -> Result<(), Failure> {
        const UNKNOWN_VARIABLE: u16 = 1193;
        let millis = deadline.remaining().as_millis().clamp(1, u128::from(u32::MAX)) as u32;
        match run(
            deadline,
            conn.exec_drop("SET SESSION max_execution_time = ?", (millis,)),
        )
        .await?
        {
            Err(Error::Server(error)) if error.code == UNKNOWN_VARIABLE => (),
            result => return result.map_err(|error| classify(&error, false)),
        }
        let seconds = deadline.remaining().as_secs_f64().max(0.001);
        match run(
            deadline,
            conn.exec_drop("SET SESSION max_statement_time = ?", (seconds,)),
        )
        .await?
        {
            Err(Error::Server(error)) if error.code == UNKNOWN_VARIABLE => Ok(()),
            result => result.map_err(|error| classify(&error, false)),
        }
    }

    async fn run<T>(deadline: Deadline, operation: impl Future<Output = T>) -> Result<T, Failure> {
        // Check before every driver poll so an I/O-ready task cannot resume
        // after the cutoff even when Tokio has not yet polled its timer.
        let mut operation = std::pin::pin!(operation);
        std::future::poll_fn(|cx| {
            if deadline.remaining().is_zero() {
                return Poll::Ready(Err(Failure::Timeout));
            }
            operation.as_mut().poll(cx).map(Ok)
        })
        .await
    }

    fn params(parameter: Option<&Scalar>) -> Params {
        let Some(parameter) = parameter else {
            return Params::Empty;
        };
        let value = match parameter {
            Scalar::Null => Value::NULL,
            Scalar::Boolean(value) => Value::Int(i64::from(*value)),
            Scalar::Number(value) => {
                if let Some(value) = value.as_i64() {
                    Value::Int(value)
                } else if let Some(value) = value.as_u64() {
                    Value::UInt(value)
                } else {
                    // serde_json::Number without arbitrary precision is finite.
                    Value::Double(value.as_f64().unwrap_or_default())
                }
            }
            Scalar::Text(value) => Value::Bytes(value.as_bytes().to_vec()),
        };
        Params::Positional(vec![value])
    }

    fn classify(error: &Error, verified_connect: bool) -> Failure {
        match error {
            Error::Server(error) if error.code == 1045 => Failure::AuthenticationFailed,
            // MariaDB ER_STATEMENT_TIMEOUT and MySQL ER_QUERY_TIMEOUT.
            Error::Server(error) if matches!(error.code, 1969 | 3024) => Failure::Timeout,
            Error::Io(IoError::Tls(_)) | Error::Driver(DriverError::NoClientSslFlagFromServer) => Failure::Tls,
            Error::Io(IoError::Io(error)) if verified_connect && error.kind() == std::io::ErrorKind::InvalidData => {
                Failure::Tls
            }
            Error::Io(IoError::Io(error)) => Failure::from_io(error),
            _ => Failure::UnexpectedReply,
        }
    }
}
