use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::platform_settings::PlatformSettings;
use crate::settings::SettingsSource;
use crate::store::Store;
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
        let (reply, result) = oneshot::channel();
        self.changes
            .send(PlatformChange { candidate, reply })
            .await
            .map_err(|_| Error::Code("platform settings service is stopping"))?;
        result
            .await
            .map_err(|_| Error::Code("platform settings service is stopping"))?
    }
}
