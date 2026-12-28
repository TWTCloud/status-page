mod beat;
pub(crate) mod cert;
pub(crate) mod group;
mod placement;
pub mod push;
pub mod retention;
pub mod stats;

pub use beat::{apply, Beat, MonitorState, Notify, Status};
pub use placement::{
    AgentQueue, AgentQueueSink, LocalAssignment, LocalProbeResults, RemoteChild, ServerPlacementSource, ServerSnapshot,
};

use crate::clock;
use crate::collector_contract::{
    eligibility, AssignmentGeneration, Capabilities, Location, LocationKind, ProbeContextFactory, ScopedAssignment,
    Transport,
};
use crate::error::{Error, Result};
use crate::http::admin::contract::MaintenanceLookup;
use crate::http::admin::maintenance::ExecutionMaintenance;
use crate::monitor::{Kind, Monitor};
use crate::probe::{self, Failure, HttpCheck, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use crate::store::OrgScope;
use crate::target_policy::{target_hosts, HOST_BUSY};
use async_trait::async_trait;
use group::{Groups, Observation};
use placement::{AssignedSettings, LocalSink, Placement};
use push::{PushError, PushGrant, PushRequest};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, SystemTime};
use tokio::sync::{mpsc, oneshot, watch, Mutex, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub struct Checkpoint {
    pub state: MonitorState,
    /// Last observed status, including PENDING.
    pub observed: Option<Status>,
    last_beat_at: Option<i64>,
    last_push: Option<Instant>,
}

impl Checkpoint {
    pub fn from_last(beat: &Beat) -> Self {
        Self {
            state: MonitorState {
                status: (beat.status != Status::Pending).then_some(beat.status),
                retries: beat.retries,
                down_count: u32::from(beat.status == Status::Down),
                last_important_at: beat.important.then_some(beat.time),
            },
            observed: Some(beat.status),
            last_beat_at: Some(beat.time),
            last_push: None,
        }
    }
}

#[async_trait]
pub trait Sink: Send + Sync + 'static {
    /// Store the beat and its statistics and enqueue any notification atomically.
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()>;

    async fn last_beats(&self, monitor_ids: &[i64]) -> Result<Vec<Beat>>;

    async fn restore(&self, monitor: &Monitor) -> Result<Checkpoint> {
        let beats = self.last_beats(&[monitor.id]).await?;
        Ok(beats
            .iter()
            .find(|beat| beat.org_id == monitor.org_id && beat.monitor_id == monitor.id)
            .map(Checkpoint::from_last)
            .unwrap_or_default())
    }

    /// The server may consume TLS metadata in the same writer transaction.
    async fn record_with_tls(&self, beat: Beat, notify: Option<Notify>, _tls: Option<TlsInfo>) -> Result<()> {
        self.record(beat, notify).await
    }

    async fn record_push(
        &self,
        beat: Beat,
        notify: Option<Notify>,
        _grant: PushGrant,
    ) -> std::result::Result<(), PushError> {
        self.record(beat, notify).await.map_err(PushError::Storage)
    }

    /// Delete one bounded batch on servers that retain results.
    async fn prune_batch(&self, _cutoff: retention::Cutoff) -> Result<usize> {
        Ok(0)
    }
}

pub struct Registry<S: Sink> {
    placement: Placement<S>,
    server_source: Option<Arc<dyn ServerPlacementSource>>,
    contexts: Arc<dyn ProbeContextFactory>,
    checks: Arc<Semaphore>,
    tasks: Mutex<HashMap<i64, Running>>,
    groups: Arc<SyncMutex<Groups>>,
    maintenance: Option<Arc<dyn MaintenanceLookup>>,
    clock_changes: watch::Receiver<()>,
    clock_task: JoinHandle<()>,
}

struct Running {
    monitor: Monitor,
    assignment: Option<AssignedSettings>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Checkpoint>,
    pushes: Option<mpsc::Sender<PushRequest>>,
}

