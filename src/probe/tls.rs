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

pub(crate) fn client_config(ignore_tls: bool) -> ClientConfig {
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

fn webpki_roots(additional_ca: Option<&str>) -> Result<RootCertStore, super::Failure> {
    use rustls::pki_types::pem::PemObject;

    let mut store = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Some(pem) = additional_ca {
        if pem.len() > 64 * 1024
            || pem
                .lines()
                .any(|line| line.starts_with("-----BEGIN ") && line != "-----BEGIN CERTIFICATE-----")
        {
            return Err(super::Failure::InvalidConfiguration);
        }
        let mut count = 0;
        for item in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            let der = item.map_err(|_| super::Failure::InvalidConfiguration)?;
            store.add(der).map_err(|_| super::Failure::InvalidConfiguration)?;
            count += 1;
        }
        if count == 0 {
            return Err(super::Failure::InvalidConfiguration);
        }
    }
    Ok(store)
}

pub(crate) fn valid_additional_ca(pem: &str) -> bool {
    webpki_roots(Some(pem)).is_ok()
}

/// Verified client config with an optional PEM CA bundle in addition to public roots.
pub fn verified_client_config(additional_ca: Option<&str>) -> Result<ClientConfig, super::Failure> {
    let roots = webpki_roots(additional_ca)?;
    Ok(
        ClientConfig::builder_with_provider(crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| super::Failure::Tls)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// A leaf recorder owned by one attempt. Read it only after that attempt's handshake succeeds.
#[derive(Debug)]
pub struct VerifiedLeaf {
    verifier: Arc<rustls::client::WebPkiServerVerifier>,
    leaf: std::sync::OnceLock<CertificateDer<'static>>,
}

impl VerifiedLeaf {
    pub fn info(&self) -> Option<TlsInfo> {
        info_from_der(self.leaf.get()?.as_ref())
    }
}

pub fn recording_client_config(
    additional_ca: Option<&str>,
) -> Result<(ClientConfig, Arc<VerifiedLeaf>), super::Failure> {
    let provider = Arc::new(crypto::aws_lc_rs::default_provider());
    let roots = Arc::new(webpki_roots(additional_ca)?);
    let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
        .build()
        .map_err(|_| super::Failure::Tls)?;
    let recorder = Arc::new(VerifiedLeaf {
        verifier,
        leaf: std::sync::OnceLock::new(),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| super::Failure::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(recorder.clone())
        .with_no_client_auth();
    config.resumption = Resumption::disabled();
    Ok((config, recorder))
}

impl ServerCertVerifier for VerifiedLeaf {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result = self.verifier.verify_server_cert(leaf, intermediates, name, ocsp, now)?;
        if self.leaf.get_or_init(|| leaf.clone().into_owned()).as_ref() != leaf.as_ref() {
            return Err(rustls::Error::General(
                "more than one verified TLS leaf in this attempt".into(),
            ));
        }
        Ok(result)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}
