use crate::collector_contract::{LocationKind, ProbeContextFactory, ScopedAssignment, Transport};
use crate::crypto::Key;
use crate::monitor::{FieldError, JsonSpec, KeywordSpec, Kind, Monitor};
use crate::target_policy::{host_key, is_refused, target_hosts, Guard, Targets, HOST_BUSY};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::net::UdpSocket;
use url::Url;

pub mod dns;
pub mod docker;
pub(crate) mod domain_settings;
pub mod game_server;
pub mod globalping;
pub mod grpc_keyword;
pub mod http;
pub mod kafka_producer;
pub mod mongodb;
pub mod mqtt;
pub mod mysql;
pub mod ping;
pub mod port;
pub mod postgres;
pub mod proxy;
pub mod rabbitmq;
pub mod radius;
pub(crate) mod rdap;
pub mod redis;
pub mod sip_options;
pub mod smtp;
pub mod snmp;
pub mod sqlserver;
pub mod tailscale_ping;
pub mod tls;
pub mod websocket_upgrade;

pub use self::http::http;

/// Shared HTTP clients and a certificate cache owned by one monitor task.
pub struct ProbeCtx {
    /// General-purpose verified client, with redirects disabled.
    pub client: reqwest::Client,
    /// Verified client used by the probe's redirect loop. Shares the default pool with `client`.
    pub no_redirect_client: reqwest::Client,
    pub key: Key,
    location: LocationKind,
    unverified_client: reqwest::Client,
    certificates: tls::CertificateProbe,
    pub(crate) targets: Targets,
    /// Where the last HTTP check was redirected, so that the next one waits for room there too.
    redirects: Mutex<Vec<String>>,
}

impl ProbeCtx {
    pub fn new(key: Key) -> Result<Self, reqwest::Error> {
        let verified = tls::client_config(false);
        let unverified = tls::client_config(true);
        let no_redirect_client = restricted_client(verified.clone())?;
        Ok(Self {
            client: no_redirect_client.clone(),
            no_redirect_client,
            key,
            location: LocationKind::Local,
            unverified_client: restricted_client(unverified.clone())?,
            certificates: tls::CertificateProbe::new(verified, unverified),
            targets: Targets::default(),
            redirects: Mutex::default(),
        })
    }

    /// Follow the target policy of the process, now and after each change.
    pub fn with_targets(mut self, targets: Targets) -> Self {
        self.targets = targets;
        self
    }

    /// The policy to apply. The owner of a private collector chooses what it reaches.
    pub(crate) fn guard(&self) -> Option<Arc<Guard>> {
        match self.location {
            LocationKind::Private { .. } => None,
            LocationKind::Local | LocationKind::Shared { .. } => self.targets.guard(),
        }
    }

    /// Resolve a target and keep the addresses that the policy allows.
    async fn resolve(&self, deadline: Deadline, host: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
        self.allowed(deadline.resolve(host, port).await?)
    }

    fn allowed(&self, addresses: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, Failure> {
        allowed(self.guard().as_deref(), addresses)
    }

    /// The client for one request to an address chosen in a monitor.
    fn client_for(&self, url: &Url) -> Result<reqwest::Client, Failure> {
        match self.guard() {
            Some(guard) if !guard.allows_url(url) => Err(Failure::TargetNotAllowed),
            Some(guard) => Ok(guard.client(false).clone()),
            None => Ok(self.client.clone()),
        }
    }

    /// Admit one request of an HTTP check. `hosts` are the ones this check already contacted. Its
    /// caller took room on the first one and on the known redirects; another needs room at once.
    fn admit(&self, guard: &Guard, url: &Url, hosts: &mut Vec<String>) -> Result<(), &'static str> {
        if !guard.allows_url(url) {
            return Err(Failure::TargetNotAllowed.message());
        }
        let host = host_key(url.host_str().unwrap_or_default());
        if hosts.contains(&host) {
            return Ok(());
        }
        let has_room = hosts.is_empty() || self.redirects().contains(&host) || self.targets.try_start(&host);
        hosts.push(host);
        if has_room {
            Ok(())
        } else {
            Err(HOST_BUSY)
        }
    }