enum Input {
    Probe,
    Push(mpsc::Receiver<PushRequest>),
    Group(mpsc::UnboundedReceiver<Option<Status>>),
}

impl Running {
    fn signal_stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    async fn finish(&mut self) -> Option<Checkpoint> {
        self.signal_stop();
        match (&mut self.task).await {
            Ok(state) => Some(state),
            Err(_) => {
                tracing::warn!("monitor task failed");
                None
            }
        }
    }
}

impl<S: Sink> Registry<S> {
    pub fn new(sink: S, cap: usize, ctx: ProbeCtx) -> Self {
        // Migration 0001 creates the built-in location first.
        Self::for_placement(
            Placement::Server {
                sink: Arc::new(sink),
                local: Location {
                    id: 1,
                    kind: LocationKind::Local,
                },
                results: None,
            },
            cap,
            ctx,
        )
    }

    fn for_placement(placement: Placement<S>, cap: usize, ctx: ProbeCtx) -> Self {
        let (clock, clock_changes) = watch::channel(());
        Self {
            placement,
            server_source: None,
            contexts: Arc::new(ctx),
            checks: Arc::new(Semaphore::new(cap.clamp(1, 512))),
            tasks: Mutex::new(HashMap::new()),
            groups: Arc::default(),
            maintenance: None,
            clock_changes,
            clock_task: tokio::spawn(watch_clock(clock)),
        }
    }

    pub fn with_probe_contexts(mut self, contexts: Arc<dyn ProbeContextFactory>) -> Self {
        self.contexts = contexts;
        self
    }

    pub fn with_maintenance(mut self, lookup: Arc<dyn MaintenanceLookup>) -> Self {
        self.maintenance = Some(lookup);
        self
    }

    pub async fn start(&self, monitor: Monitor) -> Result<()> {
        self.restart(monitor).await
    }

    pub async fn start_all(&self, mut monitors: Vec<Monitor>) -> Result<()> {
        group::children_first(&mut monitors);
        for monitor in monitors {
            self.start(monitor).await?;
        }
        Ok(())
    }

    pub async fn restart(&self, monitor: Monitor) -> Result<()> {
        self.replace(monitor, true).await
    }

    pub(crate) async fn reconcile_monitor(&self, monitor: Monitor) -> Result<()> {
        self.replace(monitor, false).await
    }

    async fn replace(&self, monitor: Monitor, force: bool) -> Result<()> {
        self.check_local(&monitor, monitor.kind.transport())?;
        let mut tasks = self.tasks.lock().await;
        self.replace_task(&mut tasks, monitor, None, Vec::new(), force).await
    }

    fn check_local(&self, monitor: &Monitor, transport: Transport) -> Result<&Location> {
        let Placement::Server { local, .. } = &self.placement else {
            return Err(Error::NotFound);
        };
        if monitor.location_id != local.id {
            return Err(Error::NotFound);
        }
        if transport != monitor.kind.transport() {
            return Err(Error::Code("invalid assigned transport"));
        }
        eligibility(&local.kind, &Capabilities::compiled(), monitor.kind.name(), transport)
            .map_err(|_| Error::Code("probe unavailable at built-in location"))?;
        Ok(local)
    }

    pub(crate) fn test_probe_context(&self, monitor: &Monitor) -> Result<ProbeCtx> {
        let transport = monitor.kind.transport();
        let location = self.check_local(monitor, transport)?;
        self.contexts.for_assignment(
            scoped_assignment(monitor, AssignmentGeneration::INITIAL),
            &location.kind,
            transport,
        )
    }

