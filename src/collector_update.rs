//! What a collector does with the version its server asks for: replace its own container or
//! package, and tell the server when it could not.

use crate::apt;
use crate::collector_contract::UpdateFailure;
use crate::error::{Error, Result};
use crate::update_docker::{self, UpdateProgress, UpdateStage};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::task::JoinHandle;

const ORDER: &str = "collector-order.json";

/// The part of an update that needs the Docker Engine, or the update service of a package.
#[async_trait]
pub trait Replacement: Send + Sync + 'static {
    /// Download the official image of a release and give the reference that names it.
    async fn image(&self, version: &str) -> Result<String>;
    /// Start replacing this container with that image, recording the progress on disk.
    async fn start(&self, image: &str) -> Result<()>;
    fn progress(&self) -> Option<UpdateProgress>;
}

struct Engine {
    data_dir: PathBuf,
}

#[async_trait]
impl Replacement for Engine {
    async fn image(&self, version: &str) -> Result<String> {
        update_docker::release_image(version).await
    }

    async fn start(&self, image: &str) -> Result<()> {
        let digest = image
            .split_once('@')
            .ok_or(Error::Code("invalid Docker image reference"))?
            .1;
        update_docker::launch(&self.data_dir, image, digest).await
    }

    fn progress(&self) -> Option<UpdateProgress> {
        update_docker::progress(&self.data_dir)
    }
}

/// A collector installed from a package: its update service installs what the source offers.
struct Packaged(apt::Paths);

#[async_trait]
impl Replacement for Packaged {
    async fn image(&self, version: &str) -> Result<String> {
        let report = self.0.check().await?;
        let channel = self.0.read_source().ok_or(Error::Code("APT source missing"))?.channel;
        report
            .upgrade
            .filter(|package| apt::release_version(package, channel).as_deref() == Some(version))
            .ok_or(Error::Code("the APT source does not offer this version"))
    }

    async fn start(&self, image: &str) -> Result<()> {
        self.0.install(image).await
    }

    fn progress(&self) -> Option<UpdateProgress> {
        let report = self.0.install_report()?;
        Some(UpdateProgress {
            stage: match report.stage {
                apt::Stage::Preparing => UpdateStage::Preparing,
                apt::Stage::Installing => UpdateStage::Recreating,
                apt::Stage::CheckingHealth => UpdateStage::CheckingHealth,
                apt::Stage::Succeeded => UpdateStage::Succeeded,
                apt::Stage::Failed => UpdateStage::Failed,
            },
            target: report.version,
            // The reasons a server can word are those of a container.
            reason: None,
        })
    }
}

/// Kept on disk because the container that reports the outcome is not the one that started.
#[derive(Clone, Serialize, Deserialize)]
struct Order {
    version: String,
    /// What the replacement started with; absent when it never started.
    image: Option<String>,
}

struct Tracked {
    order: Order,
    /// This process acted on the order, so hearing it again changes nothing.
    ours: bool,
    downloading: bool,
}

#[derive(Clone)]
pub struct CollectorUpdate {
    state: PathBuf,
    current: Arc<str>,
    replacement: Arc<dyn Replacement>,
    tracked: Arc<Mutex<Option<Tracked>>>,
}

impl CollectorUpdate {
    /// Nothing when this collector cannot replace itself.
    pub async fn detect(data_dir: &Path) -> Option<Self> {
        let data_dir = data_dir.canonicalize().ok()?;
        let replacement: Arc<dyn Replacement> = if apt::installed_package().is_some() {
            let paths = apt::Paths::default();
            paths.read_source()?;
            Arc::new(Packaged(paths))
        } else if update_docker::inspect(&data_dir).await.reason.is_none() {
            Arc::new(Engine {
                data_dir: data_dir.clone(),
            })
        } else {
            return None;
        };
        Some(Self::new(&data_dir, crate::updates::installed_version(), replacement))
    }

