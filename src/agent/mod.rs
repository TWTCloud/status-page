//! Outbound collector runner. The command adapter supplies only its three
//! inputs and a shutdown signal; the server's settings and store stay closed.
mod client;
pub mod installation;
pub(crate) mod spool;

use async_trait::async_trait;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use client::{Client, ConfigReply};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use spool::Spool;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};
use tokio::time::{sleep, sleep_until, Instant};
use twt_status::clock;
use twt_status::collector_contract::{
    BeatEnvelope, Capabilities, HeartbeatDelivery, Location, LocationKind, ProtocolError, ProtocolOffer,
    ProtocolVersion, LIVE_RESULT_MAX_AGE_S, MAX_CLOCK_SKEW_S, MAX_QUEUE_BYTES, POLL_TIMEOUT, SELF_UPDATE_OPTION,
    TARGET_POLICY_OPTION,
};
use twt_status::collector_update::CollectorUpdate;
use twt_status::crypto::Key;
use twt_status::engine::{AgentQueue, AgentQueueSink, Registry};
use twt_status::error::{Error, Result};
use twt_status::probe::ProbeCtx;
use twt_status::store::OrgScope;
use twt_status::target_policy::Targets;
use zeroize::Zeroizing;

const PROBE_CONCURRENCY: usize = 32;
const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(1);
const CONTACT_INTERVAL: Duration = Duration::from_secs(25);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const REFUSED: Error = Error::Code("agent credential refused");
const QUEUE_UNAVAILABLE: Error = Error::Code("agent spool unavailable");

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Run the agent until shutdown or a definitive failure. A credential
/// refusal returns after stopping all probes. Unacknowledged results stay
/// available to an agent restarted with a valid token for the same collector.
pub async fn run(
    server_url: &str,
    token_file: &Path,
    queue_dir: &Path,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    run_with_config(
        server_url,
        token_file,
        queue_dir,
        shutdown,
        Arc::new(clock::now),
        client_tls()?,
    )
    .await
}

pub(super) fn client_tls() -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Some(path) = twt_status::former_name::var_os("TWT_STATUS_AGENT_CA_FILE") {
        let invalid_ca = Error::Code("cannot load agent CA certificates");
        let certs = CertificateDer::pem_file_iter(path).map_err(|_| invalid_ca.clone())?;
        let mut added = false;
        for certificate in certs {
            roots
                .add(certificate.map_err(|_| invalid_ca.clone())?)
                .map_err(|_| invalid_ca.clone())?;
            added = true;
        }
        if !added {
            return Err(invalid_ca);
        }
    }
    Ok(
        rustls::ClientConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Code("cannot configure agent TLS"))?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

pub(crate) async fn run_with_config(
    server_url: &str,
    token_file: &Path,
    queue_dir: &Path,
    shutdown: impl Future<Output = ()>,
    now: Clock,
    tls: rustls::ClientConfig,
) -> Result<()> {
    // The data directory of a dedicated collector is the one its updates are recorded in.
    let update = CollectorUpdate::detect(queue_dir).await;
    run_updating(server_url, token_file, queue_dir, shutdown, now, tls, update).await
}

/// As `run_with_config`, with what replaces the container when the server asks for it.
pub(crate) async fn run_updating(
    server_url: &str,
    token_file: &Path,
    queue_dir: &Path,
    shutdown: impl Future<Output = ()>,
    now: Clock,
    tls: rustls::ClientConfig,
    update: Option<CollectorUpdate>,
) -> Result<()> {
    let offer = offer(update.as_ref());
    let client = Client::new(server_url, token_file, tls, &offer, now.clone())?.updating(update);
    run_client(client, offer, queue_dir, shutdown, now).await
}

fn offer(update: Option<&CollectorUpdate>) -> ProtocolOffer {
    let mut capabilities = Capabilities::compiled();
    capabilities.options.push(TARGET_POLICY_OPTION.into());
    if update.is_some() {
        capabilities.options.push(SELF_UPDATE_OPTION.into());
    }
    ProtocolOffer {
        versions: vec![ProtocolVersion::V1],
        capabilities,
    }
}

