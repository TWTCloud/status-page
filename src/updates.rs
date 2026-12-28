//! Installed build identity and the public Test and Stable update feeds.

use crate::apt::{self, Problem};
use crate::clock;
use crate::error::{Context, Error, Result};
use crate::probe::{restricted_client, tls};
use crate::store::Store;
use crate::update_docker::{self, DockerAvailability, UpdateProgress, FORMER_IMAGE};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{watch, Mutex, RwLock};

const BUILD_VERSION: &str = match option_env!("TWT_STATUS_BUILD_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

/// The source code of this very build, for the people who use it over a network. A modified
/// version names its own when it is compiled.
pub(crate) const SOURCE_URL: &str = match option_env!("TWT_STATUS_SOURCE_URL") {
    Some(url) if !url.is_empty() => url,
    _ => "https://github.com/TWTCloud/twt-status",
};

pub(crate) use crate::update_docker::OFFICIAL_IMAGE;
const FEED: &str = "https://raw.githubusercontent.com/TWTCloud/twt-status/refs/heads/update-channels";
const CHECK_INTERVAL: Duration = Duration::from_secs(86_400);
const MAX_FEED_BYTES: usize = 96 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Test,
    Stable,
}

fn image_identity(channel: Option<&str>, release: Option<String>) -> (Channel, String) {
    if let Some(release) = release.filter(|release| {
        channel == Some("stable") && parse_version(release).is_some_and(|(_, _, _, sequence)| sequence.is_none())
    }) {
        (Channel::Stable, release)
    } else {
        (Channel::Test, BUILD_VERSION.into())
    }
}

/// The version a numbered build goes by on a channel: Stable drops its Test number.
pub(crate) fn on_channel(build: &str, channel: Channel) -> String {
    match channel {
        Channel::Test => build,
        Channel::Stable => build.split_once("-test.").map_or(build, |(release, _)| release),
    }
    .to_owned()
}

fn installed_image() -> &'static (Channel, String) {
    static INSTALLATION: OnceLock<(Channel, String)> = OnceLock::new();
    INSTALLATION.get_or_init(|| {
        // A package follows the suite of its APT source; an image carries its channel itself.
        if apt::installed_package().is_some() {
            let channel = apt::Paths::default()
                .read_source()
                .map_or(Channel::Test, |source| source.channel);
            return (channel, on_channel(BUILD_VERSION, channel));
        }
        image_identity(
            std::env::var("TWT_STATUS_CHANNEL").ok().as_deref(),
            std::env::var("TWT_STATUS_RELEASE_VERSION").ok(),
        )
    })
}

pub fn installed_version() -> &'static str {
    &installed_image().1
}

/// The numbered build of this binary. A Stable installation keeps the one of the Test it was
/// promoted from, which its version no longer shows.
pub(crate) fn build_version() -> &'static str {
    BUILD_VERSION
}

pub(crate) fn installed_channel() -> Channel {
    installed_image().0
}

impl Channel {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Stable => "stable",
        }
    }

    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Test => "main",
            Self::Stable => "stable",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub version: String,
    pub image: String,
    pub digest: String,
    pub notes: String,
    pub revision: Option<String>,
}

impl Release {
    fn validate(self, channel: Channel) -> Result<Self> {
        let valid = [OFFICIAL_IMAGE, FORMER_IMAGE].contains(&self.image.as_str())
            && self
                .digest
                .strip_prefix("sha256:")
                .is_some_and(|digest| lower_hex(digest, 64))
            && parse_version(&self.version)
                .is_some_and(|(_, _, _, sequence)| sequence.is_some() == (channel == Channel::Test))
            && self.revision.as_deref().is_none_or(|revision| lower_hex(revision, 40));
        if valid {
            // Both names give the same image. The former one is there for the releases that only know it.
            Ok(Self {
                image: OFFICIAL_IMAGE.into(),
                ..self
            })
        } else {
            Err(Error::Code("invalid update feed"))
        }
    }

    pub(crate) fn is_newer(&self) -> bool {
        newer_version(&self.version, installed_version())
    }

