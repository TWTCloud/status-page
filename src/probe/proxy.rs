use super::{http, tls, Deadline, Failure, HttpCheck, ProbeCtx, ProbeResult, TlsInfo, Verdict};
use crate::collector_contract::LocationKind;
use crate::monitor::{FieldError, HttpSpec, ProxyScheme, ProxySpec};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::PROXY_AUTHORIZATION;
use reqwest::{Client, Proxy, Request, Response, StatusCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::error::Error;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tracing::instrument::WithSubscriber;
use url::{Host, Url};
use zeroize::Zeroizing;

pub const fn available() -> bool {
    true
}

pub fn validate(spec: &ProxySpec) -> Result<(), Vec<FieldError>> {
    let mut fields = Vec::new();
    if proxy_host(&spec.host).is_none() {
        fields.push(FieldError::invalid("proxy_host"));
    }
    if spec.port == 0 {
        fields.push(FieldError::invalid("proxy_port"));
    }
    if let Some(auth) = &spec.auth {
        let username = auth.username.expose();
        let password = auth.password.expose();
        let valid = !username.is_empty()
            && !password.is_empty()
            && !username.chars().chain(password.chars()).any(char::is_control)
            && match spec.scheme {
                ProxyScheme::Http | ProxyScheme::Https => !username.contains(':'),
                ProxyScheme::Socks5 | ProxyScheme::Socks5h => username.len() <= 255 && password.len() <= 255,
                ProxyScheme::Socks4 | ProxyScheme::Socks4a => false,
            };
        if !valid {
            fields.push(FieldError::invalid("proxy_auth"));
        }
    }
    if fields.is_empty() {
        Ok(())
    } else {
        Err(fields)
    }
}

pub struct CheckSpec<'a> {
    pub http: &'a HttpSpec,
    pub proxy: &'a ProxySpec,
    pub extra: HttpCheck<'a>,
}

pub async fn check(spec: CheckSpec<'_>, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    run(spec, Deadline::new(timeout), ctx, None).await
}

#[doc(hidden)]
pub async fn check_with_ca(
    spec: CheckSpec<'_>,
    timeout: Duration,
    ctx: &ProbeCtx,
    additional_ca: Option<&str>,
) -> ProbeResult {
    run(spec, Deadline::new(timeout), ctx, additional_ca).await
}

async fn run(spec: CheckSpec<'_>, deadline: Deadline, ctx: &ProbeCtx, additional_ca: Option<&str>) -> ProbeResult {
    if matches!(ctx.location(), LocationKind::Shared { .. }) {
        return Failure::Unavailable.result();
    }
    deadline
        .run(attempt(spec, deadline, additional_ca).with_subscriber(tracing::Dispatch::none()))
        .await
        .unwrap_or_else(Err)
        .unwrap_or_else(Failure::result)
}

fn proxy_host(host: &str) -> Option<Host<String>> {
    if host.contains('%') || host.contains(char::is_whitespace) {
        return None;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V6(ip)) => Some(Host::Ipv6(ip)),
        _ => Host::parse(host).ok(),
    }
}

struct ProxyRoute {
    proxy: Proxy,
    scheme: ProxyScheme,
    tls_name: Option<ServerName<'static>>,
}

impl ProxyRoute {
    fn new(spec: &ProxySpec) -> Result<Self, Failure> {
        validate(spec).map_err(|_| Failure::InvalidConfiguration)?;
        let host = proxy_host(&spec.host).ok_or(Failure::InvalidConfiguration)?;
        let mut url = Url::parse(&format!("{}://{host}:{}/", spec.scheme.as_str(), spec.port))
            .map_err(|_| Failure::InvalidConfiguration)?;
        let tls_name = (spec.scheme == ProxyScheme::Https)
            .then(|| server_name(&url))
            .transpose()?;
        if let Some(auth) = &spec.auth {
            // URL userinfo escapes separators. Escape literal percent characters as well,
            // since the proxy matcher percent-decodes the configured credentials.
            let user = Zeroizing::new(auth.username.expose().replace('%', "%25"));
            let password = Zeroizing::new(auth.password.expose().replace('%', "%25"));
            url.set_username(&user).map_err(|_| Failure::InvalidConfiguration)?;
            url.set_password(Some(&password))
                .map_err(|_| Failure::InvalidConfiguration)?;
        }
        // The proxy matcher consumes an HTTP URI and silently drops unparseable rules.
        url.as_str()
            .parse::<::http::Uri>()
            .map_err(|_| Failure::InvalidConfiguration)?;
        let proxy = Proxy::all(url).map_err(|_| Failure::InvalidConfiguration)?;
        Ok(Self {
            proxy,
            scheme: spec.scheme,
            tls_name,
        })
    }

