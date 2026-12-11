use super::{ProbeResult, TlsInfo, Verdict};
use crate::monitor::PortSpec;
use aws_lc_rs::digest::{digest, SHA256};
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::net::{lookup_host, TcpStream};
use tokio::time::{timeout_at, Instant};
use tokio_rustls::{
    rustls::{self, pki_types::ServerName, ClientConfig, RootCertStore},
    TlsConnector,
};
use url::Host;
use x509_parser::parse_x509_certificate;

static TLS_CONNECTOR: LazyLock<TlsConnector> =
    LazyLock::new(|| tls_connector(webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect()));

/// Check TCP reachability and, if requested, complete an authenticated TLS handshake.
pub async fn port(spec: &PortSpec, timeout: Duration) -> ProbeResult {
    check_port(spec, timeout, spec.tls.then(|| &*TLS_CONNECTOR)).await
}

async fn check_port(spec: &PortSpec, timeout: Duration, connector: Option<&TlsConnector>) -> ProbeResult {
    let deadline = Instant::now() + timeout;
    let host = match spec.host.parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => match Host::parse(&spec.host) {
            Ok(Host::Domain(name)) => name,
            Ok(Host::Ipv4(ip)) => ip.to_string(),
            Ok(Host::Ipv6(ip)) => ip.to_string(),
            Err(_) => return down("invalid host", None),
        },
    };
    let (stream, ping_ms) = match timeout_at(deadline, connect(&host, spec.port))
        .await
        .unwrap_or(Err("timeout"))
    {
        Ok((stream, ping_ms)) => (stream, Some(ping_ms)),
        Err(msg) => return down(msg, None),
    };
    let tls = if let Some(connector) = connector {
        match timeout_at(deadline, tls_handshake(connector, &host, stream))
            .await
            .unwrap_or(Err("timeout"))
        {
            Ok(info) => Some(info),
            Err(msg) => return down(msg, ping_ms),
        }
    } else {
        None
    };

    ProbeResult {
        verdict: Verdict::Up,
        msg: if tls.is_some() {
            "TLS handshake succeeded"
        } else {
            "connected"
        }
        .into(),
        ping_ms,
        tls,
    }
}

async fn connect(host: &str, port: u16) -> Result<(TcpStream, u32), &'static str> {
    let addresses: Vec<_> = lookup_host((host, port)).await.map_err(|_| "host not found")?.collect();
    if addresses.is_empty() {
        return Err("host not found");
    }

    let start = Instant::now();
    let stream = TcpStream::connect(addresses.as_slice())
        .await
        .map_err(|error| match error.kind() {
            ErrorKind::ConnectionRefused => "connection refused",
            ErrorKind::TimedOut => "timeout",
            _ => "connection error",
        })?;
    let ping_ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
    Ok((stream, ping_ms))
}

fn tls_connector(roots: RootCertStore) -> TlsConnector {
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("the AWS-LC provider supports the enabled TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn tls_handshake(connector: &TlsConnector, host: &str, stream: TcpStream) -> Result<TlsInfo, &'static str> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let name = ServerName::try_from(host.to_owned()).map_err(|_| "invalid TLS server name")?;
    let stream = connector.connect(name, stream).await.map_err(|_| "TLS error")?;
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .ok_or("TLS certificate missing")?;
    let (_, certificate) = parse_x509_certificate(leaf.as_ref()).map_err(|_| "TLS certificate invalid")?;
    let fingerprint = digest(&SHA256, leaf.as_ref());
    let mut fingerprint_sha256 = String::with_capacity(fingerprint.as_ref().len() * 2);
    for byte in fingerprint.as_ref() {
        write!(&mut fingerprint_sha256, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(TlsInfo {
        not_after: certificate.validity().not_after.timestamp(),
        fingerprint_sha256,
        issuer: certificate.issuer().to_string(),
        subject: certificate.subject().to_string(),
    })
}

fn down(msg: &'static str, ping_ms: Option<u32>) -> ProbeResult {
    ProbeResult {
        verdict: Verdict::Down,
        msg: msg.into(),
        ping_ms,
        tls: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{date_time_ymd, CertificateParams, DistinguishedName, DnType, KeyPair};
    use std::net::Ipv4Addr;
    use tokio::net::TcpListener;
    use tokio_rustls::{
        rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig},
        TlsAcceptor,
    };

    const TIMEOUT: Duration = Duration::from_secs(2);

    #[tokio::test]
    async fn open_port_up() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = PortSpec {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port: listener.local_addr().unwrap().port(),
            tls: false,
        };
        let result = port(&spec, TIMEOUT).await;
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.ping_ms.is_some());
        assert!(result.tls.is_none());
    }

    #[tokio::test]
    async fn closed_port_down_connection_refused() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = PortSpec {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port: listener.local_addr().unwrap().port(),
            tls: false,
        };
        drop(listener);
        let result = port(&spec, TIMEOUT).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "connection refused");
        assert!(result.ping_ms.is_none());
    }

    #[tokio::test]
    async fn tls_handshake_reports_not_after() {
        let (acceptor, roots, expected_not_after) = tls_fixture();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = PortSpec {
            host: "localhost".into(),
            port: listener.local_addr().unwrap().port(),
            tls: true,
        };
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(stream).await.unwrap();
            assert_eq!(tls.get_ref().1.server_name(), Some("localhost"));
        });
        let connector = tls_connector(roots);

        let result = check_port(&spec, TIMEOUT, Some(&connector)).await;
        assert_eq!(result.verdict, Verdict::Up, "{}", result.msg);
        assert!(result.ping_ms.is_some());
        let info = result.tls.unwrap();
        assert_eq!(info.not_after, expected_not_after);
        assert_eq!(info.fingerprint_sha256.len(), 64);
        assert!(info
            .fingerprint_sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(info.issuer, "CN=example.com");
        assert_eq!(info.subject, "CN=example.com");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn tls_handshake_uses_the_probe_deadline() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = PortSpec {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port: listener.local_addr().unwrap().port(),
            tls: true,
        };
        let result = port(&spec, Duration::from_millis(100)).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "timeout");
        assert!(result.ping_ms.is_some());
        assert!(result.tls.is_none());
    }

    #[tokio::test]
    async fn tls_handshake_rejects_an_untrusted_certificate() {
        let (acceptor, _, _) = tls_fixture();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let spec = PortSpec {
            host: "localhost".into(),
            port: listener.local_addr().unwrap().port(),
            tls: true,
        };
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            assert!(acceptor.accept(stream).await.is_err());
        });
        let result = port(&spec, TIMEOUT).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "TLS error");
        assert!(result.tls.is_none());
        server.await.unwrap();
    }

    fn tls_fixture() -> (TlsAcceptor, RootCertStore, i64) {
        let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        params.not_after = date_time_ymd(2099, 1, 1);
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, "example.com");
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap().der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], PrivatePkcs8KeyDer::from(key.serialize_der()).into())
            .unwrap();
        (
            TlsAcceptor::from(Arc::new(config)),
            roots,
            params.not_after.unix_timestamp(),
        )
    }
}
