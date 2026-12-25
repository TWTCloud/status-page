use super::Clock;
use async_trait::async_trait;
use reqwest::header::{self, HeaderValue};
use reqwest::{Response, StatusCode};
use serde::{de::DeserializeOwned, Serialize};
use status_page::collector_contract::{
    BatchAck, ExecutionSnapshot, HeartbeatBatch, HeartbeatDelivery, ProtocolError, ProtocolOffer, ProtocolResult,
    ProtocolVersion, AGENT_ORGANISATION_HEADER, AGENT_PAIR_PATH, HEARTBEATS_PATH, KINDS_HEADER, MAX_BATCH_BYTES,
    MAX_CAPABILITY_HEADER_BYTES, MONITORS_PATH, OPTIONS_HEADER, POLL_TIMEOUT, PROTOCOL_HEADER, TARGETS_HEADER,
    UPDATE_FAILED_HEADER, UPDATE_HEADER, VERSION_HEADER,
};
use status_page::collector_update::CollectorUpdate;
use status_page::error::{Error, Result};
use status_page::http::setup::{Contact, ContactIssue};
use status_page::store::OrgScope;
use status_page::target_policy::TargetRules;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};
use url::Url;
use zeroize::Zeroizing;

const MAX_CONFIG_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 512;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Client {
    https: reqwest::Client,
    server: Url,
    version: ProtocolVersion,
    authorization: HeaderValue,
    now: Clock,
    contact: Contact,
    update: Option<CollectorUpdate>,
}

pub(super) struct ConfigReply {
    pub(super) tag: HeaderValue,
    pub(super) snapshot: Option<ExecutionSnapshot>,
    pub(super) organisation: Option<OrgScope>,
    pub(super) target_rules: Option<TargetRules>,
}

struct Failure {
    code: ProtocolError,
    retry_after: Duration,
}

impl From<ProtocolError> for Failure {
    fn from(code: ProtocolError) -> Self {
        Self {
            code,
            retry_after: Duration::ZERO,
        }
    }
}

impl Failure {
    async fn respect_retry_after(self) -> ProtocolError {
        // Use monotonic waits even for an HTTP-date hint and avoid creating
        // a timer with an unrepresentably distant deadline.
        let mut remaining = self.retry_after;
        while !remaining.is_zero() {
            let step = remaining.min(Duration::from_secs(86_400));
            tokio::time::sleep(step).await;
            remaining -= step;
        }
        self.code
    }
}

type RequestResult<T> = std::result::Result<T, Failure>;

impl Client {
    pub(super) fn new(
        server_url: &str,
        token_file: &Path,
        tls: rustls::ClientConfig,
        offer: &ProtocolOffer,
        now: Clock,
    ) -> Result<Self> {
        let server = server_url_from(server_url)?;
        let authorization = read_token(token_file)?;
        Self::with_authorization(server, authorization, tls, offer, now, Contact::default())
    }

    pub(super) fn with_key(
        server: Url,
        key: &str,
        tls: rustls::ClientConfig,
        offer: &ProtocolOffer,
        now: Clock,
        contact: Contact,
    ) -> Result<Self> {
        let authorization = bearer(key).ok_or(Error::Code("invalid agent key"))?;
        Self::with_authorization(server, authorization, tls, offer, now, contact)
    }

    fn with_authorization(
        server: Url,
        authorization: HeaderValue,
        tls: rustls::ClientConfig,
        offer: &ProtocolOffer,
        now: Clock,
        contact: Contact,
    ) -> Result<Self> {
        let version = offer
            .negotiate()
            .map_err(|_| Error::Code("unsupported agent protocol"))?;
        let https = https_client(tls)?;
        Ok(Self {
            https,
            server,
            version,
            authorization,
            now,
            contact,
            update: None,
        })
    }

    /// Let the replies of the server order updates of this collector.
    pub(super) fn updating(mut self, update: Option<CollectorUpdate>) -> Self {
        self.update = update;
        self
    }

    pub(super) fn origin(&self) -> String {
        self.server.origin().ascii_serialization()
    }

    pub(super) async fn poll(&self, offer: &ProtocolOffer, tag: Option<&HeaderValue>) -> ProtocolResult<ConfigReply> {
        match self.get_config(offer, tag).await {
            Ok(reply) => {
                self.contact.received(
                    (self.now)(),
                    reply
                        .snapshot
                        .as_ref()
                        .map(|snapshot| snapshot.assignments.len() + snapshot.unavailable.len()),
                );
                Ok(reply)
            }
            Err(err) => {
                self.failed(&err);
                Err(err.respect_retry_after().await)
            }
        }
    }

