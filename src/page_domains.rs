//! Custom domains of status pages: accepted names, proof of ownership in the DNS, and the
//! worker that activates and releases them.

use crate::error::{invalid, Error, FieldError, Result};
use crate::public_snapshot::Clock;
use crate::store::pages::{AuditActor, PageDomain, PageRepo, Proof};
use crate::store::OrgScope;
use async_trait::async_trait;
use futures_util::future::join_all;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::TokioResolver;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, Semaphore};
use tracing::instrument::WithSubscriber;
use url::{Host, Url};

const RECORD_PREFIX: &str = "_status-page.";
const TOKEN_PREFIX: &str = "status-page-verification=";
/// A name of 253 characters at most, once the `TXT` prefix is added.
const MAX_HOSTNAME: usize = 253 - RECORD_PREFIX.len();
const TICK: Duration = Duration::from_secs(60);
const CHECKS_PER_TICK: u32 = 20;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
/// Between two checks asked by hand on one domain.
const RECHECK_AFTER: i64 = 10;
/// Checks asked by hand that run at the same time, for the whole instance.
const MANUAL_CHECKS: usize = 20;

/// The DNS could not answer, which says nothing about the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsUnavailable;

/// `name` is a complete name without its final dot. An empty list is the DNS stating that
/// there is no such record.
#[async_trait]
pub trait DomainDns: Send + Sync {
    async fn txt(&self, name: &str) -> std::result::Result<Vec<String>, DnsUnavailable>;
    async fn cname(&self, name: &str) -> std::result::Result<Vec<String>, DnsUnavailable>;
}

/// The resolvers of the machine.
pub struct SystemDns;

impl SystemDns {
    async fn lookup(name: &str, kind: RecordType) -> std::result::Result<Vec<RData>, DnsUnavailable> {
        let query = async {
            let mut builder = TokioResolver::builder_tokio().map_err(|_| DnsUnavailable)?;
            let options = builder.options_mut();
            options.timeout = Duration::from_secs(3);
            options.attempts = 1;
            let resolver = builder.build().map_err(|_| DnsUnavailable)?;
            match resolver.lookup(format!("{name}."), kind).await {
                Ok(answer) => Ok(answer.answers().iter().map(|record| record.data.clone()).collect()),
                Err(error) if error.is_no_records_found() => Ok(Vec::new()),
                Err(_) => Err(DnsUnavailable),
            }
        };
        // Resolver traces would carry names typed by users.
        tokio::time::timeout(LOOKUP_TIMEOUT, query.with_subscriber(tracing::Dispatch::none()))
            .await
            .unwrap_or(Err(DnsUnavailable))
    }
}

#[async_trait]
impl DomainDns for SystemDns {
    async fn txt(&self, name: &str) -> std::result::Result<Vec<String>, DnsUnavailable> {
        let records = Self::lookup(name, RecordType::TXT).await?;
        Ok(records
            .iter()
            .filter_map(|data| match data {
                RData::TXT(txt) => Some(String::from_utf8_lossy(&txt.txt_data.concat()).into_owned()),
                _ => None,
            })
            .collect())
    }

    async fn cname(&self, name: &str) -> std::result::Result<Vec<String>, DnsUnavailable> {
        let records = Self::lookup(name, RecordType::CNAME).await?;
        Ok(records
            .iter()
            .filter_map(|data| match data {
                RData::CNAME(target) => Some(target.to_string()),
                _ => None,
            })
            .collect())
    }
}

/// The normalised form of a host name an organisation may claim: ASCII, lower case, at least
/// two labels of letters, digits and hyphens. Anything else, IP addresses included, is `None`.
pub fn hostname(input: &str) -> Option<String> {
    let input = input.trim();
    let Ok(Host::Domain(name)) = Host::parse(input.strip_suffix('.').unwrap_or(input)) else {
        return None;
    };
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    (name.len() <= MAX_HOSTNAME && name.contains('.') && name.split('.').all(label)).then_some(name)
}

/// The instance side of custom domains, from its settings.
#[derive(Clone)]
pub struct CustomDomains {
    target: String,
    own_hosts: Arc<[String]>,
    dns: Arc<dyn DomainDns>,
}

impl CustomDomains {
    /// `target` is the name customers point their `CNAME` to, `origins` the addresses of the
    /// instance itself, which nobody can claim.
    pub fn new<'a>(target: &str, origins: impl IntoIterator<Item = &'a Url>, dns: Arc<dyn DomainDns>) -> Result<Self> {
        Ok(Self {
            target: hostname(target).ok_or(Error::Code("invalid custom domain target"))?,
            own_hosts: origins
                .into_iter()
                .filter_map(|url| url.host_str().map(str::to_ascii_lowercase))
                .collect(),
            dns,
        })
    }

    pub(crate) fn owns(&self, host: &str) -> bool {
        self.own_hosts.iter().any(|own| own == host)
    }
}

