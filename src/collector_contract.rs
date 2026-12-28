//! Phase 4 boundaries shared by the server, scheduler and outbound collector.
//! Timestamps are UTC Unix seconds. Only the execution snapshot has a plaintext
//! projection of probe credentials. All protocol authority comes from the grant.

use crate::crypto::Secret;
use crate::engine::{Beat, Status};
use crate::error::{Error, Result};
use crate::http::admin::{single_header, Actor, ApiProblem, OpenApiOperation, SessionRequest};
use crate::monitor::{self, wire::WireKind, Kind, Monitor, Timing};
use crate::probe::TlsInfo;
use crate::store::OrgScope;
use crate::target_policy::TargetRules;
use crate::update_docker::FailureReason;
use async_trait::async_trait;
use http::{HeaderMap, Method, StatusCode};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::time::Duration;
use uuid::Uuid;

pub const MONITORS_PATH: &str = "/api/v1/agents/self/monitors";
pub const AGENT_PAIR_PATH: &str = "/agent/pair";
pub const HEARTBEATS_PATH: &str = "/api/v1/agents/self/heartbeats";
pub const PROTOCOL_HEADER: &str = "status-page-agent-protocol";
pub const VERSION_HEADER: &str = "status-page-agent-version";
pub const KINDS_HEADER: &str = "status-page-agent-kinds";
pub const OPTIONS_HEADER: &str = "status-page-agent-options";
pub const AGENT_ORGANISATION_HEADER: &str = "status-page-agent-organisation";
/// Option of a collector that can replace its own container.
pub const SELF_UPDATE_OPTION: &str = "self-update";
/// The release a collector is asked to install: a version number and nothing else.
pub const UPDATE_HEADER: &str = "status-page-agent-update";
/// The release a collector could not install, followed by the reason when it is known.
pub const UPDATE_FAILED_HEADER: &str = "status-page-agent-update-failed";
/// Option of a collector that applies the target policy.
pub const TARGET_POLICY_OPTION: &str = "target-policy";
/// The rules a shared collector applies, absent while nothing is restricted.
pub const TARGETS_HEADER: &str = "status-page-agent-targets";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFailure {
    pub version: String,
    pub reason: Option<FailureReason>,
}

impl UpdateFailure {
    pub(crate) fn reason_code(&self) -> Option<String> {
        match serde_json::to_value(self.reason?) {
            Ok(Value::String(code)) => Some(code),
            _ => None,
        }
    }

