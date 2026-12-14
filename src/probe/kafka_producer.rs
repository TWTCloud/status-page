//! Produce a single acknowledged record on an existing Kafka topic.

use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{Endpoint, FieldError, KafkaProducerSpec};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-kafka-producer")
}

fn address(peer: &Endpoint) -> Option<String> {
    use std::net::{IpAddr, SocketAddr};
    use url::Host;

    if peer.port == 0 || peer.host.len() > 254 {
        return None;
    }
    if let Ok(ip) = peer.host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, peer.port).to_string());
    }
    match Host::parse(&peer.host).ok()? {
        Host::Ipv6(ip) => Some(SocketAddr::new(ip.into(), peer.port).to_string()),
        Host::Ipv4(ip) => Some(SocketAddr::new(ip.into(), peer.port).to_string()),
        Host::Domain(host) => {
            rustls::pki_types::DnsName::try_from(host.as_str()).ok()?;
            Some(format!("{host}:{}", peer.port))
        }
    }
}

pub fn validate(spec: &KafkaProducerSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut require = |valid: bool, field| {
        if !valid {
            errors.push(FieldError::invalid(field));
        }
    };
    require(
        (1..=16).contains(&spec.bootstrap.len()) && spec.bootstrap.iter().all(|peer| address(peer).is_some()),
        "bootstrap",
    );
    require(
        (1..=249).contains(&spec.topic.len())
            && !matches!(spec.topic.as_str(), "." | "..")
            && spec
                .topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
        "topic",
    );
    require(i32::try_from(spec.partition).is_ok(), "partition");
    for (field, credential, other_present) in [
        ("username", &spec.username, spec.password.is_some()),
        ("password", &spec.password, spec.username.is_some()),
    ] {
        require(
            credential.as_ref().map_or(!other_present, |value| {
                let text = value.expose();
                (1..=4096).contains(&text.len()) && !text.contains('\0')
            }),
            field,
        );
    }
    require(
        spec.tls.is_verified() || (spec.username.is_none() && spec.password.is_none()),
        "tls_mode",
    );
    require(spec.tls.ca_pem().is_none_or(super::tls::valid_additional_ca), "ca_pem");
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(not(feature = "probe-kafka-producer"))]
pub async fn check(_spec: &KafkaProducerSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-kafka-producer")]
pub async fn check(spec: &KafkaProducerSpec, timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    let deadline = super::Deadline::new(timeout);
    let Ok(executable) = std::env::current_exe() else {
        return Failure::ConnectionFailed.result();
    };
    check_with_executable(spec, deadline, &executable).await
}

#[cfg(feature = "probe-kafka-producer")]
#[doc(hidden)]
pub async fn check_with_executable(
    spec: &KafkaProducerSpec,
    deadline: super::Deadline,
    executable: &std::path::Path,
) -> ProbeResult {
    match enabled::probe(spec, deadline, executable).await {
        Ok(ping_ms) => ProbeResult {
            verdict: super::Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            // krafka 0.33.1 does not expose the verified leaf from its connections.
            tls: None,
        },
        Err(failure) => failure.result(),
    }
}

#[cfg(feature = "probe-kafka-producer")]
#[doc(hidden)]
pub use enabled::{run_worker, WORKER_ARG};

#[cfg(feature = "probe-kafka-producer")]
mod enabled {
    use super::{address, validate, Failure, KafkaProducerSpec};
    use crate::crypto::Secret;
    use crate::monitor::{Endpoint, TlsMode};
    use crate::probe::Deadline;
    use krafka::admin::DescribeTopicsOptions;
    use krafka::auth::{AuthConfig, TlsConfig};
    use krafka::error::ErrorCode;
    use krafka::producer::Acks;
    use krafka::{CloseOptions, Compression, Kafka, KrafkaError, Record};
    use serde::{Deserialize, Serialize, Serializer};
    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::process::{ExitCode, Stdio};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;
    use tokio::time::Instant;
    use zeroize::Zeroizing;

    pub const WORKER_ARG: &str = "--internal-kafka-probe";
    const MAX_INPUT: u64 = 512 * 1024;
    const MAX_RESPONSE: usize = 1024 * 1024;
    const RECORD_VALUE: &[u8] = b"status-page probe";
    // krafka's PEM setter replaces WebPKI roots. Carry the matching Mozilla
    // certificates in PEM form so the configured CA extends the same trust set.
    const PUBLIC_ROOTS: &[u8] = include_bytes!("../../tests/fixtures/phase5/kafka_producer/webpki-roots.pem");

    #[derive(Serialize, Deserialize)]
    struct Request {
        budget: Budget,
        #[serde(serialize_with = "serialize_spec")]
        spec: KafkaProducerSpec,
    }

    fn serialize_spec<S: Serializer>(spec: &KafkaProducerSpec, serializer: S) -> Result<S::Ok, S::Error> {
        // The ordinary spec serializer emits only secret presence markers.
        // Plaintext exists only in this bounded, private pipe to the worker.
        #[derive(Serialize)]
        struct WorkerSpec<'a> {
            bootstrap: &'a [Endpoint],
            topic: &'a str,
            partition: u32,
            tls: &'a TlsMode,
            username: Option<&'a str>,
            password: Option<&'a str>,
        }
        WorkerSpec {
            bootstrap: &spec.bootstrap,
            topic: &spec.topic,
            partition: spec.partition,
            tls: &spec.tls,
            username: spec.username.as_ref().map(Secret::expose),
            password: spec.password.as_ref().map(Secret::expose),
        }
        .serialize(serializer)
    }

    // CLOCK_MONOTONIC is shared by the two processes. Reconstruct the
    // original start and cutoff instants, including time spent spawning.
    #[derive(Serialize, Deserialize)]
    struct Budget {
        sampled_at: Duration,
        elapsed: Duration,
        work: Duration,
        close: Duration,
    }

    fn monotonic() -> Result<Duration, Failure> {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: the initialized timespec is a valid, writable out parameter.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
            return Err(Failure::ConnectionFailed);
        }
        let seconds = u64::try_from(time.tv_sec).map_err(|_| Failure::ConnectionFailed)?;
        let nanos = u32::try_from(time.tv_nsec).map_err(|_| Failure::ConnectionFailed)?;
        Ok(Duration::new(seconds, nanos))
    }

    impl Budget {
        fn deadlines(self) -> Result<(Deadline, Deadline), Failure> {
            let since_sample = monotonic()?.saturating_sub(self.sampled_at);
            let now = Instant::now();
            let start = now
                .checked_sub(self.elapsed.saturating_add(since_sample))
                .ok_or(Failure::InvalidConfiguration)?;
            let end = |remaining: Duration| {
                now.checked_add(remaining.saturating_sub(since_sample))
                    .ok_or(Failure::InvalidConfiguration)
            };
            Ok((
                Deadline {
                    start,
                    end: end(self.work)?,
                },
                Deadline {
                    start,
                    end: end(self.close)?,
                },
            ))
        }
    }

    pub(super) async fn probe(spec: &KafkaProducerSpec, deadline: Deadline, executable: &Path) -> Result<u32, Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let cleanup = (deadline.remaining() / 5).min(Duration::from_millis(150));
        let work = deadline.reserve_cleanup(cleanup)?;
        let reap = deadline.reserve_cleanup(cleanup / 3)?;
        let payload = Zeroizing::new(
            serde_json::to_vec(&Request {
                budget: Budget {
                    sampled_at: monotonic()?,
                    elapsed: deadline.start.elapsed(),
                    work: work.remaining(),
                    close: reap.remaining(),
                },
                spec: spec.clone(),
            })
            .map_err(|_| Failure::InvalidConfiguration)?,
        );

        if reap.remaining().is_zero() {
            return Err(Failure::Timeout);
        }

        // A runtime alone cannot cancel krafka's blocking DNS and SCRAM jobs.
        // Kill and reap this invocation of the same binary at the cutoff,
        // which also closes every broker socket if the producer is still busy.
        let mut worker = Command::new(executable)
            .arg(WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Failure::ConnectionFailed)?;
        let reply = reap
            .run(async {
                let mut input = worker.stdin.take().ok_or(Failure::ConnectionFailed)?;
                let mut output = worker.stdout.take().ok_or(Failure::ConnectionFailed)?;
                input.write_all(&payload).await.map_err(|_| Failure::ConnectionFailed)?;
                drop(input);
                let mut reply = [0; 5];
                output
                    .read_exact(&mut reply)
                    .await
                    .map_err(|_| Failure::UnexpectedReply)?;
                let status = worker.wait().await.map_err(|_| Failure::UnexpectedReply)?;
                if status.success() {
                    Ok(reply)
                } else {
                    Err(Failure::UnexpectedReply)
                }
            })
            .await;
        match reply {
            Ok(Ok(reply)) => decode_result(reply),
            Ok(Err(failure)) | Err(failure) => {
                // wait() can fail or be cancelled while the child is alive.
                worker.kill().await.map_err(|_| Failure::UnexpectedReply)?;
                Err(failure)
            }
        }
    }

    pub fn run_worker() -> ExitCode {
        std::panic::set_hook(Box::new(|_| {}));
        let mut input = Zeroizing::new(Vec::new());
        let reply = io::stdin()
            .lock()
            .take(MAX_INPUT + 1)
            .read_to_end(&mut input)
            .ok()
            .filter(|&size| size as u64 <= MAX_INPUT)
            .and_then(|_| serde_json::from_slice::<Request>(&input).ok());
        drop(input);

        let result = reply.ok_or(Failure::InvalidConfiguration).and_then(|request| {
            let (work, close) = request.budget.deadlines()?;
            validate(&request.spec).map_err(|_| Failure::InvalidConfiguration)?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Failure::ConnectionFailed)?;
            // The worker has no global subscriber. All driver tasks and
            // their sockets belong to this process and this one check.
            let result = runtime.block_on(produce(&request.spec, work, close));
            drop(runtime);
            result
        });
        if io::stdout().lock().write_all(&encode_result(result)).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    fn encode_result(result: Result<u32, Failure>) -> [u8; 5] {
        let mut response = [0; 5];
        match result {
            Ok(elapsed) => response[1..].copy_from_slice(&elapsed.to_be_bytes()),
            Err(failure) => {
                response[0] = (1_u8..)
                    .zip(Failure::ALL)
                    .find_map(|(id, item)| (item == failure).then_some(id))
                    .unwrap_or(u8::MAX);
            }
        }
        response
    }

    fn decode_result(response: [u8; 5]) -> Result<u32, Failure> {
        let [status, a, b, c, d] = response;
        if status == 0 {
            Ok(u32::from_be_bytes([a, b, c, d]))
        } else {
            Err(Failure::ALL
                .get(usize::from(status) - 1)
                .copied()
                .unwrap_or(Failure::UnexpectedReply))
        }
    }

    fn security(spec: &KafkaProducerSpec) -> AuthConfig {
        if !spec.tls.is_verified() {
            return AuthConfig::plaintext();
        }
        let mut tls = TlsConfig::new();
        if let Some(ca) = spec.tls.ca_pem() {
            let mut roots = PUBLIC_ROOTS.to_vec();
            roots.extend_from_slice(ca.as_bytes());
            tls = tls.with_ca_cert_pem(roots);
        }
        match (&spec.username, &spec.password) {
            (Some(user), Some(password)) => {
                AuthConfig::sasl_scram_sha256(user.expose(), password.expose()).with_tls(tls)
            }
            _ => AuthConfig::ssl(tls),
        }
    }

    async fn produce(spec: &KafkaProducerSpec, work: Deadline, close: Deadline) -> Result<u32, Failure> {
        let partition = i32::try_from(spec.partition).map_err(|_| Failure::InvalidConfiguration)?;
        let seed = spec.bootstrap.iter().filter_map(address).collect::<Vec<_>>().join(",");
        let security = security(spec);
        let budget = work.remaining();
        let request_timeout = budget / 3;
        let kafka = work
            .run(
                Kafka::builder(seed)
                    .client_id("status-page-probe")
                    .security(security)
                    .allow_auto_create_topics(false)
                    .max_response_size(MAX_RESPONSE)
                    .connect_timeout(request_timeout)
                    .request_timeout(request_timeout)
                    .connect(),
            )
            .await?
            .map_err(|error| classify(&error))?;

        // Ask for typed topic and partition status before starting the producer.
        // This avoids retrying an absent topic until it is reported as a timeout.
        let mut topics = work
            .run(kafka.admin().describe_topics(
                [&spec.topic],
                DescribeTopicsOptions::default().timeout(work.remaining()),
            ))
            .await?
            .map_err(|error| classify(&error))?;
        let topic = topics
            .remove(&spec.topic)
            .ok_or(Failure::UnexpectedReply)?
            .map_err(|error| classify(&error))?;
        if !topic.partitions.iter().any(|info| info.partition == partition) {
            return Err(Failure::ConditionMismatch);
        }

        let record = Record::new(&spec.topic, RECORD_VALUE).partition(partition);
        let producer = work
            .run(
                kafka
                    .producer()
                    .acks(Acks::All)
                    .idempotent(true)
                    .compression(Compression::None)
                    .metrics_push(false)
                    .linger(Duration::ZERO)
                    .batch_size(record.estimated_size())
                    .buffer_memory(record.estimated_size())
                    .max_request_size(4096)
                    .delivery_timeout(work.remaining().max(request_timeout))
                    .max_block(work.remaining())
                    .build(),
            )
            .await?
            .map_err(|error| classify(&error))?;

        let delivery = match work.run(producer.send(record)).await {
            Ok(Ok(ack)) if ack.is_success() && ack.offset >= 0 && ack.partition == partition => Ok(work.elapsed_ms()),
            Ok(Ok(_)) => Err(Failure::UnexpectedReply),
            Ok(Err(ref error)) => Err(classify(error)),
            Err(failure) => Err(failure),
        };
        let closed = close
            .run(producer.close_with(CloseOptions::new().timeout(close.remaining())))
            .await
            .and_then(|result| result.map_err(|error| classify(&error)));
        delivery.and_then(|ping_ms| closed.map(|()| ping_ms))
    }

    fn classify(error: &KrafkaError) -> Failure {
        match error {
            KrafkaError::Auth { source, .. } => {
                if source
                    .as_ref()
                    .and_then(std::error::Error::source)
                    .and_then(|cause| cause.downcast_ref::<io::Error>())
                    .and_then(io::Error::get_ref)
                    .is_some_and(|cause| cause.is::<rustls::Error>())
                {
                    Failure::Tls
                } else {
                    Failure::AuthenticationFailed
                }
            }
            KrafkaError::Broker { code, .. } => match code {
                ErrorCode::TopicAuthorizationFailed
                | ErrorCode::ClusterAuthorizationFailed
                | ErrorCode::SaslAuthenticationFailed
                | ErrorCode::UnsupportedSaslMechanism => Failure::AuthenticationFailed,
                ErrorCode::UnknownTopicOrPartition | ErrorCode::UnknownTopicId => Failure::ConditionMismatch,
                ErrorCode::RequestTimedOut => Failure::Timeout,
                _ => Failure::UnexpectedReply,
            },
            KrafkaError::UnknownTopic { .. } => Failure::ConditionMismatch,
            KrafkaError::Timeout { .. } | KrafkaError::DeliveryTimeout { .. } => Failure::Timeout,
            KrafkaError::Config { .. } => Failure::InvalidConfiguration,
            KrafkaError::Network(error) => {
                // Bootstrap wraps the last connect failure in a network error.
                let mut source = error.get_ref().map(|error| error as &dyn std::error::Error);
                while let Some(cause) = source {
                    if let Some(reason) = cause.downcast_ref::<KrafkaError>() {
                        return classify(reason);
                    }
                    source = cause.source();
                }
                Failure::from_io(error)
            }
            _ => Failure::UnexpectedReply,
        }
    }
}
