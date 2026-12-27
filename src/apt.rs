//! The Debian packages. The server and the collector run unprivileged: they write what they want
//! done, and `status-page-update.service` does it with APT, from the source the administrator
//! configured. Only that service writes the reports.

use crate::error::{Context, Error, Result};
use crate::files;
use crate::updates::{self, Channel};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;
use tempfile::{NamedTempFile, TempDir};
use tokio::time::{sleep, Instant};

const MARKER: &str = "/usr/lib/status-page/apt-package";
const BINARY: &str = "/usr/bin/status-page";
pub const SERVER_PACKAGE: &str = "status-page";
pub const COLLECTOR_PACKAGE: &str = "status-page-collector";
const MAX_BYTES: u64 = 4096;
/// `apt-get update` of one small repository.
const CHECK_WAIT: Duration = Duration::from_secs(60);
/// The service may be finishing a check before it takes the installation.
const PICKUP_WAIT: Duration = Duration::from_secs(60);
const HEALTH_ATTEMPTS: u32 = 60;

/// The package this program was installed from.
pub fn installed_package() -> Option<&'static str> {
    static PACKAGE: OnceLock<Option<&'static str>> = OnceLock::new();
    *PACKAGE.get_or_init(|| package_of(&std::env::current_exe().ok()?, &fs::read_to_string(MARKER).ok()?))
}

/// A package installed on the host does not make a container or a development build one of its own.
fn package_of(executable: &Path, marker: &str) -> Option<&'static str> {
    (executable == Path::new(BINARY))
        .then_some([SERVER_PACKAGE, COLLECTOR_PACKAGE])?
        .into_iter()
        .find(|name| *name == marker.trim())
}

/// What a package version is called: "1.4.0~test.42" is 1.4.0-test.42 on Test, and 1.4.0 once
/// promoted to Stable, where the same package is served without a rebuild.
pub(crate) fn release_version(package: &str, channel: Channel) -> Option<String> {
    let build = package.replace("~test.", "-test.");
    updates::is_release_version(&build).then(|| updates::on_channel(&build, channel))
}

