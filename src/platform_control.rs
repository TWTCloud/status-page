use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::platform_settings::{complete_setup_in, setup_available_in, PlatformSettings};
use crate::settings::SettingsSource;
use crate::store::Store;
use rusqlite::Transaction;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

/// Serializes persisted changes with the server that applies their runtime configuration.
#[derive(Clone)]
pub struct PlatformControl {
    source: Arc<SettingsSource>,
    store: Store,
    key: Key,
    changes: mpsc::Sender<PlatformChange>,
}

pub struct PlatformChange {
    pub candidate: PlatformSettings,
    pub reply: oneshot::Sender<Result<()>>,
    operation: ChangeOperation,
}

type SetupMutation = Box<dyn FnOnce(&Transaction<'_>, &Key) -> Result<()> + Send>;

enum ChangeOperation {
    Edit,
    Setup(SetupMutation),
    Consumed,
}

impl PlatformChange {
    pub async fn commit(&mut self, store: &Store, key: &Key) -> Result<()> {
        let setup = match std::mem::replace(&mut self.operation, ChangeOperation::Consumed) {
            ChangeOperation::Edit => return self.candidate.save(store, key).await,
            ChangeOperation::Setup(setup) => setup,
            ChangeOperation::Consumed => return Err(Error::Code("platform settings change was already processed")),
        };
        let (candidate, key) = (self.candidate.clone(), key.clone());
        store
            .write(move |tx| {
                if !setup_available_in(tx)? {
                    return Err(Error::Code("setup is already complete"));
                }
                setup(tx, &key)?;
                candidate.save_in(tx, &key)?;
                complete_setup_in(tx)
            })
            .await
    }
}

impl PlatformControl {
    pub fn new(source: SettingsSource, store: Store, key: Key) -> (Self, mpsc::Receiver<PlatformChange>) {
        let (changes, receiver) = mpsc::channel(1);
        (
            Self {
                source: Arc::new(source),
                store,
                key,
                changes,
            },
            receiver,
        )
    }

    pub fn source(&self) -> &SettingsSource {
        &self.source
    }

    pub async fn current(&self) -> Result<PlatformSettings> {
        PlatformSettings::load(&self.store, &self.key).await
    }

    pub async fn apply(&self, candidate: PlatformSettings) -> Result<()> {
        self.submit(candidate, ChangeOperation::Edit).await
    }

    pub(crate) async fn finish_setup(
        &self,
        candidate: PlatformSettings,
        setup: impl FnOnce(&Transaction<'_>, &Key) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        if self.source.file_present() {
            return Err(Error::Code("setup requires an instance without a settings file"));
        }
        self.submit(candidate, ChangeOperation::Setup(Box::new(setup))).await
    }

    async fn submit(&self, candidate: PlatformSettings, operation: ChangeOperation) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.changes
            .send(PlatformChange {
                candidate,
                reply,
                operation,
            })
            .await
            .map_err(|_| Error::Code("platform settings service is stopping"))?;
        result
            .await
            .map_err(|_| Error::Code("platform settings service is stopping"))?
    }
}
