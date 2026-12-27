//! What the monitors and channels of an organisation may contact from machines of the platform, and
//! how often. Nothing is restricted until the platform administrator asks for it. The address is
//! checked where it is used, after its resolution, so a name cannot change between the two.

mod hosts;

pub(crate) use hosts::{host_key, target_hosts, HOST_BUSY};

use crate::error::{invalid, Context, Result};
use crate::probe::{restricted_builder, tls, Failure};
use crate::store::Store;
use hosts::Hosts;
use ipnet::IpNet;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, PoisonError, RwLock};
use std::{error, fmt};
use tokio::net::lookup_host;
use url::{Host, Url};

/// Checks that one host receives in a minute from the whole instance.
pub const CHECKS_PER_MINUTE: u32 = 12;
/// The rules travel in a header.
const MAX_DENIED_NETWORKS: usize = 64;
const SETTING: &str = "target_policy";

/// Private, local and reserved networks, then the metadata service of Azure, which is on a public address.
const REFUSED_V4: [(Ipv4Addr, u32); 16] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
    (Ipv4Addr::new(168, 63, 129, 16), 32),
];
/// The only allocated public space. NAT64, local and multicast addresses are outside it.
const PUBLIC_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
/// Inside it: protocol assignments with Teredo, documentation and 6to4.
const REFUSED_V6: [(Ipv6Addr, u32); 4] = [
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
];

fn public(ip: IpAddr) -> bool {
    let within_v4 =
        |ip: Ipv4Addr, (network, prefix): (Ipv4Addr, u32)| (ip.to_bits() ^ network.to_bits()) >> (32 - prefix) == 0;
    let within_v6 =
        |ip: Ipv6Addr, (network, prefix): (Ipv6Addr, u32)| (ip.to_bits() ^ network.to_bits()) >> (128 - prefix) == 0;
    match ip.to_canonical() {
        IpAddr::V4(ip) => !REFUSED_V4.iter().any(|range| within_v4(ip, *range)),
        IpAddr::V6(ip) => within_v6(ip, PUBLIC_V6) && !REFUSED_V6.iter().any(|range| within_v6(ip, *range)),
    }
}

/// Whether this machine holds the address. Its own public address passes for an outside one, yet the
/// connection never leaves the machine and avoids its firewall. Connecting a UDP socket sends
/// nothing: the system only picks the source address, which is the target itself when it is local.
fn held_here(ip: IpAddr) -> bool {
    let any = match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    UdpSocket::bind((any, 0))
        .and_then(|socket| {
            socket.connect((ip, 9))?;
            socket.local_addr()
        })
        .is_ok_and(|source| source.ip() == ip)
}

fn outside(ip: IpAddr) -> bool {
    public(ip) && !held_here(ip)
}

/// The choice of the platform administrator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetPolicy {
    pub enabled: bool,
    /// Networks refused on top of the private and reserved ones, such as the public addresses of
    /// the platform itself.
    pub denied_networks: Vec<IpNet>,
}

impl TargetPolicy {
    /// Reads networks or single addresses, as typed.
    pub(crate) fn parse<'a>(enabled: bool, networks: impl Iterator<Item = &'a str>) -> Result<Self> {
        let mut denied_networks = Vec::new();
        for network in networks {
            let network = network
                .parse::<IpNet>()
                .or_else(|_| network.parse::<IpAddr>().map(IpNet::from))
                .map_err(|_| invalid("denied_networks"))?;
            // Addresses are compared in their IPv4 form, which this network would never contain.
            if network.addr().to_canonical() != network.addr() {
                return Err(invalid("denied_networks"));
            }
            let network = network.trunc();
            if !denied_networks.contains(&network) {
                denied_networks.push(network);
            }
        }
        if denied_networks.len() > MAX_DENIED_NETWORKS {
            return Err(invalid("denied_networks"));
        }
        Ok(Self {
            enabled,
            denied_networks,
        })
    }

    pub fn load(conn: &Connection) -> Result<Self> {
        let stored = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [SETTING], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        match stored {
            Some(value) => serde_json::from_str(&value).or_code("invalid stored target policy"),
            None => Ok(Self::default()),
        }
    }

    pub fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        let value = serde_json::to_string(self).or_code("cannot encode target policy")?;
        tx.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [SETTING, &value],
        )?;
        Ok(())
    }
}

/// The rules one process applies. The server gives them to its shared collectors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRules {
    /// The share of this process in the limit of the instance.
    pub checks_per_minute: u32,
    /// Networks refused on top of the private and reserved ones.
    pub denied_networks: Vec<IpNet>,
}