    pub fn new(data_dir: &Path, current: &str, replacement: Arc<dyn Replacement>) -> Self {
        let state = data_dir.join(update_docker::STATE_DIR);
        let tracked = update_docker::read_json(&state.join(ORDER)).ok().map(|order| Tracked {
            order,
            ours: false,
            downloading: false,
        });
        Self {
            state,
            current: current.into(),
            replacement,
            tracked: Arc::new(Mutex::new(tracked)),
        }
    }

    /// The order that did not go through, to repeat until the server has it.
    pub fn failure(&self) -> Option<UpdateFailure> {
        let mut tracked = self.tracked();
        let Tracked { order, downloading, .. } = tracked.as_ref()?;
        if *downloading {
            return None;
        }
        if *order.version == *self.current {
            // The replacement talks to the server while its health is still being checked: the
            // container it replaces needs the order if it is restored.
            if !self
                .replacement
                .progress()
                .is_some_and(|progress| progress.stage.is_active())
            {
                self.forget(&mut tracked);
            }
            return None;
        }
        let version = order.version.clone();
        let Some(image) = &order.image else {
            return Some(UpdateFailure { version, reason: None });
        };
        let progress = self.replacement.progress()?;
        let failed = matches!(
            progress.stage,
            UpdateStage::RolledBack | UpdateStage::Failed | UpdateStage::RollbackFailed
        );
        (progress.target == *image && failed).then_some(UpdateFailure {
            version,
            reason: progress.reason,
        })
    }

    /// The server has the report: a later order for the same version is a new attempt.
    pub fn reported(&self) {
        self.forget(&mut self.tracked());
    }

    /// Act on the version the server asks for without holding up the caller. The handle is the
    /// download and start of the replacement, when this order begins one.
    pub fn ordered(&self, version: &str) -> Option<JoinHandle<()>> {
        if *version == *self.current || !crate::updates::is_release_version(version) {
            return None;
        }
        let mut tracked = self.tracked();
        if let Some(known) = tracked.as_ref().filter(|known| known.order.version == version) {
            let handled = known.ours
                || match &known.order.image {
                    // Failed before this restart: waiting to be reported.
                    None => true,
                    // Once launched, its outcome is to be reported, a launch cut short included.
                    Some(image) => self
                        .replacement
                        .progress()
                        .is_some_and(|progress| progress.target == *image),
                };
            if handled {
                return None;
            }
        }
        // A collector never goes back, whatever it is asked: the refusal is reported.
        let newer = crate::updates::newer_version(version, &self.current);
        self.track(&mut tracked, version, None, newer);
        newer.then(|| tokio::spawn(self.clone().replace(version.to_owned())))
    }

    async fn replace(self, version: String) {
        let image = match self.replacement.image(&version).await {
            Ok(image) => image,
            Err(error) => {
                tracing::warn!(%error, %version, "could not download the collector update");
                return self.track(&mut self.tracked(), &version, None, false);
            }
        };
        // Recorded before the start, so that a restart right after it still finds the order.
        self.track(&mut self.tracked(), &version, Some(image.clone()), true);
        let started = self.replacement.start(&image).await;
        let image = match started {
            Ok(()) => Some(image),
            Err(error) => {
                tracing::warn!(%error, %version, "could not start the collector update");
                None
            }
        };
        self.track(&mut self.tracked(), &version, image, false);
    }

    fn tracked(&self) -> MutexGuard<'_, Option<Tracked>> {
        self.tracked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn track(&self, tracked: &mut Option<Tracked>, version: &str, image: Option<String>, downloading: bool) {
        let order = Order {
            version: version.to_owned(),
            image,
        };
        let saved =
            crate::files::private_dir(&self.state).and_then(|()| update_docker::write_json(&self.state, ORDER, &order));
        if let Err(error) = saved {
            tracing::warn!(%error, "could not record the collector update order");
        }
        *tracked = Some(Tracked {
            order,
            ours: true,
            downloading,
        });
    }

