use super::{group, Beat, Checkpoint, Notify, Registry, Running, Sink, Status};
use crate::clock;
use crate::collector_contract::{
    AssignmentGeneration, BeatEnvelope, Capabilities, CollectorContact, ExecutionSnapshot, FreshnessView, KindName,
    LiveObservation, Location, LocationKind, MaintenanceRule, ScopedAssignment, Transport, UnavailableAssignment,
    UnavailableReason,
};
use crate::error::{Error, Result};
use crate::http::admin::maintenance::ExecutionMaintenance;
use crate::monitor::{Kind, Monitor};
use crate::probe::{ProbeCtx, TlsInfo};
use crate::store::OrgScope;
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// A monitor read together with its committed built-in assignment.
pub struct LocalAssignment {
    pub monitor: Monitor,
    pub generation: AssignmentGeneration,
    pub transport: Transport,
}

/// Storage adapter for active built-in probes. The assignment is captured
/// when the task starts. Check its scope, location and generation inside
/// the same writer transaction as the beat, statistics and notification.
/// Return NotFound for a superseded assignment.
#[async_trait]
pub trait LocalProbeResults: Send + Sync {
    /// Check the current active assignment before starting probe I/O.
    async fn is_current(&self, assignment: ScopedAssignment) -> Result<bool>;
    /// Restore the checkpoint of this assignment from committed live state.
    async fn restore(&self, assignment: ScopedAssignment) -> Result<Checkpoint>;

    async fn record(
        &self,
        assignment: ScopedAssignment,
        beat: Beat,
        notify: Option<Notify>,
        tls: Option<TlsInfo>,
    ) -> Result<()>;
}

/// Durable queue input for a collector. The envelope contains the engine's
/// UUID and safe diagnostics. Its generation is bound to the task.
#[async_trait]
pub trait AgentQueue: Send + Sync + 'static {
    async fn enqueue(&self, beat: BeatEnvelope) -> Result<()>;
}

/// Observation-only input for a remote group member, scoped by the caller.
/// Read contact, interruption and the live watermark from committed state.
#[derive(Clone, Copy)]
pub struct RemoteChild {
    pub monitor_id: i64,
    pub parent: i64,
    pub generation: AssignmentGeneration,
    pub last_contact: Option<i64>,
    pub observation: Option<LiveObservation>,
    pub interrupted_at: Option<i64>,
}

impl RemoteChild {
    pub fn freshness_at(self, now: i64) -> FreshnessView {
        FreshnessView::remote(
            CollectorContact::at(self.last_contact, now),
            self.generation,
            self.observation,
            self.interrupted_at,
            now,
        )
    }
}

/// Active local work and active remote group members from one scoped read.
pub struct ServerSnapshot {
    pub local: Vec<LocalAssignment>,
    pub remote: Vec<RemoteChild>,
}

#[async_trait]
pub trait ServerPlacementSource: Send + Sync {
    async fn read(&self, scope: OrgScope) -> Result<ServerSnapshot>;

    fn now(&self) -> i64 {
        clock::now()
    }
}

pub(super) enum Placement<S> {
    Server {
        sink: Arc<S>,
        local: Location,
        results: Option<Arc<dyn LocalProbeResults>>,
    },
    Agent {
        location: Location,
        queue: Arc<dyn AgentQueue>,
    },
}

#[derive(PartialEq)]
pub(super) struct AssignedSettings {
    pub generation: AssignmentGeneration,
    pub transport: Transport,
    pub maintenance: Vec<MaintenanceRule>,
}

pub(super) struct LocalSink {
    pub results: Arc<dyn LocalProbeResults>,
    pub assignment: ScopedAssignment,
}

#[async_trait]
impl Sink for LocalSink {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        self.record_with_tls(beat, notify, None).await
    }

    async fn record_with_tls(&self, beat: Beat, notify: Option<Notify>, tls: Option<TlsInfo>) -> Result<()> {
        self.results.record(self.assignment, beat, notify, tls).await
    }

    async fn last_beats(&self, _: &[i64]) -> Result<Vec<Beat>> {
        Ok(Vec::new())
    }

    async fn restore(&self, _: &Monitor) -> Result<Checkpoint> {
        self.results.restore(self.assignment).await
    }
}

/// Sink used by an agent registry. One instance is bound to each task.
pub struct AgentQueueSink {
    pub(super) queue: Arc<dyn AgentQueue>,
    pub(super) generation: AssignmentGeneration,
}