    fn require_confirmation(&self, digest: &str) -> Result<()> {
        if self.image == OFFICIAL_IMAGE && self.digest == digest && self.is_newer() {
            Ok(())
        } else {
            Err(Error::Code("update release changed"))
        }
    }

    pub(crate) fn image_ref(&self) -> String {
        format!("{}@{}", self.image, self.digest)
    }
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn is_release_version(value: &str) -> bool {
    parse_version(value).is_some()
}

/// Whether `version` was published after `than`. A stable release follows its test versions.
pub(crate) fn newer_version(version: &str, than: &str) -> bool {
    match (parse_version(version), parse_version(than)) {
        (Some((a, b, c, seq)), Some((x, y, z, other))) => {
            (a, b, c, seq.unwrap_or(u64::MAX)) > (x, y, z, other.unwrap_or(u64::MAX))
        }
        _ => false,
    }
}

/// Whether `version` is known to carry later code than the numbered build `build`. A Stable release
/// is one of the Test builds of its number, although `newer_version` puts it after all of them.
pub(crate) fn built_after(version: &str, build: &str) -> bool {
    match (parse_version(version), parse_version(build)) {
        (Some((a, b, c, seq)), Some((x, y, z, other))) => {
            (a, b, c) > (x, y, z) || (a, b, c) == (x, y, z) && matches!((seq, other), (Some(s), Some(o)) if s > o)
        }
        _ => false,
    }
}

fn parse_version(value: &str) -> Option<(u64, u64, u64, Option<u64>)> {
    fn number(value: &str) -> Option<u64> {
        if value.len() > 1 && value.starts_with('0') || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        value.parse().ok()
    }
    let (version, sequence) = match value.split_once("-test.") {
        Some((version, sequence)) => (version, Some(number(sequence)?)),
        None => (value, None),
    };
    let mut parts = version.split('.');
    let version = (
        number(parts.next()?)?,
        number(parts.next()?)?,
        number(parts.next()?)?,
        sequence,
    );
    parts.next().is_none().then_some(version)
}

#[derive(Clone, Default)]
pub enum CheckState {
    #[default]
    Pending,
    Failed {
        at: i64,
        reason: CheckFailure,
    },
    Checked {
        at: i64,
        release: Release,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum CheckFailure {
    Unavailable,
    Invalid,
    /// No APT source this program accepts.
    Source,
    /// The package is held back.
    Held,
}

const NO_SOURCE: Error = Error::Code("APT source missing or not accepted");
const HELD: Error = Error::Code("package held back");
/// The database as it was before the last package update.
const BEFORE_UPDATE: &str = "before-update.sqlite3";

struct UpdateState {
    store: Store,
    data_dir: PathBuf,
    channel: Channel,
    checking_locked: bool,
    endpoint: String,
    check: RwLock<CheckState>,
    request: Mutex<()>,
    fixture: Option<(DockerAvailability, Option<UpdateProgress>)>,
    /// Set when a Debian package installed this server.
    apt: Option<apt::Paths>,
}

#[derive(Clone)]
pub struct UpdateService(Arc<UpdateState>);

impl UpdateService {
    pub fn new(store: Store, data_dir: PathBuf) -> Self {
        let channel = installed_channel();
        let data_dir = data_dir.canonicalize().unwrap_or(data_dir);
        let checking_locked = matches!(
            crate::former_name::var("TWT_STATUS_UPDATE_CHECK").as_deref(),
            Ok("0" | "false")
        );
        Self(Arc::new(UpdateState {
            store,
            data_dir,
            channel,
            checking_locked,
            endpoint: format!("{FEED}/{}.json", channel.name()),
            check: RwLock::new(CheckState::Pending),
            request: Mutex::new(()),
            fixture: None,
            apt: apt::installed_package().map(|_| apt::Paths::default()),
        }))
    }

    /// Behave as a packaged installation whose files are elsewhere.
    #[doc(hidden)]
    pub fn with_apt(self, paths: apt::Paths) -> Self {
        let mut state = Arc::into_inner(self.0).expect("inject isolated APT files before sharing them");
        state.channel = paths.read_source().map_or(Channel::Test, |source| source.channel);
        state.endpoint = format!("{FEED}/{}.json", state.channel.name());
        state.apt = Some(paths);
        Self(Arc::new(state))
    }

    pub(crate) fn apt(&self) -> Option<&apt::Paths> {
        self.0.apt.as_ref()
    }

    #[doc(hidden)]
    pub fn with_fixture(self, check: CheckState, docker: DockerAvailability, progress: Option<UpdateProgress>) -> Self {
        let mut state = Arc::into_inner(self.0).expect("inject an isolated update fixture before sharing it");
        state.check = RwLock::new(check);
        state.fixture = Some((docker, progress));
        Self(Arc::new(state))
    }

    pub(crate) fn channel(&self) -> Channel {
        self.0.channel
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.0.data_dir
    }

    pub(crate) fn checking_locked(&self) -> bool {
        self.0.checking_locked
    }

    pub(crate) async fn checking_enabled(&self) -> Result<bool> {
        if self.checking_locked() {
            return Ok(false);
        }
        self.0
            .store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT checking_enabled FROM update_preferences WHERE id = 1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
    }

    pub(crate) async fn set_checking(&self, enabled: bool) -> Result<()> {
        let _request = self.0.request.lock().await;
        if self.checking_locked() {
            return Err(Error::Code("update checks disabled at startup"));
        }
        self.0
            .store
            .write(move |tx| {
                tx.execute(
                    "UPDATE update_preferences SET checking_enabled = ?1 WHERE id = 1",
                    [enabled],
                )?;
                Ok(())
            })
            .await?;
        if enabled {
            self.refresh().await;
        } else {
            *self.0.check.write().await = CheckState::Pending;
        }
        Ok(())
    }

    pub(crate) async fn check_state(&self) -> CheckState {
        self.0.check.read().await.clone()
    }

    pub(crate) async fn check(&self) -> Result<()> {
        let _request = self.0.request.lock().await;
        if self.checking_enabled().await? {
            self.refresh().await;
        }
        Ok(())
    }

    async fn refresh(&self) {
        if self.0.fixture.is_some() {
            return;
        }
        let release = match &self.0.apt {
            Some(paths) => self.packaged_release(paths).await,
            None => fetch_release(&self.0.endpoint, self.0.channel).await,
        };
        let at = clock::now();
        *self.0.check.write().await = match release {
            Ok(release) => CheckState::Checked { at, release },
            Err(error) => {
                tracing::debug!(%error, "update check failed");
                let reason = match error {
                    Error::Code("invalid update feed" | "update feed too large") => CheckFailure::Invalid,
                    NO_SOURCE => CheckFailure::Source,
                    HELD => CheckFailure::Held,
                    _ => CheckFailure::Unavailable,
                };
                CheckState::Failed { at, reason }
            }
        };
    }

    /// What the APT source offers, as the update service saw it. The package version stands for
    /// the digest of an image: it is what the administrator confirms.
    async fn packaged_release(&self, paths: &apt::Paths) -> Result<Release> {
        let report = paths.check().await?;
        match report.problem {
            None => {}
            Some(Problem::Source) => return Err(NO_SOURCE),
            Some(Problem::Held) => return Err(HELD),
            Some(_) => return Err(Error::Code("update feed unavailable")),
        }
        let (version, package, notes) = match report.upgrade {
            Some(package) => {
                let version =
                    apt::release_version(&package, self.0.channel).ok_or(Error::Code("invalid update feed"))?;
                let notes = self.notes(&version).await;
                (version, package, notes)
            }
            None => (
                installed_version().to_owned(),
                report.installed.unwrap_or_default(),
                String::new(),
            ),
        };
        Ok(Release {
            version,
            image: String::new(),
            digest: package,
            notes,
            revision: None,
        })
    }

    /// The published notes of a version, when the feed of this channel has them.
    async fn notes(&self, version: &str) -> String {
        let url = match self.0.channel {
            Channel::Test => format!("{}/{version}.json", self.0.endpoint.trim_end_matches(".json")),
            Channel::Stable => self.0.endpoint.clone(),
        };
        match fetch_release(&url, self.0.channel).await {
            Ok(release) if release.version == version => release.notes,
            _ => String::new(),
        }
    }

    pub async fn run_scheduled(&self, mut stop: watch::Receiver<bool>) {
        let timer = async {
            let mut tick = tokio::time::interval(CHECK_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if let Err(error) = self.check().await {
                    tracing::warn!(%error, "cannot read update preferences");
                }
            }
        };
        tokio::select! {
            _ = stop.wait_for(|requested| *requested) => {}
            _ = timer => {}
        }
    }

    pub(crate) async fn docker_status(&self) -> (DockerAvailability, Option<UpdateProgress>) {
        if let Some((docker, progress)) = &self.0.fixture {
            return (docker.clone(), progress.clone());
        }
        (
            update_docker::inspect(&self.0.data_dir).await,
            update_docker::progress(&self.0.data_dir),
        )
    }

    pub(crate) async fn apply(&self, expected_digest: &str) -> Result<()> {
        let _request = self.0.request.lock().await;
        if !self.checking_enabled().await? || self.0.fixture.is_some() {
            return Err(Error::Code("update installation unavailable"));
        }
        self.confirmed(expected_digest).await?;
        self.refresh().await;
        let release = self.confirmed(expected_digest).await?;
        let Some(paths) = &self.0.apt else {
            return update_docker::launch(&self.0.data_dir, &release.image_ref(), &release.digest).await;
        };
        // A package update is not rolled back: keep the database as it was before it.
        let backup = self.0.data_dir.join(BEFORE_UPDATE);
        match std::fs::remove_file(&backup) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::Code("cannot replace the previous pre-update backup"));
            }
            _ => {}
        }
        self.0.store.backup(&backup).await?;
        paths.install(&release.digest).await
    }