    fn client(
        &self,
        origin: &Url,
        ignore_tls: bool,
        deadline: Deadline,
        additional_ca: Option<&str>,
    ) -> Result<Hop, Failure> {
        let tls_name = (origin.scheme() == "https").then(|| server_name(origin)).transpose()?;
        let ipv4_origin = if self.scheme == ProxyScheme::Socks4 {
            origin.host_str().map(str::to_owned)
        } else {
            None
        };
        if matches!(self.scheme, ProxyScheme::Socks4 | ProxyScheme::Socks4a)
            && matches!(origin.host(), Some(Host::Ipv6(_)))
        {
            return Err(Failure::InvalidConfiguration);
        }
        let (mut config, origin_verifier) = tls::recording_client_config(additional_ca)?;
        let proxy = self
            .tls_name
            .as_ref()
            .map(|name| tls::recording_client_config(additional_ca).map(|(_, verifier)| (name.clone(), verifier)))
            .transpose()?;
        let verifier = Arc::new(HopVerifier {
            proxy,
            origin: tls_name,
            origin_verifier,
            ignore_origin_tls: ignore_tls,
            handshakes: AtomicU8::new(0),
        });
        config.dangerous().set_certificate_verifier(verifier.clone());
        config.resumption = Resumption::disabled();

        // Each hop gets one fresh connection. Disabling pooling also prevents Hyper
        // from racing a background dial against a pooled connection.
        let client = Client::builder()
            .no_proxy()
            .proxy(self.proxy.clone())
            .dns_resolver(Arc::new(Resolver { deadline, ipv4_origin }))
            .tls_backend_preconfigured(config)
            .tls_info(true)
            .http1_only()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .build()
            .map_err(|_| Failure::InvalidConfiguration)?;
        Ok(Hop { client, verifier })
    }

    fn forwards(&self, request: &Request) -> bool {
        matches!(self.scheme, ProxyScheme::Http | ProxyScheme::Https) && request.url().scheme() == "http"
    }
}

async fn attempt(spec: CheckSpec<'_>, deadline: Deadline, additional_ca: Option<&str>) -> Result<ProbeResult, Failure> {
    let route = ProxyRoute::new(spec.proxy)?;
    let http = spec.http;
    let first = route.client(&http.url, http.ignore_tls, deadline, additional_ca)?;
    let request = http::build_request(&first.client, http).map_err(|_| Failure::InvalidConfiguration)?;
    let mut first = Some(first);
    let mut response = http::follow_redirects(request, http.max_redirects, |mut request: Request| {
        // Only reqwest's configured proxy may supply a hop-by-hop auth header.
        request.headers_mut().remove(PROXY_AUTHORIZATION);
        let hop = first
            .take()
            .map(Ok)
            .unwrap_or_else(|| route.client(request.url(), http.ignore_tls, deadline, additional_ca));
        let forwards = route.forwards(&request);
        async move {
            let hop = hop.map_err(Failure::message)?;
            let mut response = hop
                .client
                .execute(request)
                .await
                .map_err(|error| connection_failure(error).message())?;
            if forwards && response.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                return Err(Failure::AuthenticationFailed.message());
            }
            response.extensions_mut().insert(hop.verifier);
            Ok(response)
        }
    })
    .await
    .map_err(safe_failure)?;
    let mut result = http::check_response(&mut response, http, spec.extra, deadline.start).await;
    if result.verdict == Verdict::Up {
        result.msg = "ok".into();
        result.ping_ms = Some(deadline.elapsed_ms());
    } else if http.accepts_status(response.status().as_u16()) {
        result = safe_failure(&result.msg).result();
    }
    result.tls = response
        .extensions()
        .get::<Arc<HopVerifier>>()
        .and_then(|verifier| verifier.target_info(&response));
    Ok(result)
}