#[async_trait]
impl Sink for AgentQueueSink {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        self.record_with_tls(beat, notify, None).await
    }

    async fn record_with_tls(&self, beat: Beat, _: Option<Notify>, tls: Option<TlsInfo>) -> Result<()> {
        let envelope = BeatEnvelope::from_beat(&beat, self.generation, tls.as_ref())
            .ok_or(Error::Code("invalid scheduled heartbeat"))?;
        self.queue.enqueue(envelope).await
    }

    async fn last_beats(&self, _: &[i64]) -> Result<Vec<Beat>> {
        Ok(Vec::new())
    }
}

impl<S: Sink> Registry<S> {
    /// Enable generation fencing for built-in probes. Supply the actual
    /// persisted built-in location when composing the server.
    pub fn with_local_results(mut self, location_id: i64, adapter: Arc<dyn LocalProbeResults>) -> Self {
        if let Placement::Server { local, results, .. } = &mut self.placement {
            local.id = location_id;
            *results = Some(adapter);
        }
        self
    }

    pub fn with_server_placement_source(mut self, source: Arc<dyn ServerPlacementSource>) -> Self {
        self.server_source = Some(source);
        self
    }

    /// Read and reconcile a committed snapshot in order with other updates.
    /// Call on the built-in server, including when a contact expires.
    pub async fn refresh_server_placement(&self, scope: OrgScope) -> Result<()> {
        let source = self
            .server_source
            .as_ref()
            .ok_or(Error::Code("missing server placement source"))?;
        let mut tasks = self.tasks.lock().await;
        let snapshot = source.read(scope).await?;
        self.apply_server_snapshot(&mut tasks, scope, snapshot.local, snapshot.remote, source.now())
            .await
    }

    pub(crate) fn has_server_placement_source(&self) -> bool {
        self.server_source.is_some()
    }

    /// Reconcile one organisation's complete committed placement. Remote
    /// children contribute observations only. Refresh on relevant commits
    /// and at contact expiry, using the same read for placement and freshness.
    pub async fn reconcile_server(
        &self,
        scope: OrgScope,
        local: Vec<LocalAssignment>,
        remote: Vec<RemoteChild>,
        now: i64,
    ) -> Result<()> {
        let mut tasks = self.tasks.lock().await;
        self.apply_server_snapshot(&mut tasks, scope, local, remote, now).await
    }

    async fn apply_server_snapshot(
        &self,
        tasks: &mut HashMap<i64, Running>,
        scope: OrgScope,
        local: Vec<LocalAssignment>,
        remote: Vec<RemoteChild>,
        now: i64,
    ) -> Result<()> {
        if !matches!(self.placement, Placement::Server { .. }) {
            return Err(Error::NotFound);
        }
        let mut ids = HashSet::new();
        let mut desired = HashMap::new();
        let mut monitors = Vec::new();
        for entry in local {
            let LocalAssignment {
                monitor,
                generation,
                transport,
            } = entry;
            if monitor.org_id != scope.org_id {
                return Err(Error::NotFound);
            }
            self.check_local(&monitor, transport)?;
            reject_duplicate(&mut ids, monitor.id)?;
            if monitor.active {
                if !matches!(monitor.kind, Kind::Push | Kind::Group) {
                    desired.insert(
                        monitor.id,
                        AssignedSettings {
                            generation,
                            transport,
                            maintenance: Vec::new(),
                        },
                    );
                }
                monitors.push(monitor);
            }
        }
        for child in &remote {
            reject_duplicate(&mut ids, child.monitor_id)?;
        }
        group::children_first(&mut monitors);
        if ids
            .iter()
            .any(|id| tasks.get(id).is_some_and(|task| task.monitor.org_id != scope.org_id))
        {
            return Err(Error::NotFound);
        }
        let local_ids = monitors.iter().map(|monitor| monitor.id).collect();
        stop_missing(tasks, Some(scope), &local_ids).await;
        self.groups
            .lock()
            .expect("group index mutex")
            .reconcile_remote(scope.org_id, &local_ids, remote, now);
        for monitor in monitors {
            let assignment = desired.remove(&monitor.id);
            self.replace_task(tasks, monitor, assignment, Vec::new(), false).await?;
        }
        Ok(())
    }

