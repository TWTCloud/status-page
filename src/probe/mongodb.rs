//! One-shot MongoDB checks over verified TLS.

use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, MongodbSpec, Scalar};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(all(feature = "probe-mongodb", unix))
}

pub fn validate(spec: &MongodbSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    for (field, name) in [("database", &spec.database), ("auth_database", &spec.auth_database)] {
        if name.is_empty() || name.len() >= 64 || name.contains(['\0', '/', '\\', '.', ' ', '"', '$']) {
            errors.push(FieldError::invalid(field));
        }
    }
    if let Some(read) = &spec.read {
        let collection = &read.collection;
        if collection.is_empty()
            || spec.database.len().saturating_add(1).saturating_add(collection.len()) > 255
            || collection.contains(['\0', '$'])
            || collection.starts_with("system.")
            || collection.contains(".system.")
        {
            errors.push(FieldError::invalid("collection"));
        }
        let field = &read.where_equal.field;
        if field.len() > 255 || field.contains(['\0', '$']) || field.split('.').any(str::is_empty) {
            errors.push(FieldError::invalid("where_field"));
        }
        if matches!(&read.where_equal.value, Scalar::Text(text) if text.len() > 4096) {
            errors.push(FieldError::invalid("where_value"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(not(all(feature = "probe-mongodb", unix)))]
pub async fn check(_spec: &MongodbSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(all(feature = "probe-mongodb", unix))]
pub async fn check(spec: &MongodbSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let deadline = super::Deadline::new(timeout);
    match enabled::probe(spec, deadline, ctx.guard()).await {
        Ok((ping_ms, tls)) => ProbeResult {
            verdict: super::Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls,
        },
        Err(failure) => failure.result(),
    }
}

#[cfg(all(feature = "probe-mongodb", unix))]
mod enabled {
    use super::{validate, Failure, MongodbSpec, Scalar};
    use crate::probe::{allowed, tls, Deadline, TlsInfo};
    use crate::target_policy::Guard;
    use mongodb::{
        bson::{doc, Bson, Document},
        error::{Error, ErrorKind},
        event::{sdam::SdamEvent, EventHandler},
        options::{AuthMechanism, ClientOptions, Credential, ServerAddress, ServerMonitoringMode},
        Client,
    };
    use rustls::pki_types::{CertificateDer, ServerName};
    use std::{
        fs::Permissions,
        net::SocketAddr,
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::{
        io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        net::{TcpStream, UnixListener, UnixStream},
        runtime::Builder,
        sync::{mpsc, oneshot},
        task::JoinSet,
    };
    use tokio_rustls::TlsConnector;

    pub(super) async fn probe(
        spec: &MongodbSpec,
        deadline: Deadline,
        guard: Option<Arc<Guard>>,
    ) -> Result<(u32, Option<TlsInfo>), Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let (Some(username), Some(password)) = (&spec.username, &spec.password) else {
            return Err(Failure::InvalidConfiguration);
        };
        if !spec.tls.is_verified() || spec.port == 0 || username.expose().is_empty() || password.expose().is_empty() {
            return Err(Failure::InvalidConfiguration);
        }

        let budget = deadline.remaining();
        let cutoff = deadline.reserve_cleanup((budget / 10).min(Duration::from_millis(200)))?;
        let shutdown = deadline.reserve_cleanup((budget / 50).min(Duration::from_millis(25)))?;
        let (cancel, mut cancelled) = oneshot::channel::<()>();
        let spec = spec.clone();
        let worker = tokio::task::spawn_blocking(move || {
            if cutoff.remaining().is_zero() || !matches!(cancelled.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            {
                return Err(Failure::Timeout);
            }
            // The driver can leave pooled I/O in an inconsistent state when
            // cancelled. Its workers and their transport are owned by this
            // runtime. Drop it before returning the result to the probe.
            let runtime = Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Failure::ConnectionFailed)?;
            tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
                let result = runtime.block_on(attempt(spec, guard, cutoff, shutdown, cancelled));
                drop(runtime);
                result
            })
        });
        // Dropping the outer future wakes the isolated runtime, including
        // while it is resolving the target or waiting for the server.
        let result = deadline.run(worker).await;
        drop(cancel);
        result?.map_err(|_| Failure::UnexpectedReply)?
    }

    async fn attempt(
        spec: MongodbSpec,
        guard: Option<Arc<Guard>>,
        cutoff: Deadline,
        shutdown: Deadline,
        mut cancelled: oneshot::Receiver<()>,
    ) -> Result<(u32, Option<TlsInfo>), Failure> {
        let host = spec.host.trim_start_matches('[').trim_end_matches(']');
        let name = ServerName::try_from(host.to_owned()).map_err(|_| Failure::InvalidConfiguration)?;
        let mut config = tls::verified_client_config(spec.tls.ca_pem())?;
        config.resumption = rustls::client::Resumption::disabled();
        let addresses = tokio::select! {
            biased;
            _ = &mut cancelled => return Err(Failure::Timeout),
            result = cutoff.resolve(host, spec.port) => result?,
        };
        let addresses = allowed(guard.as_deref(), addresses)?;

        // MongoDB 3.10.2 accepts a Unix socket but exposes neither an owned
        // stream hook nor its verified peer leaf. Relay its wire protocol
        // through a socket in a private directory. All target I/O goes
        // directly through this attempt's hostname-verified TLS streams.
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|_| Failure::ConnectionFailed)?;
        let path = directory.path().join("mongo.sock");
        let listener = UnixListener::bind(&path).map_err(|_| Failure::ConnectionFailed)?;
        let (report, mut driver_failure) = mpsc::channel(1);
        let transport = Arc::new(Transport {
            addresses,
            name,
            connector: TlsConnector::from(Arc::new(config)),
            leaf: Mutex::default(),
            cutoff,
            report: report.clone(),
        });
        let options = ClientOptions::builder()
            .hosts(vec![ServerAddress::Unix { path }])
            .direct_connection(true)
            .credential(
                Credential::builder()
                    .username(spec.username.as_ref().map(|secret| secret.expose().to_owned()))
                    .password(spec.password.as_ref().map(|secret| secret.expose().to_owned()))
                    .source(spec.auth_database)
                    .mechanism(AuthMechanism::ScramSha256)
                    .build(),
            )
            .max_pool_size(1)
            .max_connecting(1)
            .server_selection_timeout(cutoff.remaining())
            .connect_timeout(cutoff.remaining())
            .server_monitoring_mode(ServerMonitoringMode::Poll)
            .retry_reads(false)
            .retry_writes(false)
            .sdam_event_handler(EventHandler::callback(move |event| {
                // Server selection otherwise flattens malformed hello
                // responses into a diagnostic string. Keep only the class.
                if let SdamEvent::ServerHeartbeatFailed(event) = event {
                    let failure = classify(&event.failure);
                    if failure == Failure::UnexpectedReply {
                        let _ = report.try_send(failure);
                    }
                }
            }))
            .build();

        if cutoff.remaining().is_zero() {
            return Err(Failure::Timeout);
        }
        let client = Client::with_options(options).map_err(|error| classify(&error))?;
        let mut relay = tokio::spawn(transport.clone().relay(listener));
        let database = client.database(&spec.database);
        let mut operation = tokio::spawn(async move {
            database
                .run_command(doc! { "ping": 1 })
                .await
                .map_err(|error| classify(&error))?;
            if let Some(read) = spec.read {
                let value = scalar_bson(read.where_equal.value)?;
                let filter = Document::from_iter([(read.where_equal.field, value)]);
                let millis = u64::try_from(cutoff.remaining().as_millis()).unwrap_or(u64::MAX);
                if millis == 0 {
                    return Err(Failure::Timeout);
                }
                let row = database
                    .collection::<Document>(&read.collection)
                    .find_one(filter)
                    .projection(doc! { "_id": 1 })
                    .max_time(Duration::from_millis(millis))
                    .await
                    .map_err(|error| classify(&error))?;
                if row.is_none() {
                    return Err(Failure::ConditionMismatch);
                }
            }
            Ok(cutoff.elapsed_ms())
        });

        let result = tokio::select! {
            biased;
            _ = &mut cancelled => Err(Failure::Timeout),
            failure = &mut relay => Err(failure.unwrap_or(Failure::UnexpectedReply)),
            Some(failure) = driver_failure.recv() => Err(failure),
            result = cutoff.run(&mut operation) => result
                .and_then(|joined| joined.unwrap_or(Err(Failure::UnexpectedReply))),
        };
        if !operation.is_finished() {
            operation.abort();
            let _ = shutdown.run(operation).await;
        }
        // Capture the active session's leaf before shutdown can open another
        // connection to end sessions. Ambiguous leaves are omitted.
        let result = result.map(|elapsed| (elapsed, transport.leaf.lock().ok().and_then(|leaf| leaf.info())));
        let _ = shutdown
            .run(async { client.clone().shutdown().immediate(true).await })
            .await;
        result
    }

    fn scalar_bson(value: Scalar) -> Result<Bson, Failure> {
        Ok(match value {
            Scalar::Null => Bson::Null,
            Scalar::Boolean(value) => Bson::Boolean(value),
            Scalar::Text(value) => Bson::String(value),
            Scalar::Number(value) if value.is_i64() => {
                Bson::Int64(value.as_i64().ok_or(Failure::InvalidConfiguration)?)
            }
            // Preserve u64 values outside the signed BSON integer range.
            Scalar::Number(value) if value.is_u64() => {
                Bson::Decimal128(value.to_string().parse().map_err(|_| Failure::InvalidConfiguration)?)
            }
            Scalar::Number(value) => Bson::Double(value.as_f64().ok_or(Failure::InvalidConfiguration)?),
        })
    }

    fn classify(error: &Error) -> Failure {
        match error.kind.as_ref() {
            ErrorKind::Authentication { .. } => Failure::AuthenticationFailed,
            ErrorKind::Command(error) if error.code == 18 => Failure::AuthenticationFailed,
            ErrorKind::Command(error) if error.code == 50 => Failure::Timeout,
            ErrorKind::ServerSelection { .. } => Failure::Timeout,
            ErrorKind::InvalidTlsConfig { .. } => Failure::Tls,
            ErrorKind::InvalidArgument { .. } => Failure::InvalidConfiguration,
            ErrorKind::Io(error) if error.kind() != std::io::ErrorKind::InvalidData => Failure::from_io(error),
            _ => Failure::UnexpectedReply,
        }
    }

    struct Transport {
        addresses: Vec<SocketAddr>,
        name: ServerName<'static>,
        connector: TlsConnector,
        leaf: Mutex<PeerLeaf>,
        cutoff: Deadline,
        report: mpsc::Sender<Failure>,
    }

    impl Transport {
        async fn relay(self: Arc<Self>, listener: UnixListener) -> Failure {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    result = connections.join_next(), if !connections.is_empty() => {
                        if let Some(Err(_)) = result {
                            return Failure::UnexpectedReply;
                        }
                    }
                    stream = listener.accept() => match stream {
                        Ok((socket, _)) => { connections.spawn(self.clone().forward(socket)); }
                        Err(_) => return Failure::ConnectionFailed,
                    }
                }
            }
        }

        async fn forward(self: Arc<Self>, mut local: UnixStream) {
            let failure = match self.open_target().await {
                Ok(target) => {
                    let (mut from_driver, to_driver) = local.split();
                    let (from_target, mut to_target) = io::split(target);
                    tokio::select! {
                        result = forward_replies(from_target, to_driver) => result.err(),
                        _ = io::copy(&mut from_driver, &mut to_target) => None,
                    }
                }
                Err(failure) => Some(failure),
            };
            if let Some(failure) = failure {
                let _ = self.report.try_send(failure);
                // Keep the driver side parked until shutdown. Immediate
                // Unix connect errors can spin its polling monitor while
                // the driver's topology worker is trying to shut down.
                std::future::pending::<()>().await;
            }
        }

        async fn open_target(&self) -> Result<tokio_rustls::client::TlsStream<TcpStream>, Failure> {
            let socket = self
                .cutoff
                .run(TcpStream::connect(self.addresses.as_slice()))
                .await?
                .map_err(|error| Failure::from_io(&error))?;
            socket.set_nodelay(true).map_err(|error| Failure::from_io(&error))?;
            let target = self
                .cutoff
                .run(self.connector.connect(self.name.clone(), socket))
                .await?
                .map_err(|_| Failure::Tls)?;
            let leaf = target
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                .ok_or(Failure::Tls)?;
            self.leaf.lock().map_err(|_| Failure::UnexpectedReply)?.observe(leaf);
            Ok(target)
        }
    }

    async fn forward_replies(
        mut target: impl AsyncRead + Unpin,
        mut driver: impl AsyncWrite + Unpin,
    ) -> Result<(), Failure> {
        const HEADER_BYTES: i32 = 16;
        // The driver can replace its initial limit with a value from hello.
        // Enforce the standard wire limit before forwarding any frame.
        const MAX_MESSAGE_BYTES: i32 = 48_000_000;
        loop {
            let mut prefix = [0; 4];
            match target.read(&mut prefix[..1]).await {
                Ok(0) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(error) => return Err(Failure::from_io(&error)),
                Ok(_) => (),
            }
            target
                .read_exact(&mut prefix[1..])
                .await
                .map_err(|_| Failure::UnexpectedReply)?;
            let length = i32::from_le_bytes(prefix);
            if !(HEADER_BYTES..=MAX_MESSAGE_BYTES).contains(&length) {
                return Err(Failure::UnexpectedReply);
            }
            let remaining = (length - 4) as u64;
            // A closed local stream means the driver is done with this connection.
            if driver.write_all(&prefix).await.is_err() {
                return Ok(());
            }
            match io::copy(&mut (&mut target).take(remaining), &mut driver).await {
                Ok(copied) if copied == remaining => (),
                Ok(_) => return Err(Failure::UnexpectedReply),
                Err(_) => return Ok(()),
            }
        }
    }

    #[derive(Default)]
    enum PeerLeaf {
        #[default]
        Unseen,
        Verified(CertificateDer<'static>),
        Ambiguous,
    }

    impl PeerLeaf {
        fn observe(&mut self, certificate: &CertificateDer<'static>) {
            match self {
                Self::Unseen => *self = Self::Verified(certificate.clone()),
                Self::Verified(leaf) if leaf != certificate => *self = Self::Ambiguous,
                _ => (),
            }
        }

        fn info(&self) -> Option<TlsInfo> {
            match self {
                Self::Verified(leaf) => tls::info_from_der(leaf.as_ref()),
                _ => None,
            }
        }
    }
}