    fn forget(&self, tracked: &mut Option<Tracked>) {
        *tracked = None;
        match std::fs::remove_file(self.state.join(ORDER)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(%error, "could not forget the collector update order");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update_docker::FailureReason;

    #[derive(Default)]
    struct Fake {
        downloads: Mutex<Vec<String>>,
        starts: Mutex<Vec<String>>,
        progress: Mutex<Option<UpdateProgress>>,
        unpublished: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        fn at(&self, stage: UpdateStage, version: &str, reason: Option<FailureReason>) {
            *self.progress.lock().unwrap() = Some(UpdateProgress {
                stage,
                target: format!("image@{version}"),
                reason,
            });
        }

        fn starts(&self) -> usize {
            self.starts.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl Replacement for Fake {
        async fn image(&self, version: &str) -> Result<String> {
            self.downloads.lock().unwrap().push(version.to_owned());
            if self.unpublished.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::Code("no such image"));
            }
            Ok(format!("image@{version}"))
        }

        async fn start(&self, image: &str) -> Result<()> {
            self.starts.lock().unwrap().push(image.to_owned());
            *self.progress.lock().unwrap() = Some(UpdateProgress {
                stage: UpdateStage::Pulling,
                target: image.to_owned(),
                reason: None,
            });
            Ok(())
        }

        fn progress(&self) -> Option<UpdateProgress> {
            self.progress.lock().unwrap().clone()
        }
    }

    fn collector(data: &Path, current: &str, fake: &Arc<Fake>) -> CollectorUpdate {
        CollectorUpdate::new(data, current, fake.clone())
    }

    #[tokio::test]
    async fn a_packaged_collector_installs_the_version_its_source_offers() {
        use crate::apt::tests::{answering, paths, Fake};

        let root = tempfile::tempdir().unwrap();
        let updater = apt::Updater {
            paths: paths(root.path(), "stable"),
            package: apt::COLLECTOR_PACKAGE,
            machine: Fake::new("1.4.0~test.1", "99.1.0~test.2"),
        };
        let packaged = Packaged(updater.paths.clone());
        assert!(answering(&updater, packaged.image("99.2.0")).await.is_err());
        // Stable names the package after its release, without its Test number.
        let package = answering(&updater, packaged.image("99.1.0")).await.unwrap();
        assert_eq!(package, "99.1.0~test.2");
        answering(&updater, packaged.start(&package)).await.unwrap();
        let progress = packaged.progress().unwrap();
        assert_eq!((progress.stage, progress.target), (UpdateStage::Succeeded, package));
    }

    #[tokio::test]
    async fn a_repeated_order_replaces_the_container_once() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        let update = collector(data.path(), "1.4.0", &fake);
        let replacing = update.ordered("1.5.0").expect("a new order");
        assert!(update.ordered("1.5.0").is_none(), "while downloading");
        assert_eq!(update.failure(), None);
        replacing.await.unwrap();
        assert!(update.ordered("1.5.0").is_none(), "once started");
        assert_eq!(update.failure(), None);
        assert_eq!(fake.starts(), 1);
    }

    #[tokio::test]
    async fn a_failed_download_is_reported_until_the_server_has_it() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        fake.unpublished.store(true, std::sync::atomic::Ordering::Relaxed);
        let update = collector(data.path(), "1.4.0", &fake);
        update.ordered("1.5.0").unwrap().await.unwrap();
        let failure = UpdateFailure {
            version: "1.5.0".into(),
            reason: None,
        };
        assert_eq!(update.failure(), Some(failure.clone()));
        assert!(update.ordered("1.5.0").is_none(), "no retry before the report");
        assert_eq!(collector(data.path(), "1.4.0", &fake).failure(), Some(failure));

        update.reported();
        assert_eq!(update.failure(), None);
        update.ordered("1.5.0").expect("asked again").await.unwrap();
        assert_eq!(fake.downloads.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_restored_collector_reports_why_the_replacement_was_abandoned() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        collector(data.path(), "1.4.0", &fake)
            .ordered("1.5.0")
            .unwrap()
            .await
            .unwrap();
        fake.at(UpdateStage::RolledBack, "1.5.0", Some(FailureReason::Exited));

        let restored = collector(data.path(), "1.4.0", &fake);
        assert_eq!(
            restored.failure(),
            Some(UpdateFailure {
                version: "1.5.0".into(),
                reason: Some(FailureReason::Exited),
            })
        );
        assert!(restored.ordered("1.5.0").is_none());
        assert_eq!(fake.starts(), 1);
    }

    #[tokio::test]
    async fn the_updated_collector_forgets_the_order_it_runs() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        collector(data.path(), "1.4.0", &fake)
            .ordered("1.5.0")
            .unwrap()
            .await
            .unwrap();
        fake.at(UpdateStage::Succeeded, "1.5.0", None);
        let updated = collector(data.path(), "1.5.0", &fake);
        assert_eq!(updated.failure(), None);
        assert!(updated.ordered("1.5.0").is_none());
        assert!(!data.path().join(update_docker::STATE_DIR).join(ORDER).exists());
    }

