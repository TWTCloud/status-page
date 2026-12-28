//! Production wiring for the administration routes and background workers.

mod monitors;

use super::access::{self, Access};
use super::channels::OutboxDelivery;
use super::identity::{Identity, InvitationAcceptance, InvitationClaim, Providers};
use super::mail::{AccountMailQueue, MailWorker, SmtpTransport};
use super::maintenance::Resolver;
use super::platform;
use super::AdminState;
use crate::clock;
use crate::collector_contract::{ScopedAssignment, OFFLINE_AFTER_S};
use crate::crypto::Key;
use crate::engine::{
    Beat, Checkpoint, LocalAssignment, LocalProbeResults, Notify, Registry, RemoteChild, ServerPlacementSource,
    ServerSnapshot,
};
use crate::error::{Context, Result};
use crate::http::{router_with_admin, router_with_collectors, AppState};
use crate::notify::Worker;
use crate::phase3::Phase3;
use crate::platform_control::PlatformControl;
use crate::probe::{ProbeCtx, TlsInfo};
use crate::public_snapshot::Clock;
use crate::settings::{SettingSource, Settings};
use crate::store::collectors::{assignment_in, remote_observation_in, CollectorStore};
use crate::store::{monitors::list_active_local_in, OrgScope, Store, StoreSink};
use crate::target_policy::Targets;
use async_trait::async_trait;
use axum::{Extension, Router};
use monitors::Monitors;
use one_auth::AuthSettings;
use rusqlite::Transaction;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Notify as Wake};
use tokio::time::{self, MissedTickBehavior};

const TARGET_POLICY_INTERVAL: Duration = Duration::from_secs(10);

pub struct Runtime {
    admin: AdminState,
    platform_control: Option<PlatformControl>,
    identity: Arc<Identity>,
    access: Arc<Access>,
    monitors: Arc<Monitors>,
    registry: Arc<Registry<StoreSink>>,
    domain_probes: ProbeCtx,
    collectors: Arc<CollectorStore>,
    placements: Arc<Placements>,
    collector_changed: Arc<Wake>,
    notifications: Worker,
    mail: MailWorker,
    keep_data_days: u16,
}

impl Runtime {
    pub async fn new(store: Store, key: Key, settings: &Settings, smtp: Option<SmtpTransport>) -> Result<Self> {
        Self::new_with_auth(store, key, settings, smtp, &settings.auth_settings()?).await
    }

    pub async fn new_with_auth(
        store: Store,
        key: Key,
        settings: &Settings,
        smtp: Option<SmtpTransport>,
        auth: &AuthSettings,
    ) -> Result<Self> {
        let collectors = CollectorStore::new(store.clone(), key.clone());
        let providers = Providers::new(auth)?;
        Self::assemble(store, key, settings, smtp, providers, Arc::new(clock::now), collectors).await
    }

    #[doc(hidden)]
    pub async fn new_with_clock(
        store: Store,
        key: Key,
        settings: &Settings,
        smtp: Option<SmtpTransport>,
        clock: Clock,
    ) -> Result<Self> {
        let now = clock.clone();
        let collectors = CollectorStore::with_clock(store.clone(), key.clone(), move || now());
        let providers = identity_providers(settings)?;
        Self::assemble(store, key, settings, smtp, providers, clock, collectors).await
    }

