use super::super::contract::{AdapterFuture, MaintenanceLookup, MonitorRuntime, TestProbe};
use crate::clock;
use crate::crypto::Key;
use crate::engine::{self, Registry};
use crate::error::{Error, Result};
use crate::monitor::{Kind, Monitor};
use crate::probe::{Failure, ProbeCtx, Verdict};
use crate::store::{monitors::active_local_for_reconciliation, OrgScope, Store, StoreSink};
use crate::target_policy::HOST_BUSY;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Mutex, Semaphore};
use tokio::time::{self, MissedTickBehavior};

pub(super) struct Monitors {
    store: Store,
    key: Key,
    registry: Arc<Registry<StoreSink>>,
    maintenance: Arc<dyn MaintenanceLookup>,
    pending: Mutex<BTreeMap<i64, BTreeSet<i64>>>,
    tests: Semaphore,
}

impl Monitors {
    pub(super) fn new(
        store: Store,
        key: Key,
        registry: Arc<Registry<StoreSink>>,
        _probes: ProbeCtx,
        maintenance: Arc<dyn MaintenanceLookup>,
    ) -> Self {
        Self {
            store,
            key,
            registry,
            maintenance,
            pending: Mutex::default(),
            tests: Semaphore::new(4),
        }
    }

    async fn apply(&self, scope: OrgScope, ids: &mut BTreeSet<i64>) -> Result<()> {
        if self.registry.has_server_placement_source() {
            self.registry.refresh_server_placement(scope).await?;
            ids.clear();
            return Ok(());
        }
        let mut committed = active_local_for_reconciliation(scope, &self.store, &self.key, ids).await?;
        let active: BTreeSet<_> = committed.iter().map(|monitor| monitor.id).collect();
        for id in ids.difference(&active) {
            self.registry.stop_scoped(scope, *id).await;
        }
        ids.retain(|id| active.contains(id));

        engine::group::children_first(&mut committed);
        let mut result = Ok(());
        for monitor in committed {
            let id = monitor.id;
            match self.registry.reconcile_monitor(monitor).await {
                Ok(()) => {
                    ids.remove(&id);
                }
                Err(error) => result = Err(error),
            }
        }
        result
    }

    pub(super) async fn retry(&self, mut stop: watch::Receiver<bool>) {
        let mut ticks = time::interval(Duration::from_secs(2));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return,
                _ = ticks.tick() => {}
            }
            let mut pending = self.pending.lock().await;
            for (&org_id, ids) in pending.iter_mut() {
                if self.apply(OrgScope { org_id }, ids).await.is_err() {
                    tracing::warn!("monitor reconciliation retry failed");
                }
            }
            pending.retain(|_, ids| !ids.is_empty());
        }
    }
}

impl MonitorRuntime for Monitors {
    fn reconcile(&self, scope: OrgScope, monitor_ids: Vec<i64>) -> AdapterFuture<'_, ()> {
        Box::pin(async move {
            if monitor_ids.is_empty() {
                return Ok(());
            }
            // Serialize the read together with task replacement. A request
            // that committed earlier can arrive here after a later request.
            let mut pending = self.pending.lock().await;
            let ids = pending.entry(scope.org_id).or_default();
            ids.extend(monitor_ids);
            let result = self.apply(scope, ids).await;
            if ids.is_empty() {
                pending.remove(&scope.org_id);
            }
            result
        })
    }

    fn test_now(&self, scope: OrgScope, monitor: Monitor) -> AdapterFuture<'_, TestProbe> {
        Box::pin(async move {
            if monitor.org_id != scope.org_id || matches!(monitor.kind, Kind::Push | Kind::Group | Kind::Domain(_)) {
                return Err(Error::NotFound);
            }
            let probes = self.registry.test_probe_context(&monitor)?;
            let _slot = self
                .tests
                .try_acquire()
                .map_err(|_| Error::Code("monitor tests busy"))?;
            let limit = Duration::from_secs(u64::from(monitor.timing.timeout.min(30)));
            let attempt = time::timeout(limit, async {
                let skipped = |code| TestProbe {
                    up: false,
                    code,
                    ping_ms: None,
                };
                if self.maintenance.in_maintenance(scope, monitor.id, clock::now()).await? {
                    return Ok(skipped("maintenance"));
                }
                // The person waits for an answer: a full host is told at once.
                if !probes.claim_hosts(&monitor.kind) {
                    return Ok(skipped(HOST_BUSY));
                }
                let result = match engine::check(&monitor, &probes).await {
                    Err(Error::Code(HOST_BUSY)) => return Ok(skipped(HOST_BUSY)),
                    result => result?,
                };
                let up = result.verdict == Verdict::Up;
                let phase5 =
                    crate::collector_contract::phase5_configuration(monitor.kind.name(), monitor.kind.transport());
                Ok(TestProbe {
                    up,
                    code: if up {
                        "ok"
                    } else if result.msg == Failure::TargetNotAllowed.message() {
                        Failure::TargetNotAllowed.test_code()
                    } else if phase5 && result.msg == Failure::Timeout.message() {
                        Failure::Timeout.test_code()
                    } else {
                        "failed"
                    },
                    ping_ms: result.ping_ms,
                })
            })
            .await;
            attempt.unwrap_or(Ok(TestProbe {
                up: false,
                code: "timeout",
                ping_ms: None,
            }))
        })
    }
}