async fn run_client(
    client: Client,
    offer: ProtocolOffer,
    queue_dir: &Path,
    shutdown: impl Future<Output = ()>,
    now: Clock,
) -> Result<()> {
    let queue = Queue::open(queue_dir, now).await?;
    let origin = client.origin();
    let expected_origin = origin.clone();
    queue.call(move |spool, _| spool.check_origin(&expected_origin)).await?;

    tokio::pin!(shutdown);
    let initial = tokio::select! {
        biased;
        _ = &mut shutdown => return Ok(()),
        result = authenticate(&client, &offer) => result?,
        result = retain(&queue) => return result,
    };
    let snapshot = initial.snapshot.expect("unconditional configuration reply");
    let collector_id = snapshot.collector_id;
    let replaying = queue
        .call(move |spool, now| {
            spool.bind(&origin, collector_id)?;
            spool.begin_replay(now)
        })
        .await?;

    // ProbeCtx creates the same dispatch and TLS contexts as the server. An
    // ephemeral key keeps this role independent of the server instance key.
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut *key)
        .map_err(|_| Error::Code("cannot initialize agent probe key"))?;
    let context = ProbeCtx::new(Key::from_bytes(&key)).map_err(|_| Error::Code("cannot create agent probe context"))?;
    drop(key);
    let targets = Targets::default();
    targets.restrict(initial.target_rules?)?;
    let context = context.with_targets(targets.clone());
    let registry = match initial.organisation {
        Some(owner) => Registry::new_agent(
            queue.clone(),
            PROBE_CONCURRENCY,
            context,
            Location {
                id: collector_id,
                kind: LocationKind::Private { owner },
            },
        )?,
        // Old servers omit the authenticated owner, so retain shared restrictions.
        None => Registry::new_baseline_agent(queue.clone(), PROBE_CONCURRENCY, context, collector_id)?,
    };
    if replaying {
        drop(snapshot);
    } else if let Err(err) = registry.reconcile_agent(snapshot, &offer.capabilities).await {
        registry.stop_all().await;
        return Err(err);
    }

    let (ready, waiting) = watch::channel(!replaying);
    let result = tokio::select! {
        biased;
        _ = &mut shutdown => Ok(()),
        result = upload(&queue, &client, ready) => result,
        result = poll(
            &client, &offer, (&registry, &targets), (collector_id, initial.organisation),
            initial.tag, replaying, waiting,
        ) => result,
        result = retain(&queue) => result,
    };
    registry.stop_all().await;
    result
}

async fn authenticate(client: &Client, offer: &ProtocolOffer) -> Result<ConfigReply> {
    let mut backoff = Backoff::new();
    loop {
        match client.poll(offer, None).await {
            Ok(reply) => return Ok(reply),
            Err(err) => backoff.wait("configuration", err).await?,
        }
    }
}

async fn poll(
    client: &Client,
    offer: &ProtocolOffer,
    (registry, targets): (&Registry<AgentQueueSink>, &Targets),
    identity: (i64, Option<OrgScope>),
    initial_tag: reqwest::header::HeaderValue,
    mut waiting: bool,
    ready: watch::Receiver<bool>,
) -> Result<()> {
    let (collector_id, organisation) = identity;
    let mut tag = Some(initial_tag);
    let mut backoff = Backoff::new();
    loop {
        if waiting && *ready.borrow() {
            // A restart never schedules from the snapshot that only
            // authenticated the spool. Request a full snapshot now.
            waiting = false;
            tag = None;
        }
        match client.poll(offer, tag.as_ref()).await {
            Ok(reply) => {
                if reply.organisation != organisation {
                    return Err(Error::Code("agent location authority changed"));
                }
                // Going on with the previous rules could reach what the platform now refuses.
                targets.restrict(reply.target_rules?)?;
                if let Some(snapshot) = reply.snapshot {
                    if snapshot.collector_id != collector_id {
                        return Err(Error::Code("agent spool identity mismatch"));
                    }
                    if !waiting {
                        registry.reconcile_agent(snapshot, &offer.capabilities).await?;
                    }
                }
                tag = Some(reply.tag);
                backoff = Backoff::new();
                sleep(MIN_REQUEST_INTERVAL).await;
            }
            Err(err) => backoff.wait("configuration", err).await?,
        }
    }
}

