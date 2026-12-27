//! Opt-in updates of a standalone Docker container through the local Engine socket.

use crate::error::{Context, Error, Result};
use crate::files;
use crate::former_name;
use reqwest::{Client, Method, StatusCode};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;

pub const OFFICIAL_IMAGE: &str = "ghcr.io/twtcloud/twt-status";
/// Releases up to 1.3.0 only accept this name. Every build is published under both.
pub(crate) const FORMER_IMAGE: &str = "ghcr.io/twtcloud/status-page";

const SOCKET: &str = "/var/run/docker.sock";
const BINARY: &str = "/usr/local/bin/twt-status";
const FORMER_BINARY: &str = "/usr/local/bin/status-page";
const TARGET_LABEL: &str = "io.twtcloud.status-page.update-target";
pub(crate) const STATE_DIR: &str = ".docker-update";
const DATABASE: &str = "status-page.sqlite3";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(60);
const SERVER_EXITED: &str = "Docker server exited before becoming healthy";
const HEALTH_TIMED_OUT: &str = "Docker server health check timed out";
const COLLECTOR_EXITED: &str = "Docker collector did not stay running";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const REMOVE: Method = Method::DELETE;
const POST: Method = Method::POST;
const GET: Method = Method::GET;
pub(crate) const UNSUPPORTED_CONTAINER: &str = "unsupported_container";
pub(crate) const INVALID_CONFIGURATION: Error = Error::Code("unsupported Docker container configuration");

#[derive(Debug, Clone)]
pub struct DockerAvailability {
    pub container_name: Option<String>,
    pub swarm_service: Option<String>,
    pub image_ref: Option<String>,
    pub image_id: Option<String>,
    pub repo_digests: Vec<String>,
    pub socket_mounted: bool,
    pub reason: Option<&'static str>,
}

