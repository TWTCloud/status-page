//! Runtime assembly for published status pages and their background projections.

use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::http::admin::mail::SmtpTransport;
use crate::page_domains::{CustomDomains, PageDomains};
use crate::public_json::PublicIngress;
use crate::public_snapshot::{Clock, SnapshotJob, SnapshotProjection, SnapshotReport, SnapshotStorage};
use crate::store::incidents::{DraftObserver, IncidentRepo, Ports};
use crate::store::pages::{PageRepo, ServedDomains};
use crate::store::public_status::PublicStatusRepo;
use crate::store::{Phase3Store, Store};
use crate::subscribers::{Deliveries, Next, Subscribers};
use crate::supplier_status::READS_PER_ORGANIZATION;
use crate::target_policy::Targets;
use futures_util::stream::{self, FuturesUnordered};
use futures_util::StreamExt;
use ipnet::IpNet;
use std::collections::HashSet;
use std::num::NonZeroU16;
use std::sync::atomic::AtomicI64;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use url::Url;

pub struct Phase3 {
    pub(crate) pages: PageRepo,
    pub(crate) incidents: IncidentRepo,
    pub(crate) public: PublicStatusRepo,
    pub(crate) ingress: PublicIngress,
    pub(crate) snapshots: Option<Arc<SnapshotJob>>,
    pub(crate) domains: Option<PageDomains>,
    observer: DraftObserver,
    store: Store,
    key: Key,
    smtp: Option<SmtpTransport>,
    /// The last organisation whose news was queued: the next round starts after it.
    announced: Arc<AtomicI64>,
    clock: Clock,
}

impl Phase3 {
    pub fn new(
        store: Store,
        key: &Key,
        origin: Url,
        trusted_proxies: Vec<IpNet>,
        snapshot_storage: Option<Arc<dyn SnapshotStorage>>,
        clock: Clock,
    ) -> Result<Self> {
        Self::with_shell_origin(store, key, origin, None, trusted_proxies, snapshot_storage, clock)
    }

    /// Like `new`, with page links published on `shell_origin` when the page
    /// files are hosted there and `origin` serves only the public data.
    pub fn with_shell_origin(
        store: Store,
        key: &Key,
        origin: Url,
        shell_origin: Option<Url>,
        trusted_proxies: Vec<IpNet>,
        snapshot_storage: Option<Arc<dyn SnapshotStorage>>,
        clock: Clock,
    ) -> Result<Self> {
        let adapter = Arc::new(Phase3Store::default());
        let pages = PageRepo::new(store.clone(), key.clone(), adapter.clone());
        let incidents = IncidentRepo::new(
            store.clone(),
            Ports {
                pages: adapter.clone(),
                audit: adapter.clone(),
                snapshots: adapter.clone(),
                maintenance: adapter.clone(),
            },
        );
        let public =
            PublicStatusRepo::new(store.clone(), incidents.clone(), origin)?.with_shell_origin(shell_origin)?;
        let snapshots = snapshot_storage.map(|storage| {
            let job = Arc::new(SnapshotJob::new(Arc::new(public.clone()), storage, clock.clone()));
            let _ = adapter.snapshot_job.set(Arc::downgrade(&job));
            job
        });
        let ingress = PublicIngress::new(trusted_proxies, NonZeroU16::new(180).unwrap()).with_clock({
            let clock = clock.clone();
            move || clock()
        });
        let observer = DraftObserver::new(incidents.clone(), adapter);
        Ok(Self {
            pages,
            incidents,
            public,
            ingress,
            snapshots,
            domains: None,
            observer,
            store,
            key: key.clone(),
            smtp: None,
            announced: Arc::default(),
            clock,
        })
    }

    /// Let visitors subscribe by email. Without a relay, no page offers it.
    pub fn with_mail(mut self, smtp: Option<SmtpTransport>) -> Self {
        self.public = self.public.with_mail(smtp.is_some());
        self.smtp = smtp;
        self
    }

    pub(crate) fn subscribers(&self) -> Subscribers {
        Subscribers::new(
            self.store.clone(),
            self.key.clone(),
            self.public.clone(),
            self.pages.clone(),
            self.clock.clone(),
            self.smtp.is_some(),
        )
    }

    fn deliveries(&self) -> Option<Deliveries> {
        let smtp = self.smtp.clone()?;
        Some(Deliveries::new(self.subscribers(), smtp))
    }

    /// Send the messages that are due to the subscribers of the pages.
    pub async fn deliver_once(&self) -> Result<()> {
        if let Some(deliveries) = self.deliveries() {
            while deliveries.run_once().await? == Next::More {}
        }
        Ok(())
    }