#[derive(Clone)]
pub(crate) struct PageDomains {
    pages: PageRepo,
    custom: CustomDomains,
    clock: Clock,
    manual: Arc<Semaphore>,
}

impl PageDomains {
    pub fn new(pages: PageRepo, custom: CustomDomains, clock: Clock) -> Self {
        Self {
            pages,
            custom,
            clock,
            manual: Arc::new(Semaphore::new(MANUAL_CHECKS)),
        }
    }

    pub fn custom(&self) -> &CustomDomains {
        &self.custom
    }

    pub fn target(&self) -> &str {
        &self.custom.target
    }

    /// The `TXT` record that proves a claim: its name and its value.
    pub fn proof_record(domain: &PageDomain) -> (String, String) {
        (record_name(&domain.hostname), record_value(&domain.token))
    }

    pub async fn list(&self, scope: &OrgScope, page: i64) -> Result<Vec<PageDomain>> {
        self.pages.domains(scope, page).await
    }

    pub async fn add(&self, scope: &OrgScope, actor: AuditActor, page: i64, input: &str) -> Result<PageDomain> {
        let name = hostname(input).ok_or_else(|| invalid("hostname"))?;
        if self.custom.owns(&name) || name == self.custom.target {
            return Err(Error::Validation(vec![FieldError {
                field: "hostname",
                code: "reserved",
            }]));
        }
        self.pages.add_domain(scope, actor, page, name, (self.clock)()).await
    }

    pub async fn remove(&self, scope: &OrgScope, actor: AuditActor, page: i64, id: i64) -> Result<()> {
        self.pages.remove_domain(scope, actor, page, id).await
    }

    /// Check one domain on request. Two requests in a row answer from the first one.
    pub async fn check(&self, scope: &OrgScope, page: i64, id: i64) -> Result<PageDomain> {
        let domain = self.pages.domain(scope, page, id).await?;
        let _running = self
            .manual
            .acquire()
            .await
            .map_err(|_| Error::Code("custom domain checks are closed"))?;
        let now = (self.clock)();
        if self.pages.begin_domain_check(domain.id, now, RECHECK_AFTER).await? {
            self.verify(domain.id, &domain.hostname, &domain.token).await?;
        }
        self.pages.domain(scope, page, id).await
    }

    async fn verify(&self, id: i64, hostname: &str, token: &str) -> Result<()> {
        let record = record_name(hostname);
        let (txt, cname) = tokio::join!(self.custom.dns.txt(&record), self.custom.dns.cname(hostname));
        let expected = record_value(token);
        let proof = match txt {
            Ok(values) if values.iter().any(|value| value.trim() == expected) => Proof::Found,
            Ok(_) => Proof::Missing,
            Err(DnsUnavailable) => Proof::Unavailable,
        };
        let cname_ok = cname.ok().map(|targets| {
            targets
                .iter()
                .any(|name| name.trim_end_matches('.').eq_ignore_ascii_case(&self.custom.target))
        });
        self.pages
            .record_domain_check(id, proof, cname_ok, (self.clock)())
            .await
    }

    /// Check every domain that is due. One failure does not stop the others.
    pub async fn check_due(&self) -> Result<()> {
        let claims = self.pages.due_domains((self.clock)(), CHECKS_PER_TICK).await?;
        let checks = claims
            .iter()
            .map(|claim| self.verify(claim.id, &claim.hostname, &claim.token));
        join_all(checks).await.into_iter().collect()
    }

    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.wait_for(|stop| *stop) => return,
                _ = async {
                    tick.tick().await;
                    if let Err(error) = self.check_due().await {
                        tracing::warn!(%error, "cannot check custom domains");
                    }
                } => {}
            }
        }
    }
}

fn record_name(hostname: &str) -> String {
    format!("{RECORD_PREFIX}{hostname}")
}

fn record_value(token: &str) -> String {
    format!("{TOKEN_PREFIX}{token}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_are_normalised_or_refused() {
        for (input, expected) in [
            ("status.example.com", "status.example.com"),
            (" Status.EXAMPLE.com. ", "status.example.com"),
            ("état.example.com", "xn--tat-9la.example.com"),
        ] {
            assert_eq!(hostname(input).as_deref(), Some(expected), "{input}");
        }
        let long = format!("{}.example.com", "a".repeat(64));
        let total = format!("{}example.com", "a.".repeat(120));
        for input in [
            "",
            ".",
            "localhost",
            "192.0.2.1",
            "0x7f.1",
            "[2001:db8::1]",
            "2001:db8::1",
            "*.example.com",
            "status.example.com:8443",
            "https://status.example.com",
            "status.example.com/app",
            "user@status.example.com",
            "status..example.com",
            "status.example.com..",
            "-status.example.com",
            "status-.example.com",
            "_status-page.example.com",
            "status example.com",
            "status.example.com\r\nx: y",
            &long,
            &total,
        ] {
            assert_eq!(hostname(input), None, "{input}");
        }
    }
}
