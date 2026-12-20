use axum::serve::Listener;
use base64::{engine::general_purpose::STANDARD, Engine};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use status_page::error::{Error, Result};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_rustls::{server::TlsStream, TlsAcceptor};
use zeroize::{Zeroize, Zeroizing};

const MAX_HANDSHAKES: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PRIVATE_FILE: &str = "setup-tls.json";
const CERTIFICATE_FILE: &str = "setup-cert.pem";

pub async fn bind(data_dir: &Path, listen: SocketAddr) -> Result<impl Listener<Addr = SocketAddr>> {
    let tcp = TcpListener::bind(listen)
        .await
        .map_err(|_| Error::Code("cannot bind local HTTPS listener"))?;
    let material = load_or_generate(data_dir, listen.ip())?;
    let fingerprint = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &material.certificate);
    let acceptor = TlsAcceptor::from(Arc::new(server_config(material)?));
    let fingerprint = fingerprint
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    tracing::info!(event = "setup_certificate", sha256 = %fingerprint, "Local HTTPS certificate fingerprint");
    Ok(TlsListener {
        tcp,
        acceptor,
        handshakes: JoinSet::new(),
    })
}

struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    handshakes: JoinSet<Option<(TlsStream<TcpStream>, SocketAddr)>>,
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                biased;
                result = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Some(Ok(Some(peer))) = result {
                        return peer;
                    }
                }
                (socket, peer) = Listener::accept(&mut self.tcp), if self.handshakes.len() < MAX_HANDSHAKES => {
                    let acceptor = self.acceptor.clone();
                    self.handshakes.spawn(async move {
                        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(socket))
                            .await.ok()?.ok()?;
                        Some((stream, peer))
                    });
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TlsMaterial {
    certificate: Vec<u8>,
    private_key: Vec<u8>,
}

impl Drop for TlsMaterial {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

fn load_or_generate(data_dir: &Path, listen: IpAddr) -> Result<TlsMaterial> {
    let path = data_dir.join(PRIVATE_FILE);
    let material = match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => generate(data_dir, listen)?,
        _ => load(&path)?,
    };
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in STANDARD.encode(&material.certificate).as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    let public = data_dir.join(CERTIFICATE_FILE);
    let file = write_private(data_dir, pem.as_bytes())?;
    file.persist(public)
        .map_err(|_| Error::Code("cannot publish local HTTPS certificate"))?;
    Ok(material)
}

fn generate(data_dir: &Path, listen: IpAddr) -> Result<TlsMaterial> {
    let mut names = vec!["127.0.0.1".to_owned(), "::1".to_owned(), "localhost".to_owned()];
    let address = listen.to_string();
    if !listen.is_unspecified() && !names.contains(&address) {
        names.push(address);
    }
    let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(names)
        .map_err(|_| Error::Code("cannot generate local HTTPS certificate"))?;
    let material = TlsMaterial {
        certificate: cert.der().to_vec(),
        private_key: signing_key.serialize_der(),
    };
    let encoded =
        Zeroizing::new(serde_json::to_vec(&material).map_err(|_| Error::Code("cannot encode local TLS key"))?);
    let file = write_private(data_dir, &encoded)?;
    let path = data_dir.join(PRIVATE_FILE);
    match file.persist_noclobber(&path) {
        Ok(_) => Ok(material),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => load(&path),
        Err(_) => Err(Error::Code("cannot save local TLS key")),
    }
}

fn load(path: &Path) -> Result<TlsMaterial> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Code("cannot open local TLS key"))?;
    let metadata = file
        .metadata()
        .map_err(|_| Error::Code("cannot inspect local TLS key"))?;
    let owner = fs::metadata(path.parent().expect("TLS key is in data directory"))
        .map_err(|_| Error::Code("cannot inspect data directory"))?
        .uid();
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 || metadata.uid() != owner {
        return Err(Error::Code(
            "local TLS key must be owned by the data directory owner with mode 0600",
        ));
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(16 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Code("cannot read local TLS key"))?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Code("invalid local TLS key"))
}

fn write_private(data_dir: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut file =
        tempfile::NamedTempFile::new_in(data_dir).map_err(|_| Error::Code("cannot create local TLS file"))?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| Error::Code("cannot write local TLS file"))?;
    Ok(file)
}

fn server_config(mut material: TlsMaterial) -> Result<rustls::ServerConfig> {
    let certificate = CertificateDer::from(std::mem::take(&mut material.certificate));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(std::mem::take(&mut material.private_key)));
    rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_no_client_auth().with_single_cert(vec![certificate], key))
        .map_err(|_| Error::Code("cannot configure local HTTPS"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::ConnectInfo, routing::get, serve::ListenerExt, Router};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsConnector;

    #[test]
    fn persists_private_material_and_recreates_the_public_copy() {
        let directory = tempfile::tempdir().unwrap();
        let listen = "192.0.2.10".parse().unwrap();
        let first = load_or_generate(directory.path(), listen).unwrap();
        let key = directory.path().join(PRIVATE_FILE);
        let certificate = directory.path().join(CERTIFICATE_FILE);
        assert_eq!(fs::metadata(&key).unwrap().mode() & 0o777, 0o600);
        let pem = fs::read(&certificate).unwrap();
        fs::remove_file(&certificate).unwrap();
        let next = load_or_generate(directory.path(), "::".parse().unwrap()).unwrap();
        assert_eq!(first.certificate, next.certificate);
        assert_eq!(fs::read(certificate).unwrap(), pem);
        fs::set_permissions(key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_or_generate(directory.path(), listen).is_err());
    }

    #[tokio::test]
    async fn tls_listener_supplies_peer_and_accepts_after_a_stalled_handshake() {
        let directory = tempfile::tempdir().unwrap();
        let listener = bind(directory.path(), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let listen = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener.tap_io(|_| {}),
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let _stalled = TcpStream::connect(listen).await.unwrap();
        let connector = {
            let material = load(&directory.path().join(PRIVATE_FILE)).unwrap();
            let mut roots = rustls::RootCertStore::empty();
            roots.add(CertificateDer::from(material.certificate.clone())).unwrap();
            let config =
                rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_root_certificates(roots)
                    .with_no_client_auth();
            TlsConnector::from(Arc::new(config))
        };
        for host in ["127.0.0.1", "::1", "localhost"] {
            tokio::time::timeout(Duration::from_secs(3), async {
                let stream = TcpStream::connect(listen).await.unwrap();
                let local = stream.local_addr().unwrap();
                let mut stream = connector.connect(host.try_into().unwrap(), stream).await.unwrap();
                let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
                stream.write_all(request.as_bytes()).await.unwrap();
                let mut response = Vec::new();
                stream.read_to_end(&mut response).await.unwrap();
                assert!(String::from_utf8(response).unwrap().ends_with(&local.to_string()));
            })
            .await
            .unwrap();
        }
        server.abort();
        let _ = server.await;
    }
}