    async fn replace_task(
        &self,
        tasks: &mut HashMap<i64, Running>,
        monitor: Monitor,
        assignment: Option<AssignedSettings>,
        rules: Vec<ExecutionMaintenance>,
        force: bool,
    ) -> Result<()> {
        // Keep the handle in the map while joining, even if a caller cancels a
        // restart mid-write. The replacement can only begin after that write.
        self.groups.lock().expect("group index mutex").validate(&monitor)?;
        let mut checkpoint = None;
        if let Some(running) = tasks.get_mut(&monitor.id) {
            if running.monitor.org_id != monitor.org_id {
                return Err(Error::NotFound);
            }
            if !force
                && running.monitor == monitor
                && running.assignment == assignment
                && running.stop.is_some()
                && !running.task.is_finished()
            {
                return Ok(());
            }
            let retained = running.finish().await;
            if running.assignment == assignment {
                checkpoint = retained;
            }
            tasks.remove(&monitor.id);
        }
        let (org_id, id) = (monitor.org_id, monitor.id);
        if !monitor.active {
            self.groups.lock().expect("group index mutex").remove(org_id, id);
            return Ok(());
        }
        // Domain checks use their own daily schedule and never produce heartbeats.
        if matches!(monitor.kind, Kind::Domain(_)) {
            return Ok(());
        }

        let scope = assignment
            .as_ref()
            .map(|settings| scoped_assignment(&monitor, settings.generation));
        let transport = assignment
            .as_ref()
            .map_or_else(|| monitor.kind.transport(), |settings| settings.transport);
        let mut preflight = None;
        let (sink, ctx): (Arc<dyn Sink>, Option<ProbeCtx>) = match &self.placement {
            Placement::Server { sink, local, results } if !matches!(monitor.kind, Kind::Push | Kind::Group) => {
                let bound: Arc<dyn Sink> = if let Some(results) = results {
                    let assignment = scope.ok_or(Error::Code("missing committed probe assignment"))?;
                    preflight = Some((results.clone(), assignment));
                    Arc::new(LocalSink {
                        results: results.clone(),
                        assignment,
                    })
                } else if scope.is_some() {
                    return Err(Error::Code("missing committed probe writer"));
                } else {
                    sink.clone()
                };
                let ctx = self.contexts.for_assignment(
                    scope.unwrap_or_else(|| scoped_assignment(&monitor, AssignmentGeneration::INITIAL)),
                    &local.kind,
                    transport,
                )?;
                (bound, Some(ctx))
            }
            Placement::Server { sink, .. } => (sink.clone(), None),
            Placement::Agent { location, queue } => {
                let assignment = scope.ok_or(Error::Code("missing agent probe assignment"))?;
                let ctx = self.contexts.for_assignment(assignment, &location.kind, transport)?;
                (
                    Arc::new(AgentQueueSink {
                        queue: queue.clone(),
                        generation: assignment.generation,
                    }),
                    Some(ctx),
                )
            }
        };
        let checkpoint = match checkpoint {
            Some(checkpoint) => checkpoint,
            None => sink.restore(&monitor).await?,
        };
        let (input, pushes, events) = match monitor.kind {
            Kind::Push => {
                let (send, receive) = mpsc::channel(1);
                (Input::Push(receive), Some(send), None)
            }
            Kind::Group => {
                let (send, receive) = mpsc::unbounded_channel();
                (Input::Group(receive), None, Some(send))
            }
            _ => (Input::Probe, None, None),
        };
        let groups = match &self.placement {
            Placement::Server { .. } => {
                self.groups
                    .lock()
                    .expect("group index mutex")
                    .insert(&monitor, checkpoint.observed, events);
                Some(self.groups.clone())
            }
            Placement::Agent { .. } => None,
        };
        let (stop, receiver) = oneshot::channel();
        let task = Task {
            monitor: monitor.clone(),
            checkpoint,
            sink,
            ctx,
            rules,
            preflight,
            checks: self.checks.clone(),
            stop: receiver,
            groups,
            maintenance: self.maintenance.clone(),
            clock_changes: self.clock_changes.clone(),
        };
        tasks.insert(
            id,
            Running {
                monitor,
                assignment,
                stop: Some(stop),
                task: tokio::spawn(task.run(input)),
                pushes,
            },
        );
        Ok(())
    }