    async fn assemble(
        store: Store,
        key: Key,
        settings: &Settings,
        smtp: Option<SmtpTransport>,
        providers: Providers,
        clock: Clock,
        collectors: CollectorStore,
    ) -> Result<Self> {
        let limits = store.engine_settings().await?;
        let local = store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT id FROM location WHERE org_id IS NULL AND kind = 'local'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await?;
        let sink = StoreSink::new(store.clone());
        let placements = Arc::new(Placements {
            store: store.clone(),
            key: key.clone(),
            clock: clock.clone(),
        });
        let maintenance = Arc::new(Resolver::new(store.clone()));
        let targets = Targets::default();
        targets.refresh(&store).await?;
        let probes = ProbeCtx::new(key.clone())
            .or_code("cannot initialize probes")?
            .with_targets(targets.clone());
        let domain_probes = probes.for_monitor();
        let registry = Arc::new(
            Registry::new(sink.clone(), limits.max_concurrent_checks, probes.for_monitor())
                .with_maintenance(maintenance.clone())
                .with_local_results(local, Arc::new(LocalResults(sink)))
                .with_server_placement_source(placements.clone()),
        );
        let access = Arc::new(Access::new(store.clone()));
        let oidc_configured = providers.has_oidc();
        let identity = Arc::new(instance_identity(store.clone(), key.clone(), settings).with_providers(providers));
        let monitors = Arc::new(Monitors::new(
            store.clone(),
            key.clone(),
            registry.clone(),
            probes,
            maintenance.clone(),
        ));

        let collectors = Arc::new(collectors);
        let mut admin = AdminState::new(store.clone())
            .with_security(key.clone(), settings.public_url.clone())
            .with_clock(move || clock());
        admin.identity = identity.clone();
        admin.access = access.clone();
        admin.monitor_runtime = monitors.clone();
        admin.maintenance = maintenance;
        admin.mail_queue = Arc::new(AccountMailQueue::new(key.clone()));
        admin.channel_delivery = Arc::new(OutboxDelivery);
        admin.collectors = collectors.clone();
        admin.smtp_configured = smtp.is_some();
        admin.oidc_configured = oidc_configured;
        admin.targets = targets.clone();

        let mail = MailWorker::new(store.clone(), key.clone(), settings.public_url.clone(), smtp.clone())?;
        let mut notifications = Worker::new(store, key.clone())?
            .with_targets(targets)
            .with_public_url(settings.public_url.clone());
        if let Some(smtp) = smtp {
            notifications = notifications.with_smtp(smtp);
        }
        if let Some(base) = &settings.telegram_api {
            notifications = notifications.with_telegram_api(base.clone())?;
        }

        Ok(Self {
            admin,
            platform_control: None,
            identity,
            access,
            monitors,
            registry,
            domain_probes,
            collectors,
            placements,
            collector_changed: Arc::new(Wake::new()),
            notifications,
            mail,
            keep_data_days: limits.keep_data_days,
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn with_shutdown(mut self, stop: watch::Receiver<bool>) -> Self {
        self.admin.set_shutdown(stop);
        self
    }

    pub fn with_public_url_source(mut self, source: SettingSource) -> Self {
        self.admin.public_url_configured = source != SettingSource::Default;
        self
    }

    pub fn registry(&self) -> &Arc<Registry<StoreSink>> {
        &self.registry
    }

    pub fn targets(&self) -> &Targets {
        &self.admin.targets
    }

    pub fn with_platform_control(mut self, control: PlatformControl) -> Self {
        self.admin.platform_settings_available = true;
        self.platform_control = Some(control);
        self
    }

    pub fn with_updates(mut self, updates: crate::updates::UpdateService) -> Self {
        self.admin = self.admin.with_updates(updates);
        self
    }

    fn router_extensions(&self, router: Router) -> Router {
        let router = router
            .layer(Extension(self.identity.clone()))
            .layer(Extension(self.registry.clone()));
        match &self.platform_control {
            Some(control) => router.layer(Extension(control.clone())),
            None => router,
        }
    }

    pub fn router(&self) -> Router {
        self.router_extensions(router_with_admin(
            AppState {
                store: self.admin.store.clone(),
            },
            self.admin.clone(),
        ))
    }

    pub fn router_with_phase3(&self, phase3: &Phase3) -> Result<Router> {
        Ok(self.router_extensions(router_with_collectors(
            AppState {
                store: self.admin.store.clone(),
            },
            self.admin.clone(),
            phase3,
            self.collectors.clone(),
            self.collector_changed.clone(),
        )?))
    }

    pub async fn start_checks(&self) -> Result<()> {
        let organisations = self
            .admin
            .store
            .read(|conn| {
                let mut query = conn.prepare("SELECT id FROM organization WHERE suspended_at IS NULL ORDER BY id")?;
                let ids = query
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok(ids)
            })
            .await?;
        for org_id in organisations {
            self.registry.refresh_server_placement(OrgScope { org_id }).await?;
        }
        Ok(())
    }

    pub async fn run_workers(self, stop: watch::Receiver<bool>) {
        let mut stop_retention = stop.clone();
        let retention = async {
            tokio::select! {
                _ = stop_retention.wait_for(|requested| *requested) => {}
                _ = crate::engine::retention::run(StoreSink::new(self.admin.store.clone()), self.keep_data_days) => {}
            }
        };
        tokio::join!(
            self.notifications.run(stop.clone()),
            self.mail.run(stop.clone()),
            (*self.access).clone().run_audit_retention(stop.clone()),
            self.monitors.retry(stop.clone()),
            crate::store::domain::run(
                &self.admin.store,
                &self.placements.key,
                &self.domain_probes,
                &self.placements.clock,
                stop.clone()
            ),
            follow_target_policy(&self.admin, stop.clone()),
            self.placements
                .run(&self.registry, &self.collectors, &self.collector_changed, stop.clone()),
            retention,
        );
    }
}

/// The share of the server in the limit of a host depends on the active shared collectors.
async fn follow_target_policy(admin: &AdminState, mut stop: watch::Receiver<bool>) {
    let mut ticks = time::interval(TARGET_POLICY_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|requested| *requested) => return,
            _ = ticks.tick() => {}
        }
        if admin.targets.refresh(&admin.store).await.is_err() {
            tracing::warn!("cannot read the target policy");
        }
    }
}

impl Placements {
    async fn run(
        &self,
        registry: &Registry<StoreSink>,
        collectors: &CollectorStore,
        changed: &Wake,
        mut stop: watch::Receiver<bool>,
    ) {
        let mut ticks = time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut previous = BTreeMap::new();
        loop {
            let scan = tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return,
                _ = ticks.tick() => true,
                _ = changed.notified() => false,
            };
            let now = (self.clock)();
            if scan && collectors.scan_offline(now).await.is_err() {
                tracing::warn!("collector offline scan failed");
            }
            let Ok(mut current) = self.revisions(now).await else {
                tracing::warn!("cannot read remote group observations");
                continue;
            };
            let changed: BTreeSet<_> = previous.keys().chain(current.keys()).copied().collect();
            for org_id in changed {
                if previous.get(&org_id) != current.get(&org_id)
                    && registry.refresh_server_placement(OrgScope { org_id }).await.is_err()
                {
                    // Retain the old revision so a failed refresh is retried.
                    tracing::warn!("remote group reconciliation failed");
                    if let Some(old) = previous.remove(&org_id) {
                        current.insert(org_id, old);
                    } else {
                        current.remove(&org_id);
                    }
                }
            }
            previous = current;
        }
    }
}