    fn failed(&self, failure: &Failure) {
        self.contact.failed(match failure.code {
            ProtocolError::Unauthorized => ContactIssue::Refused,
            ProtocolError::Unavailable => ContactIssue::Unreachable,
            _ => ContactIssue::Failed,
        });
    }

    pub(super) async fn recognizes_key(&self, offer: &ProtocolOffer) -> ProtocolResult<bool> {
        match self.get_config(offer, None).await {
            Ok(reply) => Ok(reply.snapshot.is_some()),
            Err(error) if error.code == ProtocolError::Unauthorized => Ok(false),
            Err(error) => Err(error.code),
        }
    }

    async fn get_config(&self, offer: &ProtocolOffer, previous: Option<&HeaderValue>) -> RequestResult<ConfigReply> {
        let capabilities = &offer.capabilities;
        let versions = offer
            .versions
            .iter()
            .map(|version| version.get().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let kinds = capabilities
            .kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let mut request = self
            .https
            .get(self.endpoint(MONITORS_PATH))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header(PROTOCOL_HEADER, versions)
            .header(VERSION_HEADER, &capabilities.binary_version)
            .header(KINDS_HEADER, kinds)
            .header(OPTIONS_HEADER, capabilities.options.join(","))
            .timeout(POLL_TIMEOUT + REQUEST_TIMEOUT);
        if let Some(tag) = previous {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let failure = self.update.as_ref().and_then(CollectorUpdate::failure);
        if let Some(failure) = &failure {
            request = request.header(UPDATE_FAILED_HEADER, failure.header());
        }
        let response = request.send().await.map_err(|_| ProtocolError::Unavailable)?;
        let status = response.status();
        if !matches!(status, StatusCode::OK | StatusCode::NOT_MODIFIED) {
            return Err(self.failure(&response));
        }
        if ProtocolVersion::from_upload_headers(response.headers())? != self.version {
            return Err(ProtocolError::UnsupportedVersion.into());
        }
        if let Some(update) = &self.update {
            if failure.is_some() {
                update.reported();
            }
            let ordered = response.headers().get(UPDATE_HEADER);
            if let Some(version) = ordered.and_then(|value| value.to_str().ok()) {
                update.ordered(version);
            }
        }
        let tag = response
            .headers()
            .get(header::ETAG)
            .filter(|tag| valid_etag(tag))
            .cloned()
            .ok_or(ProtocolError::InvalidHeaders)?;
        let organisation = configuration_owner(response.headers())?;
        // Without readable rules, checking anything could reach what the platform refuses.
        let target_rules = response
            .headers()
            .get(TARGETS_HEADER)
            .map(|value| {
                let rules = value.to_str().ok().and_then(TargetRules::parse);
                rules.ok_or(ProtocolError::InvalidHeaders)
            })
            .transpose()?;
        let snapshot = if status == StatusCode::OK {
            Some(json(response, MAX_CONFIG_BYTES).await?)
        } else if previous != Some(&tag) {
            return Err(ProtocolError::InvalidHeaders.into());
        } else {
            None
        };
        Ok(ConfigReply {
            tag,
            snapshot,
            organisation,
            target_rules,
        })
    }

    async fn post_batch(&self, batch: &HeartbeatBatch) -> RequestResult<BatchAck> {
        let body = serde_json::to_vec(batch).map_err(|_| ProtocolError::InvalidBatch)?;
        if body.len() > MAX_BATCH_BYTES {
            return Err(ProtocolError::BodyTooLarge.into());
        }
        let response = self
            .https
            .post(self.endpoint(HEARTBEATS_PATH))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header(PROTOCOL_HEADER, self.version.get())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| ProtocolError::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(self.failure(&response));
        }
        Ok(json(response, MAX_BATCH_BYTES).await?)
    }

    fn failure(&self, response: &Response) -> Failure {
        let code = match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ProtocolError::Unauthorized,
            StatusCode::TOO_MANY_REQUESTS => ProtocolError::RateLimited,
            StatusCode::UNPROCESSABLE_ENTITY => ProtocolError::ClockSkew,
            StatusCode::BAD_REQUEST => ProtocolError::InvalidBatch,
            StatusCode::PAYLOAD_TOO_LARGE => ProtocolError::BodyTooLarge,
            StatusCode::UNSUPPORTED_MEDIA_TYPE => ProtocolError::UnsupportedMediaType,
            _ => ProtocolError::Unavailable,
        };
        let retry_after = if code == ProtocolError::Unauthorized {
            Duration::ZERO
        } else {
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .map_or(Duration::ZERO, |value| retry_after(value, (self.now)()))
        };
        Failure { code, retry_after }
    }