    pub async fn push(&self, grant: PushGrant, result: ProbeResult) -> std::result::Result<(), PushError> {
        let (reply, receive) = oneshot::channel();
        {
            let tasks = self.tasks.lock().await;
            let sender = tasks
                .get(&grant.monitor_id)
                .filter(|running| running.monitor.org_id == grant.org_id)
                .and_then(|running| running.pushes.as_ref())
                .ok_or(PushError::NotFound)?;
            sender
                .try_send(PushRequest {
                    grant,
                    result,
                    reply,
                    received_at: Instant::now(),
                })
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => PushError::RateLimited,
                    mpsc::error::TrySendError::Closed(_) => PushError::NotFound,
                })?;
        }
        receive.await.unwrap_or(Err(PushError::NotFound))
    }

    pub async fn stop(&self, id: i64) {
        self.stop_matching(id, None).await;
    }

    pub(crate) async fn stop_scoped(&self, scope: OrgScope, id: i64) {
        self.stop_matching(id, Some(scope)).await;
    }

    async fn stop_matching(&self, id: i64, scope: Option<OrgScope>) {
        let mut tasks = self.tasks.lock().await;
        if let Some(running) = tasks
            .get_mut(&id)
            .filter(|running| scope.is_none_or(|scope| scope.org_id == running.monitor.org_id))
        {
            running.finish().await;
            self.groups
                .lock()
                .expect("group index mutex")
                .remove(running.monitor.org_id, id);
            tasks.remove(&id);
        }
    }

    pub async fn stop_all(&self) {
        let mut tasks = self.tasks.lock().await;
        for running in tasks.values_mut() {
            running.signal_stop();
        }
        while let Some(&id) = tasks.keys().next() {
            if let Some(running) = tasks.get_mut(&id) {
                running.finish().await;
                tasks.remove(&id);
            }
        }
        *self.groups.lock().expect("group index mutex") = Groups::default();
    }
}

impl<S: Sink> Drop for Registry<S> {
    fn drop(&mut self) {
        self.clock_task.abort();
        for running in self.tasks.get_mut().values_mut() {
            running.signal_stop();
        }
    }
}

struct Task {
    monitor: Monitor,
    checkpoint: Checkpoint,
    sink: Arc<dyn Sink>,
    ctx: Option<ProbeCtx>,
    rules: Vec<ExecutionMaintenance>,
    preflight: Option<(Arc<dyn LocalProbeResults>, ScopedAssignment)>,
    checks: Arc<Semaphore>,
    stop: oneshot::Receiver<()>,
    groups: Option<Arc<SyncMutex<Groups>>>,
    maintenance: Option<Arc<dyn MaintenanceLookup>>,
    clock_changes: watch::Receiver<()>,
}

impl Task {
    async fn run(mut self, input: Input) -> Checkpoint {
        match input {
            Input::Probe => self.run_probe().await,
            Input::Push(pushes) => self.run_push(pushes).await,
            Input::Group(events) => self.run_group(events).await,
        }
        self.checkpoint
    }

    async fn run_probe(&mut self) {
        loop {
            let outcome = tokio::select! {
                biased;
                _ = &mut self.stop => break,
                outcome = scheduled_check(&self.monitor, self.ctx.as_ref().expect("a probe has a context"),
                    &self.checks, &self.rules, self.maintenance.as_deref(), self.preflight.as_ref()) => outcome,
            };
            let delay = match outcome {
                Ok(mut result) => {
                    let in_maintenance = result.is_none();
                    let tls = result.as_mut().and_then(|result| result.tls.take());
                    let (beat, notify, delay) = apply(
                        &mut self.checkpoint.state,
                        &self.monitor,
                        result,
                        in_maintenance,
                        clock::now(),
                    );
                    self.record(beat, notify, tls).await;
                    delay
                }
                Err(Error::NotFound) if self.preflight.is_some() => break,
                Err(error) => {
                    if error != Error::Code(HOST_BUSY) {
                        tracing::warn!("scheduled probe could not be prepared");
                    }
                    Duration::from_secs(u64::from(self.monitor.timing.interval))
                }
            };

            // After a check, wait a full delay from here. A late wakeup never
            // creates a backlog of checks or repeats a jump seen in flight.
            self.clock_changes.borrow_and_update();
            tokio::select! {
                biased;
                _ = &mut self.stop => break,
                _ = tokio::time::sleep(delay) => {},
                _ = self.clock_changes.changed() => {},
            }
        }
    }