#[derive(Clone, Debug)]
pub struct Paths {
    /// The APT source, which carries the repository address and the channel.
    pub source: PathBuf,
    pub keyring: PathBuf,
    /// Written by the unprivileged program, watched by `status-page-update.path`.
    pub request: PathBuf,
    /// Written by the update service only.
    pub reports: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            source: "/etc/apt/sources.list.d/status-page.sources".into(),
            keyring: "/etc/apt/keyrings/status-page.gpg".into(),
            request: "/run/status-page/update-request.json".into(),
            reports: "/var/lib/status-page-update".into(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Source {
    uri: String,
    pub(crate) channel: Channel,
    architectures: Option<String>,
}

impl Source {
    fn deb822(&self, keyring: &Path) -> String {
        let architectures = self
            .architectures
            .as_ref()
            .map_or_else(String::new, |list| format!("Architectures: {list}\n"));
        format!(
            "Types: deb\nURIs: {}\nSuites: {}\nComponents: main\n{architectures}Signed-By: {}\n",
            self.uri,
            self.channel.name(),
            keyring.display()
        )
    }
}

/// One signed source of one suite, and nothing APT would read that this does not check.
fn parse_source(text: &str, keyring: &Path) -> Option<Source> {
    let mut fields = BTreeMap::new();
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        if !name.bytes().all(|byte| byte.is_ascii_alphabetic() || byte == b'-')
            || value.is_empty()
            || fields.insert(name.to_ascii_lowercase(), value.to_owned()).is_some()
        {
            return None;
        }
    }
    let uri = fields.remove("uris")?;
    let channel = match fields.remove("suites")?.as_str() {
        "test" => Channel::Test,
        "stable" => Channel::Stable,
        _ => return None,
    };
    let architectures = fields.remove("architectures");
    let accepted = fields.remove("types")? == "deb"
        && fields.remove("components")? == "main"
        && Path::new(&fields.remove("signed-by")?) == keyring
        && fields.remove("enabled").is_none_or(|enabled| enabled == "yes")
        && fields.is_empty()
        && !uri.contains(char::is_whitespace)
        && (uri.starts_with("https://") || uri.starts_with("file:/"))
        && architectures
            .as_deref()
            .is_none_or(|list| list.split_whitespace().all(|arch| arch == "amd64" || arch == "arm64"));
    accepted.then_some(Source {
        uri,
        channel,
        architectures,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Check,
    Install { version: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    Source,
    Refresh,
    Held,
    Changed,
    Install,
    Health,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Preparing,
    Installing,
    CheckingHealth,
    Succeeded,
    Failed,
}

impl Stage {
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Succeeded | Self::Failed)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckReport {
    pub id: String,
    pub installed: Option<String>,
    /// The package version to install, when the source has a later one.
    pub upgrade: Option<String>,
    pub problem: Option<Problem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallReport {
    pub id: String,
    pub version: String,
    pub stage: Stage,
    pub problem: Option<Problem>,
}

/// What the update service wrote about a request.
trait Report: DeserializeOwned {
    const FILE: &'static str;
    fn id(&self) -> &str;
}

impl Report for CheckReport {
    const FILE: &'static str = "check.json";
    fn id(&self) -> &str {
        &self.id
    }
}

impl Report for InstallReport {
    const FILE: &'static str = "install.json";
    fn id(&self) -> &str {
        &self.id
    }
}

/// Read a small regular file without following a link.
fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn write_file(path: &Path, value: &impl Serialize, mode: u32) -> Result<()> {
    let failed = "cannot write the update exchange";
    let parent = path.parent().ok_or(Error::Code(failed))?;
    let mut file = NamedTempFile::new_in(parent).or_code(failed)?;
    serde_json::to_writer(&mut file, value).or_code(failed)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))
        .or_code(failed)?;
    file.persist(path).map_err(|_| Error::Code(failed))?;
    Ok(())
}

impl Paths {
    /// The source, when it is one this program knows how to trust and only its owner can write.
    pub fn read_source(&self) -> Option<Source> {
        let metadata = fs::symlink_metadata(&self.source).ok()?;
        let owned = metadata.uid() == 0 || metadata.uid() == files::uid();
        if !metadata.is_file() || metadata.mode() & 0o022 != 0 || !owned {
            return None;
        }
        parse_source(&fs::read_to_string(&self.source).ok()?, &self.keyring)
    }

    fn report<T: Report>(&self) -> Option<T> {
        serde_json::from_slice(&read_file(&self.reports.join(T::FILE)).ok()?).ok()
    }

    pub fn install_report(&self) -> Option<InstallReport> {
        self.report()
    }

    /// Ask the update service, and wait for the report that carries this request's identifier.
    async fn ask<T: Report>(&self, action: Action, wait: Duration) -> Result<T> {
        let id = uuid::Uuid::new_v4().to_string();
        write_file(&self.request, &Request { id: id.clone(), action }, 0o600)?;
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            sleep(Duration::from_millis(200)).await;
            if let Some(found) = self.report::<T>().filter(|found| found.id() == id) {
                return Ok(found);
            }
        }
        // Nothing must start long after the person who asked has given up.
        let _ = fs::remove_file(&self.request);
        Err(Error::Code("the update service did not answer"))
    }

    pub(crate) async fn check(&self) -> Result<CheckReport> {
        self.ask(Action::Check, CHECK_WAIT).await
    }

    /// Returns once the service has taken the installation; its report then tells how it goes.
    pub(crate) async fn install(&self, version: &str) -> Result<()> {
        let action = Action::Install {
            version: version.to_owned(),
        };
        self.ask::<InstallReport>(action, PICKUP_WAIT).await?;
        Ok(())
    }
}

/// What the update service runs on the machine. Tests answer in its place.
pub trait Machine {
    /// The standard output of a command that succeeded, or nothing.
    fn run(&self, program: &str, arguments: &[&str]) -> Option<String>;
    fn pause(&self) {
        std::thread::sleep(Duration::from_secs(1));
    }
}

pub struct Host;

impl Machine for Host {
    fn run(&self, program: &str, arguments: &[&str]) -> Option<String> {
        let output = Command::new(program)
            .args(arguments)
            .env("LC_ALL", "C")
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("NEEDRESTART_MODE", "l")
            // What APT and dpkg complain about belongs in the journal.
            .stderr(Stdio::inherit())
            .output()
            .ok()?;
        if !output.status.success() {
            // Maintainer scripts report on their standard output.
            let _ = std::io::stderr().write_all(&output.stdout);
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// The privileged side, run by `status-page-update.service`.
pub struct Updater<M> {
    pub paths: Paths,
    pub package: &'static str,
    pub machine: M,
}

/// A refreshed view of the configured source alone, apart from the system's package lists.
struct Refreshed {
    options: Vec<String>,
    installed: String,
    upgrade: Option<String>,
    _work: TempDir,
}

impl<M: Machine> Updater<M> {
    /// Answer every pending request.
    pub fn serve(&self) -> Result<()> {
        while let Some(request) = self.take()? {
            match request.action {
                Action::Check => self.check(request.id)?,
                Action::Install { version } => self.install(request.id, version)?,
            }
        }
        Ok(())
    }

    /// After a run that did not finish, whatever stopped it.
    pub fn recover(&self) -> Result<()> {
        match self.paths.install_report() {
            Some(report) if report.stage.is_active() => {
                self.installation(&report.id, &report.version, Stage::Failed, Some(Problem::Interrupted))
            }
            _ => Ok(()),
        }
    }

    /// The request comes from an unprivileged program: no link is followed, and nothing in it
    /// reaches a command unless it equals the version the signed source offers.
    fn take(&self) -> Result<Option<Request>> {
        loop {
            let bytes = match read_file(&self.paths.request) {
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                bytes => bytes.ok(),
            };
            fs::remove_file(&self.paths.request).or_code("cannot remove the update request")?;
            match bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
                Some(request) => return Ok(Some(request)),
                None => tracing::warn!("ignored an unreadable update request"),
            }
        }
    }

    fn check(&self, id: String) -> Result<()> {
        let report = match self.refresh() {
            Ok(found) => CheckReport {
                id,
                installed: Some(found.installed),
                upgrade: found.upgrade,
                problem: None,
            },
            Err(problem) => CheckReport {
                id,
                installed: None,
                upgrade: None,
                problem: Some(problem),
            },
        };
        write_file(&self.paths.reports.join(CheckReport::FILE), &report, 0o644)
    }

    fn installation(&self, id: &str, version: &str, stage: Stage, problem: Option<Problem>) -> Result<()> {
        let report = InstallReport {
            id: id.to_owned(),
            version: version.to_owned(),
            stage,
            problem,
        };
        write_file(&self.paths.reports.join(InstallReport::FILE), &report, 0o644)
    }

    fn install(&self, id: String, version: String) -> Result<()> {
        self.installation(&id, &version, Stage::Preparing, None)?;
        let (stage, problem) = match self.upgrade(&id, &version)? {
            Ok(()) => (Stage::Succeeded, None),
            Err(problem) => (Stage::Failed, Some(problem)),
        };
        self.installation(&id, &version, stage, problem)
    }

    /// The outer error is a report that cannot be written; the inner one is why nothing was installed.
    fn upgrade(&self, id: &str, version: &str) -> Result<std::result::Result<(), Problem>> {
        let found = match self.refresh() {
            Ok(found) => found,
            Err(problem) => return Ok(Err(problem)),
        };
        if found.upgrade.as_deref() != Some(version) {
            return Ok(Err(Problem::Changed));
        }
        let unit = format!("{}.service", self.package);
        let was_running = self.is_active(&unit);
        self.installation(id, version, Stage::Installing, None)?;
        let target = format!("{}={version}", self.package);
        let mut arguments: Vec<&str> = found.options.iter().map(String::as_str).collect();
        arguments.extend([
            "-o",
            "DPkg::Lock::Timeout=120",
            "-o",
            "Dpkg::Options::=--force-confdef",
            "-o",
            "Dpkg::Options::=--force-confold",
            "--no-remove",
            "--no-install-recommends",
            "--only-upgrade",
            "--assume-yes",
            "install",
            &target,
        ]);
        if self.machine.run("apt-get", &arguments).is_none() || self.installed().as_deref() != Some(version) {
            return Ok(Err(Problem::Install));
        }
        self.installation(id, version, Stage::CheckingHealth, None)?;
        // A service the administrator had stopped is not expected to answer.
        if was_running && !self.healthy(&unit) {
            return Ok(Err(Problem::Health));
        }
        Ok(Ok(()))
    }

    fn installed(&self) -> Option<String> {
        self.machine
            .run("dpkg-query", &["-W", "-f=${Version}", self.package])
            .map(|version| version.trim().to_owned())
    }

    fn is_active(&self, unit: &str) -> bool {
        self.machine.run("systemctl", &["is-active", "--quiet", unit]).is_some()
    }

    fn healthy(&self, unit: &str) -> bool {
        (0..HEALTH_ATTEMPTS).any(|_| {
            let healthy = self.is_active(unit) && self.machine.run(BINARY, &["healthcheck"]).is_some();
            if !healthy {
                self.machine.pause();
            }
            healthy
        })
    }

    fn refresh(&self) -> std::result::Result<Refreshed, Problem> {
        let source = self.paths.read_source().ok_or(Problem::Source)?;
        let work = self.private_source(&source).map_err(|error| {
            tracing::warn!(%error, "cannot prepare the APT source");
            Problem::Refresh
        })?;
        let list = work.path().join("status-page.sources");
        let lists = work.path().join("lists");
        let options: Vec<String> = [
            format!("Dir::Etc::sourcelist={}", list.display()),
            "Dir::Etc::sourceparts=-".into(),
            format!("Dir::State::lists={}", lists.display()),
            "Dir::Cache::pkgcache=".into(),
            "Dir::Cache::srcpkgcache=".into(),
            "APT::Get::AllowUnauthenticated=false".into(),
            "Acquire::AllowInsecureRepositories=false".into(),
            "Acquire::AllowDowngradeToInsecureRepositories=false".into(),
        ]
        .into_iter()
        .flat_map(|option| ["-o".to_owned(), option])
        .collect();
        let with = |extra: &[&'static str]| -> Vec<String> {
            options
                .iter()
                .cloned()
                .chain(extra.iter().map(|&value| value.to_owned()))
                .collect()
        };
        let run = |program: &str, arguments: &[String]| {
            let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
            self.machine.run(program, &arguments)
        };
        run("apt-get", &with(&["-o", "APT::Update::Error-Mode=any", "update"])).ok_or(Problem::Refresh)?;
        let installed = self.installed().ok_or(Problem::Refresh)?;
        let held = self.machine.run("apt-mark", &["showhold"]).ok_or(Problem::Refresh)?;
        if held.lines().any(|name| name == self.package) {
            return Err(Problem::Held);
        }
        let mut policy = with(&["policy"]);
        policy.push(self.package.to_owned());
        let policy = run("apt-cache", &policy).ok_or(Problem::Refresh)?;
        let upgrade = policy
            .lines()
            .find_map(|line| line.strip_prefix("  Candidate: "))
            .map(str::trim)
            .filter(|candidate| release_version(candidate, source.channel).is_some())
            .filter(|candidate| {
                self.machine
                    .run("dpkg", &["--compare-versions", candidate, "gt", &installed])
                    .is_some()
            })
            .map(str::to_owned);
        Ok(Refreshed {
            options,
            installed,
            upgrade,
            _work: work,
        })
    }

    fn private_source(&self, source: &Source) -> std::io::Result<TempDir> {
        let work = tempfile::Builder::new()
            .prefix("apt-")
            .tempdir_in(&self.paths.reports)?;
        // APT downloads as its own unprivileged user, which must reach the lists.
        let readable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(work.path(), readable.clone())?;
        fs::create_dir(work.path().join("lists"))?;
        fs::set_permissions(work.path().join("lists"), readable)?;
        fs::write(
            work.path().join("status-page.sources"),
            source.deb822(&self.paths.keyring),
        )?;
        Ok(work)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A machine with one installed package and one candidate, that records what it was asked.
    pub(crate) struct Fake {
        pub installed: Mutex<String>,
        pub candidate: String,
        pub held: bool,
        pub healthy: bool,
        pub commands: Mutex<Vec<String>>,
    }

    impl Fake {
        pub(crate) fn new(installed: &str, candidate: &str) -> Self {
            Self {
                installed: Mutex::new(installed.into()),
                candidate: candidate.into(),
                held: false,
                healthy: true,
                commands: Mutex::default(),
            }
        }

        fn installations(&self) -> usize {
            self.commands
                .lock()
                .unwrap()
                .iter()
                .filter(|command| command.contains(" install "))
                .count()
        }
    }

    impl Machine for Fake {
        fn run(&self, program: &str, arguments: &[&str]) -> Option<String> {
            let command = format!("{program} {}", arguments.join(" "));
            self.commands.lock().unwrap().push(command.clone());
            match program {
                "apt-get" => {
                    if let Some((_, target)) = command.split_once(" install ") {
                        let (_, version) = target.split_once('=')?;
                        *self.installed.lock().unwrap() = version.to_owned();
                    }
                    Some(String::new())
                }
                "dpkg-query" => Some(self.installed.lock().unwrap().clone()),
                "apt-mark" => Some(if self.held {
                    "status-page\n".into()
                } else {
                    String::new()
                }),
                "apt-cache" => Some(format!("status-page:\n  Candidate: {}\n", self.candidate)),
                "dpkg" => {
                    let name = |version: &str| release_version(version, Channel::Test);
                    updates::newer_version(&name(arguments[1])?, &name(arguments[3])?).then(String::new)
                }
                "systemctl" => Some(String::new()),
                _ => self.healthy.then(String::new),
            }
        }

        fn pause(&self) {}
    }

    /// Files of an APT installation in a directory of their own, with a Test source.
    pub(crate) fn paths(root: &Path, suite: &str) -> Paths {
        let paths = Paths {
            source: root.join("status-page.sources"),
            keyring: root.join("status-page.gpg"),
            request: root.join("update-request.json"),
            reports: root.join("reports"),
        };
        fs::create_dir_all(&paths.reports).unwrap();
        let source = format!(
            "# Status Page\nTypes: deb\nURIs: https://packages.example.com/apt\nSuites: {suite}\n\
             Components: main\nSigned-By: {}\n",
            paths.keyring.display()
        );
        fs::write(&paths.source, source).unwrap();
        fs::set_permissions(&paths.source, fs::Permissions::from_mode(0o644)).unwrap();
        paths
    }

    fn updater(root: &Path, fake: Fake) -> Updater<Fake> {
        Updater {
            paths: paths(root, "test"),
            package: SERVER_PACKAGE,
            machine: fake,
        }
    }

    fn ask(updater: &Updater<Fake>, action: Action) {
        let request = Request {
            id: "request".into(),
            action,
        };
        write_file(&updater.paths.request, &request, 0o600).unwrap();
        updater.serve().unwrap();
        assert!(!updater.paths.request.exists(), "a request is answered once");
    }

    fn install(updater: &Updater<Fake>, version: &str) -> InstallReport {
        let action = Action::Install {
            version: version.into(),
        };
        ask(updater, action);
        updater.paths.install_report().unwrap()
    }

    #[test]
    fn only_the_packaged_program_is_an_apt_installation() {
        assert_eq!(package_of(Path::new(BINARY), "status-page\n"), Some(SERVER_PACKAGE));
        assert_eq!(
            package_of(Path::new(BINARY), "status-page-collector\n"),
            Some(COLLECTOR_PACKAGE)
        );
        assert_eq!(package_of(Path::new(BINARY), "another\n"), None);
        assert_eq!(
            package_of(Path::new("/usr/local/bin/status-page"), "status-page\n"),
            None
        );
    }

    #[test]
    fn a_promoted_package_is_named_after_its_suite() {
        assert_eq!(
            release_version("1.4.0~test.42", Channel::Test).as_deref(),
            Some("1.4.0-test.42")
        );
        assert_eq!(
            release_version("1.4.0~test.42", Channel::Stable).as_deref(),
            Some("1.4.0")
        );
        assert_eq!(release_version("1.4.0-1", Channel::Test), None);
        assert_eq!(release_version("(none)", Channel::Stable), None);
    }

    #[test]
    fn only_a_signed_source_of_a_known_suite_is_accepted() {
        let keyring = Path::new("/etc/apt/keyrings/status-page.gpg");
        let source = "Types: deb\nURIs: https://packages.example.com/apt\nSuites: stable\nComponents: main\n\
                      Architectures: amd64\nSigned-By: /etc/apt/keyrings/status-page.gpg\n";
        let parsed = parse_source(source, keyring).unwrap();
        assert!(parsed.channel == Channel::Stable);
        assert_eq!(parsed.deb822(keyring), source);
        for refused in [
            source.replace("stable", "unstable"),
            source.replace("https:", "http:"),
            source.replace("keyrings/status-page", "keyrings/other"),
            source.replace("Types: deb", "Types: deb deb-src"),
            source.replace("/apt\n", "/apt https://other.example.com\n"),
            format!("{source}Trusted: yes\n"),
            format!("{source}Suites: test\n"),
            format!("{source}\n{source}"),
            String::new(),
        ] {
            assert_eq!(parse_source(&refused, keyring), None, "{refused}");
        }
    }

    #[test]
    fn a_source_others_can_write_is_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path(), "stable");
        assert!(paths.read_source().is_some());
        fs::set_permissions(&paths.source, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(paths.read_source().is_none());
    }

    #[test]
    fn a_check_reports_a_later_package_only() {
        let root = tempfile::tempdir().unwrap();
        let later = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        ask(&later, Action::Check);
        let report: CheckReport = later.paths.report().unwrap();
        assert_eq!(report.id, "request");
        assert_eq!(report.upgrade.as_deref(), Some("1.4.0~test.2"));
        assert_eq!(report.problem, None);

        let root = tempfile::tempdir().unwrap();
        let older = updater(root.path(), Fake::new("1.4.0~test.2", "1.4.0~test.1"));
        ask(&older, Action::Check);
        let report: CheckReport = older.paths.report().unwrap();
        assert_eq!(report.upgrade, None);
    }

    #[test]
    fn installs_the_offered_version_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let updater = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        for version in ["1.4.0~test.3", "1.4.0~test.1", "1.4.0~test.2 other-package"] {
            let report = install(&updater, version);
            assert_eq!((report.stage, report.problem), (Stage::Failed, Some(Problem::Changed)));
        }
        assert_eq!(updater.machine.installations(), 0);

        let report = install(&updater, "1.4.0~test.2");
        assert_eq!((report.stage, report.problem), (Stage::Succeeded, None));
        let commands = updater.machine.commands.lock().unwrap();
        let installation = commands.iter().find(|command| command.contains(" install ")).unwrap();
        assert!(installation.ends_with("--only-upgrade --assume-yes install status-page=1.4.0~test.2"));
        assert!(installation.contains("Dir::Etc::sourceparts=-"));
    }

    #[test]
    fn says_why_an_installation_failed() {
        let root = tempfile::tempdir().unwrap();
        let mut fake = Fake::new("1.4.0~test.1", "1.4.0~test.2");
        fake.healthy = false;
        let report = install(&updater(root.path(), fake), "1.4.0~test.2");
        assert_eq!(report.problem, Some(Problem::Health));

        let mut fake = Fake::new("1.4.0~test.1", "1.4.0~test.2");
        fake.held = true;
        let report = install(&updater(root.path(), fake), "1.4.0~test.2");
        assert_eq!(report.problem, Some(Problem::Held));

        let updater = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        fs::remove_file(&updater.paths.source).unwrap();
        assert_eq!(install(&updater, "1.4.0~test.2").problem, Some(Problem::Source));
    }

    #[test]
    fn an_interrupted_installation_does_not_stay_in_progress() {
        let root = tempfile::tempdir().unwrap();
        let updater = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        updater
            .installation("request", "1.4.0~test.2", Stage::Installing, None)
            .unwrap();
        updater.recover().unwrap();
        let report = updater.paths.install_report().unwrap();
        assert_eq!(
            (report.stage, report.problem),
            (Stage::Failed, Some(Problem::Interrupted))
        );
    }

    #[test]
    fn a_request_that_is_a_link_is_dropped_unread() {
        let root = tempfile::tempdir().unwrap();
        let updater = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        let elsewhere = root.path().join("elsewhere.json");
        fs::write(&elsewhere, r#"{"id":"x","action":"check"}"#).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &updater.paths.request).unwrap();
        updater.serve().unwrap();
        assert!(elsewhere.exists() && !updater.paths.request.exists());
        assert!(updater.machine.commands.lock().unwrap().is_empty());
    }

    /// Answer as the path unit would, until the caller has its report.
    pub(crate) async fn answering<T>(updater: &Updater<Fake>, asked: impl std::future::Future<Output = T>) -> T {
        let service = async {
            loop {
                updater.serve().unwrap();
                sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            result = asked => result,
            () = service => unreachable!("the service never stops by itself"),
        }
    }

    #[tokio::test]
    async fn the_asker_gets_the_report_of_its_own_request() {
        let root = tempfile::tempdir().unwrap();
        let updater = updater(root.path(), Fake::new("1.4.0~test.1", "1.4.0~test.2"));
        let report = answering(&updater, updater.paths.check()).await.unwrap();
        assert_eq!(report.upgrade.as_deref(), Some("1.4.0~test.2"));
        answering(&updater, updater.paths.install("1.4.0~test.2"))
            .await
            .unwrap();
        assert_eq!(*updater.machine.installed.lock().unwrap(), "1.4.0~test.2");
    }
}