    /// The group's current child-derived observation. None also covers a
    /// nonexistent group or missing data.
    pub fn group_observation(&self, scope: OrgScope, id: i64) -> Option<Status> {
        self.groups
            .lock()
            .expect("group index mutex")
            .observation(scope.org_id, id)
    }
}

impl Registry<AgentQueueSink> {
    pub fn new_agent(queue: impl AgentQueue, cap: usize, ctx: ProbeCtx, location: Location) -> Result<Self> {
        if matches!(location.kind, LocationKind::Local) {
            return Err(Error::NotFound);
        }
        Ok(Self::for_placement(
            Placement::Agent {
                location,
                queue: Arc::new(queue),
            },
            cap,
            ctx,
        ))
    }

    /// Start from an authenticated config reply when no location metadata is
    /// available. The phase 4 shared policy is the safe common baseline.
    pub fn new_baseline_agent(queue: impl AgentQueue, cap: usize, ctx: ProbeCtx, collector_id: i64) -> Result<Self> {
        Self::new_agent(
            queue,
            cap,
            ctx,
            Location {
                id: collector_id,
                kind: LocationKind::Shared { region: String::new() },
            },
        )
    }

    /// Replace the complete assignment set for this collector. Always
    /// recheck the running capabilities, even when the revision is unchanged.
    /// Call serially in config reply order because revisions are opaque.
    pub async fn reconcile_agent(
        &self,
        snapshot: ExecutionSnapshot,
        capabilities: &Capabilities,
    ) -> Result<Vec<UnavailableAssignment>> {
        let Placement::Agent { location, .. } = &self.placement else {
            return Err(Error::NotFound);
        };
        if location.id != snapshot.collector_id {
            return Err(Error::NotFound);
        }
        let mut unavailable = snapshot.unavailable;
        let mut ids = HashSet::new();
        let mut desired = Vec::new();
        for assignment in unavailable.iter() {
            reject_duplicate(&mut ids, assignment.monitor_id)?;
        }
        for assignment in snapshot.assignments {
            let settings = &assignment.settings;
            if matches!(location.kind, LocationKind::Private { owner } if owner.org_id != settings.org_id) {
                return Err(Error::NotFound);
            }
            reject_duplicate(&mut ids, settings.monitor_id)?;
            let prepared = assignment.runnable_monitor(location, capabilities).and_then(|monitor| {
                let rules = settings
                    .maintenance
                    .iter()
                    .map(ExecutionMaintenance::compile)
                    .collect::<Result<Vec<_>>>()
                    .map_err(|_| UnavailableReason::InvalidConfiguration)?;
                Ok((monitor, rules))
            });
            match prepared {
                Ok((monitor, rules)) => desired.push((
                    monitor,
                    AssignedSettings {
                        generation: settings.generation,
                        transport: settings.transport,
                        maintenance: assignment.settings.maintenance,
                    },
                    rules,
                )),
                Err(reason) => {
                    let kind = match assignment.probe.kind() {
                        Ok(kind) => KindName::try_from(kind.name().to_owned()).expect("stable probe kind"),
                        Err(name) => name.clone(),
                    };
                    unavailable.push(UnavailableAssignment {
                        monitor_id: settings.monitor_id,
                        generation: settings.generation,
                        kind,
                        reason,
                    });
                }
            }
        }
        let mut tasks = self.tasks.lock().await;
        let desired_ids = desired.iter().map(|(monitor, _, _)| monitor.id).collect();
        stop_missing(&mut tasks, None, &desired_ids).await;
        for (monitor, assignment, rules) in desired {
            self.replace_task(&mut tasks, monitor, Some(assignment), rules, false)
                .await?;
        }
        Ok(unavailable)
    }
}

fn reject_duplicate(ids: &mut HashSet<i64>, id: i64) -> Result<()> {
    if !ids.insert(id) {
        return Err(Error::Code("duplicate scheduled monitor"));
    }
    Ok(())
}

async fn stop_missing(tasks: &mut HashMap<i64, Running>, scope: Option<OrgScope>, desired: &HashSet<i64>) {
    let removed: Vec<_> = tasks
        .values_mut()
        .filter(|task| {
            !desired.contains(&task.monitor.id) && scope.is_none_or(|scope| scope.org_id == task.monitor.org_id)
        })
        .map(|task| {
            task.signal_stop();
            task.monitor.id
        })
        .collect();
    for id in removed {
        tasks.get_mut(&id).expect("stopping task is registered").finish().await;
        tasks.remove(&id);
    }
}