    async fn in_maintenance(&self, at: i64) -> Result<bool> {
        in_maintenance(self.maintenance.as_deref(), &self.monitor, at).await
    }

    async fn record(&mut self, mut beat: Beat, notify: Option<Notify>, tls: Option<TlsInfo>) {
        beat.uuid = Uuid::new_v4();
        let (status, time) = (beat.status, beat.time);
        if let Err(error) = self.sink.record_with_tls(beat, notify, tls).await {
            if error == Error::NotFound && self.preflight.is_some() {
                return;
            }
            tracing::warn!(monitor_id = self.monitor.id, "heartbeat write failed");
        }
        self.publish(status, time);
    }

    fn publish(&mut self, status: Status, time: i64) {
        self.checkpoint.observed = Some(status);
        self.checkpoint.last_beat_at = Some(time);
        if let Some(groups) = &self.groups {
            groups.lock().expect("group index mutex").record(
                self.monitor.org_id,
                self.monitor.id,
                Observation::Known(status),
            );
        }
    }
}

fn scoped_assignment(monitor: &Monitor, generation: AssignmentGeneration) -> ScopedAssignment {
    ScopedAssignment {
        scope: OrgScope { org_id: monitor.org_id },
        monitor_id: monitor.id,
        location_id: monitor.location_id,
        generation,
    }
}

async fn in_maintenance(lookup: Option<&dyn MaintenanceLookup>, monitor: &Monitor, at: i64) -> Result<bool> {
    let Some(lookup) = lookup else { return Ok(false) };
    lookup
        .in_maintenance(OrgScope { org_id: monitor.org_id }, monitor.id, at)
        .await
}

async fn paused(
    monitor: &Monitor,
    rules: &[ExecutionMaintenance],
    maintenance: Option<&dyn MaintenanceLookup>,
) -> Result<bool> {
    let now = clock::now();
    Ok(rules.iter().any(|rule| rule.active(now)) || in_maintenance(maintenance, monitor, now).await?)
}

pub(crate) async fn scheduled_check(
    monitor: &Monitor,
    ctx: &ProbeCtx,
    checks: &Semaphore,
    rules: &[ExecutionMaintenance],
    maintenance: Option<&dyn MaintenanceLookup>,
    preflight: Option<&(Arc<dyn LocalProbeResults>, ScopedAssignment)>,
) -> Result<Option<ProbeResult>> {
    if ctx.guard().is_some() {
        if paused(monitor, rules, maintenance).await? {
            return Ok(None);
        }
        // Before the permit, so that a busy host does not hold back the checks of the others.
        ctx.wait_for_hosts(monitor).await;
    }
    let _permit = checks.acquire().await.expect("the probe semaphore stays open");
    if paused(monitor, rules, maintenance).await? {
        return Ok(None);
    }
    if let Some((results, assignment)) = preflight {
        if !results.is_current(*assignment).await? {
            return Err(Error::NotFound);
        }
    }
    check(monitor, ctx).await.map(Some)
}

