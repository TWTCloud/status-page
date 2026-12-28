//! DNS records tracked by a domain monitor.

use crate::target_policy::Targets;
use futures_util::future::try_join_all;
use hickory_resolver::{
    config::{NameServerConfig, ResolveHosts, ResolverConfig},
    lookup::Lookup,
    net::{runtime::TokioRuntimeProvider, DnsError, NetError},
    proto::{
        op::ResponseCode,
        rr::{Name, RData, RecordType},
    },
    TokioResolver,
};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::Ipv4Addr;
use std::time::Duration;
use tracing::instrument::WithSubscriber;

const PRIMARY: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
const CONFIRMATION: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024;

pub(crate) type Snapshot = BTreeMap<String, Vec<String>>;

pub(crate) async fn lookup(
    targets: &Targets,
    host: &str,
    selectors: &[String],
    include_addresses: bool,
    secondary: bool,
) -> Option<Snapshot> {
    let resolver = if secondary { CONFIRMATION } else { PRIMARY };
    if targets.guard().is_some_and(|guard| !guard.allows(resolver.into())) {
        return None;
    }
    let read = async {
        let server = NameServerConfig::udp_and_tcp(resolver.into());
        let config = ResolverConfig::from_name_servers(vec![server]);
        let mut builder = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default());
        let options = builder.options_mut();
        options.timeout = TIMEOUT;
        options.attempts = 1;
        options.cache_size = 0;
        options.use_hosts_file = ResolveHosts::Never;
        let resolver = builder.build().ok()?;
        snapshot(host, selectors, include_addresses, |name, kind, subdomain| {
            let resolver = &resolver;
            async move {
                let name = Name::from_ascii(name).ok()?;
                answer_records(resolver.lookup(name, kind).await, subdomain)
            }
        })
        .await
    };
    // Resolver debug traces can contain entire TXT records.
    tokio::time::timeout(TIMEOUT, read.with_subscriber(tracing::Dispatch::none()))
        .await
        .ok()?
}

fn answer_records(answer: Result<Lookup, NetError>, subdomain: bool) -> Option<Vec<RData>> {
    match answer {
        Ok(answer) if answer.message().response_code == ResponseCode::NoError => {
            Some(answer.answers().iter().map(|record| record.data.clone()).collect())
        }
        Err(NetError::Dns(DnsError::NoRecordsFound(negative)))
            if negative.soa.is_some()
                && (negative.response_code == ResponseCode::NoError
                    || (subdomain && negative.response_code == ResponseCode::NXDomain)) =>
        {
            Some(Vec::new())
        }
        _ => None,
    }
}

async fn snapshot<F, Fut>(host: &str, selectors: &[String], include_addresses: bool, query: F) -> Option<Snapshot>
where
    F: Fn(String, RecordType, bool) -> Fut,
    Fut: Future<Output = Option<Vec<RData>>>,
{
    let apex = format!("{host}.");
    let dmarc = format!("_dmarc.{apex}");
    let mut requests = vec![
        ("NS".to_owned(), apex.clone(), RecordType::NS),
        ("MX".to_owned(), apex.clone(), RecordType::MX),
        ("SPF".to_owned(), apex.clone(), RecordType::TXT),
    ];
    // At the name length limit this subdomain cannot exist.
    let dmarc_fits = dmarc.len() <= 254;
    if dmarc_fits {
        requests.push(("DMARC".to_owned(), dmarc, RecordType::TXT));
    }
    requests.extend(selectors.iter().map(|selector| {
        (
            format!("DKIM {selector}"),
            format!("{selector}._domainkey.{apex}"),
            RecordType::TXT,
        )
    }));
    if include_addresses {
        requests.push(("A".to_owned(), apex.clone(), RecordType::A));
        requests.push(("AAAA".to_owned(), apex.clone(), RecordType::AAAA));
    }
    let mut rows = try_join_all(requests.into_iter().map(|(key, name, kind)| {
        let subdomain = name != apex;
        let response = query(name, kind, subdomain);
        async move {
            let mut values: Vec<_> = response
                .await
                .ok_or(())?
                .into_iter()
                .filter(|data| data.record_type() == kind)
                .filter_map(|data| record_value(&key, data))
                .collect();
            // An apex with no nameservers cannot supply a reliable reference.
            if key == "NS" && values.is_empty() {
                return Err(());
            }
            values.sort_unstable();
            values.dedup();
            Ok((key, values))
        }
    }))
    .await
    .ok()?;
    if !dmarc_fits {
        rows.push(("DMARC".into(), Vec::new()));
    }
    let bytes: usize = rows
        .iter()
        .flat_map(|(_, values)| values)
        .map(|value| value.len() + 1)
        .sum();
    (bytes <= MAX_SNAPSHOT_BYTES).then(|| rows.into_iter().collect())
}