    pub fn header(&self) -> String {
        match self.reason_code() {
            Some(reason) => format!("{} {reason}", self.version),
            None => self.version.clone(),
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let (version, reason) = value.split_once(' ').unwrap_or((value, ""));
        crate::updates::is_release_version(version).then(|| Self {
            version: version.to_owned(),
            reason: serde_json::from_value(Value::String(reason.to_owned())).ok(),
        })
    }
}
pub const MAX_CAPABILITY_HEADER_BYTES: usize = 512;
pub const MAX_BATCH_BYTES: usize = 512 * 1024;
pub const MAX_BATCH_BEATS: usize = 250;
pub const MAX_CLOCK_SKEW_S: u64 = 60;
pub const REPLAY_HORIZON_S: u64 = 7 * 24 * 60 * 60;
pub const MAX_QUEUE_BYTES: u32 = 100_000_000;
pub const POLL_TIMEOUT: Duration = Duration::from_secs(30);
pub const OFFLINE_AFTER_S: i64 = 90;
pub const PUBLIC_UNKNOWN_AFTER_S: i64 = 600;
pub const LIVE_RESULT_MAX_AGE_S: i64 = 600;
const MAX_NAMES: usize = 32;
const MAX_NAME_BYTES: usize = 48;
const MAX_VERSION_BYTES: usize = 64;
const PROXY_OPTION: &str = "proxy";
const SHARED_PROBES: &[&str] = &["http", "keyword", "json-query", "dns", "port", "ping"];
pub(crate) fn phase5_configuration(kind: &str, transport: Transport) -> bool {
    transport == Transport::Proxy || crate::probe::phase5_probes().iter().any(|(name, _)| *name == kind)
}

fn known_probe(kind: &str) -> bool {
    SHARED_PROBES.contains(&kind) || crate::probe::phase5_probes().iter().any(|(name, _)| *name == kind)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// Existing `monitor.location_id` and collector identifier for remote locations.
    pub id: i64,
    pub kind: LocationKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationKind {
    Local,
    Shared { region: String },
    Private { owner: OrgScope },
}

/// Call with the row from a scoped lookup. A private foreign location is
/// indistinguishable from a missing row.
pub fn resolve_location(scope: OrgScope, id: i64, found: Option<&Location>) -> Result<&Location> {
    found
        .filter(|location| location.id == id)
        .filter(|location| match location.kind {
            LocationKind::Private { owner } => owner == scope,
            _ => true,
        })
        .ok_or(Error::NotFound)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAuthority {
    Platform,
    Organisation(OrgScope),
}

/// Minted by the agent credential lookup after validating scope, binding and lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentPrincipal {
    pub collector_id: i64,
    pub authority: AgentAuthority,
}

impl AgentPrincipal {
    pub const fn shared(collector_id: i64) -> Self {
        Self {
            collector_id,
            authority: AgentAuthority::Platform,
        }
    }

    pub const fn private(collector_id: i64, owner: OrgScope) -> Self {
        Self {
            collector_id,
            authority: AgentAuthority::Organisation(owner),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AgentGrant {
    pub principal: AgentPrincipal,
    // Digest identifies the exact credential again in a read or writer transaction.
    digest: [u8; 32],
}

impl AgentGrant {
    pub const fn new(principal: AgentPrincipal, digest: [u8; 32]) -> Self {
        Self { principal, digest }
    }

    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
pub struct AssignmentGeneration(i64);

impl AssignmentGeneration {
    pub const INITIAL: Self = Self(1);

    pub const fn new(value: i64) -> Option<Self> {
        if value > 0 {
            Some(Self(value))
        } else {
            None
        }
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for AssignmentGeneration {
    type Error = &'static str;

    fn try_from(value: i64) -> std::result::Result<Self, Self::Error> {
        Self::new(value).ok_or("invalid assignment generation")
    }
}

impl From<AssignmentGeneration> for i64 {
    fn from(generation: AssignmentGeneration) -> Self {
        generation.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedAssignment {
    pub scope: OrgScope,
    pub monitor_id: i64,
    pub location_id: i64,
    pub generation: AssignmentGeneration,
}

impl ScopedAssignment {
    /// Called against the current, active assignment after checking the live grant.
    pub fn authorizes(self, principal: AgentPrincipal, location: &Location, generation: AssignmentGeneration) -> bool {
        self.location_id == location.id
            && location.id == principal.collector_id
            && self.generation == generation
            && match (&location.kind, principal.authority) {
                (LocationKind::Shared { .. }, AgentAuthority::Platform) => true,
                (LocationKind::Private { owner }, AgentAuthority::Organisation(organisation)) => {
                    *owner == self.scope && *owner == organisation
                }
                _ => false,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KindName(String);

impl KindName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

impl TryFrom<String> for KindName {
    type Error = &'static str;

    fn try_from(name: String) -> std::result::Result<Self, Self::Error> {
        valid_name(&name).then_some(Self(name)).ok_or("invalid probe kind name")
    }
}

impl From<KindName> for String {
    fn from(name: KindName) -> Self {
        name.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub binary_version: String,
    pub kinds: Vec<KindName>,
    pub options: Vec<String>,
}

impl Capabilities {
    pub fn compiled() -> Self {
        // All baseline probes are compiled into this binary. Push, group and
        // domain are local server work and are not agent capabilities.
        Self {
            binary_version: crate::updates::installed_version().into(),
            kinds: SHARED_PROBES
                .iter()
                .copied()
                .chain(
                    crate::probe::phase5_probes()
                        .into_iter()
                        .filter_map(|(name, available)| available.then_some(name)),
                )
                .map(|name| KindName(name.into()))
                .collect(),
            options: if crate::probe::proxy::available() {
                vec![PROXY_OPTION.into()]
            } else {
                Vec::new()
            },
        }
    }

    pub(crate) fn for_this_build() -> &'static Self {
        static COMPILED: std::sync::LazyLock<Capabilities> = std::sync::LazyLock::new(Capabilities::compiled);
        &COMPILED
    }

    pub fn supports_kind(&self, name: &str) -> bool {
        self.kinds.iter().any(|kind| kind.as_str() == name)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    Direct,
    Proxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    LocalOnly,
    LocationPolicy,
    UnsupportedKind,
    UnsupportedTransport,
    InvalidConfiguration,
}

/// Pass the stable `Kind::name()` (or its stored wire name) after resolving
/// the location in scope. Use the same gate before opening any probe secrets.
pub fn eligibility(
    location: &LocationKind,
    capabilities: &Capabilities,
    kind: &str,
    transport: Transport,
) -> std::result::Result<(), UnavailableReason> {
    if matches!(kind, "push" | "group" | "domain") {
        return match (location, transport) {
            (LocationKind::Local, Transport::Direct) => Ok(()),
            (LocationKind::Local, Transport::Proxy) => Err(UnavailableReason::UnsupportedTransport),
            _ => Err(UnavailableReason::LocalOnly),
        };
    }
    if matches!(location, LocationKind::Shared { .. })
        && (!SHARED_PROBES.contains(&kind) || transport == Transport::Proxy)
    {
        return Err(UnavailableReason::LocationPolicy);
    }
    if !known_probe(kind) || !capabilities.supports_kind(kind) {
        return Err(UnavailableReason::UnsupportedKind);
    }
    if transport == Transport::Proxy
        && (!matches!(kind, "http" | "keyword" | "json-query")
            || !capabilities.options.iter().any(|option| option == PROXY_OPTION))
    {
        return Err(UnavailableReason::UnsupportedTransport);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolVersion(u16);

impl ProtocolVersion {
    pub const V1: Self = Self(1);

    pub const fn get(self) -> u16 {
        self.0
    }

    /// The upload header contains one selected version rather than an offer.
    pub fn selected(header: &str) -> ProtocolResult<Self> {
        let versions = parse_versions(header)?;
        match versions.as_slice() {
            [version] if *version == Self::V1 => Ok(*version),
            [_] => Err(ProtocolError::UnsupportedVersion),
            _ => Err(ProtocolError::InvalidHeaders),
        }
    }

    pub fn from_upload_headers(headers: &HeaderMap) -> ProtocolResult<Self> {
        Self::selected(required_header(headers, PROTOCOL_HEADER)?)
    }
}

#[derive(Debug, Clone)]
pub struct ProtocolOffer {
    pub versions: Vec<ProtocolVersion>,
    pub capabilities: Capabilities,
}

fn parse_versions(header: &str) -> ProtocolResult<Vec<ProtocolVersion>> {
    if header.len() > MAX_CAPABILITY_HEADER_BYTES {
        return Err(ProtocolError::InvalidHeaders);
    }
    let mut versions = Vec::new();
    for number in header.split(',').map(str::trim) {
        let version = number
            .parse::<u16>()
            .ok()
            .filter(|value| *value > 0)
            .filter(|value| value.to_string() == number)
            .ok_or(ProtocolError::InvalidHeaders)?;
        versions.push(ProtocolVersion(version));
        if versions.len() > MAX_NAMES {
            return Err(ProtocolError::InvalidHeaders);
        }
    }
    Ok(versions)
}

fn parse_names(header: &str) -> ProtocolResult<Vec<String>> {
    if header.len() > MAX_CAPABILITY_HEADER_BYTES {
        return Err(ProtocolError::InvalidHeaders);
    }
    let names = if header.is_empty() {
        Vec::new()
    } else {
        header.split(',').map(str::trim).collect::<Vec<_>>()
    };
    if names.len() > MAX_NAMES || !names.iter().all(|name| valid_name(name)) {
        return Err(ProtocolError::InvalidHeaders);
    }
    let mut names = names.into_iter().map(str::to_owned).collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

impl ProtocolOffer {
    pub fn from_config_headers(headers: &HeaderMap) -> ProtocolResult<Self> {
        Self::parse(
            required_header(headers, PROTOCOL_HEADER)?,
            required_header(headers, VERSION_HEADER)?,
            required_header(headers, KINDS_HEADER)?,
            single_header(headers, OPTIONS_HEADER)
                .map_err(|_| ProtocolError::InvalidHeaders)?
                .unwrap_or_default(),
        )
    }

    pub fn parse(versions: &str, binary_version: &str, kinds: &str, options: &str) -> ProtocolResult<Self> {
        if binary_version.is_empty()
            || binary_version.len() > MAX_VERSION_BYTES
            || !binary_version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+' | b'_'))
        {
            return Err(ProtocolError::InvalidHeaders);
        }
        Ok(Self {
            versions: parse_versions(versions)?,
            capabilities: Capabilities {
                binary_version: binary_version.into(),
                kinds: parse_names(kinds)?.into_iter().map(KindName).collect(),
                options: parse_names(options)?,
            },
        })
    }

    pub fn negotiate(&self) -> ProtocolResult<ProtocolVersion> {
        self.versions
            .contains(&ProtocolVersion::V1)
            .then_some(ProtocolVersion::V1)
            .ok_or(ProtocolError::UnsupportedVersion)
    }
}

fn required_header<'a>(headers: &'a HeaderMap, name: &'static str) -> ProtocolResult<&'a str> {
    single_header(headers, name)
        .ok()
        .flatten()
        .ok_or(ProtocolError::InvalidHeaders)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    Unauthorized,
    InvalidHeaders,
    UnsupportedVersion,
    InvalidBatch,
    BodyTooLarge,
    UnsupportedMediaType,
    ClockSkew,
    RateLimited,
    Unavailable,
    Internal,
}

pub type ProtocolResult<T> = std::result::Result<T, ProtocolError>;

impl From<ProtocolError> for ApiProblem {
    fn from(error: ProtocolError) -> Self {
        let (status, code) = match error {
            ProtocolError::Unauthorized => return ApiProblem::unauthorized(),
            ProtocolError::InvalidHeaders => (StatusCode::BAD_REQUEST, "invalid_agent_headers"),
            ProtocolError::UnsupportedVersion => (StatusCode::BAD_REQUEST, "unsupported_agent_protocol"),
            ProtocolError::InvalidBatch => (StatusCode::BAD_REQUEST, "invalid_heartbeat_batch"),
            ProtocolError::BodyTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "heartbeat_body_too_large"),
            ProtocolError::UnsupportedMediaType => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected_json"),
            ProtocolError::ClockSkew => (StatusCode::UNPROCESSABLE_ENTITY, "agent_clock_skew"),
            ProtocolError::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            ProtocolError::Unavailable => return ApiProblem::unavailable(),
            ProtocolError::Internal => return ApiProblem::internal(),
        };
        ApiProblem::new(status, code)
    }
}

/// A change cursor for the read/wakeup race. The HTTP ETag separately covers
/// effective policy and capabilities; it is opaque to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConfigRevision(pub i64);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSnapshot {
    pub collector_id: i64,
    pub revision: ConfigRevision,
    pub assignments: Vec<ExecutionAssignment>,
    pub unavailable: Vec<UnavailableAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnavailableAssignment {
    pub monitor_id: i64,
    pub generation: AssignmentGeneration,
    pub kind: KindName,
    pub reason: UnavailableReason,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionAssignment {
    pub settings: ExecutionSettings,
    pub probe: ExecutionProbe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSettings {
    pub monitor_id: i64,
    pub org_id: i64,
    pub generation: AssignmentGeneration,
    #[serde(with = "TimingWire")]
    pub timing: Timing,
    pub upside_down: bool,
    pub transport: Transport,
    pub maintenance: Vec<MaintenanceRule>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Timing", deny_unknown_fields)]
struct TimingWire {
    interval: u32,
    retry_interval: u32,
    max_retries: u8,
    timeout: u32,
    resend_interval: u32,
}

impl ExecutionSettings {
    pub fn new(assignment: ScopedAssignment, timing: Timing) -> Self {
        Self {
            org_id: assignment.scope.org_id,
            monitor_id: assignment.monitor_id,
            generation: assignment.generation,
            timing,
            upside_down: false,
            transport: Transport::Direct,
            maintenance: Vec::new(),
        }
    }

    /// Adapt the validated snapshot to the existing registry and beat rules.
    pub fn monitor(&self, location_id: i64, kind: Kind) -> Monitor {
        Monitor {
            id: self.monitor_id,
            org_id: self.org_id,
            location_id,
            name: format!("Monitor {}", self.monitor_id),
            description: None,
            active: true,
            kind,
            timing: self.timing,
            parent: None,
            upside_down: self.upside_down,
            expiry_notification: false,
            notifications: Vec::new(),
        }
    }
}

/// Effective enabled rules, including ancestor targets. The schedule tags and
/// civil values match the administration schedule format. C2 evaluates them
/// in the supplied IANA zone; no admin names, targets or descriptions travel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRule {
    pub time_zone: String,
    pub schedule: MaintenanceSchedule,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MaintenanceSchedule {
    Manual,
    Single {
        starts: String,
        duration_minutes: u32,
    },
    Interval {
        starts: String,
        every_days: u32,
        duration_minutes: u32,
    },
    Weekdays {
        days: Vec<u8>,
        time: String,
        duration_minutes: u32,
    },
    Monthdays {
        days: Vec<u8>,
        time: String,
        duration_minutes: u32,
    },
    Cron {
        expression: String,
        duration_minutes: u32,
    },
}

#[derive(Clone)]
pub enum ExecutionProbe {
    Known(Box<Kind>),
    /// Retain the stable name for availability reporting. Discard its payload.
    Unknown(KindName),
}

impl std::fmt::Debug for ExecutionProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Known(kind) => kind.name(),
            Self::Unknown(name) => name.as_str(),
        };
        f.debug_tuple("ExecutionProbe").field(&name).finish()
    }
}

impl ExecutionProbe {
    pub fn kind(&self) -> std::result::Result<&Kind, &KindName> {
        match self {
            Self::Known(kind) => Ok(kind),
            Self::Unknown(name) => Err(name),
        }
    }
}

impl<'de> Deserialize<'de> for ExecutionProbe {
    fn deserialize<D: Deserializer<'de>>(input: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TaggedProbe {
            #[serde(rename = "type")]
            name: KindName,
            #[serde(default)]
            spec: Value,
        }
        let probe = TaggedProbe::deserialize(input)?;
        if !known_probe(probe.name.as_str()) {
            return Ok(Self::Unknown(probe.name));
        }
        let tagged = Value::Object(
            [
                ("type".into(), Value::String(probe.name.into())),
                ("spec".into(), probe.spec),
            ]
            .into_iter()
            .collect(),
        );
        let kind: WireKind<Secret> =
            serde_json::from_value(tagged).map_err(|_| de::Error::custom("invalid execution probe"))?;
        Ok(Self::Known(Box::new(kind.into())))
    }
}

#[derive(Debug)]
pub enum ProjectionError {
    Unauthorized,
    Unavailable(UnavailableReason),
    Configuration(Error),
}

impl ExecutionAssignment {
    /// Pass metadata from the current active assignment and defer opening
    /// secrets until both placement and capability policy have passed. Use
    /// the same consistent read for the metadata and the secret load.
    pub fn project(
        principal: AgentPrincipal,
        assignment: ScopedAssignment,
        location: &Location,
        capabilities: &Capabilities,
        settings: ExecutionSettings,
        kind_name: &str,
        open_kind: impl FnOnce() -> Result<Kind>,
    ) -> std::result::Result<Self, ProjectionError> {
        if settings.org_id != assignment.scope.org_id
            || settings.monitor_id != assignment.monitor_id
            || !assignment.authorizes(principal, location, settings.generation)
        {
            return Err(ProjectionError::Unauthorized);
        }
        eligibility(&location.kind, capabilities, kind_name, settings.transport)
            .map_err(ProjectionError::Unavailable)?;
        let kind = open_kind().map_err(ProjectionError::Configuration)?;
        if kind.name() != kind_name
            || kind.transport() != settings.transport
            || monitor::validate(&settings.monitor(location.id, kind.clone())).is_err()
        {
            return Err(ProjectionError::Configuration(Error::Code(
                "invalid assigned monitor configuration",
            )));
        }
        Ok(Self {
            settings,
            probe: ExecutionProbe::Known(Box::new(kind)),
        })
    }

    /// Check the running build's capabilities again before scheduling. An
    /// unknown probe is unavailable even if a capability was advertised.
    pub fn runnable_monitor(
        &self,
        location: &Location,
        capabilities: &Capabilities,
    ) -> std::result::Result<Monitor, UnavailableReason> {
        resolve_location(
            OrgScope {
                org_id: self.settings.org_id,
            },
            location.id,
            Some(location),
        )
        .map_err(|_| UnavailableReason::LocationPolicy)?;
        let kind = self.probe.kind().map_err(|_| UnavailableReason::UnsupportedKind)?;
        if kind.transport() != self.settings.transport {
            return Err(UnavailableReason::InvalidConfiguration);
        }
        eligibility(&location.kind, capabilities, kind.name(), kind.transport())?;
        let monitor = self.settings.monitor(location.id, kind.clone());
        monitor::validate(&monitor).map_err(|_| UnavailableReason::InvalidConfiguration)?;
        Ok(monitor)
    }
}

impl ExecutionSnapshot {
    /// Only pass to the authenticated config response with `Cache-Control:
    /// no-store`. The snapshot itself has no general-purpose Serialize impl.
    pub fn wire(&self) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct WireAssignment<'a> {
            settings: &'a ExecutionSettings,
            #[serde(serialize_with = "serialize_probe")]
            probe: &'a ExecutionProbe,
        }
        #[derive(Serialize)]
        struct WireSnapshot<'a> {
            collector_id: i64,
            revision: ConfigRevision,
            assignments: Vec<WireAssignment<'a>>,
            unavailable: &'a [UnavailableAssignment],
        }
        WireSnapshot {
            collector_id: self.collector_id,
            revision: self.revision,
            assignments: self
                .assignments
                .iter()
                .map(|assignment| WireAssignment {
                    settings: &assignment.settings,
                    probe: &assignment.probe,
                })
                .collect(),
            unavailable: &self.unavailable,
        }
    }
}

fn serialize_probe<S: Serializer>(probe: &&ExecutionProbe, output: S) -> std::result::Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(transparent)]
    struct Plain(#[serde(serialize_with = "serialize_secret")] Secret);
    fn serialize_secret<S: Serializer>(secret: &Secret, output: S) -> std::result::Result<S::Ok, S::Error> {
        output.serialize_str(secret.expose())
    }
    match probe {
        ExecutionProbe::Known(kind) => WireKind::from(*kind.clone())
            .map_secrets(
                |http| http.map_secrets(|_, secret| Ok(Plain(secret))),
                |_, secret| Ok(Plain(secret)),
            )
            .map_err(|_| serde::ser::Error::custom("invalid execution probe"))?
            .serialize(output),
        ExecutionProbe::Unknown(name) => json!({"type": name}).serialize(output),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Diagnostic {
    Up,
    Down,
    Pending,
    Maintenance,
    Timeout,
    ConnectionFailed,
    CheckFailed,
}

impl Diagnostic {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Up => "Probe succeeded",
            Self::Down => "Probe failed",
            Self::Pending => "Probe retry pending",
            Self::Maintenance => "Maintenance",
            Self::Timeout => "Probe timed out",
            Self::ConnectionFailed => "Probe connection failed",
            Self::CheckFailed => "Probe check failed",
        }
    }
}

/// The v1 allow-list excludes certificate names and raw certificate data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsMetadata {
    pub not_after: i64,
    pub fingerprint_sha256: String,
}

impl TlsMetadata {
    fn valid(&self) -> bool {
        self.fingerprint_sha256.len() == 64
            && self
                .fingerprint_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeatEnvelope {
    uuid: Uuid,
    pub monitor_id: i64,
    pub generation: AssignmentGeneration,
    pub observed_at: i64,
    pub status: Status,
    pub retries: u8,
    pub duration_s: i64,
    /// A reported observation, never authority to notify or update live state.
    pub important: bool,
    pub diagnostic: Diagnostic,
    pub ping_ms: Option<u32>,
    pub tls: Option<TlsMetadata>,
}

impl BeatEnvelope {
    /// Reuse the engine's UUID and discard the tenant, free-form message and
    /// certificate names before writing to the outbound queue.
    pub fn from_beat(beat: &Beat, generation: AssignmentGeneration, tls: Option<&TlsInfo>) -> Option<Self> {
        let envelope = Self {
            uuid: beat.uuid,
            monitor_id: beat.monitor_id,
            generation,
            observed_at: beat.time,
            status: beat.status,
            retries: beat.retries,
            duration_s: beat.duration_s,
            important: beat.important,
            diagnostic: match beat.status {
                Status::Up => Diagnostic::Up,
                Status::Down => Diagnostic::Down,
                Status::Pending => Diagnostic::Pending,
                Status::Maintenance => Diagnostic::Maintenance,
            },
            ping_ms: beat.ping_ms,
            tls: tls
                .map(|tls| TlsMetadata {
                    not_after: tls.not_after,
                    fingerprint_sha256: tls.fingerprint_sha256.to_ascii_lowercase(),
                })
                .filter(TlsMetadata::valid),
        };
        envelope.valid().then_some(envelope)
    }

    pub const fn uuid(&self) -> Uuid {
        self.uuid
    }

    fn valid(&self) -> bool {
        !self.uuid.is_nil()
            && self.monitor_id > 0
            && self.retries <= 10
            && self.duration_s >= 0
            && self.tls.as_ref().is_none_or(TlsMetadata::valid)
    }

    /// Item-level validation. C1 rechecks the grant and the current active
    /// assignment and infers all tenant and notification authority at commit.
    pub fn admissible_at(&self, received_at: i64) -> bool {
        let age = received_at.saturating_sub(self.observed_at);
        self.valid() && (-(MAX_CLOCK_SKEW_S as i64)..=REPLAY_HORIZON_S as i64).contains(&age)
    }

    pub fn is_live_at(&self, received_at: i64) -> bool {
        self.admissible_at(received_at) && received_at.saturating_sub(self.observed_at) < LIVE_RESULT_MAX_AGE_S
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueTelemetry {
    pub pending: u32,
    pub bytes: u32,
    pub oldest_observed_at: Option<i64>,
    pub dropped_total: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCompletion {
    /// Persisted by the agent and reused until acknowledged. Equal to the
    /// batch episode ID. Send only after reaching the durable high-water mark.
    pub id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatBatch {
    /// Renew on retry while preserving all observation UUIDs and timestamps.
    pub sent_at: i64,
    pub queue: QueueTelemetry,
    pub replay_id: Option<Uuid>,
    pub replay_complete: Option<ReplayCompletion>,
    pub beats: Vec<BeatEnvelope>,
}

/// Capture once on receipt using the server UTC clock, before the writer queue.
/// C3 applies the byte limit when reading the request, including chunked bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveClock(pub i64);

impl ReceiveClock {
    /// Whole-request validation, before recording contact or calling ingestion.
    pub fn validate(self, batch: HeartbeatBatch, body_bytes: usize) -> ProtocolResult<ReceivedBatch> {
        if body_bytes > MAX_BATCH_BYTES {
            return Err(ProtocolError::BodyTooLarge);
        }
        if batch.beats.len() > MAX_BATCH_BEATS
            || batch.queue.bytes > MAX_QUEUE_BYTES
            || (batch.queue.pending == 0) != batch.queue.oldest_observed_at.is_none()
            || batch.replay_id.is_some_and(|id| id.is_nil())
            || batch
                .replay_complete
                .is_some_and(|marker| batch.replay_id != Some(marker.id) || !batch.beats.is_empty())
        {
            return Err(ProtocolError::InvalidBatch);
        }
        if self.0.abs_diff(batch.sent_at) > MAX_CLOCK_SKEW_S {
            return Err(ProtocolError::ClockSkew);
        }
        Ok(ReceivedBatch {
            received_at: self.0,
            batch,
        })
    }
}

pub struct ReceivedBatch {
    received_at: i64,
    batch: HeartbeatBatch,
}

impl ReceivedBatch {
    pub fn into_parts(self) -> (i64, HeartbeatBatch) {
        (self.received_at, self.batch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckOutcome {
    Accepted,
    Duplicate,
    /// Terminal and deliberately identical for an invalid, stale or foreign item.
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeatAck {
    pub uuid: Uuid,
    pub outcome: AckOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayAck {
    pub id: Uuid,
    pub outcome: AckOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchAck {
    /// One terminal outcome per submitted beat, in request order.
    pub results: Vec<BeatAck>,
    pub replay: Option<ReplayAck>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectorContact {
    Pending,
    Online,
    Offline { since: i64 },
}

impl CollectorContact {
    pub fn at(last_contact: Option<i64>, now: i64) -> Self {
        match last_contact {
            None => Self::Pending,
            Some(last) => {
                let since = last.saturating_add(OFFLINE_AFTER_S);
                if now >= since {
                    Self::Offline { since }
                } else {
                    Self::Online
                }
            }
        }
    }
}

/// Watermark from an observation eligible for current status when committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveObservation {
    pub generation: AssignmentGeneration,
    pub observed_at: i64,
    pub status: Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreshnessView {
    /// False for scheduler groups while the child is missing current data.
    pub current: bool,
    /// Public projection fallback until the ten-minute offline boundary.
    pub observed: Option<Status>,
    pub data_delayed: bool,
}

impl FreshnessView {
    /// Keep the persisted `interrupted_at` after renewed contact until an
    /// eligible sample of the current assignment clears it in the writer.
    pub fn remote(
        contact: CollectorContact,
        generation: AssignmentGeneration,
        observation: Option<LiveObservation>,
        interrupted_at: Option<i64>,
        now: i64,
    ) -> Self {
        let since = interrupted_at.or(match contact {
            CollectorContact::Offline { since } => Some(since),
            _ => None,
        });
        let observed = observation
            .filter(|sample| sample.generation == generation)
            .map(|sample| sample.status);
        let current = contact == CollectorContact::Online && since.is_none() && observed.is_some();
        let retained = since.is_some_and(|since| now < since.saturating_add(PUBLIC_UNKNOWN_AFTER_S));
        Self {
            current,
            observed: if current || retained { observed } else { None },
            data_delayed: since.is_some(),
        }
    }
}

#[derive(Clone)]
pub struct ConfigRead {
    pub snapshot: ExecutionSnapshot,
    /// Strong, quoted and opaque per collector, covering effective policy.
    pub etag: String,
}

#[async_trait]
pub trait AgentAuthorization: Send + Sync {
    /// Accept only a live agent-scoped digest bound to one remote collector.
    async fn authorize(&self, digest: [u8; 32], now: i64) -> ProtocolResult<AgentGrant>;
}

#[async_trait]
pub trait AgentConfiguration: Send + Sync {
    /// Recheck the grant and project the full current snapshot in one read.
    async fn read(&self, grant: &AgentGrant, capabilities: &Capabilities, now: i64) -> ProtocolResult<ConfigRead>;

    /// Wake after a relevant commit. Return immediately if the cursor is
    /// already stale; hold no read transaction while waiting. C3 imposes
    /// the timeout and reads again with a fresh clock before replying.
    async fn wait_for_change(&self, grant: &AgentGrant, after: ConfigRevision) -> ProtocolResult<()>;

    /// Record authenticated contact including a 304. Recheck the live grant
    /// in the writer. Return false if the release cursor is obsolete so C3
    /// reads again before returning the response.
    async fn record_contact(&self, grant: &AgentGrant, revision: ConfigRevision, now: i64) -> ProtocolResult<bool>;

    /// Record the version advertised on this poll together with its contact.
    /// The default allows adapters that only track contact time.
    async fn record_contact_with_capabilities(
        &self,
        grant: &AgentGrant,
        revision: ConfigRevision,
        now: i64,
        _capabilities: &Capabilities,
    ) -> ProtocolResult<bool> {
        self.record_contact(grant, revision, now).await
    }

    /// Keep the failure a collector reports for the release it was asked to install.
    async fn update_failed(&self, _grant: &AgentGrant, _failure: &UpdateFailure, _now: i64) -> ProtocolResult<()> {
        Ok(())
    }

    /// The release this collector is asked to install, if any.
    async fn requested_update(&self, _grant: &AgentGrant) -> ProtocolResult<Option<String>> {
        Ok(None)
    }

    /// What this collector may contact, unless it belongs to an organisation.
    async fn target_rules(&self, _grant: &AgentGrant) -> ProtocolResult<Option<TargetRules>> {
        Ok(None)
    }
}

#[async_trait]
pub trait HeartbeatIngestion: Send + Sync {
    /// Recheck grant and assignment, record contact even for an empty batch,
    /// and return acknowledgements only after the durable transaction commits.
    async fn ingest(&self, grant: &AgentGrant, batch: ReceivedBatch) -> ProtocolResult<BatchAck>;
}

#[async_trait]
pub trait HeartbeatDelivery: Send + Sync {
    /// The agent's upload transport. An error leaves the batch unacknowledged.
    async fn deliver(&self, batch: &HeartbeatBatch) -> ProtocolResult<BatchAck>;
}

/// Scheduler context seam for transport policy. The baseline uses the
/// existing ProbeCtx; later phases can supply location-aware contexts.
pub trait ProbeContextFactory: Send + Sync {
    fn for_assignment(
        &self,
        assignment: ScopedAssignment,
        location: &LocationKind,
        transport: Transport,
    ) -> Result<crate::probe::ProbeCtx>;
}

#[derive(Clone, Copy)]
pub enum CollectorAdminActor<'a> {
    Organisation(&'a Actor),
    Platform(&'a SessionRequest),
}

#[derive(Debug, Clone)]
pub struct CollectorSummary {
    pub location: Location,
    pub name: String,
    pub suspended: bool,
    pub last_contact_at: Option<i64>,
    pub binary_version: Option<String>,
    pub queue: Option<QueueTelemetry>,
    pub assignment_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum CollectorCommand {
    /// The platform supplies a region; an organisation creates private collectors.
    Create {
        name: String,
        region: Option<String>,
    },
    CreateAndPair {
        name: String,
        region: Option<String>,
    },
    IssuePairingCode {
        id: i64,
    },
    Pair {
        id: i64,
        expires_at: Option<i64>,
    },
    Rename {
        id: i64,
        name: String,
    },
    SetSuspended {
        id: i64,
        suspended: bool,
    },
    IssueCredential {
        id: i64,
        expires_at: Option<i64>,
    },
    RevokeCredential {
        id: i64,
    },
    Remove {
        id: i64,
    },
}

/// A request key scoped to the live actor and endpoint by the store.
#[derive(Clone, Copy)]
pub struct CollectorRequestKey {
    pub endpoint_key: [u8; 32],
    pub command_digest: [u8; 32],
}

pub enum CollectorChange {
    Saved(CollectorSummary),
    Removed,
    PairingCodeIssued {
        collector_id: i64,
        installation: Uuid,
        secret: Secret,
    },
    /// Use the administration one-time response path. Never serialize in a
    /// collector detail response or store plaintext as an idempotency reply.
    Credential {
        id: i64,
        secret: Secret,
    },
}

#[async_trait]
pub trait CollectorAdministration: Send + Sync {
    /// The HTTP surface remains dormant until an administration adapter is installed.
    fn is_available(&self) -> bool {
        true
    }

    /// Scope assignments and counts for organisation views, including shared regions.
    async fn list(
        &self,
        actor: CollectorAdminActor<'_>,
        now: i64,
    ) -> std::result::Result<Vec<CollectorSummary>, ApiProblem>;
    async fn get(
        &self,
        actor: CollectorAdminActor<'_>,
        id: i64,
        now: i64,
    ) -> std::result::Result<CollectorSummary, ApiProblem>;

    /// Recheck current permissions and recent reauthentication for credential
    /// changes in the writer transaction. C5 owns the HTTP and UI adapters.
    async fn apply(
        &self,
        actor: CollectorAdminActor<'_>,
        command: CollectorCommand,
        now: i64,
    ) -> std::result::Result<CollectorChange, ApiProblem>;

    /// Consume the key in the same writer transaction as the change and audit
    /// row. Replays return a conflict and never return a credential.
    async fn apply_once(
        &self,
        _actor: CollectorAdminActor<'_>,
        _command: CollectorCommand,
        _request: CollectorRequestKey,
        _now: i64,
    ) -> std::result::Result<CollectorChange, ApiProblem> {
        Err(ApiProblem::unavailable())
    }
}

/// Draft 2020-12 JSON Schemas embedded verbatim in the OpenAPI 3.1 operations.
pub mod schemas {
    use super::*;

    fn object(properties: Value, required: &[&str]) -> Value {
        json!({"type":"object", "additionalProperties":false, "properties":properties, "required":required})
    }

    fn integer(min: i64, max: i64) -> Value {
        json!({"type":"integer", "minimum":min, "maximum":max})
    }

    fn nullable(schema: Value) -> Value {
        json!({"anyOf":[schema, {"type":"null"}]})
    }

    fn array(items: Value) -> Value {
        json!({"type":"array", "items":items})
    }

    fn timestamp() -> Value {
        integer(i64::MIN, i64::MAX)
    }

    fn id() -> Value {
        integer(1, i64::MAX)
    }

    fn uuid() -> Value {
        json!({"type":"string", "format":"uuid", "not":{"const":"00000000-0000-0000-0000-000000000000"}})
    }

    fn kind_name() -> Value {
        json!({"type":"string", "maxLength":MAX_NAME_BYTES, "pattern":"^[a-z][a-z0-9-]*$"})
    }

    fn http_spec(secret: &Value) -> Value {
        let string = json!({"type":"string"});
        object(
            json!({
                "url":{"type":"string", "format":"uri"}, "query":nullable(secret.clone()), "method":string,
                "headers":{"type":"object", "additionalProperties":secret}, "body":nullable(secret.clone()),
                "basic_auth":nullable(object(json!({"username":secret,"password":secret}), &["username", "password"])),
                "proxy":nullable(crate::monitor::phase5::schema::proxy(secret)),
                "accepted_status_codes":array(string), "max_redirects":integer(0, 255), "ignore_tls":{"type":"boolean"}
            }),
            &["url"],
        )
    }

    fn probe() -> Value {
        let mut alternatives = probe_alternatives(&json!({"type":"string"}));
        let known: Vec<_> = SHARED_PROBES
            .iter()
            .copied()
            .chain(crate::probe::phase5_probes().into_iter().map(|(name, _)| name))
            .collect();
        alternatives.push(object(
            json!({
                "type":{"allOf":[kind_name(), {"not":{"enum":known}}]}, "spec":{}
            }),
            &["type"],
        ));
        json!({"oneOf": alternatives, "description":"Unknown probe names are retained as unavailable and their spec is discarded."})
    }

    pub(crate) fn admin_probe() -> Value {
        let secret = json!({"oneOf":[{"type":"string", "writeOnly":true}, secret_marker()],
            "description":"Omit or use null to clear optional credentials. Use a string to replace or a set marker to retain at the same target and location."});
        admin_probe_with_secret(&secret)
    }

    pub(crate) fn admin_probe_view() -> Value {
        admin_probe_with_secret(&secret_marker())
    }

    fn secret_marker() -> Value {
        object(json!({"set":{"const":true}}), &["set"])
    }

    fn admin_probe_with_secret(secret: &Value) -> Value {
        let mut alternatives = probe_alternatives(secret);
        for name in ["push", "group"] {
            alternatives.push(object(json!({"type":{"const":name}}), &["type"]));
        }
        let domain = object(
            json!({
                "host": {"type":"string"},
                "manual_expiry": nullable(json!({"type":"string", "format":"date"})),
                "confirm_registered_domain": {"type":"boolean"}
            }),
            &["host"],
        );
        alternatives.push(object(
            json!({"type":{"const":"domain"}, "spec":domain}),
            &["type", "spec"],
        ));
        json!({"oneOf":alternatives})
    }

    fn probe_alternatives(secret: &Value) -> Vec<Value> {
        let string = json!({"type":"string"});
        let keyword = object(json!({"keyword":string, "inverted":{"type":"boolean"}}), &["keyword"]);
        let query = object(
            json!({
                "path":string, "operator":{"enum":["==", "!=", "<", "<=", ">", ">=", "contains"]}, "expected":{}
            }),
            &["path", "operator", "expected"],
        );
        let dns_condition = object(
            json!({"operator":{"enum":["==", "contains"]}, "value":string}),
            &["operator", "value"],
        );
        let specs = [
            ("http", http_spec(secret)),
            (
                "keyword",
                object(json!({"http":http_spec(secret), "check":keyword}), &["http", "check"]),
            ),
            (
                "json-query",
                object(json!({"http":http_spec(secret), "check":query}), &["http", "check"]),
            ),
            (
                "dns",
                object(
                    json!({
                        "host":string, "record_type":{"enum":["A", "AAAA", "CAA", "CNAME", "MX", "NS", "PTR", "SOA", "SRV", "TXT"]},
                        "servers":string, "port":integer(1, 65535), "conditions":array(dns_condition)
                    }),
                    &["host", "record_type", "servers"],
                ),
            ),
            (
                "port",
                object(
                    json!({"host":string, "port":integer(1, 65535), "tls":{"type":"boolean"}}),
                    &["host", "port"],
                ),
            ),
            (
                "ping",
                object(json!({"host":string, "packet_count":integer(1, 255)}), &["host"]),
            ),
        ];
        specs
            .into_iter()
            .chain(crate::monitor::phase5::schema::specs(secret))
            .map(|(name, spec)| object(json!({"type":{"const":name}, "spec":spec}), &["type", "spec"]))
            .collect()
    }

    fn maintenance() -> Value {
        let string = json!({"type":"string"});
        let duration = integer(1, 10080);
        let schedule = json!({"oneOf":[
            object(json!({"kind":{"const":"manual"}}), &["kind"]),
            object(json!({"kind":{"const":"single"}, "starts":string, "duration_minutes":duration}), &["kind", "starts", "duration_minutes"]),
            object(json!({"kind":{"const":"interval"}, "starts":string, "duration_minutes":duration, "every_days":integer(1, i64::from(u32::MAX))}), &["kind", "starts", "duration_minutes", "every_days"]),
            object(json!({"kind":{"const":"weekdays"}, "days":array(integer(1, 7)), "time":string, "duration_minutes":duration}), &["kind", "days", "time", "duration_minutes"]),
            object(json!({"kind":{"const":"monthdays"}, "days":array(integer(1, 31)), "time":string, "duration_minutes":duration}), &["kind", "days", "time", "duration_minutes"]),
            object(json!({"kind":{"const":"cron"}, "expression":string, "duration_minutes":duration}), &["kind", "expression", "duration_minutes"])
        ]});
        object(
            json!({
                "time_zone":string, "schedule":schedule,
                "started_at":nullable(timestamp()), "ended_at":nullable(timestamp())
            }),
            &["time_zone", "schedule"],
        )
    }

    pub fn snapshot() -> Value {
        let timing = object(
            json!({
                "interval":integer(20, 86400), "retry_interval":integer(20, 86400),
                "max_retries":integer(0, 10), "timeout":integer(1, 69120), "resend_interval":integer(0, 1000)
            }),
            &[
                "interval",
                "retry_interval",
                "max_retries",
                "timeout",
                "resend_interval",
            ],
        );
        let settings = object(
            json!({
                "monitor_id":id(), "org_id":id(), "generation":id(), "timing":timing,
                "maintenance":array(maintenance()), "upside_down":{"type":"boolean"}, "transport":{"enum":["direct", "proxy"]}
            }),
            &[
                "monitor_id",
                "org_id",
                "generation",
                "timing",
                "maintenance",
                "upside_down",
                "transport",
            ],
        );
        let assignment = object(json!({"settings":settings, "probe":probe()}), &["settings", "probe"]);
        let unavailable = object(
            json!({
                "monitor_id":id(), "generation":id(), "kind":kind_name(),
                "reason":{"enum":["local_only", "location_policy", "unsupported_kind", "unsupported_transport", "invalid_configuration"]}
            }),
            &["monitor_id", "generation", "kind", "reason"],
        );
        object(
            json!({
                "collector_id":id(), "revision":integer(0, i64::MAX), "assignments":array(assignment), "unavailable":array(unavailable)
            }),
            &["collector_id", "revision", "assignments", "unavailable"],
        )
    }

    pub fn heartbeat_batch() -> Value {
        let u32_range = integer(0, i64::from(u32::MAX));
        let queue = object(
            json!({
                "pending":u32_range, "bytes":integer(0, i64::from(MAX_QUEUE_BYTES)),
                "oldest_observed_at":nullable(timestamp()), "dropped_total":u32_range
            }),
            &["pending", "bytes", "dropped_total"],
        );
        let tls = object(
            json!({
                "not_after":timestamp(), "fingerprint_sha256":{"type":"string", "pattern":"^[0-9a-f]{64}$"}
            }),
            &["not_after", "fingerprint_sha256"],
        );
        let beat = object(
            json!({
                "uuid":uuid(), "monitor_id":id(), "generation":id(), "observed_at":timestamp(),
                "status":{"enum":["up", "down", "pending", "maintenance"]}, "retries":integer(0, 10),
                "duration_s":integer(0, i64::MAX), "important":{"type":"boolean"},
                "diagnostic":{"enum":["up", "down", "pending", "maintenance", "timeout", "connection_failed", "check_failed"]},
                "ping_ms":nullable(u32_range), "tls":nullable(tls)
            }),
            &[
                "uuid",
                "monitor_id",
                "generation",
                "observed_at",
                "status",
                "retries",
                "duration_s",
                "important",
                "diagnostic",
            ],
        );
        object(
            json!({
                "sent_at":timestamp(), "queue":queue, "replay_id":nullable(uuid()),
                "replay_complete":nullable(object(json!({"id":uuid()}), &["id"])),
                "beats":{"type":"array", "maxItems":MAX_BATCH_BEATS, "items":beat}
            }),
            &["sent_at", "queue", "beats"],
        )
    }

    pub fn batch_ack() -> Value {
        let outcome = json!({"enum":["accepted", "duplicate", "refused"]});
        let beat = object(json!({"uuid":uuid(), "outcome":outcome}), &["uuid", "outcome"]);
        let replay = object(json!({"id":uuid(), "outcome":outcome}), &["id", "outcome"]);
        object(
            json!({
                "results":{"type":"array", "maxItems":MAX_BATCH_BEATS, "items":beat}, "replay":nullable(replay)
            }),
            &["results"],
        )
    }

    pub fn problem() -> Value {
        object(
            json!({
                "type":{"const":"about:blank"}, "title":{"type":"string"}, "status":integer(400, 599),
                "code":{"type":"string"}, "errors":array(object(json!({"field":{"type":"string"},"code":{"type":"string"}}), &["field", "code"]))
            }),
            &["type", "title", "status", "code"],
        )
    }
}

/// C3 uses these operations when C7 composes the mounted agent API.
pub fn openapi() -> Vec<OpenApiOperation> {
    fn header(name: &str, required: bool, description: &str, limit: usize) -> Value {
        json!({"name":name, "in":"header", "required":required, "description":description,
            "schema":{"type":"string", "maxLength":limit}})
    }
    fn problem(error: ProtocolError) -> Value {
        let problem = ApiProblem::from(error);
        let status = problem.status();
        let mut response = json!({"description":status.canonical_reason().unwrap_or("Request failed"),
        "content":{"application/problem+json":{"schema":schemas::problem(), "example":{
            "type":"about:blank", "title":status.canonical_reason().unwrap_or("Request failed"),
            "status":status.as_u16(), "code":problem.code()
        }}}});
        if status == StatusCode::UNAUTHORIZED {
            response["headers"] = json!({"WWW-Authenticate":{"schema":{"const":"Bearer"}}});
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            response["headers"] = json!({
                "RateLimit":{"schema":{"type":"string"}}, "RateLimit-Policy":{"schema":{"type":"string"}},
                "Retry-After":{"schema":{"type":"integer"}}
            });
        }
        response
    }
    let config_headers = json!({
        "ETag":{"schema":{"type":"string"}, "description":"Strong opaque validator scoped to the collector and response."},
        "Cache-Control":{"schema":{"const":"no-store"}},
        "RateLimit":{"schema":{"type":"string"}},
        "RateLimit-Policy":{"schema":{"type":"string"}},
        (PROTOCOL_HEADER):{"schema":{"const":"1"}, "description":"Selected protocol version."},
        (AGENT_ORGANISATION_HEADER):{"schema":{"type":"integer","minimum":1},
            "description":"Owner of the authenticated private collector. Omitted for shared collectors."},
        (UPDATE_HEADER):{"schema":{"type":"string"},
            "description":"Release to install, a version number. Sent to a collector with the self-update option while an administrator asks for it."},
        (TARGETS_HEADER):{"schema":{"type":"string"},
            "description":"JSON object with checks_per_minute, the limit for one host, and denied_networks, refused on top of private and reserved addresses. Sent to a shared collector while the target policy is on."}
    });
    let security = json!([{"bearerAuth":[]}]);
    let get = json!({
        "operationId":"agentMonitors", "summary":"Read the collector's full execution snapshot", "security":security,
        "description":"Agent bearer only. The matching ETag waits up to 30 seconds; a 304 still records contact. Keep the executable snapshot in memory.",
        "parameters":[
            header(PROTOCOL_HEADER, true, "Supported versions as a comma-separated list; the server selects a common version.", MAX_CAPABILITY_HEADER_BYTES),
            header(VERSION_HEADER, true, "Agent binary version.", MAX_VERSION_BYTES),
            header(KINDS_HEADER, true, "Comma-separated stable Kind names; unknown names are allowed.", MAX_CAPABILITY_HEADER_BYTES),
            header(OPTIONS_HEADER, false, "Comma-separated execution options, such as proxy.", MAX_CAPABILITY_HEADER_BYTES),
            header(UPDATE_FAILED_HEADER, false, "Release that could not be installed, then the reason when known.", MAX_VERSION_BYTES),
            {"name":"If-None-Match", "in":"header", "schema":{"type":"string"}}
        ],
        "responses":{
            "200":{"description":"Full replacement", "headers":config_headers,
                "content":{"application/json":{"schema":schemas::snapshot(), "example":fixtures::snapshot()}}},
            "304":{"description":"Snapshot unchanged", "headers":config_headers},
            "400":problem(ProtocolError::UnsupportedVersion), "401":problem(ProtocolError::Unauthorized),
            "429":problem(ProtocolError::RateLimited), "503":problem(ProtocolError::Unavailable), "500":problem(ProtocolError::Internal)
        }
    });
    let post = json!({
        "operationId":"agentHeartbeats", "summary":"Upload results for the current collector", "security":security,
        "description":"Agent bearer only. Times are UTC Unix seconds. A batch retry renews sent_at and preserves the exact observations. A completion marker is sent in an empty batch with the same replay_id after the agent durably acknowledges the replay cutoff.",
        "parameters":[header(PROTOCOL_HEADER, true, "One selected version (1).", MAX_CAPABILITY_HEADER_BYTES)],
        "requestBody":{"required":true, "x-max-body-bytes":MAX_BATCH_BYTES,
            "content":{"application/json":{"schema":schemas::heartbeat_batch(), "example":fixtures::batch()}}},
        "responses":{
            "200":{"description":"Terminal acknowledgements in request order",
                "headers":{"RateLimit":{"schema":{"type":"string"}}, "RateLimit-Policy":{"schema":{"type":"string"}}},
                "content":{"application/json":{"schema":schemas::batch_ack(), "example":fixtures::ack()}}},
            "400":problem(ProtocolError::InvalidBatch), "401":problem(ProtocolError::Unauthorized),
            "413":problem(ProtocolError::BodyTooLarge),
            "415":problem(ProtocolError::UnsupportedMediaType),
            "422":problem(ProtocolError::ClockSkew), "429":problem(ProtocolError::RateLimited),
            "503":problem(ProtocolError::Unavailable), "500":problem(ProtocolError::Internal)
        }
    });
    vec![
        OpenApiOperation {
            method: Method::GET,
            path: MONITORS_PATH,
            operation: get,
        },
        OpenApiOperation {
            method: Method::POST,
            path: HEARTBEATS_PATH,
            operation: post,
        },
    ]
}

/// Synthetic, credential-free v1 examples shared by contract and adapter tests.
pub mod fixtures {
    use super::*;

    pub const NOW: i64 = 1_800_000_000;

    pub fn snapshot() -> Value {
        json!({"collector_id":10, "revision":1, "assignments":[{
            "settings":{"org_id":1, "monitor_id":1, "generation":1,
                "timing":{"interval":60,"retry_interval":60,"max_retries":1,"timeout":30,"resend_interval":0},
                "upside_down":false, "transport":"direct", "maintenance":[]},
            "probe":{"type":"http","spec":{"url":"https://example.com/"}}
        }], "unavailable":[]})
    }

    pub fn batch() -> Value {
        json!({"sent_at":NOW, "queue":{"pending":1, "bytes":512, "oldest_observed_at":NOW, "dropped_total":0},
            "replay_id":null, "replay_complete":null, "beats":[{
                "uuid":"943e4ef1-7f57-4ed1-bf6d-000000000001", "monitor_id":1, "generation":1, "observed_at":NOW,
                "status":"up", "retries":0, "duration_s":60, "important":true, "diagnostic":"up", "ping_ms":12, "tls":null
            }]
        })
    }

    pub fn ack() -> Value {
        json!({"results":[{"uuid":"943e4ef1-7f57-4ed1-bf6d-000000000001", "outcome":"accepted"}], "replay":null})
    }
}

/// In-memory fixture adapters. Replace their inputs explicitly to exercise
/// revision races, refusal and transport failures without the other groups.
pub mod fakes {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::watch;

    #[derive(Clone)]
    struct State {
        grant: Option<AgentGrant>,
        config: ConfigRead,
    }

    pub struct Agent {
        state: watch::Sender<State>,
        last_contact_at: Mutex<Option<i64>>,
    }

    impl Agent {
        pub fn new(grant: AgentGrant, config: ConfigRead) -> Self {
            Self {
                state: watch::channel(State {
                    grant: Some(grant),
                    config,
                })
                .0,
                last_contact_at: Mutex::new(None),
            }
        }

        /// The fixture supplies a new cursor and ETag when changing the config.
        pub fn replace(&self, config: ConfigRead) {
            self.state.send_modify(|state| state.config = config);
        }

        pub fn revoke(&self) {
            self.state.send_modify(|state| state.grant = None);
        }

        pub fn last_contact_at(&self) -> Option<i64> {
            *self.last_contact_at.lock().unwrap()
        }
    }

    #[async_trait]
    impl AgentAuthorization for Agent {
        async fn authorize(&self, digest: [u8; 32], _: i64) -> ProtocolResult<AgentGrant> {
            self.state
                .borrow()
                .grant
                .as_ref()
                .filter(|grant| grant.digest() == digest)
                .cloned()
                .ok_or(ProtocolError::Unauthorized)
        }
    }

    #[async_trait]
    impl AgentConfiguration for Agent {
        async fn read(&self, grant: &AgentGrant, _: &Capabilities, _: i64) -> ProtocolResult<ConfigRead> {
            let state = self.state.borrow();
            if state.grant.as_ref() != Some(grant) {
                return Err(ProtocolError::Unauthorized);
            }
            Ok(state.config.clone())
        }

        async fn wait_for_change(&self, grant: &AgentGrant, after: ConfigRevision) -> ProtocolResult<()> {
            let mut receiver = self.state.subscribe();
            let state = receiver
                .wait_for(|state| state.grant.as_ref() != Some(grant) || state.config.snapshot.revision != after)
                .await
                .map_err(|_| ProtocolError::Unavailable)?;
            if state.grant.as_ref() != Some(grant) {
                return Err(ProtocolError::Unauthorized);
            }
            Ok(())
        }

        async fn record_contact(&self, grant: &AgentGrant, revision: ConfigRevision, now: i64) -> ProtocolResult<bool> {
            let state = self.state.borrow();
            if state.grant.as_ref() != Some(grant) {
                return Err(ProtocolError::Unauthorized);
            }
            if state.config.snapshot.revision != revision {
                return Ok(false);
            }
            *self.last_contact_at.lock().unwrap() = Some(now);
            Ok(true)
        }
    }

    pub struct Ingestion<F>(pub F);

    #[async_trait]
    impl<F> HeartbeatIngestion for Ingestion<F>
    where
        F: Fn(&AgentGrant, ReceivedBatch) -> ProtocolResult<BatchAck> + Send + Sync,
    {
        async fn ingest(&self, grant: &AgentGrant, batch: ReceivedBatch) -> ProtocolResult<BatchAck> {
            (self.0)(grant, batch)
        }
    }

    pub struct Delivery<F>(pub F);

    #[async_trait]
    impl<F> HeartbeatDelivery for Delivery<F>
    where
        F: Fn(&HeartbeatBatch) -> ProtocolResult<BatchAck> + Send + Sync,
    {
        async fn deliver(&self, batch: &HeartbeatBatch) -> ProtocolResult<BatchAck> {
            (self.0)(batch)
        }
    }

    /// Fixture reads are already scoped by the caller. Script writes to verify
    /// the commands and actor reaching the admin adapter.
    pub struct Administration<F> {
        pub summaries: Vec<CollectorSummary>,
        pub apply: F,
    }

    #[async_trait]
    impl<F> CollectorAdministration for Administration<F>
    where
        F: Fn(CollectorAdminActor<'_>, CollectorCommand, i64) -> std::result::Result<CollectorChange, ApiProblem>
            + Send
            + Sync,
    {
        async fn list(
            &self,
            _: CollectorAdminActor<'_>,
            _: i64,
        ) -> std::result::Result<Vec<CollectorSummary>, ApiProblem> {
            Ok(self.summaries.clone())
        }

        async fn get(
            &self,
            _: CollectorAdminActor<'_>,
            id: i64,
            _: i64,
        ) -> std::result::Result<CollectorSummary, ApiProblem> {
            self.summaries
                .iter()
                .find(|summary| summary.location.id == id)
                .cloned()
                .ok_or_else(ApiProblem::not_found)
        }

        async fn apply(
            &self,
            actor: CollectorAdminActor<'_>,
            command: CollectorCommand,
            now: i64,
        ) -> std::result::Result<CollectorChange, ApiProblem> {
            (self.apply)(actor, command, now)
        }
    }
}