pub(crate) async fn check(monitor: &Monitor, ctx: &ProbeCtx) -> Result<ProbeResult> {
    let transport = monitor.kind.transport();
    eligibility(
        ctx.location(),
        Capabilities::for_this_build(),
        monitor.kind.name(),
        transport,
    )
    .map_err(|_| Error::Code("assigned probe unavailable"))?;
    if ctx.guard().is_some() && target_hosts(&monitor.kind).is_none() {
        return Ok(Failure::TargetNotAllowed.result());
    }
    let timeout = Duration::from_secs(u64::from(monitor.timing.timeout));
    let result = match &monitor.kind {
        Kind::Http(spec) => check_http(spec, HttpCheck::Status, timeout, ctx).await,
        Kind::Keyword(spec, keyword) => check_http(spec, HttpCheck::Keyword(keyword), timeout, ctx).await,
        Kind::JsonQuery(spec, query) => check_http(spec, HttpCheck::Json(query), timeout, ctx).await,
        Kind::Dns(spec) => probe::dns::dns(spec, timeout, ctx).await,
        Kind::Port(spec) => probe::port::port(spec, timeout, ctx).await,
        Kind::Ping(spec) => probe::ping::ping(spec, timeout, ctx).await,
        Kind::Snmp(spec) => probe::snmp::check(spec, timeout, ctx).await,
        Kind::Mysql(spec) => probe::mysql::check(spec, timeout, ctx).await,
        Kind::Postgres(spec) => probe::postgres::check(spec, timeout, ctx).await,
        Kind::SqlServer(spec) => probe::sqlserver::check(spec, timeout, ctx).await,
        Kind::Mongodb(spec) => probe::mongodb::check(spec, timeout, ctx).await,
        Kind::Redis(spec) => probe::redis::check(spec, timeout, ctx).await,
        Kind::Smtp(spec) => probe::smtp::check(spec, timeout, ctx).await,
        Kind::GrpcKeyword(spec) => probe::grpc_keyword::check(spec, timeout, ctx).await,
        Kind::Mqtt(spec) => probe::mqtt::check(spec, timeout, ctx).await,
        Kind::RabbitMq(spec) => probe::rabbitmq::check(spec, timeout, ctx).await,
        Kind::KafkaProducer(spec) => probe::kafka_producer::check(spec, timeout, ctx).await,
        Kind::Radius(spec) => probe::radius::check(spec, timeout, ctx).await,
        Kind::SipOptions(spec) => probe::sip_options::check(spec, timeout, ctx).await,
        Kind::WebSocketUpgrade(spec) => probe::websocket_upgrade::check(spec, timeout, ctx).await,
        Kind::Docker(spec) => probe::docker::check(spec, timeout, ctx).await,
        Kind::GameServer(spec) => probe::game_server::check(spec, timeout, ctx).await,
        Kind::TailscalePing(spec) => probe::tailscale_ping::check(spec, timeout, ctx).await,
        Kind::Globalping(spec) => probe::globalping::check(spec, timeout, ctx).await,
        Kind::Push | Kind::Group | Kind::Domain(_) => return Err(Error::Code("monitor has no active probe")),
    };
    // An answer that succeeds may contain any text.
    if result.verdict == Verdict::Down && result.msg == HOST_BUSY {
        return Err(Error::Code(HOST_BUSY));
    }
    if crate::collector_contract::phase5_configuration(monitor.kind.name(), transport) {
        result.phase5_safe().ok_or(Error::Code("assigned probe unavailable"))
    } else {
        Ok(result)
    }
}

async fn check_http(
    spec: &crate::monitor::HttpSpec,
    extra: HttpCheck<'_>,
    timeout: Duration,
    ctx: &ProbeCtx,
) -> ProbeResult {
    if let Some(proxy) = &spec.proxy {
        probe::proxy::check(
            probe::proxy::CheckSpec {
                http: spec,
                proxy,
                extra,
            },
            timeout,
            ctx,
        )
        .await
    } else {
        probe::http(spec, extra, timeout, ctx).await
    }
}

// One watcher per registry detects wall-clock changes, including suspend on
// platforms where the timer clock excludes time spent suspended.
async fn watch_clock(changes: watch::Sender<()>) {
    let mut wall = SystemTime::now();
    let mut steady = std::time::Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let next_wall = SystemTime::now();
        let next_steady = std::time::Instant::now();
        let expected = wall + (next_steady - steady);
        let skew = next_wall
            .duration_since(expected)
            .unwrap_or_else(|error| error.duration());
        if skew >= Duration::from_secs(2) {
            changes.send_modify(|()| {});
        }
        wall = next_wall;
        steady = next_steady;
    }
}