fn record_value(key: &str, data: RData) -> Option<String> {
    match data {
        RData::NS(ns) => Some(ns.to_lowercase().to_ascii()),
        RData::MX(mx) => Some(format!("{} {}", mx.preference, mx.exchange.to_lowercase().to_ascii())),
        RData::A(ip) => Some(ip.to_string()),
        RData::AAAA(ip) => Some(ip.to_string()),
        RData::TXT(txt) => {
            let value = String::from_utf8(txt.txt_data.concat()).ok()?;
            let tags = || value.split(';').filter_map(|tag| tag.split_once('='));
            let version = || tags().next().filter(|(name, _)| name.trim().eq_ignore_ascii_case("v"));
            let tracked = match key {
                "SPF" => value
                    .split_ascii_whitespace()
                    .next()
                    .is_some_and(|version| version.eq_ignore_ascii_case("v=spf1")),
                "DMARC" => version().is_some_and(|(_, version)| version.trim().eq_ignore_ascii_case("DMARC1")),
                _ => {
                    version().is_none_or(|(_, version)| version.trim().eq_ignore_ascii_case("DKIM1"))
                        && tags().any(|(name, _)| name.trim().eq_ignore_ascii_case("p"))
                }
            };
            tracked.then_some(value)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_policy::TargetRules;
    use hickory_resolver::{
        net::NoRecords,
        proto::{
            op::Query,
            rr::{rdata, Record},
        },
    };
    use std::future::ready;

    const DOMAIN: &str = "example.test";

    fn ns(host: &str) -> RData {
        RData::NS(rdata::NS(Name::from_ascii(host).unwrap()))
    }

    fn txt(parts: &[&str]) -> RData {
        RData::TXT(rdata::TXT::try_new(parts.iter().map(|part| part.as_bytes())).unwrap())
    }

    #[tokio::test]
    async fn ignores_dns_record_order_case_and_duplicates() {
        let lookup = |reverse| {
            snapshot(DOMAIN, &[], false, move |_, kind, _| {
                let mut records = match kind {
                    RecordType::NS => vec![
                        ns("NS2.example.test."),
                        ns("ns1.example.test."),
                        ns("ns2.example.test."),
                    ],
                    RecordType::MX => vec![RData::MX(rdata::MX::new(
                        10,
                        Name::from_ascii("MAIL.example.test.").unwrap(),
                    ))],
                    _ => Vec::new(),
                };
                if reverse {
                    records.reverse();
                }
                ready(Some(records))
            })
        };
        let primary = lookup(false).await.unwrap();
        assert_eq!(primary, lookup(true).await.unwrap());
        assert_eq!(primary["NS"], ["ns1.example.test.", "ns2.example.test."]);
        assert_eq!(primary["MX"], ["10 mail.example.test."]);
    }

    #[tokio::test]
    async fn a_domain_at_the_name_length_limit_has_no_dmarc_subdomain() {
        let host = ["a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)].join(".");
        let result = snapshot(&host, &[], false, |name, kind, _| {
            assert_eq!(name.strip_suffix('.'), Some(host.as_str()));
            let records = if kind == RecordType::NS {
                vec![ns("ns.example.test.")]
            } else {
                Vec::new()
            };
            ready(Some(records))
        })
        .await
        .unwrap();
        assert!(result["DMARC"].is_empty());
    }

    #[tokio::test]
    async fn reads_named_policies_and_optional_addresses() {
        let selectors = ["mx1".to_owned()];
        let lookup = |include_addresses| {
            snapshot(DOMAIN, &selectors, include_addresses, move |name, kind, _| {
                ready(Some(match (name.as_str(), kind) {
                    ("example.test.", RecordType::NS) => vec![ns("ns.example.test.")],
                    ("example.test.", RecordType::MX) => Vec::new(),
                    ("example.test.", RecordType::TXT) => vec![txt(&["v=spf", "1 -all"]), txt(&["unrelated"])],
                    ("_dmarc.example.test.", RecordType::TXT) => {
                        vec![txt(&["v=DMARC1; p=reject"]), txt(&["unrelated"])]
                    }
                    ("mx1._domainkey.example.test.", RecordType::TXT) => {
                        vec![txt(&["v=DKIM1; p", "="]), txt(&["p=key"]), txt(&["unrelated"])]
                    }
                    ("example.test.", RecordType::A) if include_addresses => {
                        vec![RData::A(rdata::A::new(192, 0, 2, 1))]
                    }
                    ("example.test.", RecordType::AAAA) if include_addresses => {
                        vec![RData::AAAA(rdata::AAAA("2001:db8::1".parse().unwrap()))]
                    }
                    _ => panic!("unexpected DNS question"),
                }))
            })
        };
        let settings = lookup(false).await.unwrap();
        assert_eq!(settings["SPF"], ["v=spf1 -all"]);
        assert_eq!(settings["DMARC"], ["v=DMARC1; p=reject"]);
        assert_eq!(settings["DKIM mx1"], ["p=key", "v=DKIM1; p="]);
        assert!(!settings.contains_key("A") && !settings.contains_key("AAAA"));
        let addresses = lookup(true).await.unwrap();
        assert_eq!(addresses["A"], ["192.0.2.1"]);
        assert_eq!(addresses["AAAA"], ["2001:db8::1"]);
    }

    #[tokio::test]
    async fn incomplete_or_oversized_reads_do_not_produce_snapshots() {
        for unavailable in [RecordType::NS, RecordType::MX, RecordType::TXT] {
            assert!(snapshot(DOMAIN, &[], false, |_, kind, _| {
                ready((kind != unavailable).then(|| vec![ns("ns.example.test.")]))
            })
            .await
            .is_none());
        }
        assert!(snapshot(DOMAIN, &[], false, |_, _, _| ready(Some(Vec::new())))
            .await
            .is_none());
        let part = "a".repeat(255);
        let mut parts = vec!["v=spf1 "];
        parts.extend(std::iter::repeat_n(part.as_str(), 65));
        let oversized_policy = txt(&parts);
        assert!(snapshot(DOMAIN, &[], false, |name, kind, _| {
            ready(Some(match (name.as_str(), kind) {
                (_, RecordType::NS) => vec![ns("ns.example.test.")],
                ("example.test.", RecordType::TXT) => vec![oversized_policy.clone()],
                _ => Vec::new(),
            }))
        })
        .await
        .is_none());
    }

    #[tokio::test]
    async fn a_resolver_in_a_denied_network_is_not_asked() {
        let targets = Targets::default();
        targets
            .restrict(Some(TargetRules {
                denied_networks: vec!["1.1.1.0/24".parse().unwrap(), "9.9.9.9/32".parse().unwrap()],
                checks_per_minute: 12,
            }))
            .unwrap();
        for secondary in [false, true] {
            assert_eq!(lookup(&targets, DOMAIN, &[], false, secondary).await, None);
        }
    }

    #[test]
    fn accepts_only_authoritative_absence() {
        let no_records = |code, soa| {
            let mut negative = NoRecords::new(Query::new(), code);
            if soa {
                let name = Name::from_ascii("example.test.").unwrap();
                negative.soa = Some(Box::new(Record::from_rdata(
                    name.clone(),
                    60,
                    rdata::SOA::new(name.clone(), name, 1, 1, 1, 1, 1),
                )));
            }
            Err(negative.into())
        };
        assert!(answer_records(no_records(ResponseCode::NoError, true), false)
            .unwrap()
            .is_empty());
        assert!(answer_records(no_records(ResponseCode::NXDomain, true), true)
            .unwrap()
            .is_empty());
        assert!(answer_records(no_records(ResponseCode::NXDomain, true), false).is_none());
        assert!(answer_records(no_records(ResponseCode::NoError, false), true).is_none());
        assert!(answer_records(Err(NetError::Dns(DnsError::ResponseCode(ResponseCode::ServFail))), true).is_none());
        assert!(answer_records(Err(NetError::Timeout), true).is_none());
    }
}