struct LocalResults(StoreSink);

#[async_trait]
impl LocalProbeResults for LocalResults {
    async fn is_current(&self, assignment: ScopedAssignment) -> Result<bool> {
        self.0.is_current_local(assignment).await
    }

    async fn restore(&self, assignment: ScopedAssignment) -> Result<Checkpoint> {
        self.0.restore_local_assignment(assignment).await
    }

    async fn record(
        &self,
        assignment: ScopedAssignment,
        beat: Beat,
        notify: Option<Notify>,
        tls: Option<TlsInfo>,
    ) -> Result<()> {
        self.0.record_local_assignment(assignment, beat, notify, tls).await
    }
}

struct Placements {
    store: Store,
    key: Key,
    clock: Clock,
}

const REMOTE_LOCATIONS: &str = " FROM monitor m JOIN location l ON l.id = m.location_id AND l.kind = 'agent'
      JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL";
const REMOTE_GROUP_MEMBERS: &str =
    " WHERE m.active = 1 AND m.parent IS NOT NULL AND (l.org_id IS NULL OR l.org_id = m.org_id)";

// An ordinary contact renewal doesn't change a group. A new watermark, a
// missed deadline, or a suspended location must all trigger reconciliation.
#[derive(PartialEq, Eq)]
struct RemoteRevision {
    id: i64,
    parent: i64,
    generation: i64,
    observed_at: Option<i64>,
    status: Option<u8>,
    interrupted_at: Option<i64>,
    online: bool,
    suspended: bool,
}