    fn redirects(&self) -> MutexGuard<'_, Vec<String>> {
        self.redirects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for room on each host of a scheduled check.
    pub(crate) async fn wait_for_hosts(&self, monitor: &Monitor) {
        if self.guard().is_none() {
            return;
        }
        let mut hosts = target_hosts(&monitor.kind).unwrap_or_default();
        hosts.extend(self.redirects().iter().cloned());
        for host in hosts {
            self.targets.wait(&host, monitor.org_id).await;
        }
    }

    /// Take room on each host of a check that does not wait.
    pub(crate) fn claim_hosts(&self, kind: &Kind) -> bool {
        self.guard().is_none()
            || target_hosts(kind)
                .into_iter()
                .flatten()
                .all(|host| self.targets.try_start(&host))
    }

    pub(crate) fn location(&self) -> &LocationKind {
        &self.location
    }

    /// Share the connection pools and key, with a fresh certificate cache for the task.
    pub fn for_monitor(&self) -> Self {
        Self {
            client: self.client.clone(),
            no_redirect_client: self.no_redirect_client.clone(),
            key: self.key.clone(),
            location: self.location.clone(),
            unverified_client: self.unverified_client.clone(),
            certificates: self.certificates.for_monitor(),
            targets: self.targets.clone(),
            redirects: Mutex::default(),
        }
    }
}

impl ProbeContextFactory for ProbeCtx {
    fn for_assignment(
        &self,
        _: ScopedAssignment,
        location: &LocationKind,
        transport: Transport,
    ) -> crate::error::Result<Self> {
        if transport == Transport::Proxy && (matches!(location, LocationKind::Shared { .. }) || !proxy::available()) {
            return Err(crate::error::Error::Code("unsupported probe transport"));
        }
        let mut ctx = self.for_monitor();
        ctx.location = location.clone();
        Ok(ctx)
    }
}

pub(crate) fn restricted_client(config: rustls::ClientConfig) -> Result<reqwest::Client, reqwest::Error> {
    restricted_builder(config).build().map_err(reqwest::Error::without_url)
}

pub(crate) fn restricted_builder(config: rustls::ClientConfig) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_proxy()
        .retry(reqwest::retry::never())
}