impl Default for DockerAvailability {
    fn default() -> Self {
        Self {
            container_name: None,
            swarm_service: None,
            image_ref: None,
            image_id: None,
            repo_digests: Vec::new(),
            socket_mounted: false,
            reason: Some("disabled"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStage {
    Pulling,
    Preparing,
    Stopping,
    BackingUp,
    Recreating,
    CheckingHealth,
    RollingBack,
    Succeeded,
    RolledBack,
    Failed,
    RollbackFailed,
}

impl UpdateStage {
    pub fn is_active(self) -> bool {
        !matches!(
            self,
            Self::Succeeded | Self::RolledBack | Self::Failed | Self::RollbackFailed
        )
    }
}

/// Why an update was abandoned. A stable code rather than the Engine or SQLite message, which can
/// carry host paths; the updates page translates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    Stop,
    Backup,
    Create,
    Start,
    Exited,
    Timeout,
    HealthCheck,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateProgress {
    pub stage: UpdateStage,
    pub target: String,
    #[serde(default, deserialize_with = "known_reason", skip_serializing_if = "Option::is_none")]
    pub reason: Option<FailureReason>,
}

/// The update program of a newer image may record a reason this server does not know.
fn known_reason<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<FailureReason>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

struct Docker(Client);

impl Docker {
    fn new() -> Result<Self> {
        Client::builder()
            .tls_backend_preconfigured(crate::probe::tls::client_config(false))
            .unix_socket(SOCKET)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map(Self)
            .or_code("cannot configure Docker client")
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        let mut url = url::Url::parse(&format!("http://localhost{path}")).or_code("invalid Docker API path")?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        let request = self.0.request(method, url).timeout(timeout);
        let request = match body {
            Some(data) => request
                .header("Content-Type", "application/json")
                .body(data.to_string()),
            None => request,
        };
        request.send().await.or_code("Docker request failed")
    }

    async fn read(&self, path: &str) -> Result<Value> {
        let response = self.request(GET, path, &[], None, REQUEST_TIMEOUT).await?;
        decode(response).await
    }

    async fn create(&self, path: &str, query: &[(&str, &str)], body: &Value) -> Result<String> {
        let result = decode(self.request(POST, path, query, Some(body), REQUEST_TIMEOUT).await?).await?;
        result["Id"]
            .as_str()
            .filter(|id| is_id(id))
            .map(str::to_owned)
            .ok_or(Error::Code("invalid Docker ID"))
    }

    async fn change(&self, method: Method, path: &str, query: &[(&str, &str)], accepted: &[StatusCode]) -> Result<()> {
        let response = self.request(method, path, query, None, Duration::from_secs(90)).await?;
        if response.status().is_success() || accepted.contains(&response.status()) {
            Ok(())
        } else {
            Err(Error::Code("Docker rejected the container operation"))
        }
    }

    async fn container(&self, id: &str) -> Result<Value> {
        match self.read(&format!("/containers/{id}/json")).await {
            Err(Error::Code("invalid Docker response")) => Err(INVALID_CONFIGURATION),
            result => result,
        }
    }

    async fn lookup(&self, name: &str) -> Result<Option<Value>> {
        let response = self
            .request(GET, &format!("/containers/{name}/json"), &[], None, REQUEST_TIMEOUT)
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        decode(response).await.map(Some)
    }

    async fn restart_policy(&self, id: &str, policy: &Value) -> Result<()> {
        decode(
            self.request(
                POST,
                &format!("/containers/{id}/update"),
                &[],
                Some(&json!({"RestartPolicy": policy})),
                REQUEST_TIMEOUT,
            )
            .await?,
        )
        .await?;
        Ok(())
    }

    async fn image(&self, image: &str) -> Result<Value> {
        self.read(&format!("/images/{image}/json")).await
    }

    async fn download(&self, query: &[(&str, &str)]) -> Result<()> {
        let mut response = self
            .request(POST, "/images/create", query, None, Duration::from_secs(600))
            .await?;
        if !response.status().is_success() {
            return Err(Error::Code("Docker rejected the image pull"));
        }
        // Pull streams progress and late errors: it is over when the stream ends.
        while response.chunk().await.or_code("Docker image pull failed")?.is_some() {}
        Ok(())
    }

    /// The immutable reference of the official image published for a version, refused when `build`
    /// is later than the one that image was made from.
    async fn release(&self, version: &str, build: &str) -> Result<String> {
        if !crate::updates::is_release_version(version) {
            return Err(Error::Code("invalid release version"));
        }
        self.download(&[("fromImage", OFFICIAL_IMAGE), ("tag", version)])
            .await?;
        let official = format!("{OFFICIAL_IMAGE}@sha256:");
        let image = self.image(&format!("{OFFICIAL_IMAGE}:{version}")).await?;
        // A Stable image keeps the label of the Test build it was promoted from.
        if image["Config"]["Labels"]["org.opencontainers.image.version"]
            .as_str()
            .is_some_and(|label| crate::updates::built_after(build, label))
        {
            return Err(Error::Code("Docker image is older than this build"));
        }
        digest_list(&image)
            .into_iter()
            .find(|digest| digest.starts_with(&official))
            .ok_or(Error::Code("Docker image has no official digest"))
    }

    async fn pull(&self, pinned: &str) -> Result<()> {
        self.download(&[("fromImage", pinned)]).await?;
        // Inspect the final immutable reference to verify that Engine resolved the
        // advertised digest.
        if !digest_list(&self.image(pinned).await?)
            .iter()
            .any(|digest| digest == pinned)
        {
            return Err(Error::Code("Docker image digest does not match the advertised digest"));
        }
        Ok(())
    }
}

async fn decode(response: reqwest::Response) -> Result<Value> {
    if !response.status().is_success() {
        return Err(Error::Code("Docker rejected the inspection or creation"));
    }
    let bytes = response.bytes().await.or_code("cannot read Docker response")?;
    serde_json::from_slice(&bytes).or_code("invalid Docker response")
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn readable_array(value: &Value, entry_is_valid: impl Fn(&Value) -> bool) -> bool {
    value.is_null() || value.as_array().is_some_and(|items| items.iter().all(entry_is_valid))
}

fn validate_configuration(container: &Value) -> Result<()> {
    let config = &container["Config"];
    let host = &container["HostConfig"];
    let network = &container["NetworkSettings"];
    let is_string = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    let is_optional_object = |value: &Value| value.is_null() || value.is_object();
    if !config.is_object()
        || !host.is_object()
        || !readable_array(&config["Env"], Value::is_string)
        || !is_optional_object(&config["Labels"])
        || !readable_array(&host["Binds"], is_string)
        || !readable_array(&host["Mounts"], |mount| {
            is_string(&mount["Type"])
                && is_string(&mount["Target"])
                && if mount["Type"] == "bind" {
                    is_string(&mount["Source"])
                } else {
                    mount["Source"].is_null() || mount["Source"].is_string()
                }
        })
        || !readable_array(&container["Mounts"], |mount| {
            is_string(&mount["Destination"])
                && match mount["Type"].as_str() {
                    Some("bind") => is_string(&mount["Source"]),
                    Some("volume") => is_string(&mount["Name"]),
                    Some(kind) => !kind.is_empty(),
                    None => false,
                }
        })
        || !is_optional_object(&host["RestartPolicy"])
        || !readable_array(&host["GroupAdd"], is_string)
        || !readable_array(&host["VolumesFrom"], is_string)
        || !readable_array(&host["Links"], is_string)
        || !is_optional_object(network)
        || !is_optional_object(&network["Ports"])
        || !is_optional_object(&network["Networks"])
    {
        return Err(INVALID_CONFIGURATION);
    }
    Ok(())
}

fn is_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

pub fn validate_target(image: &str, announced_digest: &str) -> Result<()> {
    if announced_digest.strip_prefix("sha256:").is_some_and(is_id)
        && image
            .split_once('@')
            .is_some_and(|(name, digest)| [OFFICIAL_IMAGE, FORMER_IMAGE].contains(&name) && digest == announced_digest)
    {
        Ok(())
    } else {
        Err(Error::Code(
            "Docker update image must match the advertised official image digest",
        ))
    }
}

fn own_container(mountinfo: &str) -> Option<&str> {
    for line in mountinfo.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().take(6).collect();
        if let [_, _, _, source, "/etc/hostname", _] = fields.as_slice() {
            let Some((parent, "hostname")) = source.rsplit_once('/') else {
                continue;
            };
            let Some((prefix, id)) = parent.rsplit_once('/') else {
                continue;
            };
            if prefix.ends_with("/containers") && is_id(id) {
                return Some(id);
            }
        }
    }
    None
}

fn read_only_socket(mountinfo: &str) -> bool {
    // The usual `/var/run` path resolves to `/run` in the official image.
    mountinfo.lines().any(|line| {
        let fields: Vec<_> = line.split_ascii_whitespace().take(6).collect();
        matches!(fields.as_slice(), [_, _, _, _, "/var/run/docker.sock" | "/run/docker.sock", options]
            if options.split(',').any(|option| option == "ro"))
    })
}

fn digest_list(image: &Value) -> Vec<String> {
    array(&image["RepoDigests"])
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn enabled() -> bool {
    former_name::var("TWT_STATUS_DOCKER_UPDATES").is_ok_and(|value| matches!(value.as_str(), "1" | "true"))
}

fn socket_mount(container: &Value) -> Option<&Value> {
    array(&container["Mounts"])
        .iter()
        .find(|mount| matches!(mount["Destination"].as_str(), Some(SOCKET | "/run/docker.sock")))
}

fn data_mount<'a>(container: &'a Value, data_dir: &Path) -> Option<&'a Value> {
    let path = |mount: &'a Value| mount["Destination"].as_str().map(Path::new);
    let mounts = array(&container["Mounts"]);
    let containing_mount = mounts
        .iter()
        .filter_map(|mount| {
            path(mount)
                .filter(|path| data_dir.starts_with(path))
                .map(|path| (path, mount))
        })
        .max_by_key(|(path, _)| path.components().count())?;
    if mounts
        .iter()
        .filter_map(path)
        .any(|dest| dest != containing_mount.0 && dest.starts_with(data_dir))
    {
        return None;
    }
    let mount = containing_mount.1;
    (mount["RW"] == true && matches!(mount["Type"].as_str(), Some("bind" | "volume"))).then_some(mount)
}

fn container_name(container: &Value) -> Option<&str> {
    container["Name"]
        .as_str()
        .and_then(|name| name.strip_prefix('/'))
        .filter(|name| is_name(name))
}

fn deployment_reason(container: &Value, data_dir: &Path) -> Option<&'static str> {
    let label_has = |prefix| {
        container["Config"]["Labels"]
            .as_object()
            .is_some_and(|labels| labels.keys().any(|name| name.starts_with(prefix)))
    };
    if label_has("com.docker.swarm.") {
        return Some("swarm");
    }
    if label_has("io.kubernetes.") {
        return Some("kubernetes");
    }
    if validate_configuration(container).is_err()
        || container_name(container).is_none()
        || !container["Id"].as_str().is_some_and(is_id)
        || container["HostConfig"]["AutoRemove"] == true
        || container["HostConfig"]["NetworkMode"]
            .as_str()
            .is_some_and(|mode| mode.starts_with("container:"))
        || !array(&container["HostConfig"]["VolumesFrom"]).is_empty()
        || !array(&container["HostConfig"]["Links"]).is_empty()
        || !container["State"]["Running"].as_bool().unwrap_or(false)
        || container["State"]["Paused"] == true
        || container["State"]["Restarting"] == true
        || (server_settings_args(container).is_none() && agent_data_dir(container) != Some(data_dir))
    {
        return Some(UNSUPPORTED_CONTAINER);
    }
    if data_mount(container, data_dir).is_none() {
        return Some("data_not_mounted");
    }
    None
}

async fn inspect_current(data_dir: &Path) -> (DockerAvailability, Option<Value>) {
    let mut availability = DockerAvailability {
        socket_mounted: fs::metadata(SOCKET).is_ok_and(|metadata| metadata.file_type().is_socket()),
        ..DockerAvailability::default()
    };
    macro_rules! unavailable {
        ($reason:expr) => {{
            availability.reason = Some($reason);
            return (availability, None);
        }};
    }
    if std::env::var_os("KUBERNETES_SERVICE_HOST").is_some()
        || Path::new("/var/run/secrets/kubernetes.io/serviceaccount").is_dir()
        || fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroup| cgroup.contains("kubepods"))
    {
        unavailable!("kubernetes");
    }
    if !availability.socket_mounted {
        if enabled() {
            unavailable!("no_socket");
        }
        return (availability, None);
    }
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if read_only_socket(&mountinfo) {
        unavailable!("socket_read_only");
    }
    let Ok(docker) = Docker::new() else {
        unavailable!("socket_unavailable");
    };
    let Ok(version) = docker.read("/version").await else {
        unavailable!("socket_unavailable");
    };
    if !is_docker(&version) {
        unavailable!("not_docker");
    }
    let Some(id) = own_container(&mountinfo) else {
        unavailable!("container_unknown");
    };
    let container = match docker.container(id).await {
        Ok(container) => container,
        Err(INVALID_CONFIGURATION) => unavailable!(UNSUPPORTED_CONTAINER),
        Err(_) => unavailable!("container_unknown"),
    };
    if !container["Id"].as_str().is_some_and(is_id) {
        unavailable!(UNSUPPORTED_CONTAINER);
    }
    if container["Id"] != id {
        unavailable!("container_unknown");
    }
    availability.container_name = container_name(&container).map(str::to_owned);
    availability.swarm_service = container["Config"]["Labels"]["com.docker.swarm.service.name"]
        .as_str()
        .filter(|name| is_name(name))
        .map(str::to_owned);
    availability.image_ref = container["Config"]["Image"].as_str().map(str::to_owned);
    availability.image_id = container["Image"].as_str().map(str::to_owned);
    if let Some(id) = availability
        .image_id
        .as_ref()
        .and_then(|id| id.strip_prefix("sha256:"))
        .filter(|id| is_id(id))
    {
        if let Ok(image) = docker.image(id).await {
            availability.repo_digests = digest_list(&image);
        }
    }
    availability.reason = deployment_reason(&container, data_dir)
        .or_else(|| {
            (!socket_mount(&container).is_some_and(|mount| mount["Type"] == "bind" && mount["RW"] == true))
                .then_some("socket_read_only")
        })
        .or_else(|| (!enabled()).then_some("disabled"));
    (availability, Some(container))
}

fn is_docker(version: &Value) -> bool {
    version["Os"] == "linux"
        && array(&version["Components"])
            .iter()
            .any(|component| component["Name"] == "Engine")
}

pub async fn inspect(data_dir: &Path) -> DockerAvailability {
    let absolute = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_owned());
    inspect_current(&absolute).await.0
}

pub fn progress(data_dir: &Path) -> Option<UpdateProgress> {
    let state = data_dir.join(STATE_DIR);
    let mut progress: UpdateProgress = read_json(&state.join("progress.json")).ok()?;
    if progress.stage == UpdateStage::Pulling
        && files::open_private(&state.join("launch.lock"), false).is_ok_and(|lock| lock.try_lock().is_ok())
    {
        // A server restart can interrupt the download before any helper exists.
        progress.stage = UpdateStage::Failed;
    }
    Some(progress)
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = files::open_private(path, false)?;
    serde_json::from_reader(file).or_code("cannot read Docker update state")
}