    #[tokio::test]
    async fn an_older_or_malformed_version_never_replaces_the_container() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        let update = collector(data.path(), "1.4.0", &fake);
        for version in ["latest", "1.4", "1.5.0@sha256:x", "../1.5.0"] {
            assert!(update.ordered(version).is_none(), "{version}");
        }
        assert_eq!(update.failure(), None);
        assert!(update.ordered("1.4.0-test.9").is_none());
        assert_eq!(update.failure().unwrap().version, "1.4.0-test.9");
        assert!(fake.downloads.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_replacement_abandoned_after_reaching_the_server_is_still_reported() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        collector(data.path(), "1.4.0", &fake)
            .ordered("1.5.0")
            .unwrap()
            .await
            .unwrap();
        fake.at(UpdateStage::CheckingHealth, "1.5.0", None);
        // The replacement contacts the server while it is still being checked.
        assert_eq!(collector(data.path(), "1.5.0", &fake).failure(), None);
        fake.at(UpdateStage::RolledBack, "1.5.0", Some(FailureReason::Exited));
        assert_eq!(
            collector(data.path(), "1.4.0", &fake).failure(),
            Some(UpdateFailure {
                version: "1.5.0".into(),
                reason: Some(FailureReason::Exited),
            })
        );
    }

    #[tokio::test]
    async fn a_launch_cut_by_a_restart_is_reported_then_can_be_asked_again() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        collector(data.path(), "1.4.0", &fake)
            .ordered("1.5.0")
            .unwrap()
            .await
            .unwrap();
        // What the Engine progress reads once nobody holds the launch lock any more.
        fake.at(UpdateStage::Failed, "1.5.0", None);
        let restarted = collector(data.path(), "1.4.0", &fake);
        assert!(restarted.ordered("1.5.0").is_none(), "reported before any retry");
        assert_eq!(restarted.failure().unwrap().version, "1.5.0");
        restarted.reported();
        restarted.ordered("1.5.0").expect("asked again").await.unwrap();
        assert_eq!(fake.starts(), 2);
    }

    #[tokio::test]
    async fn an_order_recorded_but_never_started_is_started_after_a_restart() {
        let data = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        collector(data.path(), "1.4.0", &fake)
            .ordered("1.5.0")
            .unwrap()
            .await
            .unwrap();
        *fake.progress.lock().unwrap() = None;
        let restarted = collector(data.path(), "1.4.0", &fake);
        assert_eq!(restarted.failure(), None);
        restarted.ordered("1.5.0").expect("start it").await.unwrap();
        assert_eq!(fake.starts(), 2);
    }
}