async fn upload(queue: &Queue, client: &impl HeartbeatDelivery, ready: watch::Sender<bool>) -> Result<()> {
    let mut starting = !*ready.borrow();
    let mut reconnecting = false;
    let mut next_contact = Instant::now();
    let mut backoff = Backoff::new();
    loop {
        let pending = queue.call(move |spool, now| spool.prepare(now, reconnecting)).await?;
        let batch = &pending.batch;
        if batch.replay_id.is_none() && !reconnecting {
            if batch.queue.pending > 0
                && (starting || has_late_observation(batch.queue.oldest_observed_at, batch.sent_at))
            {
                queue.call(Spool::begin_replay).await?;
                continue;
            }
            if starting {
                starting = false;
                ready.send_replace(true);
            }
            if batch.beats.is_empty() && Instant::now() < next_contact {
                tokio::select! {
                    _ = queue.changed.notified() => {},
                    _ = sleep_until(next_contact) => {},
                }
                continue;
            }
        }

        let in_replay = batch.replay_id.is_some();
        let failure = match client.deliver(batch).await {
            Ok(ack) => {
                if queue.call(move |spool, _| spool.apply(&pending, ack)).await? {
                    if reconnecting {
                        // Freeze only after successful contact. Failed
                        // attempts don't cut the offline backlog short.
                        queue.call(Spool::begin_replay).await?;
                        reconnecting = false;
                    }
                    next_contact = Instant::now() + CONTACT_INTERVAL;
                    backoff = Backoff::new();
                    sleep(MIN_REQUEST_INTERVAL).await;
                    continue;
                }
                ProtocolError::InvalidBatch
            }
            Err(err) => err,
        };
        if !in_replay && failure == ProtocolError::Unavailable {
            reconnecting = true;
        }
        backoff.wait("upload", failure).await?;
    }
}

fn has_late_observation(oldest: Option<i64>, now: i64) -> bool {
    // Let ingestion decide whether a result was late at receipt. Include any
    // beat that could cross that boundary within the accepted clock skew.
    oldest.is_some_and(|at| now.saturating_sub(at) >= LIVE_RESULT_MAX_AGE_S - MAX_CLOCK_SKEW_S as i64)
}

async fn retain(queue: &Queue) -> Result<()> {
    loop {
        queue.call(|spool, now| spool.prune(now, 0)).await?;
        sleep(POLL_TIMEOUT).await;
    }
}

struct Backoff(Duration);

impl Backoff {
    fn new() -> Self {
        Self(MIN_REQUEST_INTERVAL)
    }

    async fn wait(&mut self, operation: &'static str, error: ProtocolError) -> Result<()> {
        if error == ProtocolError::Unauthorized {
            return Err(REFUSED);
        }
        tracing::warn!(operation, reason = ?error, "agent control request failed");
        sleep(self.0).await;
        self.0 = (self.0 * 2).min(MAX_BACKOFF);
        Ok(())
    }
}

#[derive(Clone)]
struct Queue {
    spool: Arc<Mutex<QueueState>>,
    changed: Arc<Notify>,
    now: Clock,
}

struct QueueState {
    spool: Spool,
    failed: bool,
}

impl Queue {
    async fn open(dir: &Path, now: Clock) -> Result<Self> {
        let path = dir.to_owned();
        let spool = tokio::task::spawn_blocking(move || Spool::open(&path, MAX_QUEUE_BYTES))
            .await
            .map_err(|_| QUEUE_UNAVAILABLE)??;
        Ok(Self {
            spool: Arc::new(Mutex::new(QueueState { spool, failed: false })),
            changed: Arc::new(Notify::new()),
            now,
        })
    }

    async fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Spool, i64) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let spool = self.spool.clone();
        let now = self.now.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = spool.lock().map_err(|_| QUEUE_UNAVAILABLE)?;
            if state.failed {
                return Err(QUEUE_UNAVAILABLE);
            }
            let result = operation(&mut state.spool, now());
            // After a partial filesystem operation, recover from disk on
            // restart. Keep ownership while the runner stops its probes.
            state.failed = result.is_err();
            result
        })
        .await
        .map_err(|_| QUEUE_UNAVAILABLE)?
    }
}

#[async_trait]
impl AgentQueue for Queue {
    async fn enqueue(&self, beat: BeatEnvelope) -> Result<()> {
        self.call(move |spool, now| spool.append(beat, now)).await?;
        self.changed.notify_one();
        Ok(())
    }
}