pub(crate) fn write_json(directory: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let mut file = NamedTempFile::new_in(directory).or_code("cannot prepare Docker update state")?;
    serde_json::to_writer(&mut file, value).or_code("cannot write Docker update state")?;
    file.flush().or_code("cannot flush Docker update state")?;
    file.as_file().sync_all().or_code("cannot sync Docker update state")?;
    file.persist(directory.join(name))
        .or_code("cannot publish Docker update state")?;
    File::open(directory)
        .and_then(|dir| dir.sync_all())
        .or_code("cannot sync Docker update directory")
}

#[derive(Serialize, Deserialize)]
struct JobRequest {
    id: String,
    name: String,
    target: String,
}

impl JobRequest {
    fn for_container(id: String, container: &Value, target: &str) -> Result<Self> {
        let name = container_name(container).ok_or(INVALID_CONFIGURATION)?;
        Ok(Self {
            id,
            name: name.to_owned(),
            target: target.to_owned(),
        })
    }

    fn read(state: &Path, id: &str, target: &str) -> Result<Self> {
        // Old launchers also persisted the replacement and its derived settings.
        // The helper only needs the request and derives everything else again.
        let request: Self = read_json(&state.join("job.json"))?;
        if request.id != id || !is_name(&request.name) || request.target != target {
            return Err(Error::Code("invalid Docker update job"));
        }
        Ok(request)
    }
}

struct Job {
    request: JobRequest,
    old_id: String,
    replacement: Value,
    settings_args: Option<Vec<String>>,
    collector: bool,
}

impl Job {
    fn prepare(request: JobRequest, original: &Value, original_id: &str, data_dir: &Path) -> Result<Self> {
        if original["Id"] != original_id || container_name(original) != Some(&request.name) {
            return Err(Error::Code("the original Docker container changed"));
        }
        check_manual_deployment(original, data_dir)?;
        Ok(Self {
            old_id: original_id.to_owned(),
            replacement: replacement_config(original, &request.target, original_id)?,
            settings_args: server_settings_args(original),
            collector: agent_data_dir(original) == Some(data_dir) || paired_collector(data_dir),
            request,
        })
    }

    fn update(&self, state: &Path, stage: UpdateStage) -> Result<()> {
        write_progress(state, stage, &self.request.target)
    }

    fn abandon(&self, state: &Path, stage: UpdateStage, reason: FailureReason) -> Result<()> {
        let progress = UpdateProgress {
            stage,
            target: self.request.target.clone(),
            reason: Some(reason),
        };
        write_json(state, "progress.json", &progress)
    }

    fn old_name(&self) -> String {
        format!("twt-status-before-update-{}", self.request.id)
    }

    fn new_name(&self) -> String {
        format!("twt-status-after-update-{}", self.request.id)
    }

    fn rollback_name(&self) -> String {
        format!("twt-status-rollback-{}", self.request.id)
    }

    fn backup_path(&self, state: &Path) -> PathBuf {
        state.join(format!("before-{}.sqlite3", self.request.id))
    }
}

fn write_progress(state: &Path, stage: UpdateStage, target: &str) -> Result<()> {
    write_json(
        state,
        "progress.json",
        &UpdateProgress {
            stage,
            target: target.to_owned(),
            reason: None,
        },
    )
}

fn helper_name(job_id: &str) -> String {
    format!("status-page-update-{job_id}")
}

fn mount_request(mount: &Value, destination: &str) -> Value {
    let source_field = if mount["Type"] == "volume" { "Name" } else { "Source" };
    json!({
        "Type": mount["Type"],
        "Source": mount[source_field],
        "Target": destination,
        "ReadOnly": mount["RW"] != true,
    })
}

fn helper_mount_request(container: &Value, mount: &Value, destination: &str) -> Value {
    let Some(mut request) = array(&container["HostConfig"]["Mounts"])
        .iter()
        .find(|request| request["Type"] == mount["Type"] && request["Target"] == mount["Destination"])
        .and_then(Value::as_object)
        .cloned()
    else {
        return mount_request(mount, destination);
    };
    request.insert("Target".into(), json!(destination));
    if request.get("Source").and_then(Value::as_str).is_none_or(str::is_empty) && mount["Type"] == "volume" {
        request.insert("Source".into(), mount["Name"].clone());
    }
    request.into()
}

fn server_settings_args(container: &Value) -> Option<Vec<String>> {
    let command = container["Config"]["Cmd"].as_array()?;
    match command.as_slice() {
        [server] if server == "server" => Some(Vec::new()),
        [server, flag, value] if server == "server" && flag == "--settings" => {
            Some(vec!["--settings".into(), value.as_str()?.to_owned()])
        }
        _ => None,
    }
}

fn agent_data_dir(container: &Value) -> Option<&Path> {
    let command = container["Config"]["Cmd"].as_array()?;
    let (agent, args) = command.split_first()?;
    if agent != "agent" {
        return None;
    }
    let mut data_dir = None;
    let mut server_url = None;
    let mut token_file = None;
    let (pairs, remainder) = args.as_chunks::<2>();
    for pair in pairs {
        let value = pair[1].as_str().filter(|value| !value.is_empty())?;
        match pair[0].as_str()? {
            "--data-dir" if data_dir.is_none() => data_dir = Some(Path::new(value)),
            "--server-url" if server_url.is_none() => server_url = Some(value),
            "--token-file" if token_file.is_none() => token_file = Some(value),
            _ => return None,
        }
    }
    server_url?;
    remainder.is_empty().then_some(data_dir).flatten()
}

fn paired_collector(data_dir: &Path) -> bool {
    // The local-browser collector uses the same server command, but owns a
    // private paired installation instead of a server database.
    fs::symlink_metadata(data_dir.join(DATABASE)).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        && files::open_private(&data_dir.join("collector.json"), false).is_ok()
}

fn replacement_config(container: &Value, pinned: &str, id: &str) -> Result<Value> {
    validate_configuration(container)?;
    let mut config = container["Config"].as_object().cloned().ok_or(INVALID_CONFIGURATION)?;
    let mut host = container["HostConfig"]
        .as_object()
        .cloned()
        .ok_or(INVALID_CONFIGURATION)?;
    config.insert("Image".into(), json!(pinned));
    if config
        .get("Hostname")
        .and_then(Value::as_str)
        .is_some_and(|name| Some(name) == id.get(..12))
    {
        config.insert("Hostname".into(), Value::String(String::new()));
    }
    // Let the target image supply its identity. Operational environment
    // overrides (including a configured update channel) still belong to the deployment.
    if let Some(environment) = config.get_mut("Env").and_then(Value::as_array_mut) {
        environment.retain(|entry| {
            let key = entry
                .as_str()
                .and_then(|entry| entry.split_once('='))
                .map(|(key, _)| key);
            !matches!(
                key,
                Some(
                    "TWT_STATUS_CHANNEL"
                        | "TWT_STATUS_RELEASE_VERSION"
                        | "STATUS_PAGE_CHANNEL"
                        | "STATUS_PAGE_RELEASE_VERSION"
                )
            )
        });
    }
    if let Some(labels) = config.get_mut("Labels").and_then(Value::as_object_mut) {
        labels.remove("org.opencontainers.image.version");
        labels.remove("org.opencontainers.image.revision");
    }

    // Binds and explicit mounts already retain their options, including propagation
    // and security labels. Convert implicit volumes to named mounts by the same ID.
    let mut mounts = match host.remove("Mounts") {
        Some(Value::Array(mounts)) => mounts,
        _ => Vec::new(),
    };
    let mut binds = match host.remove("Binds") {
        Some(Value::Array(binds)) => binds,
        _ => Vec::new(),
    };
    for mount in array(&container["Mounts"])
        .iter()
        .filter(|mount| mount["Type"] == "volume")
    {
        let destination = mount["Destination"].as_str().ok_or(INVALID_CONFIGURATION)?;
        let source = mount["Name"].as_str().ok_or(INVALID_CONFIGURATION)?;
        if let Some(explicit) = mounts
            .iter_mut()
            .find(|item| item["Target"] == destination)
            .and_then(Value::as_object_mut)
        {
            if explicit.get("Source").and_then(Value::as_str).is_none_or(str::is_empty) {
                explicit.insert("Source".into(), json!(source));
            }
            continue;
        }
        if let Some(anonymous) = binds.iter_mut().find(|bind| {
            bind.as_str().is_some_and(|bind| {
                bind.split(':').next() == Some(destination)
                    && !bind.split(':').nth(1).is_some_and(|second| second.starts_with('/'))
            })
        }) {
            *anonymous = json!(format!("{source}:{}", anonymous.as_str().unwrap_or_default()));
            continue;
        }
        if binds
            .iter()
            .filter_map(Value::as_str)
            .any(|bind| bind.split(':').nth(1) == Some(destination))
        {
            continue;
        }
        mounts.push(mount_request(mount, destination));
    }
    host.insert("Mounts".into(), json!(mounts));
    host.insert("Binds".into(), json!(binds));

    // Bindings requested with an ephemeral host port must keep the actual port across replacement.
    if let Some(ports) = container["NetworkSettings"]["Ports"].as_object() {
        let bindings: Map<_, _> = ports
            .iter()
            .filter(|(_, port)| port.is_array())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !bindings.is_empty() {
            host.insert("PortBindings".into(), json!(bindings));
        }
    }
    let mut endpoints = Map::new();
    if let Some(networks) = container["NetworkSettings"]["Networks"].as_object() {
        for (name, network) in networks {
            let mut endpoint = Map::new();
            for key in ["IPAMConfig", "Links", "Aliases", "DriverOpts", "GwPriority"] {
                if let Some(option) = network.get(key) {
                    endpoint.insert(key.into(), option.clone());
                }
            }
            // Docker's default bridge has no user-configurable endpoint settings.
            if !matches!(name.as_str(), "bridge" | "host" | "none") {
                if let Some(mac) = network["MacAddress"].as_str().filter(|mac| !mac.is_empty()) {
                    endpoint.insert("MacAddress".into(), json!(mac));
                }
            }
            endpoints.insert(name.clone(), endpoint.into());
        }
    }
    config.insert("HostConfig".into(), host.into());
    config.insert("NetworkingConfig".into(), json!({"EndpointsConfig": endpoints}));
    Ok(config.into())
}