    fn endpoint(&self, path: &str) -> Url {
        let mut url = self.server.clone();
        url.set_path(path);
        url
    }
}

pub(super) fn server_url_from(input: &str) -> Result<Url> {
    Url::parse(input)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or(Error::Code("invalid agent server URL"))
}

fn https_client(tls: rustls::ClientConfig) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_proxy()
        .retry(reqwest::retry::never())
        .connect_timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| Error::Code("cannot create agent HTTPS client"))
}

pub(super) async fn pair(mut server: Url, code: &str, key: &str, tls: rustls::ClientConfig) -> ProtocolResult<()> {
    #[derive(Serialize)]
    struct Pairing<'a> {
        key: &'a str,
    }

    let authorization = bearer(code.trim()).ok_or(ProtocolError::Unauthorized)?;
    let body = Zeroizing::new(serde_json::to_vec(&Pairing { key }).map_err(|_| ProtocolError::InvalidBatch)?);
    server.set_path(AGENT_PAIR_PATH);
    let response = https_client(tls)
        .map_err(|_| ProtocolError::Unavailable)?
        .post(server)
        .header(header::AUTHORIZATION, authorization)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|_| ProtocolError::Unavailable)?;
    match response.status() {
        StatusCode::NO_CONTENT => Ok(()),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(ProtocolError::Unauthorized),
        _ => Err(ProtocolError::Unavailable),
    }
}

fn configuration_owner(headers: &header::HeaderMap) -> ProtocolResult<Option<OrgScope>> {
    let mut values = headers.get_all(AGENT_ORGANISATION_HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(ProtocolError::InvalidHeaders);
    }
    let org_id = value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|&id| id > 0)
        .ok_or(ProtocolError::InvalidHeaders)?;
    Ok(Some(OrgScope { org_id }))
}

#[async_trait]
impl HeartbeatDelivery for Client {
    async fn deliver(&self, batch: &HeartbeatBatch) -> ProtocolResult<BatchAck> {
        match self.post_batch(batch).await {
            Ok(ack) => {
                self.contact.received((self.now)(), None);
                Ok(ack)
            }
            Err(err) => {
                self.failed(&err);
                Err(err.respect_retry_after().await)
            }
        }
    }
}

fn read_token(path: &Path) -> Result<HeaderValue> {
    let bad_file = Error::Code("cannot read agent token file");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| bad_file.clone())?;
    if !file.metadata().map_err(|_| bad_file.clone())?.is_file() {
        return Err(bad_file);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_TOKEN_BYTES as u64 + 3)
        .read_to_end(&mut bytes)
        .map_err(|_| bad_file)?;
    let invalid = Error::Code("invalid agent token file");
    let token = std::str::from_utf8(&bytes)
        .map_err(|_| invalid.clone())?
        .trim_end_matches(['\r', '\n']);
    if bytes.len() > MAX_TOKEN_BYTES + 2 {
        return Err(invalid);
    }
    bearer(token).ok_or(invalid)
}

fn bearer(token: &str) -> Option<HeaderValue> {
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || !token.bytes().all(|byte| byte.is_ascii_graphic() && byte != b',')
    {
        return None;
    }
    let bearer = Zeroizing::new(format!("Bearer {token}"));
    let mut value = HeaderValue::from_str(&bearer).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn valid_etag(tag: &HeaderValue) -> bool {
    let bytes = tag.as_bytes();
    if bytes.len() > MAX_CAPABILITY_HEADER_BYTES {
        return false;
    }
    let bytes = bytes.strip_prefix(b"W/").unwrap_or(bytes);
    bytes
        .strip_prefix(b"\"")
        .and_then(|bytes| bytes.strip_suffix(b"\""))
        .is_some_and(|tag| tag.iter().all(|byte| byte.is_ascii_graphic() && *byte != b'"'))
}

async fn json<T: DeserializeOwned>(mut response: Response, max_bytes: usize) -> ProtocolResult<T> {
    let mut buffer = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| ProtocolError::Unavailable)? {
        if chunk.len() > max_bytes - buffer.len() {
            return Err(ProtocolError::BodyTooLarge);
        }
        buffer.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buffer).map_err(|_| ProtocolError::InvalidBatch)
}

fn retry_after(value: &str, now: i64) -> Duration {
    if let Ok(seconds) = value.parse::<u64>() {
        return Duration::from_secs(seconds);
    }
    httpdate::parse_http_date(value)
        .ok()
        .and_then(|date| date.duration_since(UNIX_EPOCH).ok())
        .map_or(Duration::ZERO, |date| {
            let remaining = i128::from(date.as_secs()) - i128::from(now);
            Duration::from_secs(remaining.clamp(0, i128::from(u64::MAX)) as u64)
        })
}
