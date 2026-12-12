use super::{
    Clock, Manifest, PageKey, PublicDocuments, Publication, SnapshotProjection, SnapshotReader, SnapshotReport,
    SnapshotStorage, MAX_AGE_SECONDS, MAX_MANIFEST_BYTES, MAX_TIMESTAMP,
};
use crate::error::{Error, Result};
use crate::store::OrgScope;
use std::collections::{BTreeMap, VecDeque};
use std::future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};
use tokio::time::{self, MissedTickBehavior};

const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const PROJECTION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PENDING: usize = 256;

#[derive(Default)]
struct Pending {
    pages: BTreeMap<(i64, i64), i64>,
    rescan: bool,
}

/// Run one publisher per instance namespace. Readers may run separately.
pub struct SnapshotJob {
    source: Arc<dyn SnapshotProjection>,
    reader: Arc<SnapshotReader>,
    writer: AsyncMutex<()>,
    pending: Mutex<Pending>,
    wake: Notify,
}

impl SnapshotJob {
    pub fn new(source: Arc<dyn SnapshotProjection>, storage: Arc<dyn SnapshotStorage>, clock: Clock) -> Self {
        Self {
            reader: Arc::new(SnapshotReader::new(source.clone(), storage, clock)),
            source,
            writer: AsyncMutex::new(()),
            pending: Mutex::default(),
            wake: Notify::new(),
        }
    }

    pub fn reader(&self) -> Arc<SnapshotReader> {
        self.reader.clone()
    }

    pub fn report(&self) -> SnapshotReport {
        self.reader.report()
    }

    /// Called by the incident adapter after the write transaction commits.
    pub fn refresh_after_commit(&self, scope: OrgScope, page_id: i64, revision: i64) {
        let mut pending = self.pending.lock().expect("pending snapshot lock");
        let key = (scope.org_id, page_id);
        if pending.pages.len() >= MAX_PENDING && !pending.pages.contains_key(&key) {
            // Recover overflow by enumerating the committed publications again.
            pending.rescan = true;
        } else {
            let queued = pending.pages.entry(key).or_insert(revision);
            *queued = (*queued).max(revision);
        }
        self.wake.notify_one();
    }

    /// Refresh at startup and every minute. A commit can wake the worker between ticks.
    pub async fn run_scheduled(&self, mut shutdown: watch::Receiver<bool>) {
        let mut tick = time::interval(REFRESH_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut scheduled = VecDeque::new();
        loop {
            if *shutdown.borrow() || shutdown.has_changed().is_err() {
                return;
            }
            let (change, rescan, has_pending) = {
                let mut pending = self.pending.lock().expect("pending snapshot lock");
                (
                    pending.pages.pop_first(),
                    std::mem::take(&mut pending.rescan),
                    !pending.pages.is_empty(),
                )
            };
            if let Some(((org_id, page_id), revision)) = change {
                let key = PageKey {
                    scope: OrgScope { org_id },
                    page_id,
                };
                self.refresh(key, revision).await;
            }
            if rescan {
                scheduled = self.scheduled_pages().await;
            }
            if let Some(key) = scheduled.pop_front() {
                self.refresh(key, 0).await;
                continue;
            }

            let scan = tokio::select! {
                biased;
                _ = shutdown.wait_for(|stop| *stop) => return,
                _ = tick.tick() => true,
                _ = self.wake.notified() => false,
                _ = future::ready(()), if has_pending => false,
            };
            if scan {
                scheduled = self.scheduled_pages().await;
            }
        }
    }

    async fn scheduled_pages(&self) -> VecDeque<PageKey> {
        match time::timeout(PROJECTION_TIMEOUT, self.source.published_pages()).await {
            Ok(Ok(pages)) => pages.into(),
            _ => {
                self.record_failure("cannot list pages for snapshots");
                VecDeque::new()
            }
        }
    }

    async fn refresh(&self, key: PageKey, minimum_revision: i64) {
        let _writer = self.writer.lock().await;
        let generated_at = (self.reader.clock)();
        match time::timeout(PROJECTION_TIMEOUT, self.source.capture(key, generated_at)).await {
            Ok(Ok(Some(projection))) if projection.publication.revision() >= minimum_revision => {
                let _ = self
                    .publish(&projection.publication, projection.documents, generated_at)
                    .await;
            }
            Ok(Ok(None)) => {}
            Ok(Ok(Some(_))) => self.record_failure("committed snapshot revision is not visible"),
            _ => self.record_failure("cannot capture public snapshot projection"),
        }
    }

    pub async fn publish_revision(
        &self,
        publication: &Publication,
        documents: PublicDocuments,
        generated_at: i64,
    ) -> Result<()> {
        let _writer = self.writer.lock().await;
        self.publish(publication, documents, generated_at).await
    }

    async fn publish(&self, publication: &Publication, documents: PublicDocuments, generated_at: i64) -> Result<()> {
        let result = self.stage_and_commit(publication, documents, generated_at).await;
        match &result {
            Ok(()) => self.reader.report.lock().expect("snapshot report lock").last_success_at = Some(generated_at),
            Err(Error::Code(error)) => self.record_failure(error),
            Err(_) => self.record_failure("snapshot publication failed"),
        }
        result
    }

    async fn stage_and_commit(
        &self,
        publication: &Publication,
        documents: PublicDocuments,
        generated_at: i64,
    ) -> Result<()> {
        self.check_age(generated_at)?;
        let (manifest, bundle) = Manifest::build(publication, documents, generated_at)?;
        let index = serde_json::to_vec(&manifest).map_err(|_| Error::Code("cannot encode snapshot manifest"))?;
        if index.len() > MAX_MANIFEST_BYTES {
            return Err(Error::Code("snapshot manifest exceeds size limit"));
        }
        self.reader
            .storage
            .stage_generation(publication, manifest.generation, bundle)
            .await
            .map_err(|_| Error::Code("snapshot generation upload failed"))?;
        self.check_age(generated_at)?;
        self.reader
            .storage
            .commit_manifest(publication, index.into())
            .await
            .map_err(|_| Error::Code("snapshot manifest upload failed"))
    }

    fn check_age(&self, generated_at: i64) -> Result<()> {
        let now = (self.reader.clock)();
        if !(0..=MAX_TIMESTAMP).contains(&generated_at) || now < generated_at || now >= generated_at + MAX_AGE_SECONDS {
            return Err(Error::Code("snapshot has an invalid generation time"));
        }
        Ok(())
    }

    fn record_failure(&self, error: &'static str) {
        let mut report = self.reader.report.lock().expect("snapshot report lock");
        report.last_publish_failure_at = Some((self.reader.clock)());
        report.last_publish_error = Some(error);
        tracing::warn!(error, "snapshot publication failed");
    }
}
