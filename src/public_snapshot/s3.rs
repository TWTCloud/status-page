use super::projection::public_id;
use super::{Publication, SnapshotStorage, MAX_GENERATION_BYTES, MAX_MANIFEST_BYTES};
use crate::error::{Error, Result};
use async_trait::async_trait;
use axum::body::Bytes;
use http::{header, Method, StatusCode};
use reqwest::{Client, Response};
use rusty_s3::{Bucket, Credentials, S3Action};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

const REQUEST_ATTEMPTS: u32 = 3;
const STORAGE_ERROR: Error = Error::Code("S3 snapshot request failed");

/// Signed, server-to-server access to a dedicated private bucket.
pub struct S3SnapshotStorage {
    bucket: Bucket,
    credentials: Credentials,
    prefix: String,
    client: Client,
}

impl S3SnapshotStorage {
    /// Configure an object-expiration lifecycle for this instance's prefix before enabling writes.
    pub fn new(bucket: Bucket, credentials: Credentials, instance: &str, backup_bucket: Option<&str>) -> Result<Self> {
        if backup_bucket == Some(bucket.name()) {
            return Err(Error::Code(
                "public snapshots require a separate bucket from database backups",
            ));
        }
        let url = bucket.base_url();
        if !public_id(instance)
            || url.scheme() != "https"
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Code("invalid S3 snapshot endpoint or instance"));
        }
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Code("cannot configure snapshot TLS"))?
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
            .connect_timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| Error::Code("cannot configure snapshot HTTP client"))?;
        Ok(Self {
            bucket,
            credentials,
            prefix: format!("public-snapshots/{instance}/"),
            client,
        })
    }

    fn object_key(&self, publication: &Publication, name: &str) -> String {
        let partition = publication
            .storage_epoch()
            .map_or_else(String::new, |epoch| format!("{epoch}/"));
        format!(
            "{}{partition}{}/{}/{name}",
            self.prefix,
            publication.page_id(),
            publication.revision()
        )
    }

    fn manifest_key(&self, publication: &Publication) -> String {
        self.object_key(publication, "manifest.json")
    }

    fn generation_key(&self, publication: &Publication, generation: Uuid) -> String {
        self.object_key(publication, &format!("generations/{generation}"))
    }

    async fn request<'a>(
        &self,
        method: Method,
        action: impl S3Action<'a>,
        headers: &[(&str, &str)],
        body: Option<Bytes>,
    ) -> Result<Response> {
        let url = action.sign(Duration::ZERO);
        let content = body.as_deref().unwrap_or_default();
        let hash = crate::s3_auth::hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, content).as_ref());
        let signer = crate::s3_auth::Signer {
            region: self.bucket.region(),
            credentials: &self.credentials,
        };
        let timeout = Duration::from_secs(if method == Method::PUT { 8 } else { 4 });
        for attempt in 0..REQUEST_ATTEMPTS {
            let signed = signer.headers(&method, &url, headers, &hash)?;
            let mut request = self
                .client
                .request(method.clone(), url.clone())
                .headers(signed)
                .timeout(timeout);
            if let Some(bytes) = &body {
                request = request.body(bytes.clone());
            }
            // Suppress HTTP library diagnostics for the authenticated request.
            match request.send().with_subscriber(tracing::Dispatch::none()).await {
                Ok(response) if !retryable(response.status()) => return Ok(response),
                Ok(_) => {}
                Err(error) if error.is_timeout() || error.is_connect() || error.is_request() => {}
                Err(_) => break,
            }
            if attempt + 1 < REQUEST_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(150 * (1 << attempt))).await;
            }
        }
        Err(STORAGE_ERROR)
    }

    async fn put(&self, key: &str, headers: &[(&str, &str)], bytes: Bytes) -> Result<()> {
        let response = self
            .request(Method::PUT, self.bucket.put_object(None, key), headers, Some(bytes))
            .await?;
        if response.status() == StatusCode::OK {
            Ok(())
        } else {
            Err(STORAGE_ERROR)
        }
    }
}

#[async_trait]
impl SnapshotStorage for S3SnapshotStorage {
    async fn manifest(&self, publication: &Publication) -> Result<Option<Bytes>> {
        let key = self.manifest_key(publication);
        let response = self
            .request(Method::GET, self.bucket.get_object(None, &key), &[], None)
            .await?;
        match response.status() {
            StatusCode::OK => bounded_body(response, MAX_MANIFEST_BYTES).await.map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(STORAGE_ERROR),
        }
    }

    async fn generation_range(
        &self,
        publication: &Publication,
        generation: Uuid,
        range: Range<usize>,
    ) -> Result<Option<Bytes>> {
        if range.is_empty() || range.end > MAX_GENERATION_BYTES {
            return Err(Error::Code("invalid S3 snapshot byte range"));
        }
        let key = self.generation_key(publication, generation);
        let bounds = format!("{}-{}", range.start, range.end - 1);
        let request_range = format!("bytes={bounds}");
        let response = self
            .request(
                Method::GET,
                self.bucket.get_object(None, &key),
                &[("range", &request_range)],
                None,
            )
            .await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::PARTIAL_CONTENT if range_matches(&response, &bounds) => {
                bounded_body(response, range.len()).await.map(Some)
            }
            _ => Err(STORAGE_ERROR),
        }
    }

    async fn stage_generation(&self, publication: &Publication, generation: Uuid, bytes: Bytes) -> Result<()> {
        if bytes.is_empty() || bytes.len() > MAX_GENERATION_BYTES {
            return Err(Error::Code("invalid S3 snapshot generation length"));
        }
        self.put(
            &self.generation_key(publication, generation),
            &[("if-none-match", "*")],
            bytes,
        )
        .await
    }

    async fn commit_manifest(&self, publication: &Publication, bytes: Bytes) -> Result<()> {
        if bytes.is_empty() || bytes.len() > MAX_MANIFEST_BYTES {
            return Err(Error::Code("invalid S3 snapshot manifest length"));
        }
        self.put(&self.manifest_key(publication), &[], bytes).await
    }
}

fn range_matches(response: &Response, bounds: &str) -> bool {
    response
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .and_then(|value| value.split_once('/'))
        .is_some_and(|(returned_bounds, _)| returned_bounds == bounds)
}

fn retryable(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS
        )
}

async fn bounded_body(mut response: Response, limit: usize) -> Result<Bytes> {
    if response.content_length().is_some_and(|size| size > limit as u64) {
        return Err(STORAGE_ERROR);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .with_subscriber(tracing::Dispatch::none())
        .await
        .map_err(|_| STORAGE_ERROR)?
    {
        if chunk.len() > limit - body.len() {
            return Err(STORAGE_ERROR);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.into())
}