struct Resolver {
    deadline: Deadline,
    ipv4_origin: Option<String>,
}

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let deadline = self.deadline;
        let ipv4 = self.ipv4_origin.as_deref() == Some(name.as_str());
        Box::pin(async move {
            let mut addresses = deadline.resolve(name.as_str(), 0).await.map_err(resolve_error)?;
            if ipv4 {
                addresses.retain(SocketAddr::is_ipv4);
            }
            // Reqwest would send the hostname to a local-DNS SOCKS proxy if given
            // an empty iterator. Return a failure instead.
            if addresses.is_empty() {
                return Err(resolve_error(Failure::ResolutionFailed).into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn resolve_error(failure: Failure) -> io::Error {
    let kind = if matches!(failure, Failure::Timeout) {
        io::ErrorKind::TimedOut
    } else {
        io::ErrorKind::NotFound
    };
    io::Error::from(kind)
}

fn server_name(url: &Url) -> Result<ServerName<'static>, Failure> {
    let host = url.host_str().ok_or(Failure::InvalidConfiguration)?;
    ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']').to_owned())
        .map_err(|_| Failure::InvalidConfiguration)
}

struct Hop {
    client: Client,
    verifier: Arc<HopVerifier>,
}

impl HopVerifier {
    fn target_info(&self, response: &Response) -> Option<TlsInfo> {
        if self.ignore_origin_tls || response.url().scheme() != "https" {
            return None;
        }
        let recorded = self.origin_verifier.info()?;
        // Reqwest 0.13.5 omits TlsInfo for rustls CONNECT and SOCKS responses.
        // Fall back to the verified leaf from the same origin handshake.
        response
            .extensions()
            .get::<reqwest::tls::TlsInfo>()
            .and_then(reqwest::tls::TlsInfo::peer_certificate)
            .and_then(tls::info_from_der)
            .filter(|info| *info == recorded)
            .or(Some(recorded))
    }
}

struct HopVerifier {
    proxy: Option<(ServerName<'static>, Arc<tls::VerifiedLeaf>)>,
    origin: Option<ServerName<'static>>,
    origin_verifier: Arc<tls::VerifiedLeaf>,
    ignore_origin_tls: bool,
    handshakes: AtomicU8,
}

impl fmt::Debug for HopVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HopVerifier")
    }
}

impl ServerCertVerifier for HopVerifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        time: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // On this single-use connection the HTTPS proxy handshakes before any
        // CONNECT response or origin TLS. The roles can share the same name.
        let stage = self.handshakes.fetch_add(1, Ordering::Relaxed);
        if let Some((expected, verifier)) = &self.proxy {
            if stage == 0 && name == expected {
                return verifier.verify_server_cert(leaf, intermediates, name, ocsp, time);
            }
        }
        if stage != u8::from(self.proxy.is_some()) || self.origin.as_ref() != Some(name) {
            return Err(rustls::Error::General("unexpected TLS handshake".into()));
        }
        if self.ignore_origin_tls {
            Ok(ServerCertVerified::assertion())
        } else {
            self.origin_verifier
                .verify_server_cert(leaf, intermediates, name, ocsp, time)
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        leaf: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.origin_verifier.verify_tls12_signature(message, leaf, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        leaf: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.origin_verifier.verify_tls13_signature(message, leaf, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.origin_verifier.supported_verify_schemes()
    }
}

fn connection_failure(error: reqwest::Error) -> Failure {
    if error.is_timeout() {
        return Failure::Timeout;
    }
    if error.is_dns() {
        return Failure::ResolutionFailed;
    }
    let is_connect = error.is_connect();
    let mut source = error.source();
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            return Failure::Tls;
        }
        if let Some(error) = cause.downcast_ref::<io::Error>() {
            let failure = Failure::from_io(error);
            if failure != Failure::ConnectionFailed {
                return failure;
            }
            source = error.get_ref().map(|inner| inner as &dyn Error);
            continue;
        }
        source = cause.source();
        if is_connect && source.is_none() {
            if [
                "tunnel error: proxy authorization required",
                "SOCKS error: credentials not accepted",
                "SOCKS error: server does not support user/pass authentication",
                "SOCKS error: server implements authentication incorrectly",
            ]
            .into_iter()
            .any(|expected| driver_label_is(cause, expected))
            {
                return Failure::AuthenticationFailed;
            }
            if driver_label_is(cause, "Invalid Server Name") {
                return Failure::Tls;
            }
        }
    }
    if is_connect {
        Failure::ConnectionFailed
    } else {
        Failure::UnexpectedReply
    }
}

// CONNECT and SOCKS negotiation failures are private dependency types. Match
// their fixed terminal labels without retaining or exposing a diagnostic.
fn driver_label_is(cause: &dyn Error, expected: &'static str) -> bool {
    use fmt::Write;

    struct MatchLabel(&'static str);

    impl Write for MatchLabel {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            self.0 = self.0.strip_prefix(part).ok_or(fmt::Error)?;
            Ok(())
        }
    }

    let mut label = MatchLabel(expected);
    write!(label, "{cause}").is_ok() && label.0.is_empty()
}

fn safe_failure(message: &str) -> Failure {
    match message {
        "keyword found" | "keyword not found" | "JSON query did not match" => Failure::ConditionMismatch,
        "invalid JSONPath" | "JSON query takes too many steps" => Failure::InvalidConfiguration,
        _ => Failure::ALL
            .into_iter()
            .find(|failure| failure.message() == message)
            .unwrap_or(Failure::UnexpectedReply),
    }
}
