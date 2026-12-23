use super::client::{pair, server_url_from, Client};
use super::{offer, run_client};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use status_page::clock;
use status_page::collector_contract::ProtocolError;
use status_page::collector_update::CollectorUpdate;
use status_page::crypto::Secret;
use status_page::error::{Error, Result};
use status_page::http::setup::{CollectorSetupError, Contact, ContactIssue};
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use url::Url;
use zeroize::Zeroizing;

const INSTALLATION: &str = "collector.json";
const PENDING: &str = "collector.pending";
const MAX_FILE_BYTES: u64 = 4096;
const FILE_ERROR: Error = Error::Code("cannot read collector installation");
const SAVE_ERROR: Error = Error::Code("cannot save collector installation");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    server: Url,
    locale: Option<String>,
    key: Secret,
}

/// Keep competing processes from exchanging distinct credentials for the same volume.
/// The caller checks that the directory is private before acquiring this guard.
pub fn lock(directory: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(".collector-lock"))
        .map_err(|_| SAVE_ERROR.clone())?;
    check_file(directory, &file)?;
    file.try_lock()
        .map_err(|_| Error::Code("another process owns the collector volume"))?;
    Ok(file)
}

impl Installation {
    pub fn server(&self) -> &str {
        self.server.as_str()
    }

    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    pub fn load(directory: &Path) -> Result<Option<Self>> {
        load(directory, INSTALLATION)
    }

    pub async fn resume(
        directory: &Path,
        allow_initial_recovery: bool,
        tls: impl FnOnce() -> Result<rustls::ClientConfig>,
    ) -> Result<Option<Self>> {
        let installed = Self::load(directory)?;
        if installed.is_none() && !allow_initial_recovery {
            return Ok(None);
        }
        if let Some(pending) = load(directory, PENDING)? {
            let same_server = installed
                .as_ref()
                .is_none_or(|current| current.server == pending.server);
            if same_server && pending.confirm(directory, tls()?).await? {
                return Ok(Some(pending));
            }
        }
        Ok(installed)
    }

    pub async fn pair(
        directory: &Path,
        server_url: &str,
        code: Option<Secret>,
        locale: Option<&str>,
        tls: rustls::ClientConfig,
    ) -> std::result::Result<Self, CollectorSetupError> {
        let server = server_url_from(server_url.trim()).map_err(|_| CollectorSetupError::Address)?;
        let failed = |_| CollectorSetupError::Storage;
        let installed = Self::load(directory).map_err(failed)?;
        if installed.as_ref().is_some_and(|current| current.server != server) {
            return Err(CollectorSetupError::Address);
        }
        let pending = match load(directory, PENDING)
            .map_err(failed)?
            .filter(|pending| pending.server == server)
        {
            Some(pending) => {
                if pending.confirm(directory, tls.clone()).await.map_err(failed)? {
                    return Ok(pending);
                }
                Some(pending)
            }
            None => None,
        };
        let locale = locale
            .map(str::to_owned)
            .or_else(|| installed.as_ref().and_then(|current| current.locale.clone()));
        if let Some(installed) = installed {
            if code.is_none() || !matches!(installed.recognized(tls.clone()).await, Ok(false)) {
                return Ok(installed);
            }
        }
        let code = code.ok_or(CollectorSetupError::Code)?;
        let pending = match pending {
            Some(pending) => pending,
            None => {
                let mut bytes = Zeroizing::new([0; 32]);
                aws_lc_rs::rand::fill(&mut bytes[..]).map_err(|_| CollectorSetupError::Storage)?;
                let pending = Self {
                    server: server.clone(),
                    locale,
                    key: Secret::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())),
                };
                pending.save_pending(directory).map_err(failed)?;
                pending
            }
        };
        // The server might have committed the exchange even when its reply was lost.
        // Try the same durable candidate, without reusing the consumed code.
        let result = pair(server, code.expose(), pending.key.expose(), tls.clone()).await;
        if let Err(error) = result {
            if !pending.confirm(directory, tls).await.map_err(failed)? {
                return Err(match error {
                    ProtocolError::Unauthorized => CollectorSetupError::Code,
                    _ => CollectorSetupError::Connection,
                });
            }
        } else {
            commit(directory).map_err(failed)?;
        }
        Ok(pending)
    }

    pub async fn run(
        &self,
        directory: &Path,
        tls: rustls::ClientConfig,
        contact: Contact,
        shutdown: impl Future<Output = ()>,
    ) -> Result<()> {
        let now: super::Clock = Arc::new(clock::now);
        let update = CollectorUpdate::detect(directory).await;
        let offer = offer(update.as_ref());
        let client = Client::with_key(
            self.server.clone(),
            self.key.expose(),
            tls,
            &offer,
            now.clone(),
            contact.clone(),
        )?
        .updating(update);
        let result = run_client(client, offer, &directory.join("collector-spool"), shutdown, now).await;
        if let Err(error) = &result {
            contact.failed(if matches!(error, Error::Code("agent credential refused")) {
                ContactIssue::Refused
            } else {
                ContactIssue::Failed
            });
        }
        result
    }

    async fn recognized(&self, tls: rustls::ClientConfig) -> std::result::Result<bool, ProtocolError> {
        let offer = offer(None);
        match Client::with_key(
            self.server.clone(),
            self.key.expose(),
            tls,
            &offer,
            Arc::new(clock::now),
            Contact::default(),
        ) {
            Ok(client) => client.recognizes_key(&offer).await,
            Err(_) => Err(ProtocolError::Unavailable),
        }
    }

    async fn confirm(&self, directory: &Path, tls: rustls::ClientConfig) -> Result<bool> {
        if matches!(self.recognized(tls).await, Ok(true)) {
            commit(directory)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn save_pending(&self, directory: &Path) -> Result<()> {
        #[derive(Serialize)]
        struct Record<'a> {
            server: &'a Url,
            locale: Option<&'a str>,
            key: &'a str,
        }
        let bytes = Zeroizing::new(
            serde_json::to_vec(&Record {
                server: &self.server,
                locale: self.locale(),
                key: self.key.expose(),
            })
            .map_err(|_| SAVE_ERROR.clone())?,
        );
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| SAVE_ERROR.clone())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .and_then(|()| file.write_all(&bytes))
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| SAVE_ERROR.clone())?;
        file.persist(directory.join(PENDING)).map_err(|_| SAVE_ERROR.clone())?;
        sync_directory(directory)
    }
}

fn load(directory: &Path, name: &str) -> Result<Option<Installation>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(name))
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(FILE_ERROR.clone()),
    };
    check_file(directory, &file)?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FILE_ERROR.clone())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(FILE_ERROR);
    }
    let installation: Installation = serde_json::from_slice(&bytes).map_err(|_| FILE_ERROR.clone())?;
    server_url_from(installation.server()).map_err(|_| FILE_ERROR.clone())?;
    Ok(Some(installation))
}

fn check_file(directory: &Path, file: &File) -> Result<()> {
    let metadata = file.metadata().map_err(|_| FILE_ERROR.clone())?;
    let owner = fs::metadata(directory).map_err(|_| FILE_ERROR.clone())?.uid();
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 || metadata.uid() != owner {
        return Err(FILE_ERROR);
    }
    Ok(())
}

fn commit(directory: &Path) -> Result<()> {
    fs::rename(directory.join(PENDING), directory.join(INSTALLATION)).map_err(|_| SAVE_ERROR.clone())?;
    sync_directory(directory)
}

fn sync_directory(directory: &Path) -> Result<()> {
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(|_| SAVE_ERROR)
}