impl Placements {
    async fn revisions(&self, now: i64) -> Result<BTreeMap<i64, Vec<RemoteRevision>>> {
        self.store
            .read(move |conn| {
                let mut query = conn.prepare(&format!(
                    "SELECT m.org_id, m.id, m.parent, m.assignment_generation,
                        x.observed_at, x.status, x.interrupted_at, coalesce(c.last_contact_at > ?1, 0),
                        l.suspended_at IS NOT NULL{REMOTE_LOCATIONS}
                 LEFT JOIN collector_contact c ON c.collector_id = l.id
                 LEFT JOIN collector_observation x ON x.org_id = m.org_id AND x.monitor_id = m.id
                     AND x.generation = m.assignment_generation{REMOTE_GROUP_MEMBERS}
                 ORDER BY m.org_id, m.id"
                ))?;
                let rows = query.query_map([now.saturating_sub(OFFLINE_AFTER_S)], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        RemoteRevision {
                            id: row.get(1)?,
                            parent: row.get(2)?,
                            generation: row.get(3)?,
                            observed_at: row.get(4)?,
                            status: row.get(5)?,
                            interrupted_at: row.get(6)?,
                            online: row.get(7)?,
                            suspended: row.get(8)?,
                        },
                    ))
                })?;
                let mut revisions: BTreeMap<i64, Vec<RemoteRevision>> = BTreeMap::new();
                for row in rows {
                    let (org_id, revision) = row?;
                    revisions.entry(org_id).or_default().push(revision);
                }
                Ok(revisions)
            })
            .await
    }
}

#[async_trait]
impl ServerPlacementSource for Placements {
    async fn read(&self, scope: OrgScope) -> Result<ServerSnapshot> {
        let key = self.key.clone();
        self.store.read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut snapshot = ServerSnapshot { local: Vec::new(), remote: Vec::new() };
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM organization WHERE id = ?1 AND suspended_at IS NULL)",
                [scope.org_id], |row| row.get(0),
            )?;
            if !active {
                return Ok(snapshot);
            }
            for monitor in list_active_local_in(&scope, &tx, &key)? {
                let assignment = assignment_in(&tx, scope, monitor.id)?;
                snapshot.local.push(LocalAssignment { transport: monitor.kind.transport(), monitor, generation: assignment.generation });
            }
            let mut query = tx.prepare(&format!(
                "SELECT m.id, m.parent, l.suspended_at IS NOT NULL{REMOTE_LOCATIONS}{REMOTE_GROUP_MEMBERS} AND m.org_id = ?1"
            ))?;
            let rows = query.query_map([scope.org_id], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, bool>(2)?)))?;
            for row in rows {
                let (monitor_id, parent, suspended) = row?;
                let observation = if suspended {
                    None
                } else {
                    Some(remote_observation_in(&tx, scope, monitor_id)?)
                };
                let generation = match observation {
                    Some(observation) => observation.generation,
                    None => assignment_in(&tx, scope, monitor_id)?.generation,
                };
                snapshot.remote.push(RemoteChild {
                    monitor_id, parent, generation,
                    last_contact: observation.and_then(|row| row.last_contact_at),
                    observation: observation.and_then(|row| row.sample),
                    interrupted_at: observation.and_then(|row| row.interrupted_at),
                });
            }
            Ok(snapshot)
        }).await
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }
}

/// Password sign-in and invitations only: `create-admin` keeps working whatever the `auth` settings.
pub fn instance_identity(store: Store, key: Key, settings: &Settings) -> Identity {
    Identity::new(store, key, settings.trusted_proxies.clone()).with_invitations(Arc::new(Invitations))
}

/// The identity providers and trusted proxy of the settings, checked without network access.
pub fn identity_providers(settings: &Settings) -> Result<Providers> {
    Providers::new(&settings.auth_settings()?)
}

struct Invitations;

impl InvitationAcceptance for Invitations {
    fn accept(&self, tx: &Transaction<'_>, claim: InvitationClaim<'_>) -> Result<bool> {
        if platform::accept_invitation(tx, &claim)? {
            return Ok(true);
        }
        access::accept_invitation(tx, claim.account_id, claim.verified_email, claim.code_digest, claim.now)
    }
}
