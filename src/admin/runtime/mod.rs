//! Production wiring for the administration routes and background workers.

mod monitors;

use super::access::{self, Access};
use super::channels::OutboxDelivery;
use super::identity::{Identity, InvitationAcceptance, InvitationClaim};
use super::mail::{AccountMailQueue, MailWorker, SmtpTransport};
use super::maintenance::Resolver;
use super::AdminState;
use crate::crypto::Key;
use crate::engine::Registry;
use crate::error::{Context, Result};
use crate::http::{router_with_admin, router_with_phase3, AppState};
use crate::notify::Worker;
use crate::phase3::Phase3;
use crate::probe::ProbeCtx;
use crate::settings::Settings;
use crate::store::{Store, StoreSink};
use axum::{Extension, Router};
use monitors::Monitors;
use rusqlite::Transaction;
use std::sync::Arc;
use tokio::sync::watch;

pub struct Runtime {
    admin: AdminState,
    identity: Arc<Identity>,
    access: Arc<Access>,
    monitors: Arc<Monitors>,
    registry: Arc<Registry<StoreSink>>,
    notifications: Worker,
    mail: MailWorker,
    key: Key,
    keep_data_days: u16,
}

impl Runtime {
    pub async fn new(store: Store, key: Key, settings: &Settings, smtp: Option<SmtpTransport>) -> Result<Self> {
        let limits = store.engine_settings().await?;
        let maintenance = Arc::new(Resolver::new(store.clone()));
        let probes = ProbeCtx::new(key.clone()).or_code("cannot initialize probes")?;
        let registry = Arc::new(
            Registry::new(
                StoreSink::new(store.clone()),
                limits.max_concurrent_checks,
                probes.for_monitor(),
            )
            .with_maintenance(maintenance.clone()),
        );
        let access = Arc::new(Access::new(store.clone()));
        let identity = Arc::new(instance_identity(store.clone(), key.clone(), settings));
        let monitors = Arc::new(Monitors::new(
            store.clone(),
            key.clone(),
            registry.clone(),
            probes,
            maintenance.clone(),
        ));

        let mut admin = AdminState::new(store.clone()).with_security(key.clone(), settings.public_url.clone());
        admin.identity = identity.clone();
        admin.access = access.clone();
        admin.monitor_runtime = monitors.clone();
        admin.maintenance = maintenance;
        admin.mail_queue = Arc::new(AccountMailQueue::new(key.clone()));
        admin.channel_delivery = Arc::new(OutboxDelivery);

        let mail = MailWorker::new(store.clone(), key.clone(), settings.public_url.clone(), smtp.clone())?;
        let mut notifications = Worker::new(store, key.clone())?;
        if let Some(smtp) = smtp {
            notifications = notifications.with_smtp(smtp);
        }
        if let Some(base) = &settings.telegram_api {
            notifications = notifications.with_telegram_api(base.clone())?;
        }

        Ok(Self {
            admin,
            identity,
            access,
            monitors,
            registry,
            notifications,
            mail,
            key,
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

    pub fn registry(&self) -> &Arc<Registry<StoreSink>> {
        &self.registry
    }

    pub fn router(&self) -> Router {
        router_with_admin(
            AppState {
                store: self.admin.store.clone(),
            },
            self.admin.clone(),
        )
        .layer(Extension(self.identity.clone()))
        .layer(Extension(self.registry.clone()))
    }

    pub fn router_with_phase3(&self, phase3: &Phase3) -> Router {
        router_with_phase3(
            AppState {
                store: self.admin.store.clone(),
            },
            self.admin.clone(),
            phase3,
        )
        .layer(Extension(self.identity.clone()))
        .layer(Extension(self.registry.clone()))
    }

    pub async fn start_checks(&self) -> Result<()> {
        self.registry
            .start_all(self.admin.store.local_monitors(&self.key).await?)
            .await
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
            retention,
        );
    }
}

pub fn instance_identity(store: Store, key: Key, settings: &Settings) -> Identity {
    Identity::new(store, key, settings.trusted_proxies.clone()).with_invitations(Arc::new(Invitations))
}

struct Invitations;

impl InvitationAcceptance for Invitations {
    fn accept(&self, tx: &Transaction<'_>, claim: InvitationClaim<'_>) -> Result<bool> {
        access::accept_invitation(tx, claim.account_id, claim.verified_email, claim.code_digest, claim.now)
    }
}