/// A local socket can give control of the host, so only the operator names it, never a monitor.
fn operator_socket(variable: &str) -> Option<PathBuf> {
    crate::former_name::var_os(variable)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn socket_client(socket: &Path) -> Result<reqwest::Client, Failure> {
    restricted_builder(tls::client_config(false))
        .unix_socket(socket)
        .build()
        .map_err(|_| Failure::InvalidConfiguration)
}

fn allowed(guard: Option<&Guard>, addresses: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, Failure> {
    match guard {
        Some(guard) => guard.keep(addresses),
        None => Ok(addresses),
    }
}

fn send_failure(error: reqwest::Error) -> Failure {
    if is_refused(&error) {
        Failure::TargetNotAllowed
    } else {
        Failure::ConnectionFailed
    }
}

async fn limited_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::ConnectionFailed)? {
        if body.len() + chunk.len() > limit {
            return Err(Failure::UnexpectedReply);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The additional content check to run after an accepted HTTP status.
pub enum HttpCheck<'a> {
    Status,
    Keyword(&'a KeywordSpec),
    /// Compare the expected value against the selected nodes, succeeding on any match.
    Json(&'a JsonSpec),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub verdict: Verdict,
    pub msg: String,
    pub ping_ms: Option<u32>,
    pub tls: Option<TlsInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsInfo {
    pub not_after: i64,
    pub fingerprint_sha256: String,
    pub issuer: String,
    pub subject: String,
}

/// Canonical wire names and the executable status of this build's phase 5 probes.
pub(crate) fn phase5_probes() -> [(&'static str, bool); 18] {
    [
        ("snmp", cfg!(feature = "probe-snmp") && snmp::available()),
        ("mysql", cfg!(feature = "probe-mysql") && mysql::available()),
        ("postgres", cfg!(feature = "probe-postgres") && postgres::available()),
        ("sqlserver", cfg!(feature = "probe-sqlserver") && sqlserver::available()),
        ("mongodb", cfg!(feature = "probe-mongodb") && mongodb::available()),
        ("redis", cfg!(feature = "probe-redis") && redis::available()),
        ("smtp", smtp::available()),
        (
            "grpc-keyword",
            cfg!(feature = "probe-grpc-keyword") && grpc_keyword::available(),
        ),
        ("mqtt", cfg!(feature = "probe-mqtt") && mqtt::available()),
        ("rabbitmq", cfg!(feature = "probe-rabbitmq") && rabbitmq::available()),
        (
            "kafka-producer",
            cfg!(feature = "probe-kafka-producer") && kafka_producer::available(),
        ),
        ("radius", radius::available()),
        ("sip-options", sip_options::available()),
        ("websocket-upgrade", websocket_upgrade::available()),
        ("docker", docker::available()),
        ("game-server", game_server::available()),
        ("tailscale-ping", tailscale_ping::available()),
        ("globalping", globalping::available()),
    ]
}

pub(crate) fn validate_details(kind: &Kind) -> Result<(), Vec<FieldError>> {
    match kind {
        Kind::Http(spec) | Kind::Keyword(spec, _) | Kind::JsonQuery(spec, _) => {
            spec.proxy.as_ref().map_or(Ok(()), proxy::validate)
        }
        Kind::Snmp(spec) => snmp::validate(spec),
        Kind::Mysql(spec) => mysql::validate(spec),
        Kind::Postgres(spec) => postgres::validate(spec),
        Kind::SqlServer(spec) => sqlserver::validate(spec),
        Kind::Mongodb(spec) => mongodb::validate(spec),
        Kind::Redis(spec) => redis::validate(spec),
        Kind::Smtp(spec) => smtp::validate(spec),
        Kind::GrpcKeyword(spec) => grpc_keyword::validate(spec),
        Kind::Mqtt(spec) => mqtt::validate(spec),
        Kind::RabbitMq(spec) => rabbitmq::validate(spec),
        Kind::KafkaProducer(spec) => kafka_producer::validate(spec),
        Kind::Radius(spec) => radius::validate(spec),
        Kind::SipOptions(spec) => sip_options::validate(spec),
        Kind::WebSocketUpgrade(spec) => websocket_upgrade::validate(spec),
        Kind::Docker(spec) => docker::validate(spec),
        Kind::GameServer(spec) => game_server::validate(spec),
        Kind::TailscalePing(spec) => tailscale_ping::validate(spec),
        Kind::Globalping(spec) => globalping::validate(spec),
        _ => Ok(()),
    }
}

/// Safe failure classes for protocol drivers. Driver errors are never formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    ConnectionRefused,
    ConnectionFailed,
    ResolutionFailed,
    AuthenticationFailed,
    Tls,
    UnexpectedReply,
    ConditionMismatch,
    Timeout,
    InvalidConfiguration,
    Unavailable,
    ContainerMissing,
    ContainerDown,
    TargetNotAllowed,
}

impl Failure {
    pub const ALL: [Self; 13] = [
        Self::ConnectionRefused,
        Self::ConnectionFailed,
        Self::ResolutionFailed,
        Self::AuthenticationFailed,
        Self::Tls,
        Self::UnexpectedReply,
        Self::ConditionMismatch,
        Self::Timeout,
        Self::InvalidConfiguration,
        Self::Unavailable,
        Self::ContainerMissing,
        Self::ContainerDown,
        Self::TargetNotAllowed,
    ];

    pub const fn message(self) -> &'static str {
        match self {
            Self::ConnectionRefused => "connection refused",
            Self::ConnectionFailed => "connection failed",
            Self::ResolutionFailed => "DNS resolution failed",
            Self::AuthenticationFailed => "authentication failed",
            Self::Tls => "TLS error",
            Self::UnexpectedReply => "unexpected reply",
            Self::ConditionMismatch => "condition mismatch",
            Self::Timeout => "timeout",
            Self::InvalidConfiguration => "invalid probe configuration",
            Self::Unavailable => "probe unavailable at this location",
            Self::ContainerMissing => "container not found",
            Self::ContainerDown => "container not running or unhealthy",
            Self::TargetNotAllowed => "target not allowed",
        }
    }

    pub const fn test_code(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::TargetNotAllowed => "target_not_allowed",
            _ => "failed",
        }
    }

    pub fn from_io(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::ConnectionRefused => Self::ConnectionRefused,
            std::io::ErrorKind::TimedOut => Self::Timeout,
            _ => Self::ConnectionFailed,
        }
    }

    pub fn result(self) -> ProbeResult {
        ProbeResult {
            verdict: Verdict::Down,
            msg: self.message().into(),
            ping_ms: None,
            tls: None,
        }
    }
}

impl ProbeResult {
    /// Allow only fixed protocol outcomes to cross into beats, test-now or the agent spool.
    pub fn phase5_safe(mut self) -> Option<Self> {
        if self.msg == Failure::Unavailable.message() {
            return None;
        }
        if self.verdict == Verdict::Up {
            self.msg = "ok".into();
        } else if !Failure::ALL.iter().any(|failure| self.msg == failure.message())
            && !http::is_status_message(&self.msg)
        {
            self.msg = Failure::UnexpectedReply.message().into();
        }
        Some(self)
    }
}

async fn connect_udp(addresses: &[SocketAddr], deadline: Deadline) -> Result<UdpSocket, Failure> {
    // Try other resolved addresses only if the socket cannot be connected.
    // Once connected, the kernel filters the peer.
    for &peer in addresses {
        let local = if peer.is_ipv4() {
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
        } else {
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
        };
        let Ok(socket) = deadline.run(UdpSocket::bind(local)).await? else {
            continue;
        };
        if deadline.run(socket.connect(peer)).await?.is_ok() {
            return Ok(socket);
        }
    }
    Err(Failure::UnexpectedReply)
}

/// One monotonic budget for an attempt, including cleanup.
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    start: tokio::time::Instant,
    end: tokio::time::Instant,
}

impl Deadline {
    pub fn new(timeout: std::time::Duration) -> Self {
        let start = tokio::time::Instant::now();
        Self {
            start,
            end: start + timeout,
        }
    }

    pub fn remaining(self) -> std::time::Duration {
        self.end.saturating_duration_since(tokio::time::Instant::now())
    }

    pub fn elapsed_ms(self) -> u32 {
        u32::try_from(self.start.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    /// Use the returned cutoff for work that needs the original deadline for shutdown.
    pub fn reserve_cleanup(self, cleanup: std::time::Duration) -> Result<Self, Failure> {
        let end = self
            .end
            .checked_sub(cleanup)
            .filter(|end| *end > tokio::time::Instant::now())
            .ok_or(Failure::Timeout)?;
        Ok(Self { end, ..self })
    }

    pub async fn run<T>(self, operation: impl std::future::Future<Output = T>) -> Result<T, Failure> {
        // Tokio can accept a ready future even when its timer has expired.
        if self.remaining().is_zero() {
            return Err(Failure::Timeout);
        }
        let output = tokio::time::timeout_at(self.end, operation)
            .await
            .map_err(|_| Failure::Timeout)?;
        if self.remaining().is_zero() {
            return Err(Failure::Timeout);
        }
        Ok(output)
    }

    /// Bound a resolver or an injected lookup by the same budget as the probe.
    pub async fn resolve_with<A>(
        self,
        lookup: impl std::future::Future<Output = std::io::Result<A>>,
    ) -> Result<Vec<SocketAddr>, Failure>
    where
        A: IntoIterator<Item = SocketAddr>,
    {
        let addresses: Vec<_> = self
            .run(lookup)
            .await?
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::TimedOut => Failure::Timeout,
                _ => Failure::ResolutionFailed,
            })?
            .into_iter()
            .take(32)
            .collect();
        if addresses.is_empty() {
            Err(Failure::ResolutionFailed)
        } else {
            Ok(addresses)
        }
    }

    /// Resolve a target without extending the attempt budget. A literal IP needs no lookup.
    pub async fn resolve(self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
        use hickory_resolver::TokioResolver;
        use std::io;
        use tracing::instrument::WithSubscriber;

        self.resolve_with(
            async {
                if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse() {
                    return Ok(vec![SocketAddr::new(ip, port)]);
                }
                let dns_error = |_| io::Error::from(io::ErrorKind::NotFound);
                let mut builder = TokioResolver::builder_tokio().map_err(dns_error)?;
                let options = builder.options_mut();
                options.timeout = self.remaining();
                options.attempts = 1;
                let resolver = builder.build().map_err(dns_error)?;
                let lookup = resolver.lookup_ip(host).await.map_err(dns_error)?;
                Ok(lookup.iter().take(32).map(|ip| SocketAddr::new(ip, port)).collect())
            }
            .with_subscriber(tracing::Dispatch::none()),
        )
        .await
    }
}
