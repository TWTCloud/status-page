//! How often the monitors of an instance contact one host.

use super::Targets;
use crate::monitor::Kind;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::Mutex as Turn;
use tokio::time::{sleep_until, Instant};
use url::{Host, Url};

/// The outcome of a check that found no room on a host it was redirected to.
pub(crate) const HOST_BUSY: &str = "target_busy";
/// Each server listed loses a place, asked or not: one monitor must not take one everywhere.
const MAX_DNS_SERVERS: usize = 4;
/// Cloudflare, Google, Quad9 and OpenDNS. They answer far more than an instance can ask, and a limit
/// would slow down every DNS monitor, since most of them use the same ones.
const PUBLIC_RESOLVERS: [IpAddr; 16] = [
    IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
    IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)),
    IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
    IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)),
    IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
    IpAddr::V4(Ipv4Addr::new(149, 112, 112, 112)),
    IpAddr::V4(Ipv4Addr::new(208, 67, 222, 222)),
    IpAddr::V4(Ipv4Addr::new(208, 67, 220, 220)),
    IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
    IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1001)),
    IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)),
    IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0xfe, 0, 0, 0, 0, 0, 0xfe)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0xfe, 0, 0, 0, 0, 0, 0x9)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0x119, 0x35, 0, 0, 0, 0, 0x35)),
    IpAddr::V6(Ipv6Addr::new(0x2620, 0x119, 0x53, 0, 0, 0, 0, 0x53)),
];
const MINUTE: Duration = Duration::from_secs(60);

impl Targets {
    /// Waits for room on the host. An organisation holds one place at a time in the queue, so that
    /// the ones that wait are served in turn, however many checks each of them asks for.
    pub(crate) async fn wait(&self, host: &str, org_id: i64) {
        let place = self.0.hosts.place(host, org_id);
        let _place = place.lock().await;
        let starts = self.0.hosts.of(host);
        let mut starts = starts.lock().await;
        while let Some(guard) = self.guard() {
            let Some(room_at) = starts.start(guard.rules.checks_per_minute) else {
                return;
            };
            sleep_until(room_at).await;
        }
    }

    /// Takes room on the host if there is any now and nobody waits for it.
    pub(crate) fn try_start(&self, host: &str) -> bool {
        let Some(guard) = self.guard() else { return true };
        let starts = self.0.hosts.of(host);
        let Ok(mut starts) = starts.try_lock() else {
            return false;
        };
        starts.start(guard.rules.checks_per_minute).is_none()
    }
}

/// Kept when the rules change, so that a change gives no host more checks.
#[derive(Default)]
pub(super) struct Hosts(Mutex<Recent>);

#[derive(Default)]
struct Recent {
    starts: HashMap<String, Arc<Turn<Starts>>>,
    places: HashMap<(String, i64), Arc<Turn<()>>>,
    swept: Option<Instant>,
}

impl Hosts {
    fn of(&self, host: &str) -> Arc<Turn<Starts>> {
        let mut recent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if recent.swept.is_none_or(|swept| now.duration_since(swept) >= MINUTE) {
            recent.swept = Some(now);
            recent.starts.retain(|_, starts| {
                Arc::strong_count(starts) > 1 || starts.try_lock().is_ok_and(|mut starts| !starts.recent().is_empty())
            });
            recent.places.retain(|_, place| Arc::strong_count(place) > 1);
        }
        recent.starts.entry(host.to_owned()).or_default().clone()
    }

    fn place(&self, host: &str, org_id: i64) -> Arc<Turn<()>> {
        let mut recent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        recent.places.entry((host.to_owned(), org_id)).or_default().clone()
    }
}

/// When the checks of one host started in the last minute.
#[derive(Default)]
struct Starts(VecDeque<Instant>);

impl Starts {
    fn recent(&mut self) -> &mut VecDeque<Instant> {
        let now = Instant::now();
        while self.0.front().is_some_and(|start| now.duration_since(*start) >= MINUTE) {
            self.0.pop_front();
        }
        &mut self.0
    }

    /// Counts a start, or tells when there will be room for it.
    fn start(&mut self, limit: u32) -> Option<Instant> {
        let recent = self.recent();
        // A limit lowered since leaves more starts than it allows.
        let oldest = recent.len().checked_sub(limit.max(1) as usize);
        if let Some(blocking) = oldest.and_then(|index| recent.get(index)) {
            return Some(*blocking + MINUTE);
        }
        recent.push_back(Instant::now());
        None
    }
}

/// The hosts a check contacts, or `None` when the policy refuses it whatever the address.
/// Without a default arm, so that a new type has to choose.
pub(crate) fn target_hosts(kind: &Kind) -> Option<Vec<String>> {
    let url_host = |url: &Url| url.host_str().map(host_key);
    let mut hosts = match kind {
        Kind::Http(spec) | Kind::Keyword(spec, _) | Kind::JsonQuery(spec, _) => {
            if spec.proxy.is_some() {
                return None;
            }
            url_host(&spec.url).into_iter().collect()
        }
        Kind::Dns(spec) if spec.servers.len() > MAX_DNS_SERVERS => return None,
        Kind::Dns(spec) => spec
            .servers
            .iter()
            .map(|ip| ip.to_canonical())
            .filter(|ip| !PUBLIC_RESOLVERS.contains(ip))
            .map(|ip| ip.to_string())
            .collect(),
        Kind::Port(spec) => vec![host_key(&spec.host)],
        Kind::Ping(spec) => vec![host_key(&spec.host)],
        Kind::Snmp(spec) => vec![host_key(&spec.host)],
        Kind::Mysql(spec) => vec![host_key(&spec.host)],
        Kind::Postgres(spec) => vec![host_key(&spec.host)],
        Kind::SqlServer(spec) => vec![host_key(&spec.host)],
        Kind::Mongodb(spec) => vec![host_key(&spec.host)],
        Kind::Redis(spec) => vec![host_key(&spec.host)],
        Kind::Smtp(spec) => vec![host_key(&spec.host)],
        Kind::GrpcKeyword(spec) => vec![host_key(&spec.address.host)],
        Kind::Mqtt(spec) => vec![host_key(&spec.host)],
        Kind::RabbitMq(spec) => vec![host_key(&spec.host)],
        Kind::Radius(spec) => vec![host_key(&spec.host)],
        Kind::SipOptions(spec) => vec![host_key(&spec.host)],
        Kind::GameServer(spec) => vec![host_key(&spec.host)],
        Kind::WebSocketUpgrade(spec) => url_host(&spec.url).into_iter().collect(),
        // Without an address, the check reads the socket the operator declared for this machine.
        Kind::Docker(spec) => url_host(spec.url.as_ref()?).into_iter().collect(),
        // Measured from elsewhere, yet the target still receives the check.
        Kind::Globalping(spec) => match Url::parse(&spec.target) {
            Ok(url) if url.has_host() => url_host(&url).into_iter().collect(),
            _ => vec![host_key(&spec.target)],
        },
        // The client connects to the addresses that the servers announce.
        Kind::KafkaProducer(_) => return None,
        // Goes through the network of this machine, towards an address that is private by nature.
        Kind::TailscalePing(_) => return None,
        Kind::Push | Kind::Group | Kind::Domain(_) => Vec::new(),
    };
    hosts.sort_unstable();
    hosts.dedup();
    Some(hosts)
}

/// One spelling for each host: `Example.com.` and `example.com` share their limit.
pub(crate) fn host_key(host: &str) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip.to_canonical().to_string();
    }
    Host::parse(bare).map_or_else(|_| bare.to_ascii_lowercase(), |host| host.to_string())
}
