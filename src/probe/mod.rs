pub mod dns;
pub mod ping;
pub mod port;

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