/// Pull the official image of a release and give the immutable reference that names it.
pub async fn release_image(version: &str) -> Result<String> {
    Docker::new()?.release(version, crate::updates::build_version()).await
}

pub async fn launch(data_dir: &Path, image: &str, announced_digest: &str) -> Result<()> {
    validate_target(image, announced_digest)?;
    let data_dir = data_dir
        .canonicalize()
        .or_code("cannot locate Docker update data directory")?;
    let (availability, container) = inspect_current(&data_dir).await;
    if availability.reason == Some(UNSUPPORTED_CONTAINER) {
        return Err(INVALID_CONFIGURATION);
    }
    if availability.reason.is_some() {
        return Err(Error::Code("automatic Docker updates are unavailable"));
    }
    let container = container.ok_or(Error::Code("cannot inspect the current container"))?;
    let state = data_dir.join(STATE_DIR);
    files::private_dir(&state)?;
    let lock = files::open_private(&state.join("launch.lock"), true)?;
    lock.try_lock().or_code("a Docker update is already active")?;
    ensure_idle(&data_dir)?;
    let request = JobRequest::for_container(new_job_id(), &container, image)?;
    let docker = Docker::new()?;
    let socket = socket_mount(&container).ok_or(Error::Code("missing Docker socket mount"))?;
    let helper = helper_config(
        &container,
        &data_dir,
        image,
        &request.id,
        helper_mount_request(&container, socket, SOCKET),
        None,
    )?;
    write_progress(&state, UpdateStage::Pulling, image)?;
    tokio::spawn(async move {
        let _lock = lock;
        match start_helper(&docker, &request, &state, &helper).await {
            Ok(id) => monitor_helper(&docker, &id, &data_dir, &state, &request.target).await,
            Err(error) => {
                tracing::warn!(%error, "could not launch Docker update helper");
                if progress(&data_dir)
                    .is_some_and(|progress| matches!(progress.stage, UpdateStage::Pulling | UpdateStage::Preparing))
                {
                    fail_preparation(&state, &request.target);
                }
            }
        }
    });
    Ok(())
}

fn new_job_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn ensure_idle(data_dir: &Path) -> Result<()> {
    if progress(data_dir).is_some_and(|progress| {
        !matches!(progress.stage, UpdateStage::Pulling)
            && (progress.stage.is_active() || progress.stage == UpdateStage::RollbackFailed)
    }) {
        Err(Error::Code("a Docker update is already active or needs recovery"))
    } else {
        Ok(())
    }
}

fn helper_config(
    container: &Value,
    data_dir: &Path,
    image: &str,
    job_argument: &str,
    socket: Value,
    manual_socket_group: Option<u32>,
) -> Result<Value> {
    let data_mount = data_mount(container, data_dir).ok_or(Error::Code("missing Docker data mount"))?;
    let destination = data_mount["Destination"]
        .as_str()
        .ok_or(Error::Code("invalid Docker data mount"))?;
    let mut groups = array(&container["HostConfig"]["GroupAdd"]).to_vec();
    if let Some(group) = manual_socket_group {
        groups.push(json!(group.to_string()));
    }
    Ok(json!({
        "Image": image,
        "Entrypoint": [BINARY],
        "Cmd": ["docker-update-helper", data_dir, job_argument],
        "Healthcheck": {"Test": ["NONE"]},
        "Labels": {(TARGET_LABEL): container["Id"]},
        "User": container["Config"]["User"],
        "HostConfig": {
            "AutoRemove": manual_socket_group.is_none(),
            "CapDrop": ["ALL"],
            "GroupAdd": groups,
            "Mounts": [helper_mount_request(container, data_mount, destination), socket],
            "NetworkMode": "none",
            "ReadonlyRootfs": true,
            "SecurityOpt": ["no-new-privileges"],
            "UsernsMode": container["HostConfig"]["UsernsMode"],
        }
    }))
}

async fn start_helper(docker: &Docker, request: &JobRequest, state: &Path, helper: &Value) -> Result<String> {
    docker.pull(&request.target).await?;
    write_json(state, "job.json", request)?;
    write_progress(state, UpdateStage::Preparing, &request.target)?;
    let id = docker
        .create("/containers/create", &[("name", &helper_name(&request.id))], helper)
        .await?;
    if let Err(error) = docker
        .change(
            POST,
            &format!("/containers/{id}/start"),
            &[],
            &[StatusCode::NOT_MODIFIED],
        )
        .await
    {
        // A timeout may happen after a successful start. Never remove a running helper.
        let running = docker
            .container(&id)
            .await
            .is_ok_and(|container| container["State"]["Running"] == true);
        if !running {
            let _ = docker
                .change(REMOVE, &format!("/containers/{id}"), &[], &[StatusCode::NOT_FOUND])
                .await;
            return Err(error);
        }
    }
    Ok(id)
}

fn fail_preparation(state: &Path, target: &str) {
    let _ = fs::remove_file(state.join("job.json"));
    if let Err(error) = write_progress(state, UpdateStage::Failed, target) {
        tracing::warn!(%error, "could not record Docker update failure");
    }
}

