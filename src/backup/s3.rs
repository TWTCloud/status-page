use super::archive::{digest_hex, valid_checksum, Archive, MAX_ARCHIVE_BYTES};
use crate::crypto::Secret;
use crate::error::{Context, Error, Result};
use crate::files;
use aws_lc_rs::digest::{self, SHA256};
use http::{header, Method, StatusCode};
use reqwest::{Client, Response};
use rusty_s3::actions::ListObjectsV2;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tracing::instrument::WithSubscriber;
use url::{Host, Url};
use zeroize::Zeroizing;

const CHECKSUM: &str = "x-amz-meta-sha256";
const ARCHIVE_SUFFIX: &str = ".sqlite3.gz";
const MARKER_SUFFIX: &str = ".verified";
const REQUEST_ATTEMPTS: u32 = 3;
const PAGE_LIMIT: usize = 2 * 1024 * 1024;
const MAX_PAGES: usize = 100;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Settings {
    pub endpoint: Url,
    pub bucket: String,
    pub region: String,
    pub instance: String,
    pub credentials_file: Option<PathBuf>,
}

impl fmt::Debug for S3Settings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("S3Settings").finish_non_exhaustive()
    }
}

/// Private backup storage. Signed requests and endpoint details stay internal.
pub struct S3Storage {
    bucket: Bucket,
    credentials: Credentials,
    prefix: String,
    client: Client,
}

