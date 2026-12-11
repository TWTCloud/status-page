use super::TlsInfo;
use aws_lc_rs::digest::{digest, SHA256};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::crypto::{self, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::fmt::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use url::{Host, Origin};

const REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Extract the leaf certificate's expiry, identity and SHA-256 fingerprint from DER.
pub fn info_from_der(der: &[u8]) -> Option<TlsInfo> {
    let (_, cert) = x509_parser::parse_x509_certificate(der).ok()?;
    let fingerprint = digest(&SHA256, der);
    let mut fingerprint_sha256 = String::with_capacity(fingerprint.as_ref().len() * 2);
    for byte in fingerprint.as_ref() {
        write!(&mut fingerprint_sha256, "{byte:02x}").expect("writing to a String");
    }
    Some(TlsInfo {
        not_after: cert.validity().not_after.timestamp(),
        fingerprint_sha256,
        issuer: cert.issuer().to_string(),
        subject: cert.subject().to_string(),
    })
}

pub(super) fn client_config(ignore_tls: bool) -> ClientConfig {
    let provider = crypto::aws_lc_rs::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let builder = ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default TLS versions");
    if ignore_tls {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(IgnoreCertificate(algorithms)))
    } else {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        builder.with_root_certificates(roots)
    }
    .with_no_client_auth()
}

pub(super) struct CertificateProbe {
    verified: TlsConnector,
    unverified: TlsConnector,
    cached: Mutex<Option<CachedCertificate>>,
}

struct CachedCertificate {
    origin: Origin,
    ignore_tls: bool,
    attempted_at: Instant,
    info: Option<TlsInfo>,
}

impl CertificateProbe {
    pub(super) fn new(mut verified: ClientConfig, mut unverified: ClientConfig) -> Self {
        // Each refresh reads the peer's current leaf from a full handshake.
        verified.resumption = Resumption::disabled();
        unverified.resumption = Resumption::disabled();
        Self {
            verified: TlsConnector::from(Arc::new(verified)),
            unverified: TlsConnector::from(Arc::new(unverified)),
            cached: Mutex::new(None),
        }
    }

    pub(super) fn for_monitor(&self) -> Self {
        Self {
            verified: self.verified.clone(),
            unverified: self.unverified.clone(),
            cached: Mutex::new(None),
        }
    }

    pub(super) async fn read(&self, origin: Origin, peer: SocketAddr, ignore_tls: bool) -> Option<TlsInfo> {
        let mut cached = self.cached.lock().await;
        if let Some(entry) = cached
            .as_ref()
            .filter(|entry| entry.attempted_at.elapsed() < REFRESH_INTERVAL)
        {
            return if origin == entry.origin && ignore_tls == entry.ignore_tls {
                entry.info.clone()
            } else {
                None
            };
        }

        let Origin::Tuple(_, ref host, _) = origin else {
            return None;
        };
        let name = match host {
            Host::Domain(host) => ServerName::try_from(host.clone()).ok()?,
            Host::Ipv4(ip) => ServerName::IpAddress((*ip).into()),
            Host::Ipv6(ip) => ServerName::IpAddress((*ip).into()),
        };
        // Record the attempt before the handshake so a timeout also observes the refresh window.
        let entry = cached.insert(CachedCertificate {
            origin,
            ignore_tls,
            attempted_at: Instant::now(),
            info: None,
        });
        let connector = if ignore_tls { &self.unverified } else { &self.verified };
        let stream = TcpStream::connect(peer).await.ok()?;
        let stream = connector.connect(name, stream).await.ok()?;
        let certificate = stream.get_ref().1.peer_certificates()?.first()?;
        entry.info = info_from_der(certificate.as_ref());
        entry.info.clone()
    }
}

#[derive(Debug)]
struct IgnoreCertificate(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for IgnoreCertificate {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, certificate, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, certificate, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}
