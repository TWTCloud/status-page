//! Scheduled private SQLite backups and offline restoration.

mod archive;
mod restore;
mod s3;

pub use restore::{lock_database, restore, DatabaseGuard, RestoreReport, RestoreSource};
pub(crate) use s3::load_credentials;
pub use s3::{S3Settings, S3Storage};

use crate::clock;
use crate::crypto::Key;
use crate::error::{Context, Error, Result};
use crate::files;
use crate::store::Store;
use archive::Archive;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSettings {
    pub s3: S3Settings,
    #[serde(default = "default_interval")]
    pub interval_seconds: u32,
    #[serde(default = "default_retain")]
    pub retain: usize,
}

fn default_interval() -> u32 {
    3600
}

fn default_retain() -> usize {
    48
}

/// Safe for operator health and logs. Timestamps are Unix seconds in UTC.
#[derive(Clone, Debug, Default, Serialize)]
pub struct BackupReport {
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
}

pub struct BackupJob {
    data_dir: PathBuf,
    storage: S3Storage,
    interval_seconds: i64,
    retain: usize,
    report: watch::Sender<BackupReport>,
}

impl BackupJob {
    /// Use one job for the configured database. Pass the bucket used by public snapshots, if any.
    pub fn new(settings: &BackupSettings, data_dir: &Path, snapshot_bucket: Option<&str>) -> Result<Self> {
        if settings.interval_seconds == 0 || settings.retain == 0 {
            return Err(Error::Code("backup interval and retention must be positive"));
        }
        let storage = S3Storage::new(&settings.s3, snapshot_bucket)?;
        Ok(Self {
            data_dir: data_dir.to_owned(),
            storage,
            interval_seconds: i64::from(settings.interval_seconds),
            retain: settings.retain,
            report: watch::Sender::new(BackupReport::default()),
        })
    }

    pub fn report(&self) -> BackupReport {
        self.report.borrow().clone()
    }

    /// Run once at startup and at each subsequent UTC interval boundary. Finish the current copy
    /// on shutdown and skip boundaries that elapsed during the copy.
    pub async fn run_scheduled(&self, store: &Store, key: &Key, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() && shutdown.has_changed().is_ok() {
            if let Err(error) = self.run_once(store, key, clock::now()).await {
                tracing::warn!(%error, "database backup failed");
            }
            let wait = self.interval_seconds - clock::now().rem_euclid(self.interval_seconds);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait as u64)) => {},
                _ = shutdown.wait_for(|stop| *stop) => return,
            }
        }
    }

    /// Copy the current UTC slot. Repeating the slot reuses an existing immutable object.
    pub async fn run_once(&self, store: &Store, key: &Key, now: i64) -> Result<()> {
        let result = async {
            files::private_dir(&self.data_dir)?;
            let lock = files::open_private(&self.data_dir.join(".backup-lock"), true)?;
            lock.try_lock().or_code("database backup is already running")?;
            self.copy_and_prune(store, key, now.max(0)).await
        }
        .await;
        self.report
            .send_modify(|report| report.last_error = result.as_ref().err().map(ToString::to_string));
        result
    }

    async fn copy_and_prune(&self, store: &Store, key: &Key, now: i64) -> Result<()> {
        let slot = now - now.rem_euclid(self.interval_seconds);
        let name = self.storage.key_for_slot(slot);
        let checksum = match self.storage.read_archive(&name, None, None).await? {
            Some(checksum) => checksum,
            None => {
                let archive = Archive::capture(&self.data_dir, store, key).await?;
                let uploaded = self.storage.upload(&name, &archive).await?;
                self.storage
                    .read_archive(&name, uploaded.then_some(archive.checksum.as_str()), None)
                    .await?
                    .ok_or(Error::Code("S3 backup is missing after upload"))?
            }
        };
        self.storage.mark_verified(&name, &checksum).await?;
        self.report.send_modify(|report| report.last_success_at = Some(now));
        self.storage.prune(&name, self.retain).await
    }
}