impl S3Storage {
    /// Pass the configured public-snapshot bucket when public snapshots are enabled.
    pub fn new(settings: &S3Settings, snapshot_bucket: Option<&str>) -> Result<Self> {
        if snapshot_bucket == Some(settings.bucket.as_str()) {
            return Err(Error::Code(
                "database backups require a separate bucket from public snapshots",
            ));
        }
        let endpoint = &settings.endpoint;
        let loopback = match endpoint.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !(endpoint.scheme() == "https" || (endpoint.scheme() == "http" && loopback))
            || endpoint.host().is_none()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return Err(Error::Code("invalid S3 backup endpoint"));
        }
        if !label(&settings.bucket, 3, true)
            || !label(&settings.region, 1, false)
            || !label(&settings.instance, 1, false)
        {
            return Err(Error::Code("invalid S3 backup bucket, region or instance"));
        }
        let bucket = Bucket::new(
            endpoint.clone(),
            UrlStyle::Path,
            settings.bucket.clone(),
            settings.region.clone(),
        )
        .or_code("invalid S3 backup bucket")?;
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .or_code("cannot configure backup TLS")?
            .with_root_certificates(rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            })
            .with_no_client_auth();
        let client = Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(300))
            .build()
            .or_code("cannot configure backup HTTP client")?;
        Ok(Self {
            bucket,
            credentials: load_credentials(settings.credentials_file.as_deref())?,
            prefix: format!("database-backups/{}/", settings.instance),
            client,
        })
    }

    pub(super) fn key_for_slot(&self, slot: i64) -> String {
        format!("{}{:020}{ARCHIVE_SUFFIX}", self.prefix, slot)
    }

    fn archive_key(&self, key: &str) -> bool {
        key.strip_prefix(&self.prefix)
            .and_then(|name| name.strip_suffix(ARCHIVE_SUFFIX))
            .is_some_and(|slot| slot.len() == 20 && slot.bytes().all(|byte| byte.is_ascii_digit()))
    }

    pub(super) async fn upload(&self, key: &str, archive: &Archive) -> Result<bool> {
        let response = self
            .request(
                Method::PUT,
                self.bucket.put_object(None, key),
                &[
                    ("if-none-match", "*"),
                    (CHECKSUM, &archive.checksum),
                    ("content-type", "application/gzip"),
                ],
                Payload::File(&archive.path, archive.size),
                &[StatusCode::OK, StatusCode::PRECONDITION_FAILED],
                "S3 backup upload failed",
            )
            .await?;
        Ok(response.status() == StatusCode::OK)
    }

    /// Check the full response against the signed upload metadata and, when available, the local or recorded digest.
    pub(super) async fn read_archive(
        &self,
        key: &str,
        expected: Option<&str>,
        mut output: Option<&mut tokio::fs::File>,
    ) -> Result<Option<String>> {
        let mut response = self.get(key, "S3 backup download failed").await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let checksum = response
            .headers()
            .get(CHECKSUM)
            .and_then(|value| value.to_str().ok())
            .filter(|value| valid_checksum(value))
            .ok_or(Error::Code("missing S3 backup checksum"))?
            .to_owned();
        if expected.is_some_and(|value| value != checksum) {
            return Err(Error::Code("S3 backup checksum mismatch"));
        }
        if response.content_length().is_some_and(|size| size > MAX_ARCHIVE_BYTES) {
            return Err(Error::Code("S3 backup exceeds size limit"));
        }
        let mut digest = digest::Context::new(&SHA256);
        let mut size = 0;
        while let Some(chunk) = body_chunk(&mut response).await? {
            size += chunk.len() as u64;
            if size > MAX_ARCHIVE_BYTES {
                return Err(Error::Code("S3 backup exceeds size limit"));
            }
            digest.update(&chunk);
            if let Some(file) = output.as_mut() {
                file.write_all(&chunk).await.or_code("cannot stage S3 backup")?;
            }
        }
        if digest_hex(digest.finish().as_ref()) != checksum {
            return Err(Error::Code("S3 backup checksum mismatch"));
        }
        if let Some(file) = output {
            file.flush().await.or_code("cannot stage S3 backup")?;
        }
        Ok(Some(checksum))
    }

    async fn read_marker(&self, key: &str) -> Result<Option<String>> {
        let marker = format!("{key}{MARKER_SUFFIX}");
        let response = self
            .get(&marker, "S3 backup verification record could not be read")
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let contents = small_body(response, 64).await?;
        if !valid_checksum(&contents) {
            return Err(Error::Code("invalid S3 backup verification record"));
        }
        Ok(Some(contents))
    }

    pub(super) async fn mark_verified(&self, key: &str, checksum: &str) -> Result<()> {
        let marker = format!("{key}{MARKER_SUFFIX}");
        let response = self
            .request(
                Method::PUT,
                self.bucket.put_object(None, &marker),
                &[("if-none-match", "*")],
                Payload::Bytes(checksum.as_bytes()),
                &[StatusCode::OK, StatusCode::PRECONDITION_FAILED],
                "S3 backup verification record could not be written",
            )
            .await?;
        if response.status() == StatusCode::PRECONDITION_FAILED
            && self.read_marker(key).await?.as_deref() != Some(checksum)
        {
            return Err(Error::Code("S3 backup verification record checksum mismatch"));
        }
        Ok(())
    }

    pub(super) async fn download_verified(&self, key: &str, output: &mut tokio::fs::File) -> Result<()> {
        if !self.archive_key(key) {
            return Err(Error::Code("invalid S3 backup object key"));
        }
        let checksum = self
            .read_marker(key)
            .await?
            .ok_or(Error::Code("S3 backup is not verified"))?;
        self.read_archive(key, Some(&checksum), Some(output))
            .await?
            .ok_or(Error::Code("S3 backup object is missing"))?;
        Ok(())
    }

    pub(super) async fn prune(&self, verified_key: &str, retain: usize) -> Result<()> {
        let (archives, markers) = self.inventory().await?;
        if !archives.contains(verified_key) || !markers.contains(verified_key) {
            return Err(Error::Code("verified S3 backup is missing from inventory"));
        }
        // Missing halves of a pair are excluded. Deleting the archive before its marker keeps
        // a crash between deletes from causing an incomplete pair to count towards retention.
        let verified: Vec<_> = archives.intersection(&markers).collect();
        let excess = verified.len().saturating_sub(retain);
        for key in verified.into_iter().take(excess) {
            self.delete(key).await?;
            self.delete(&format!("{key}{MARKER_SUFFIX}")).await?;
        }
        Ok(())
    }

    async fn inventory(&self) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
        let mut archives = BTreeSet::new();
        let mut markers = BTreeSet::new();
        let mut continuation = None;
        let mut seen_tokens = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            let mut list = ListObjectsV2::new(&self.bucket, None);
            list.with_prefix(&self.prefix);
            if let Some(token) = continuation.as_deref() {
                list.with_continuation_token(token);
            }
            let response = self
                .request(
                    Method::GET,
                    list,
                    &[],
                    Payload::Empty,
                    &[StatusCode::OK],
                    "S3 backup listing failed",
                )
                .await?;
            let xml = small_body(response, PAGE_LIMIT).await?;
            let page = ListObjectsV2::parse_response(&xml).or_code("invalid S3 backup listing")?;
            for object in page.contents {
                if let Some(key) = object
                    .key
                    .strip_suffix(MARKER_SUFFIX)
                    .filter(|key| self.archive_key(key))
                {
                    markers.insert(key.to_owned());
                } else if self.archive_key(&object.key) {
                    archives.insert(object.key);
                }
            }
            let Some(token) = page.next_continuation_token else {
                return Ok((archives, markers));
            };
            if !seen_tokens.insert(token.clone()) {
                break;
            }
            continuation = Some(token);
        }
        Err(Error::Code("S3 backup inventory did not finish"))
    }

    async fn get(&self, key: &str, error: &'static str) -> Result<Response> {
        self.request(
            Method::GET,
            self.bucket.get_object(None, key),
            &[],
            Payload::Empty,
            &[StatusCode::OK, StatusCode::NOT_FOUND],
            error,
        )
        .await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.request(
            Method::DELETE,
            self.bucket.delete_object(None, key),
            &[],
            Payload::Empty,
            &[StatusCode::NO_CONTENT, StatusCode::OK, StatusCode::NOT_FOUND],
            "S3 backup retention delete failed",
        )
        .await?;
        Ok(())
    }

    async fn request<'a>(
        &self,
        method: Method,
        action: impl S3Action<'a>,
        headers: &[(&str, &str)],
        payload: Payload<'_>,
        accepted: &[StatusCode],
        error: &'static str,
    ) -> Result<Response> {
        let url = action.sign(Duration::ZERO);
        let checksum = headers
            .iter()
            .find_map(|(name, value)| (*name == "x-amz-meta-sha256").then_some(*value));
        let body_hash = match payload {
            Payload::Empty => {
                super::archive::digest_hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &[]).as_ref())
            }
            Payload::Bytes(bytes) => {
                super::archive::digest_hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref())
            }
            Payload::File(..) => checksum
                .ok_or(Error::Code("missing staged backup checksum"))?
                .to_owned(),
        };
        let signer = crate::s3_auth::Signer {
            region: self.bucket.region(),
            credentials: &self.credentials,
        };
        for attempt in 0..REQUEST_ATTEMPTS {
            let signed = signer.headers(&method, &url, headers, &body_hash)?;
            let mut request = self.client.request(method.clone(), url.clone()).headers(signed);
            request = match payload {
                Payload::Empty => request,
                Payload::Bytes(bytes) => request.body(bytes.to_vec()),
                Payload::File(path, size) => {
                    let file = tokio::fs::File::open(path)
                        .await
                        .or_code("cannot read staged backup archive")?;
                    request.header(header::CONTENT_LENGTH, size).body(file)
                }
            };
            match request.send().with_subscriber(tracing::Dispatch::none()).await {
                Ok(response) if accepted.contains(&response.status()) => return Ok(response),
                Ok(response) if retryable(response.status()) => {}
                Err(failure) if failure.is_timeout() || failure.is_connect() || failure.is_request() => {}
                _ => break,
            }
            if attempt + 1 < REQUEST_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(150 * (1 << attempt))).await;
            }
        }
        Err(Error::Code(error))
    }
}

