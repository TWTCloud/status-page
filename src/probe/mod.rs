use crate::collector_contract::{LocationKind, ProbeContextFactory, ScopedAssignment, Transport};
use crate::crypto::Key;
use crate::monitor::{JsonSpec, KeywordSpec};

pub mod dns;
pub mod http;
pub mod ping;
pub mod port;
pub mod tls;

pub use self::http::http;

/// Shared HTTP clients and a certificate cache owned by one monitor task.
pub struct ProbeCtx {
    /// General-purpose verified client, with redirects disabled.
    pub client: reqwest::Client,
    /// Verified client used by the probe's redirect loop. Shares the default pool with `client`.
    pub no_redirect_client: reqwest::Client,
    pub key: Key,
    unverified_client: reqwest::Client,
    certificates: tls::CertificateProbe,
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
            unverified_client: restricted_client(unverified.clone())?,
            certificates: tls::CertificateProbe::new(verified, unverified),
        })
    }

    /// Share the connection pools and key, with a fresh certificate cache for the task.
    pub fn for_monitor(&self) -> Self {
        Self {
            client: self.client.clone(),
            no_redirect_client: self.no_redirect_client.clone(),
            key: self.key.clone(),
            unverified_client: self.unverified_client.clone(),
            certificates: self.certificates.for_monitor(),
        }
    }
}

impl ProbeContextFactory for ProbeCtx {
    fn for_assignment(
        &self,
        _: ScopedAssignment,
        _: &LocationKind,
        transport: Transport,
    ) -> crate::error::Result<Self> {
        if transport != Transport::Direct {
            return Err(crate::error::Error::Code("unsupported probe transport"));
        }
        Ok(self.for_monitor())
    }
}

pub(crate) fn restricted_client(config: rustls::ClientConfig) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(config)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_proxy()
        .retry(reqwest::retry::never())
        .build()
        .map_err(reqwest::Error::without_url)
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
