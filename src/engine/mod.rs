mod beat;
pub(crate) mod cert;
pub(crate) mod group;
pub mod push;
pub mod retention;
pub mod stats;

pub use beat::{apply, Beat, MonitorState, Notify, Status};

use crate::clock;
use crate::error::{Error, Result};
use crate::http::admin::contract::MaintenanceLookup;
use crate::monitor::{Kind, Monitor};
use crate::probe::{self, HttpCheck, ProbeCtx, ProbeResult, TlsInfo};
use crate::store::OrgScope;
use async_trait::async_trait;
use group::Groups;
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
    sink: Arc<S>,
    ctx: ProbeCtx,
    checks: Arc<Semaphore>,
    tasks: Mutex<HashMap<i64, Running>>,
    groups: Arc<SyncMutex<Groups>>,
    maintenance: Option<Arc<dyn MaintenanceLookup>>,
    clock_changes: watch::Receiver<()>,
    clock_task: JoinHandle<()>,
}

struct Running {
    monitor: Monitor,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Checkpoint>,
    pushes: Option<mpsc::Sender<PushRequest>>,
}

enum Input {
    Probe,
    Push(mpsc::Receiver<PushRequest>),
    Group(mpsc::UnboundedReceiver<Status>),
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
        let (clock, clock_changes) = watch::channel(());
        Self {
            sink: Arc::new(sink),
            ctx,
            checks: Arc::new(Semaphore::new(cap.clamp(1, 512))),
            tasks: Mutex::new(HashMap::new()),
            groups: Arc::default(),
            maintenance: None,
            clock_changes,
            clock_task: tokio::spawn(watch_clock(clock)),
        }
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
        // Keep the handle in the map while joining, even if a caller cancels a
        // restart mid-write. The replacement can only begin after that write.
        let mut tasks = self.tasks.lock().await;
        self.groups.lock().expect("group index mutex").validate(&monitor)?;
        let mut checkpoint = None;
        if let Some(running) = tasks.get_mut(&monitor.id) {
            if running.monitor.org_id != monitor.org_id {
                return Err(Error::NotFound);
            }
            if !force && running.monitor == monitor && running.stop.is_some() && !running.task.is_finished() {
                return Ok(());
            }
            checkpoint = running.finish().await;
            tasks.remove(&monitor.id);
        }
        let (org_id, id) = (monitor.org_id, monitor.id);
        if !monitor.active {
            self.groups.lock().expect("group index mutex").remove(org_id, id);
            return Ok(());
        }
        let checkpoint = match checkpoint {
            Some(checkpoint) => checkpoint,
            None => self.sink.restore(&monitor).await?,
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
        self.groups
            .lock()
            .expect("group index mutex")
            .insert(&monitor, checkpoint.observed, events);
        let (stop, receiver) = oneshot::channel();
        let task = Task {
            monitor: monitor.clone(),
            checkpoint,
            sink: self.sink.clone(),
            ctx: self.ctx.for_monitor(),
            checks: self.checks.clone(),
            stop: receiver,
            groups: self.groups.clone(),
            maintenance: self.maintenance.clone(),
            clock_changes: self.clock_changes.clone(),
        };
        tasks.insert(
            id,
            Running {
                monitor,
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

struct Task<S> {
    monitor: Monitor,
    checkpoint: Checkpoint,
    sink: Arc<S>,
    ctx: ProbeCtx,
    checks: Arc<Semaphore>,
    stop: oneshot::Receiver<()>,
    groups: Arc<SyncMutex<Groups>>,
    maintenance: Option<Arc<dyn MaintenanceLookup>>,
    clock_changes: watch::Receiver<()>,
}

impl<S: Sink> Task<S> {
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
                outcome = scheduled_check(&self.monitor, &self.ctx, &self.checks, self.maintenance.as_deref()) => outcome,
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
                Err(_) => {
                    tracing::warn!("maintenance lookup failed");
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
            tracing::warn!(monitor_id = self.monitor.id, %error, "heartbeat write failed");
        }
        self.publish(status, time);
    }

    fn publish(&mut self, status: Status, time: i64) {
        self.checkpoint.observed = Some(status);
        self.checkpoint.last_beat_at = Some(time);
        self.groups
            .lock()
            .expect("group index mutex")
            .record(self.monitor.org_id, self.monitor.id, status);
    }
}

async fn in_maintenance(lookup: Option<&dyn MaintenanceLookup>, monitor: &Monitor, at: i64) -> Result<bool> {
    let Some(lookup) = lookup else { return Ok(false) };
    lookup
        .in_maintenance(OrgScope { org_id: monitor.org_id }, monitor.id, at)
        .await
}

async fn scheduled_check(
    monitor: &Monitor,
    ctx: &ProbeCtx,
    checks: &Semaphore,
    maintenance: Option<&dyn MaintenanceLookup>,
) -> Result<Option<ProbeResult>> {
    let _permit = checks.acquire().await.expect("the probe semaphore stays open");
    if in_maintenance(maintenance, monitor, clock::now()).await? {
        return Ok(None);
    }
    Ok(Some(check(monitor, ctx).await))
}

pub(crate) async fn check(monitor: &Monitor, ctx: &ProbeCtx) -> ProbeResult {
    let timeout = Duration::from_secs(u64::from(monitor.timing.timeout));
    match &monitor.kind {
        Kind::Http(spec) => probe::http(spec, HttpCheck::Status, timeout, ctx).await,
        Kind::Keyword(spec, keyword) => probe::http(spec, HttpCheck::Keyword(keyword), timeout, ctx).await,
        Kind::JsonQuery(spec, query) => probe::http(spec, HttpCheck::Json(query), timeout, ctx).await,
        Kind::Dns(spec) => probe::dns::dns(spec, timeout).await,
        Kind::Port(spec) => probe::port::port(spec, timeout).await,
        Kind::Ping(spec) => probe::ping::ping(spec, timeout).await,
        Kind::Push | Kind::Group => ProbeResult {
            verdict: probe::Verdict::Down,
            msg: "Monitor has no active probe".into(),
            ping_ms: None,
            tls: None,
        },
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