impl TargetRules {
    /// The limit of a host is shared equally between the server and its active shared collectors.
    pub fn load(conn: &Connection) -> Result<Option<Self>> {
        let policy = TargetPolicy::load(conn)?;
        if !policy.enabled {
            return Ok(None);
        }
        let shared: u32 = conn.query_row(
            "SELECT count(*) FROM location WHERE kind = 'agent' AND org_id IS NULL AND suspended_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        Ok(Some(Self {
            checks_per_minute: (CHECKS_PER_MINUTE / (shared + 1)).max(1),
            denied_networks: policy.denied_networks,
        }))
    }

    pub fn header(&self) -> String {
        serde_json::to_string(self).expect("numbers and networks have a JSON form")
    }

    pub fn parse(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }
}

/// An address or a type of check that the rules do not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refused;

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Failure::TargetNotAllowed.message())
    }
}

impl error::Error for Refused {}

/// Whether a request failed because the resolver of a guarded client refused every address.
pub(crate) fn is_refused(error: &(dyn error::Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error.is::<Refused>() {
            return true;
        }
        cause = error.source();
    }
    false
}

#[derive(Clone)]
struct Reach {
    public: fn(IpAddr) -> bool,
    denied: Arc<[IpNet]>,
}

impl Reach {
    fn allows(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        (self.public)(ip) && !self.denied.iter().any(|network| network.contains(&ip))
    }

    fn keep(&self, mut addresses: Vec<SocketAddr>) -> std::result::Result<Vec<SocketAddr>, Refused> {
        addresses.retain(|address| self.allows(address.ip()));
        if addresses.is_empty() {
            Err(Refused)
        } else {
            Ok(addresses)
        }
    }
}

impl Resolve for Reach {
    fn resolve(&self, name: Name) -> Resolving {
        let reach = self.clone();
        Box::pin(async move {
            let addresses = lookup_host((name.as_str(), 0)).await?.collect();
            Ok(Box::new(reach.keep(addresses)?.into_iter()) as Addrs)
        })
    }
}

/// The rules in force and the HTTP clients that apply them. New rules get new clients, so no
/// connection opened under the previous ones is used again.
pub(crate) struct Guard {
    rules: TargetRules,
    reach: Reach,
    verified: reqwest::Client,
    unverified: reqwest::Client,
}

impl Guard {
    fn new(rules: TargetRules, public: fn(IpAddr) -> bool) -> Result<Self> {
        let reach = Reach {
            public,
            denied: rules.denied_networks.clone().into(),
        };
        let client = |ignore_tls| {
            restricted_builder(tls::client_config(ignore_tls))
                .dns_resolver(Arc::new(reach.clone()))
                .build()
                .or_code("cannot initialize the client of the target policy")
        };
        Ok(Self {
            verified: client(false)?,
            unverified: client(true)?,
            reach,
            rules,
        })
    }

    pub(crate) fn client(&self, ignore_tls: bool) -> &reqwest::Client {
        if ignore_tls {
            &self.unverified
        } else {
            &self.verified
        }
    }

    pub(crate) fn allows(&self, ip: IpAddr) -> bool {
        self.reach.allows(ip)
    }

    /// The client asks no resolver about a literal address, which has to be checked in the URL.
    pub(crate) fn allows_url(&self, url: &Url) -> bool {
        match url.host() {
            Some(Host::Ipv4(ip)) => self.allows(ip.into()),
            Some(Host::Ipv6(ip)) => self.allows(ip.into()),
            Some(Host::Domain(_)) | None => true,
        }
    }

    pub(crate) fn keep(&self, addresses: Vec<SocketAddr>) -> std::result::Result<Vec<SocketAddr>, Failure> {
        self.reach.keep(addresses).map_err(|Refused| Failure::TargetNotAllowed)
    }
}

/// The policy of this process, shared by its monitors and channels. A change applies from the next
/// connection.
#[derive(Clone, Default)]
pub struct Targets(Arc<Shared>);

#[derive(Default)]
struct Shared {
    guard: RwLock<Option<Arc<Guard>>>,
    refreshing: tokio::sync::Mutex<()>,
    hosts: Hosts,
}

impl Targets {
    /// Reads the rules of the server again.
    pub async fn refresh(&self, store: &Store) -> Result<()> {
        // So that an earlier reading never replaces a later one.
        let _turn = self.0.refreshing.lock().await;
        self.restrict(store.read(TargetRules::load).await?)
    }

    /// Replaces the rules. Without rules, every address may be contacted.
    pub fn restrict(&self, rules: Option<TargetRules>) -> Result<()> {
        self.restrict_outside(rules, outside)
    }

    fn restrict_outside(&self, rules: Option<TargetRules>, public: fn(IpAddr) -> bool) -> Result<()> {
        let mut guard = self.0.guard.write().unwrap_or_else(PoisonError::into_inner);
        if guard.as_ref().map(|guard| &guard.rules) != rules.as_ref() {
            *guard = rules.map(|rules| Guard::new(rules, public)).transpose()?.map(Arc::new);
        }
        Ok(())
    }

    pub(crate) fn guard(&self) -> Option<Arc<Guard>> {
        self.0.guard.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[cfg(test)]
mod tests;