async fn monitor_helper(docker: &Docker, id: &str, data_dir: &Path, state: &Path, target: &str) {
    loop {
        // An auto-removed helper can exit before Docker receives the wait request.
        let exit = wait_for_helper(docker, id).await;
        if !progress(data_dir).is_some_and(|progress| progress.stage == UpdateStage::Preparing) {
            return;
        }
        let exited = exit.is_ok()
            || docker
                .lookup(id)
                .await
                .is_ok_and(|container| container.is_none_or(|container| container["State"]["Running"] == false));
        if exited {
            if progress(data_dir).is_some_and(|progress| progress.stage == UpdateStage::Preparing) {
                tracing::warn!(exit_code = exit.ok(), "Docker helper exited during update preparation");
                fail_preparation(state, target);
            }
            return;
        }
        // Leave preparation active on a transient Docker connection failure.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

pub async fn run_helper(data_dir: &Path, job_id: &str) -> Result<()> {
    let (job_id, manual_target) = match job_id.split_once(':') {
        Some((job_id, target)) if is_id(target) => (job_id, Some(target)),
        _ => (job_id, None),
    };
    if job_id.len() != 32 || uuid::Uuid::parse_str(job_id).is_err() || !data_dir.is_absolute() {
        return Err(Error::Code("invalid Docker update job arguments"));
    }
    let state = data_dir.join(STATE_DIR);
    files::private_dir(&state)?;
    let lock = files::open_private(&state.join("helper.lock"), true)?;
    lock.try_lock()
        .or_code("a Docker maintenance helper is already active")?;
    let docker = Docker::new()?;
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").or_code("cannot inspect Docker helper mounts")?;
    let helper_id = own_container(&mountinfo).ok_or(Error::Code("cannot identify this Docker helper"))?;
    let helper = docker.container(helper_id).await?;
    let target = helper["Config"]["Image"]
        .as_str()
        .ok_or(Error::Code("invalid Docker helper image"))?;
    if helper["Name"] != format!("/{}", helper_name(job_id)) {
        return Err(Error::Code("invalid Docker helper name"));
    }
    let original_id = helper["Config"]["Labels"][TARGET_LABEL]
        .as_str()
        .filter(|id| is_id(id))
        .ok_or(Error::Code("invalid Docker helper target"))?;
    let _launch_lock = if let Some(manual_target) = manual_target {
        if manual_target != original_id {
            return Err(Error::Code("invalid Docker helper target"));
        }
        let lock = files::open_private(&state.join("launch.lock"), true)?;
        lock.try_lock().or_code("a Docker update is already active")?;
        ensure_idle(data_dir)?;
        Some(lock)
    } else {
        None
    };
    let prepared = async {
        let original = docker.container(original_id).await?;
        let request = if manual_target.is_some() {
            JobRequest::for_container(job_id.to_owned(), &original, target)?
        } else {
            JobRequest::read(&state, job_id, target)?
        };
        Job::prepare(request, &original, original_id, data_dir)
    }
    .await;
    let job = match prepared {
        Ok(job) => job,
        Err(error) => {
            fail_preparation(&state, target);
            return Err(error);
        }
    };
    if manual_target.is_some() {
        // The terminal starter cannot repair progress if preparation aborts.
        // Publish it once preparation succeeds, while the launch lock is held.
        job.update(&state, UpdateStage::Preparing)?;
    }
    let result = apply(&docker, &job, data_dir, &state).await;
    if !progress(data_dir).is_some_and(|progress| progress.stage == UpdateStage::RollbackFailed) {
        let _ = fs::remove_file(state.join("job.json"));
    }
    result
}

/// Run from a one-shot container explicitly launched by the host Docker operator.
pub async fn run_manual(name: &str, image: &str, data_dir: &Path) -> Result<()> {
    let digest = image.split_once('@').map(|(_, digest)| digest).unwrap_or_default();
    validate_target(image, digest)?;
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").or_code("cannot inspect Docker starter mounts")?;
    if read_only_socket(&mountinfo) {
        return Err(Error::Code("the Docker socket mount is read-only"));
    }
    let docker = Docker::new()?;
    let own_id = own_container(&mountinfo).ok_or(Error::Code("cannot identify this Docker starter"))?;
    if docker.container(own_id).await?["Config"]["Image"] != image {
        return Err(Error::Code(
            "the Docker starter must run from the selected official image",
        ));
    }
    let group = fs::metadata(SOCKET)
        .or_code("cannot inspect Docker socket group")?
        .gid();
    manual_on_engine(&docker, name, image, data_dir, group).await
}

async fn manual_on_engine(docker: &Docker, name: &str, image: &str, data_dir: &Path, socket_group: u32) -> Result<()> {
    use std::path::Component;
    if !is_name(name) || !data_dir.is_absolute() || data_dir.components().any(|part| part == Component::ParentDir) {
        return Err(Error::Code("invalid Docker container name or data directory"));
    }
    if !is_docker(&docker.read("/version").await?) {
        return Err(Error::Code("standalone Docker Engine is required"));
    }
    // The commands shown for a collector only know the current names.
    let original = match former_name::former_container(name) {
        Some(former) if docker.lookup(name).await?.is_none() => docker.container(&former).await?,
        _ => docker.container(name).await?,
    };
    let former_data_dir = Path::new(former_name::FORMER_DATA_DIR);
    let data_dir = if data_dir == Path::new(former_name::DATA_DIR)
        && array(&original["Mounts"])
            .iter()
            .any(|mount| mount["Destination"] == former_name::FORMER_DATA_DIR)
    {
        former_data_dir
    } else {
        data_dir
    };
    check_manual_deployment(&original, data_dir)?;
    let job_id = new_job_id();
    let original_id = original["Id"].as_str().ok_or(INVALID_CONFIGURATION)?;
    docker.pull(image).await?;
    let socket = json!({"Type": "bind", "Source": SOCKET, "Target": SOCKET});
    let argument = format!("{job_id}:{original_id}");
    let helper = helper_config(&original, data_dir, image, &argument, socket, Some(socket_group))?;
    let id = docker
        .create("/containers/create", &[("name", &helper_name(&job_id))], &helper)
        .await?;
    let result = async {
        docker
            .change(
                POST,
                &format!("/containers/{id}/start"),
                &[],
                &[StatusCode::NOT_MODIFIED],
            )
            .await?;
        if wait_for_helper(docker, &id).await? == 0 {
            Ok(())
        } else {
            Err(Error::Code(
                "Docker update failed; check the application progress or the helper logs",
            ))
        }
    }
    .await;
    // If the caller was interrupted, the maintenance helper continues independently.
    // Removal without force can only clean up a stopped helper. Keep failed logs.
    if result.is_ok() {
        let _ = docker
            .change(REMOVE, &format!("/containers/{id}"), &[], &[StatusCode::NOT_FOUND])
            .await;
    }
    result
}

fn check_manual_deployment(container: &Value, data_dir: &Path) -> Result<()> {
    match deployment_reason(container, data_dir) {
        Some(UNSUPPORTED_CONTAINER) => Err(INVALID_CONFIGURATION),
        Some(_) => Err(Error::Code("manual Docker updates are unavailable for this container")),
        None => Ok(()),
    }
}

async fn wait_for_helper(docker: &Docker, id: &str) -> Result<i64> {
    let response = docker
        .request(
            POST,
            &format!("/containers/{id}/wait"),
            &[("condition", "not-running")],
            None,
            Duration::from_secs(600),
        )
        .await?;
    decode(response).await?["StatusCode"]
        .as_i64()
        .ok_or(Error::Code("invalid Docker helper result"))
}

async fn apply(docker: &Docker, job: &Job, data_dir: &Path, state: &Path) -> Result<()> {
    let mut replacement_id = None;
    let mut touched = false;
    let mut may_have_written = false;
    let mut step = FailureReason::Stop;
    let no_restart = json!({"Name": "no", "MaximumRetryCount": 0});
    let policy = &job.replacement["HostConfig"]["RestartPolicy"];
    let policy = if policy.is_null() { &no_restart } else { policy };
    let result = async {
        let original = docker.container(&job.old_id).await?;
        if original["Name"] != format!("/{}", job.request.name) || original["State"]["Running"] != true {
            return Err(Error::Code("the original Docker container changed"));
        }
        job.update(state, UpdateStage::Stopping)?;
        touched = true;
        // Even `always` must not restart the predecessor after a daemon restart
        // while the candidate has exclusive access to shared storage.
        docker.restart_policy(&job.old_id, &no_restart).await?;
        docker
            .change(
                POST,
                &format!("/containers/{}/stop", job.old_id),
                &[],
                &[StatusCode::NOT_MODIFIED],
            )
            .await?;
        if !job.collector {
            step = FailureReason::Backup;
            job.update(state, UpdateStage::BackingUp)?;
            database_task(data_dir, job.backup_path(state), false).await?;
        }
        step = FailureReason::Create;
        job.update(state, UpdateStage::Recreating)?;
        rename(docker, &job.old_id, &job.old_name()).await?;
        let id = match docker
            .create("/containers/create", &[("name", &job.new_name())], &job.replacement)
            .await
        {
            Ok(id) => id,
            Err(error) => {
                // A failed HTTP response does not imply the daemon skipped creation.
                // The operation-specific temporary name cannot match the production name.
                let Some(candidate) = docker.lookup(&job.new_name()).await? else {
                    return Err(error);
                };
                candidate["Id"]
                    .as_str()
                    .filter(|id| is_id(id))
                    .filter(|_| candidate["Config"]["Image"] == job.request.target)
                    .ok_or(error)?
                    .to_owned()
            }
        };
        replacement_id = Some(id.clone());
        rename(docker, &id, &job.request.name).await?;
        may_have_written = true;
        step = FailureReason::Start;
        docker
            .change(
                POST,
                &format!("/containers/{id}/start"),
                &[],
                &[StatusCode::NOT_MODIFIED],
            )
            .await?;
        step = FailureReason::HealthCheck;
        job.update(state, UpdateStage::CheckingHealth)?;
        wait_for_health(docker, &id, job).await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "Docker update failed");
        if !touched {
            job.update(state, UpdateStage::Failed)?;
            return Err(error);
        }
        let reason = match error {
            Error::Code(SERVER_EXITED | COLLECTOR_EXITED) => FailureReason::Exited,
            Error::Code(HEALTH_TIMED_OUT) => FailureReason::Timeout,
            _ => step,
        };
        let _ = job.abandon(state, UpdateStage::RollingBack, reason);
        let rollback = async {
            if let Some(id) = replacement_id {
                docker
                    .change(
                        REMOVE,
                        &format!("/containers/{id}"),
                        &[("force", "true")],
                        &[StatusCode::NOT_FOUND],
                    )
                    .await?;
                if may_have_written && !job.collector {
                    database_task(data_dir, job.backup_path(state), true).await?;
                }
            }
            restore_previous_container(docker, job, policy).await
        }
        .await;
        if let Err(error) = rollback {
            tracing::error!(%error, "Docker update rollback failed");
            job.abandon(state, UpdateStage::RollbackFailed, reason)?;
            return Err(error);
        }
        job.abandon(state, UpdateStage::RolledBack, reason)?;
        return Err(error);
    }
    // Keep the new container even if cleanup of the stopped predecessor fails.
    job.update(state, UpdateStage::Succeeded)?;
    remove_predecessor(docker, &job.old_id).await;
    Ok(())
}

fn ephemeral_ports(container: &Value) -> bool {
    let host = &container["HostConfig"];
    host["PublishAllPorts"] == true
        || host["PortBindings"].as_object().is_some_and(|ports| {
            ports
                .values()
                .flat_map(array)
                .any(|binding| matches!(binding["HostPort"].as_str(), Some("" | "0")))
        })
}

async fn restore_previous_container(docker: &Docker, job: &Job, policy: &Value) -> Result<()> {
    let original = docker.container(&job.old_id).await?;
    let was_renamed = original["Name"] != format!("/{}", job.request.name);
    // Engine picks a new ephemeral port on every container start. Recreate
    // from the original immutable local image in this case, retaining the
    // already captured host port and the original deployment identity.
    let recreate = original["State"]["Running"] == false && ephemeral_ports(&original);
    let id = if recreate {
        if !was_renamed {
            rename(docker, &job.old_id, &job.old_name()).await?;
        }
        let image = original["Image"]
            .as_str()
            .filter(|image| image.strip_prefix("sha256:").is_some_and(is_id))
            .ok_or(Error::Code("invalid original Docker image ID"))?;
        let mut config = job.replacement.as_object().cloned().ok_or(INVALID_CONFIGURATION)?;
        config.insert("Image".into(), json!(image));
        for field in ["Env", "Hostname", "Labels"] {
            config.insert(field.into(), original["Config"][field].clone());
        }
        let id = docker
            .create("/containers/create", &[("name", &job.rollback_name())], &config.into())
            .await?;
        rename(docker, &id, &job.request.name).await?;
        id
    } else {
        if was_renamed {
            rename(docker, &job.old_id, &job.request.name).await?;
        }
        docker.restart_policy(&job.old_id, policy).await?;
        job.old_id.clone()
    };
    docker
        .change(
            POST,
            &format!("/containers/{id}/start"),
            &[],
            &[StatusCode::NOT_MODIFIED],
        )
        .await?;
    wait_for_health(docker, &id, job).await?;
    if recreate {
        remove_predecessor(docker, &job.old_id).await;
    }
    Ok(())
}

async fn rename(docker: &Docker, id: &str, name: &str) -> Result<()> {
    docker
        .change(POST, &format!("/containers/{id}/rename"), &[("name", name)], &[])
        .await
}

async fn remove_predecessor(docker: &Docker, id: &str) {
    if let Err(error) = docker
        .change(REMOVE, &format!("/containers/{id}"), &[], &[StatusCode::NOT_FOUND])
        .await
    {
        tracing::warn!(%error, "could not remove the stopped predecessor after Docker update");
    }
}

async fn wait_for_health(docker: &Docker, id: &str, job: &Job) -> Result<()> {
    if job.collector {
        // Headless collectors have no local HTTP health endpoint. Verify the
        // launched process remains running and has not entered a restart loop.
        for _ in 0..5 {
            let state = docker.container(id).await?;
            if state["State"]["Running"] != true || state["State"]["Restarting"] == true || state["RestartCount"] != 0 {
                return Err(Error::Code(COLLECTOR_EXITED));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        return Ok(());
    }
    let settings = job
        .settings_args
        .as_deref()
        .ok_or(Error::Code("unsupported Docker server command"))?;
    let deadline = tokio::time::Instant::now() + HEALTH_TIMEOUT;
    // A rollback can restart a release that only has the former program.
    let entrypoint = &docker.container(id).await?["Config"]["Entrypoint"];
    let binary = if array(entrypoint).iter().any(|argument| argument == FORMER_BINARY) {
        FORMER_BINARY
    } else {
        BINARY
    };
    let command: Vec<_> = [binary, "healthcheck"]
        .into_iter()
        .chain(settings.iter().map(String::as_str))
        .collect();
    let health = async {
        loop {
            let state = docker.container(id).await?;
            if state["State"]["Running"] == false && state["State"]["Restarting"] != true {
                return Err(Error::Code(SERVER_EXITED));
            }
            if state["State"]["Running"] == true && state["State"]["Restarting"] != true {
                let exec = docker
                    .create(&format!("/containers/{id}/exec"), &[], &json!({"Cmd": command}))
                    .await;
                if let Ok(exec) = exec {
                    let response = docker
                        .request(
                            POST,
                            &format!("/exec/{exec}/start"),
                            &[],
                            Some(&json!({"Detach": true, "Tty": false})),
                            REQUEST_TIMEOUT,
                        )
                        .await?;
                    if response.status().is_success() {
                        loop {
                            let state = docker.read(&format!("/exec/{exec}/json")).await?;
                            if state["Running"] == false {
                                if state["ExitCode"] == 0 {
                                    return Ok(());
                                }
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::time::timeout_at(deadline, health)
        .await
        .or_code(HEALTH_TIMED_OUT)?
}

async fn database_task(data_dir: &Path, snapshot: PathBuf, restore: bool) -> Result<()> {
    let data_dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        let lock = files::open_private(&data_dir.join(".database-lock"), true)?;
        lock.try_lock().or_code("database is still in use")?;
        let database = data_dir.join(DATABASE);
        if restore {
            let backup = files::open_private(&snapshot, false)?;
            let mut copy = NamedTempFile::new_in(&data_dir).or_code("cannot stage Docker database rollback")?;
            io::copy(&mut &backup, &mut copy).or_code("cannot copy Docker database rollback")?;
            copy.as_file()
                .sync_all()
                .or_code("cannot sync Docker database rollback")?;
            for suffix in ["-wal", "-shm", "-journal"] {
                match fs::remove_file(data_dir.join(format!("{DATABASE}{suffix}"))) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return Err(Error::Code("cannot remove SQLite sidecar after failed update")),
                }
            }
            copy.persist(database)
                .or_code("cannot install Docker database rollback")?;
        } else {
            files::open_private(&database, false)?;
            let source = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            crate::store::backup_to(&source, &snapshot, false)?;
        }
        File::open(&data_dir)
            .and_then(|dir| dir.sync_all())
            .or_code("cannot sync Docker data directory")
    })
    .await
    .or_code("Docker database maintenance task failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_announced_official_digest_is_accepted() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let other = format!("sha256:{}", "b".repeat(64));
        assert!(validate_target(&format!("{OFFICIAL_IMAGE}@{digest}"), &digest).is_ok());
        assert!(validate_target(&format!("{OFFICIAL_IMAGE}@{other}"), &digest).is_err());
        assert!(validate_target(&format!("ghcr.io/third-party/twt-status@{digest}"), &digest).is_err());
        assert!(validate_target(&format!("{OFFICIAL_IMAGE}-fake@{digest}"), &digest).is_err());
        assert!(validate_target(&format!("{OFFICIAL_IMAGE}:main"), &digest).is_err());
    }

    #[test]
    fn discovers_the_full_container_id_and_read_only_socket() {
        let id = "a".repeat(64);
        let mountinfo = format!("200 100 0:38 /docker/containers/{id}/hostname /etc/hostname rw - ext4 /dev/vda rw\n201 100 0:38 /run/docker.sock /run/docker.sock ro - tmpfs tmpfs rw");
        assert_eq!(own_container(&mountinfo), Some(id.as_str()));
        assert!(read_only_socket(&mountinfo));
        assert!(own_container("200 100 0:38 /tmp/hostname /etc/hostname rw").is_none());
    }

    #[test]
    fn interrupted_pull_can_be_retried() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join(STATE_DIR);
        files::private_dir(&state).unwrap();
        let lock = files::open_private(&state.join("launch.lock"), true).unwrap();
        lock.try_lock().unwrap();
        write_json(
            &state,
            "progress.json",
            &UpdateProgress {
                stage: UpdateStage::Pulling,
                target: OFFICIAL_IMAGE.to_owned(),
                reason: None,
            },
        )
        .unwrap();
        assert_eq!(progress(directory.path()).unwrap().stage, UpdateStage::Pulling);
        drop(lock);
        assert_eq!(progress(directory.path()).unwrap().stage, UpdateStage::Failed);
        assert!(ensure_idle(directory.path()).is_ok());
    }

    #[test]
    fn helper_uses_the_same_subpath_and_bind_propagation() {
        let volume = json!({"Type":"volume", "Name":"anonymous-id", "Destination":"/data", "RW":true});
        let bind = json!({"Type":"bind", "Source":"/host/socket", "Destination":"/run/docker.sock", "RW":true});
        let container = json!({"HostConfig":{"Mounts":[
            {"Type":"volume", "Source":"", "Target":"/data", "VolumeOptions":{"Subpath":"server"}},
            {"Type":"bind", "Source":"/host/socket", "Target":"/run/docker.sock", "BindOptions":{"Propagation":"rslave"}}
        ]}});
        let data = helper_mount_request(&container, &volume, "/data");
        assert_eq!(data["Source"], "anonymous-id");
        assert_eq!(data["VolumeOptions"]["Subpath"], "server");
        let socket = helper_mount_request(&container, &bind, SOCKET);
        assert_eq!(socket["Target"], SOCKET);
        assert_eq!(socket["BindOptions"]["Propagation"], "rslave");
    }

    fn inspected_container(id: &str, host: Value) -> Value {
        json!({
            "Id": id,
            "Name": "/twt-status-example",
            "State": {"Running": true, "Paused": false, "Restarting": false},
            "Config": {"Cmd": ["server"], "Image": "example.test/twt-status:previous", "Env": null},
            "HostConfig": host,
            "Mounts": [
                {"Type": "volume", "Name": "status-data", "Source": "/var/lib/docker/volumes/status-data/_data",
                 "Destination": "/var/lib/twt-status", "Driver": "local", "Mode": "z", "RW": true, "Propagation": ""},
                {"Type": "bind", "Source": SOCKET, "Destination": SOCKET,
                 "Mode": "rw", "RW": true, "Propagation": "rprivate"}
            ],
            "NetworkSettings": {
                "Ports": {"8787/tcp": [{"HostIp": "192.0.2.10", "HostPort": "49152"}], "8788/tcp": null},
                "Networks": {"bridge": {"IPAMConfig": null, "Aliases": null}}
            }
        })
    }

    #[test]
    fn launcher_records_only_the_job_identity_and_target() {
        let directory = tempfile::tempdir().unwrap();
        let id = new_job_id();
        let target = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        let mut container = inspected_container(&"b".repeat(64), json!({}));
        container["Config"]["Env"] = json!(["EXAMPLE_VALUE=fictitious"]);
        let request = JobRequest::for_container(id.clone(), &container, &target).unwrap();
        write_json(directory.path(), "job.json", &request).unwrap();
        let saved: Value = read_json(&directory.path().join("job.json")).unwrap();
        assert_eq!(saved, json!({"id": id, "name": "twt-status-example", "target": target}));
    }

    #[test]
    fn helper_recomputes_a_legacy_job_from_the_original_container() {
        let directory = tempfile::tempdir().unwrap();
        let id = new_job_id();
        let target = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        let original_id = "b".repeat(64);
        write_json(
            directory.path(),
            "job.json",
            &json!({
                "id": id, "name": "twt-status-example", "target": target,
                "old_id": "c".repeat(64), "replacement": {"Image": "example.test/stale"},
                "settings_args": ["--settings", "/stale.json"], "collector": true,
            }),
        )
        .unwrap();
        let original = inspected_container(&original_id, json!({"Binds": ["status-data:/var/lib/twt-status"]}));
        let data_dir = Path::new("/var/lib/twt-status");
        let request = JobRequest::read(directory.path(), &id, &target).unwrap();
        let prepared = Job::prepare(request, &original, &original_id, data_dir).unwrap();
        assert_eq!(prepared.old_id, original_id);
        assert_eq!(prepared.replacement["Image"], target);
        assert_eq!(
            prepared.replacement["HostConfig"]["Binds"],
            original["HostConfig"]["Binds"]
        );
        assert_eq!(prepared.settings_args, Some(Vec::new()));
        assert!(!prepared.collector);

        let mut renamed = original.clone();
        renamed["Name"] = json!("/renamed-example");
        let request = JobRequest::read(directory.path(), &id, &target).unwrap();
        assert!(Job::prepare(request, &renamed, &original_id, data_dir).is_err());
    }

    #[test]
    fn helper_identifies_a_headless_collector_from_its_command() {
        let id = "b".repeat(64);
        let mut original = inspected_container(&id, json!({}));
        original["Config"]["Cmd"] = json!([
            "agent",
            "--data-dir",
            "/var/lib/twt-status",
            "--server-url",
            "https://example.test",
        ]);
        let data_dir = Path::new("/var/lib/twt-status");
        let target = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        let request = JobRequest::for_container(new_job_id(), &original, &target).unwrap();
        let prepared = Job::prepare(request, &original, &id, data_dir).unwrap();
        assert!(prepared.collector);
        assert_eq!(prepared.settings_args, None);
        assert_eq!(prepared.replacement["Cmd"], original["Config"]["Cmd"]);
    }

    fn fake_engine(directory: &Path, app: axum::Router) -> (Docker, tokio::task::JoinHandle<()>) {
        let socket = directory.join("d");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let engine = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = Client::builder()
            .tls_backend_preconfigured(crate::probe::tls::client_config(false))
            .unix_socket(socket)
            .no_proxy()
            .build()
            .unwrap();
        (Docker(client), engine)
    }

    /// Run one update against an Engine that fails at `failure`, and return what the updates
    /// page will read once the previous container is back.
    async fn abandoned_update(failure: &'static str, collector: bool) -> UpdateProgress {
        use axum::response::IntoResponse;
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("data");
        let state = data_dir.join(STATE_DIR);
        files::private_dir(&data_dir).unwrap();
        files::private_dir(&state).unwrap();
        if failure != "backup" {
            let database = data_dir.join(DATABASE);
            Connection::open(&database)
                .unwrap()
                .execute_batch("CREATE TABLE fixture (value TEXT)")
                .unwrap();
            fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let (old, new, exec) = ("b".repeat(64), "c".repeat(64), "e".repeat(64));
        let mut original = inspected_container(&old, json!({}));
        original["Mounts"][0]["Destination"] = json!(data_dir);
        if collector {
            original["Config"]["Cmd"] =
                json!(["agent", "--server-url", "https://example.test", "--data-dir", data_dir]);
        }
        let target = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        let request = JobRequest::for_container(new_job_id(), &original, &target).unwrap();
        let job = Job::prepare(request, &original, &old, &data_dir).unwrap();

        let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let call = format!("{} {}", request.method(), request.uri().path());
            let created = json!({"Id": new});
            let exec_id = json!({"Id": exec});
            let response = if call == format!("GET /containers/{old}/json") {
                axum::Json(original.clone()).into_response()
            } else if call == format!("GET /containers/{new}/json") {
                let running = failure != "exit";
                axum::Json(json!({"State": {"Running": running, "Restarting": false}})).into_response()
            } else if (failure == "stop" && call == format!("POST /containers/{old}/stop"))
                || (failure == "create" && call == "POST /containers/create")
                || (failure == "start" && call == format!("POST /containers/{new}/start"))
            {
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            } else if call == "POST /containers/create" {
                axum::Json(created).into_response()
            } else if call == format!("POST /containers/{old}/exec") {
                axum::Json(exec_id).into_response()
            } else if call == format!("GET /exec/{exec}/json") {
                axum::Json(json!({"Running": false, "ExitCode": 0})).into_response()
            } else if call == format!("POST /containers/{old}/update") {
                axum::Json(json!({})).into_response()
            } else if call.starts_with("GET ") {
                StatusCode::NOT_FOUND.into_response()
            } else {
                StatusCode::OK.into_response()
            };
            async move { response }
        });
        let (docker, engine) = fake_engine(directory.path(), app);
        let outcome = tokio::time::timeout(Duration::from_secs(10), apply(&docker, &job, &data_dir, &state))
            .await
            .unwrap();
        engine.abort();
        assert!(outcome.is_err(), "{failure}");
        progress(&data_dir).unwrap()
    }

    #[tokio::test]
    async fn rollback_records_why_the_replacement_was_abandoned() {
        for (failure, reason) in [
            ("stop", FailureReason::Stop),
            ("backup", FailureReason::Backup),
            ("create", FailureReason::Create),
            ("start", FailureReason::Start),
            ("exit", FailureReason::Exited),
        ] {
            let progress = abandoned_update(failure, false).await;
            assert_eq!(progress.stage, UpdateStage::RolledBack, "{failure}");
            assert_eq!(progress.reason, Some(reason), "{failure}");
        }
        let progress = abandoned_update("exit", true).await;
        assert_eq!(progress.reason, Some(FailureReason::Exited), "a collector that stops");
    }

    #[test]
    fn absent_or_unknown_failure_reasons_keep_the_progress_readable() {
        for document in [
            json!({"stage": "rolled_back", "target": "example"}),
            json!({"stage": "rolled_back", "target": "example", "reason": "added_by_a_newer_image"}),
        ] {
            let progress: UpdateProgress = serde_json::from_value(document).unwrap();
            assert_eq!(progress.stage, UpdateStage::RolledBack);
            assert_eq!(progress.reason, None);
        }
    }

    #[tokio::test]
    async fn monitor_records_an_auto_removed_helper_as_failed_during_preparation() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join(STATE_DIR);
        files::private_dir(&state).unwrap();
        let target = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        write_json(&state, "job.json", &json!({})).unwrap();
        write_progress(&state, UpdateStage::Preparing, &target).unwrap();

        let app = axum::Router::new().fallback(|| async { StatusCode::NOT_FOUND });
        let (docker, engine) = fake_engine(directory.path(), app);
        tokio::time::timeout(
            Duration::from_secs(5),
            monitor_helper(&docker, &"b".repeat(64), directory.path(), &state, &target),
        )
        .await
        .unwrap();
        engine.abort();

        assert_eq!(progress(directory.path()).unwrap().stage, UpdateStage::Failed);
        assert!(!state.join("job.json").exists());
        assert!(ensure_idle(directory.path()).is_ok());
    }

    #[test]
    fn replacement_preserves_volume_and_socket_across_docker_mount_syntaxes() {
        let id = "a".repeat(64);
        let target = "example.test/twt-status:next";
        let volume_bind = "status-data:/var/lib/twt-status";
        let socket_bind = "/var/run/docker.sock:/var/run/docker.sock:rw";
        let volume_mount = json!({"Type": "volume", "Source": "status-data", "Target": "/var/lib/twt-status",
            "VolumeOptions": {"NoCopy": true}});
        let socket_mount = json!({"Type": "bind", "Source": SOCKET, "Target": SOCKET,
            "BindOptions": {"Propagation": "rprivate"}});
        for (mount_options, binds, mounts) in [
            (
                json!({"Binds": [volume_bind, socket_bind]}),
                json!([volume_bind, socket_bind]),
                json!([]),
            ),
            (
                json!({"Binds": null, "Mounts": [volume_mount, socket_mount]}),
                json!([]),
                json!([volume_mount, socket_mount]),
            ),
            (
                json!({"Binds": [socket_bind], "Mounts": [volume_mount]}),
                json!([socket_bind]),
                json!([volume_mount]),
            ),
        ] {
            let mut host = json!({
                "GroupAdd": ["45678"], "SecurityOpt": ["no-new-privileges:true"], "ReadonlyRootfs": true,
                "RestartPolicy": {"Name": "unless-stopped", "MaximumRetryCount": 0},
                "PortBindings": {"8787/tcp": [{"HostIp": "192.0.2.10", "HostPort": ""}]}
            });
            host.as_object_mut()
                .unwrap()
                .extend(mount_options.as_object().unwrap().clone());
            let container = inspected_container(&id, host);
            let data_dir = Path::new("/var/lib/twt-status");
            assert_eq!(deployment_reason(&container, data_dir), None);
            assert!(check_manual_deployment(&container, data_dir).is_ok());
            let replacement = replacement_config(&container, target, &id).unwrap();
            assert_eq!(replacement["Image"], target);
            assert_eq!(replacement["HostConfig"]["Binds"], binds);
            assert_eq!(replacement["HostConfig"]["Mounts"], mounts);
            for key in ["GroupAdd", "SecurityOpt", "ReadonlyRootfs", "RestartPolicy"] {
                assert_eq!(replacement["HostConfig"][key], container["HostConfig"][key], "{key}");
            }
            assert_eq!(
                replacement["HostConfig"]["PortBindings"]["8787/tcp"][0]["HostPort"],
                "49152"
            );
        }
    }

    #[test]
    fn a_dedicated_collector_can_replace_itself() {
        let mut container = inspected_container(&"a".repeat(64), json!({}));
        container["Config"]["Cmd"] = json!([
            "agent",
            "--server-url",
            "https://example.test",
            "--data-dir",
            "/var/lib/twt-status"
        ]);
        let data_dir = Path::new("/var/lib/twt-status");
        assert_eq!(deployment_reason(&container, data_dir), None);
        container["Config"]["Cmd"][4] = json!("/elsewhere");
        assert_eq!(
            deployment_reason(&container, data_dir),
            Some(UNSUPPORTED_CONTAINER),
            "another data directory is not this collector's"
        );
    }

    #[tokio::test]
    async fn a_release_is_pinned_to_the_official_digest_of_its_tag() {
        use axum::http::{Method as Verb, StatusCode as Status, Uri};

        let directory = tempfile::tempdir().unwrap();
        let pinned = format!("{OFFICIAL_IMAGE}@sha256:{}", "a".repeat(64));
        let mirrored = format!("example.test/twt-status@sha256:{}", "b".repeat(64));
        let digests = json!([mirrored, pinned]);
        let app = axum::Router::new().fallback(move |method: Verb, uri: Uri| {
            let digests = digests.clone();
            async move {
                let pulled = "fromImage=ghcr.io%2Ftwtcloud%2Ftwt-status&tag=1.5.0";
                if method == Verb::POST && uri.path() == "/images/create" && uri.query() == Some(pulled) {
                    (Status::OK, "{}".to_owned())
                } else if uri.path() == format!("/images/{OFFICIAL_IMAGE}:1.5.0/json") {
                    let labels = json!({"org.opencontainers.image.version": "1.5.0-test.42"});
                    let image = json!({"RepoDigests": digests, "Config": {"Labels": labels}});
                    (Status::OK, image.to_string())
                } else {
                    (Status::NOT_FOUND, "{}".to_owned())
                }
            }
        });
        let (docker, engine) = fake_engine(directory.path(), app);
        for build in ["1.4.0", "1.5.0-test.42"] {
            assert_eq!(docker.release("1.5.0", build).await, Ok(pinned.clone()), "{build}");
        }
        assert!(
            docker.release("1.5.0", "1.5.0-test.43").await.is_err(),
            "a Stable promoted from an earlier Test"
        );
        assert!(docker.release("1.6.0", "1.4.0").await.is_err(), "an unpublished tag");
        assert!(
            docker.release("1.5.0/../../x", "1.4.0").await.is_err(),
            "only release numbers"
        );
        engine.abort();
    }

    #[test]
    fn absent_or_null_optional_fields_are_accepted() {
        let id = "a".repeat(64);
        let container = json!({"Config": {"Labels": null}, "HostConfig": {"Mounts": null}, "Mounts": null});
        let replacement = replacement_config(&container, "example.test/twt-status:next", &id).unwrap();
        assert_eq!(replacement["HostConfig"]["Mounts"], json!([]));
        assert_eq!(replacement["HostConfig"]["Binds"], json!([]));
        assert_eq!(replacement["NetworkingConfig"]["EndpointsConfig"], json!({}));
    }

    #[test]
    fn malformed_docker_configuration_is_unavailable_through_both_paths() {
        let id = "a".repeat(64);
        let valid = inspected_container(&id, json!({"Binds": ["status-data:/var/lib/twt-status"], "Mounts": []}));
        for (pointer, value) in [
            ("/Config", json!([])),
            ("/HostConfig", Value::Null),
            ("/HostConfig/Binds", json!({})),
            (
                "/HostConfig/Mounts",
                json!([{"Type": "bind", "Target": SOCKET, "Source": null}]),
            ),
            ("/Mounts/0/Name", Value::Null),
        ] {
            let mut container = valid.clone();
            *container.pointer_mut(pointer).unwrap() = value;
            let data_dir = Path::new("/var/lib/twt-status");
            assert_eq!(
                replacement_config(&container, "example.test/twt-status:next", &id),
                Err(INVALID_CONFIGURATION)
            );
            assert_eq!(deployment_reason(&container, data_dir), Some(UNSUPPORTED_CONTAINER));
            assert_eq!(
                check_manual_deployment(&container, data_dir),
                Err(INVALID_CONFIGURATION)
            );
        }
    }
}