    /// The checked release, when it is still the one the administrator confirmed.
    async fn confirmed(&self, expected: &str) -> Result<Release> {
        let CheckState::Checked { release, .. } = self.check_state().await else {
            return Err(Error::Code("update release changed"));
        };
        match &self.0.apt {
            None => release.require_confirmation(expected)?,
            Some(_) if release.digest == expected && release.is_newer() => {}
            Some(_) => return Err(Error::Code("update release changed")),
        }
        Ok(release)
    }
}

async fn fetch_release(endpoint: &str, channel: Channel) -> Result<Release> {
    let client = restricted_client(tls::client_config(false)).or_code("cannot initialize update check")?;
    let mut response = client
        .get(endpoint)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .or_code("update feed unavailable")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(Error::Code("update feed unavailable"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.or_code("cannot read update feed")? {
        if body.len() + chunk.len() > MAX_FEED_BYTES {
            return Err(Error::Code("update feed too large"));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Release>(&body)
        .or_code("invalid update feed")?
        .validate(channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn release() -> Release {
        Release {
            version: "99.0.0-test.42".into(),
            image: OFFICIAL_IMAGE.into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            notes: "Fictitious release notes".into(),
            revision: Some("b".repeat(40)),
        }
    }

    #[test]
    fn installation_requires_the_confirmed_official_digest() {
        let official = release().validate(Channel::Test).unwrap();
        assert!(official.require_confirmation(&official.digest).is_ok());
        assert!(official
            .require_confirmation(&format!("sha256:{}", "b".repeat(64)))
            .is_err());
        assert!(Release {
            image: "example.org/unrelated/twt-status".into(),
            ..release()
        }
        .validate(Channel::Test)
        .is_err());
        assert!(Release {
            digest: "sha256:abc123".into(),
            ..release()
        }
        .validate(Channel::Test)
        .is_err());
        assert!(parse_version("1.3.0-test.10") > parse_version("1.3.0-test.9"));
        assert!(parse_version("1.3.0-test.010").is_none());
    }

    #[test]
    fn only_a_known_later_build_counts_as_built_after() {
        // Stable 1.4.0, promoted from 1.4.0-test.368.
        let build = "1.4.0-test.368";
        assert!(newer_version("1.4.0", "1.4.0-test.400"), "by release name alone");
        for later in ["1.4.0-test.400", "1.5.0-test.401", "1.5.0"] {
            assert!(built_after(later, build), "{later}");
        }
        // A Stable of the same number does not say which build it is.
        for other in [
            "1.4.0-test.368",
            "1.4.0-test.9",
            "1.4.0",
            "1.3.0-test.999",
            "1.3.0",
            "dev",
        ] {
            assert!(!built_after(other, build), "{other}");
        }
    }

    #[test]
    fn image_identity_selects_its_own_channel_and_version_format() {
        let (channel, version) = image_identity(Some("stable"), Some("1.3.0".into()));
        assert!(channel == Channel::Stable);
        assert_eq!(version, "1.3.0");
        let stable = Release { version, ..release() };
        assert!(stable.clone().validate(Channel::Stable).is_ok());
        assert!(stable.validate(Channel::Test).is_err());
        assert!(release().validate(Channel::Stable).is_err());

        let (channel, version) = image_identity(Some("test"), Some("1.3.0".into()));
        assert!(channel == Channel::Test);
        assert_eq!(version, BUILD_VERSION);
    }

    #[tokio::test]
    async fn a_packaged_server_confirms_backs_up_and_asks_the_update_service() {
        use crate::apt::tests::{answering, paths, Fake};

        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let store = Store::open(&data).await.unwrap();
        let updater = apt::Updater {
            paths: paths(root.path(), "test"),
            package: apt::SERVER_PACKAGE,
            machine: Fake::new("1.4.0~test.1", "99.0.0~test.2"),
        };
        let mut service = UpdateService::new(store, data.clone()).with_apt(updater.paths.clone());
        // No network in a test: the notes are simply missing.
        Arc::get_mut(&mut service.0).unwrap().endpoint = "http://127.0.0.1:1/test.json".into();

        answering(&updater, service.check()).await.unwrap();
        let CheckState::Checked { release, .. } = service.check_state().await else {
            panic!("the source offers a later package");
        };
        assert_eq!(release.version, "99.0.0-test.2");
        assert_eq!(release.digest, "99.0.0~test.2");
        assert!(release.is_newer());
        assert!(service.apply("99.0.0~test.3").await.is_err());
        assert!(updater.paths.install_report().is_none());

        answering(&updater, service.apply("99.0.0~test.2")).await.unwrap();
        assert!(data.join(BEFORE_UPDATE).is_file());
        assert_eq!(*updater.machine.installed.lock().unwrap(), "99.0.0~test.2");

        // Nothing later is left, whatever the running binary still calls itself.
        answering(&updater, service.check()).await.unwrap();
        let CheckState::Checked { release, .. } = service.check_state().await else {
            panic!("the source still answers");
        };
        assert!(!release.is_newer());
    }

    #[test]
    fn a_stable_package_drops_the_test_number_of_its_build() {
        assert_eq!(on_channel("1.4.0-test.42", Channel::Stable), "1.4.0");
        assert_eq!(on_channel("1.4.0-test.42", Channel::Test), "1.4.0-test.42");
        assert_eq!(on_channel("1.4.0", Channel::Stable), "1.4.0");
    }

    #[tokio::test]
    async fn both_opt_outs_prevent_network_requests() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/test.json", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let receiver = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/test.json",
                axum::routing::get(move |headers: axum::http::HeaderMap| async move {
                    assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
                    assert!(!headers.contains_key(axum::http::header::COOKIE));
                    count.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let store = Store::open(&data).await.unwrap();
        let mut service = UpdateService::new(store.clone(), data.clone());
        let config = Arc::get_mut(&mut service.0).unwrap();
        config.endpoint = endpoint;
        config.checking_locked = true;

        service.check().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(service.set_checking(true).await.is_err());
        Arc::get_mut(&mut service.0).unwrap().checking_locked = false;
        service.set_checking(false).await.unwrap();
        service.check().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!UpdateService::new(store, data).checking_enabled().await.unwrap());

        service.set_checking(true).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            service.check_state().await,
            CheckState::Failed {
                reason: CheckFailure::Unavailable,
                ..
            }
        ));
        receiver.abort();
    }
}