    /// Serve pages on the names their organisations have proved, and nothing on any other.
    pub fn with_custom_domains(mut self, custom: CustomDomains) -> Self {
        self.public = self.public.with_host_bindings(Arc::new(ServedDomains));
        self.domains = Some(PageDomains::new(self.pages.clone(), custom, self.clock.clone()));
        self
    }

    pub async fn check_domains_once(&self) -> Result<()> {
        match &self.domains {
            Some(domains) => domains.check_due().await,
            None => Ok(()),
        }
    }

    pub fn snapshot_report(&self) -> Option<SnapshotReport> {
        self.snapshots.as_ref().map(|job| job.reader().report())
    }

    pub async fn reconcile_drafts(&self) -> Result<()> {
        for (scope, page, component) in Phase3Store::draft_targets(&self.store).await? {
            match self.observer.reconcile(&scope, page, component, 100).await {
                Ok(_) | Err(Error::NotFound) => {}
                // One service must not stop the others from being followed.
                Err(error) => tracing::warn!(%error, page, component, "cannot follow a service of a page"),
            }
        }
        Ok(())
    }

    /// Follow the checks, then publish what the rules of each page allow.
    pub async fn follow_incidents(&self) -> Result<()> {
        self.reconcile_drafts().await?;
        let now = (self.clock)();
        for (scope, page, component) in self.incidents.changes_of_speed().await? {
            if let Err(error) = self.incidents.reconcile_speed(&scope, page, component, now).await {
                tracing::warn!(%error, page, component, "cannot follow the speed of a service of a page");
            }
        }
        for (scope, page) in self.incidents.automated_pages().await? {
            // One page must not silence the others.
            if let Err(error) = self.incidents.advance(&scope, page, now).await {
                tracing::warn!(%error, page, "cannot advance the automatic incidents of a page");
            }
        }
        self.subscribers().announce(now, &self.announced).await
    }

    pub async fn publish_snapshots_once(&self) -> Result<()> {
        let job = self.snapshots.as_ref().ok_or(Error::Code("snapshots are disabled"))?;
        let now = (self.clock)();
        for key in self.public.published_pages().await? {
            if let Some(copy) = self.public.capture(key, now).await? {
                job.publish_revision(&copy.publication, copy.documents, now).await?;
            }
        }
        Ok(())
    }

    pub async fn run(&self, shutdown: watch::Receiver<bool>, targets: Targets) {
        let snapshots = async {
            if let Some(job) = &self.snapshots {
                job.run_scheduled(shutdown.clone()).await;
            }
        };
        let domains = async {
            if let Some(domains) = &self.domains {
                domains.run(shutdown.clone()).await;
            }
        };
        let deliveries = async {
            if let Some(deliveries) = self.deliveries() {
                deliveries.run(shutdown.clone()).await;
            }
        };
        tokio::join!(
            self.run_observer(shutdown.clone()),
            self.run_suppliers(shutdown.clone(), targets),
            snapshots,
            domains,
            deliveries,
        );
    }

    async fn run_suppliers(&self, mut shutdown: watch::Receiver<bool>, targets: Targets) {
        let (suppliers, targets) = (&self.public.suppliers, &targets);
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reading = HashSet::new();
        let mut rounds = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                // Drops the lock of the channel, which must not be held while the addresses are read.
                _ = async { drop(shutdown.wait_for(|stop| *stop).await) } => return,
                Some(org_id) = rounds.next() => {
                    reading.remove(&org_id);
                }
                _ = tick.tick() => {
                    let shown = match self.public.supplier_urls().await {
                        Ok(shown) => shown,
                        Err(error) => {
                            tracing::warn!(%error, "cannot list status suppliers");
                            continue;
                        }
                    };
                    suppliers.keep_only(&shown);
                    // Each organisation keeps its own pace: slow suppliers delay only its pages.
                    for (org_id, urls) in shown {
                        if reading.insert(org_id) {
                            rounds.push(async move {
                                stream::iter(urls)
                                    .for_each_concurrent(READS_PER_ORGANIZATION, |url| async move {
                                        suppliers.refresh(&url, org_id, targets).await;
                                    })
                                    .await;
                                org_id
                            });
                        }
                    }
                }
            }
        }
    }

    async fn run_observer(&self, mut shutdown: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.wait_for(|stop| *stop) => return,
                _ = tick.tick() => {}
            }
            if let Err(error) = self.follow_incidents().await {
                tracing::warn!(%error, "cannot follow the incidents of status pages");
            }
        }
    }
}