#[derive(Copy, Clone)]
enum Payload<'a> {
    Empty,
    Bytes(&'a [u8]),
    File(&'a Path, u64),
}

fn retryable(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::CONFLICT
        )
}

async fn body_chunk(response: &mut Response) -> Result<Option<axum::body::Bytes>> {
    response
        .chunk()
        .with_subscriber(tracing::Dispatch::none())
        .await
        .or_code("S3 backup response was interrupted")
}

async fn small_body(mut response: Response, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body_chunk(&mut response).await? {
        if chunk.len() > limit - bytes.len() {
            return Err(Error::Code("S3 backup response exceeds size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).or_code("invalid S3 backup response encoding")
}

fn label(value: &str, min: usize, allow_dot: bool) -> bool {
    (min..=63).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || (allow_dot && b == b'.'))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialsFile {
    access_key_id: Secret,
    secret_access_key: Secret,
    session_token: Option<Secret>,
}

pub(crate) fn load_credentials(path: Option<&Path>) -> Result<Credentials> {
    let credentials = if let Some(path) = path {
        const LIMIT: u64 = 16 * 1024;
        let mut bytes = Zeroizing::new(Vec::new());
        files::open_private(path, false)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .or_code("cannot read S3 backup credentials file")?;
        if bytes.len() as u64 > LIMIT {
            return Err(Error::Code("S3 backup credentials file is too large"));
        }
        let input: CredentialsFile = serde_json::from_slice(&bytes).or_code("invalid S3 backup credentials file")?;
        if let Some(token) = input.session_token {
            Credentials::new_with_token(
                input.access_key_id.expose(),
                input.secret_access_key.expose(),
                token.expose(),
            )
        } else {
            Credentials::new(input.access_key_id.expose(), input.secret_access_key.expose())
        }
    } else {
        Credentials::from_env().ok_or(Error::Code("S3 backup credentials are missing"))?
    };
    let valid = |value: &str| !value.is_empty() && value.len() <= 8192 && value.bytes().all(|b| b.is_ascii_graphic());
    if !valid(credentials.key())
        || !valid(credentials.secret())
        || credentials.token().is_some_and(|token| !valid(token))
    {
        return Err(Error::Code("invalid S3 backup credentials"));
    }
    Ok(credentials)
}
