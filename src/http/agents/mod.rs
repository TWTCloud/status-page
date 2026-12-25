//! Agent-only HTTP adapter. The collector ports own scoped reads and writes,
//! including validation at commit and the durable effects of a heartbeat.
use crate::collector_contract::{
    AgentAuthority, AgentAuthorization, AgentConfiguration, AgentGrant, HeartbeatBatch, HeartbeatIngestion,
    ProtocolError, ProtocolOffer, ProtocolResult, ProtocolVersion, ReceiveClock, UpdateFailure,
    AGENT_ORGANISATION_HEADER, AGENT_PAIR_PATH, HEARTBEATS_PATH, KINDS_HEADER, MAX_BATCH_BYTES, MONITORS_PATH,
    OPTIONS_HEADER, POLL_TIMEOUT, PROTOCOL_HEADER, SELF_UPDATE_OPTION, TARGETS_HEADER, UPDATE_FAILED_HEADER,
    UPDATE_HEADER, VERSION_HEADER,
};
use crate::crypto::Secret;
use crate::error::Error;
use crate::http::admin::{
    admin_headers, agent_bearer_digest, credential_digest, enforce_token_quota, single_header, AdminState, ApiProblem,
    OpenApiOperation,
};
use crate::store::collectors::CollectorStore;
use aws_lc_rs::{hmac, rand::SystemRandom};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::time::{timeout_at, Instant};

const MAX_STALE_CONFIG_ATTEMPTS: u8 = 3;

/// Installation exchange kept separate from the versioned collector protocol.
pub fn pairing_router(store: Arc<CollectorStore>) -> Router {
    Router::new()
        .route(AGENT_PAIR_PATH, post(exchange_pairing_code))
        .route_layer(middleware::from_fn(admin_headers))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(store)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairingKey {
    key: String,
}

async fn exchange_pairing_code(
    State(store): State<Arc<CollectorStore>>,
    request: Request,
) -> Result<StatusCode, ApiProblem> {
    let (parts, body) = request.into_parts();
    let code = agent_bearer_digest(&parts)?;
    let Json(PairingKey { key }) = Json::from_request(Request::from_parts(parts, body), &())
        .await
        .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_json"))?;
    let key = Secret::new(key);
    let valid_key = key.expose().len() == 43
        && URL_SAFE_NO_PAD
            .decode_slice(key.expose(), &mut [0; 32])
            .is_ok_and(|size| size == 32);
    if !valid_key {
        return Err(ApiProblem::bad_request("invalid_pairing_key"));
    }
    store
        .exchange_pairing_code(code, credential_digest(key.expose()))
        .await
        .map_err(|error| match error {
            Error::NotFound => ApiProblem::unauthorized(),
            _ => ApiProblem::internal(),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

/// Operation fragments for the OpenAPI 3.1 document mounted by C7.
pub fn openapi() -> Vec<OpenApiOperation> {
    let mut operations = crate::collector_contract::openapi();
    for operation in &mut operations {
        let is_poll = operation.path == MONITORS_PATH;
        if let Some(parameters) = operation.operation["parameters"].as_array_mut() {
            for parameter in parameters {
                let example = match parameter["name"].as_str() {
                    Some(PROTOCOL_HEADER) if is_poll => "1, 2",
                    Some(PROTOCOL_HEADER) => "1",
                    Some(VERSION_HEADER) => "1.2.3",
                    Some(KINDS_HEADER) => "http, dns",
                    Some(OPTIONS_HEADER) => "proxy",
                    Some("If-None-Match") => "\"opaque-validator\"",
                    _ => continue,
                };
                parameter["example"] = Value::from(example);
            }
        }
    }
    operations
}

/// Assemble the two agent routes with the same clock and quota as administration.
/// Mount once per server so all requests share the per-collector limits.
pub fn router(
    admin: AdminState,
    authorization: Arc<dyn AgentAuthorization>,
    configuration: Arc<dyn AgentConfiguration>,
    ingestion: Arc<dyn HeartbeatIngestion>,
) -> ProtocolResult<Router> {
    let etag_key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()).map_err(|_| ProtocolError::Internal)?;
    let state = Arc::new(AgentApi {
        admin,
        authorization,
        configuration,
        ingestion,
        etag_key,
        active: Mutex::default(),
    });
    Ok(Router::new()
        .route(MONITORS_PATH, get(monitors))
        .route(
            HEARTBEATS_PATH,
            post(heartbeats).layer(DefaultBodyLimit::max(MAX_BATCH_BYTES)),
        )
        .route_layer(middleware::from_fn(admin_headers))
        .with_state(state))
}

struct AgentApi {
    admin: AdminState,
    authorization: Arc<dyn AgentAuthorization>,
    configuration: Arc<dyn AgentConfiguration>,
    ingestion: Arc<dyn HeartbeatIngestion>,
    etag_key: hmac::Key,
    active: Mutex<HashSet<(i64, Operation)>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Operation {
    Poll,
    Upload,
}

struct InFlight<'a> {
    active: &'a Mutex<HashSet<(i64, Operation)>>,
    key: (i64, Operation),
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.active
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.key);
    }
}

impl AgentApi {
    async fn admit(&self, parts: &Parts, operation: Operation) -> Result<(AgentGrant, InFlight<'_>), ApiProblem> {
        let digest = agent_bearer_digest(parts)?;
        let grant = self.authorization.authorize(digest, self.admin.now()).await?;
        if grant.digest() != digest {
            return Err(ApiProblem::unauthorized());
        }
        enforce_token_quota(parts, &self.admin, digest)?;

        // One poll and one upload may coexist. Key by collector so rotating
        // credentials cannot increase its concurrency.
        let key = (grant.principal.collector_id, operation);
        if !self.active.lock().unwrap_or_else(|err| err.into_inner()).insert(key) {
            return Err(ApiProblem::unavailable());
        }
        Ok((
            grant,
            InFlight {
                active: &self.active,
                key,
            },
        ))
    }

    async fn reauthorize(&self, grant: &AgentGrant) -> ProtocolResult<()> {
        let live = self.authorization.authorize(grant.digest(), self.admin.now()).await?;
        if *grant != live {
            return Err(ProtocolError::Unauthorized);
        }
        Ok(())
    }

    fn etag(&self, collector: i64, effective_policy: &str, body: &[u8], version: ProtocolVersion) -> String {
        // Key the validator so it cannot be used to guess probe secrets from
        // the represented bytes. Rotate it when the router restarts.
        let mut mac = hmac::Context::with_key(&self.etag_key);
        mac.update(&collector.to_be_bytes());
        mac.update(&version.get().to_be_bytes());
        mac.update(&(effective_policy.len() as u64).to_be_bytes());
        mac.update(effective_policy.as_bytes());
        mac.update(body);
        format!("\"{}\"", URL_SAFE_NO_PAD.encode(mac.sign().as_ref()))
    }
}

async fn monitors(State(api): State<Arc<AgentApi>>, request: Request) -> Result<Response, ApiProblem> {
    let (parts, _) = request.into_parts();
    let (grant, _poll) = api.admit(&parts, Operation::Poll).await?;
    let offer = ProtocolOffer::from_config_headers(&parts.headers)?;
    let version = offer.negotiate()?;
    // Taken before anything is answered, so that an order in the reply is one asked for since.
    if let Some(failure) = single_header(&parts.headers, UPDATE_FAILED_HEADER)?.and_then(UpdateFailure::parse) {
        api.configuration
            .update_failed(&grant, &failure, api.admin.now())
            .await?;
    }
    let updates_itself = offer
        .capabilities
        .options
        .iter()
        .any(|option| option == SELF_UPDATE_OPTION);
    let deadline = Instant::now() + POLL_TIMEOUT;
    let wildcard = parts
        .headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value == "*");
    let mut stale_attempts = 0;

    loop {
        let read = api
            .configuration
            .read(&grant, &offer.capabilities, api.admin.now())
            .await?;
        let snapshot = read.snapshot;
        let collector = grant.principal.collector_id;
        if snapshot.collector_id != collector
            || matches!(grant.principal.authority, AgentAuthority::Organisation(scope)
                if snapshot.assignments.iter().any(|assignment| assignment.settings.org_id != scope.org_id))
        {
            return Err(ApiProblem::internal());
        }
        let revision = snapshot.revision;
        let body = serde_json::to_vec(&snapshot.wire()).map_err(|_| ApiProblem::internal())?;
        let tag = api.etag(collector, &read.etag, &body, version);
        let matching = matches_etag(&parts.headers, &tag);
        drop(snapshot);
        if matching && !wildcard && Instant::now() < deadline {
            // The adapter compares the cursor after subscribing, so a commit
            // between read and subscription cannot be missed.
            drop(body);
            let released = tokio::select! {
                biased;
                _ = api.admin.shutting_down() => return Err(ApiProblem::unavailable()),
                released = timeout_at(deadline, api.configuration.wait_for_change(&grant, revision)) => released,
            };
            if let Ok(result) = released {
                result?;
            }
        } else {
            if api
                .configuration
                .record_contact_with_capabilities(&grant, revision, api.admin.now(), &offer.capabilities)
                .await?
            {
                let mut reply = if matching || wildcard {
                    StatusCode::NOT_MODIFIED.into_response()
                } else {
                    let mut reply = Response::new(Body::from(body));
                    reply
                        .headers_mut()
                        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                    reply
                };
                reply
                    .headers_mut()
                    .insert(header::ETAG, tag.parse().map_err(|_| ApiProblem::internal())?);
                reply
                    .headers_mut()
                    .insert(PROTOCOL_HEADER, HeaderValue::from(version.get()));
                match grant.principal.authority {
                    AgentAuthority::Organisation(owner) => {
                        reply
                            .headers_mut()
                            .insert(AGENT_ORGANISATION_HEADER, HeaderValue::from(owner.org_id));
                    }
                    AgentAuthority::Platform => {
                        if let Some(rules) = api.configuration.target_rules(&grant).await? {
                            let rules = rules.header().parse().map_err(|_| ApiProblem::internal())?;
                            reply.headers_mut().insert(TARGETS_HEADER, rules);
                        }
                    }
                }
                if updates_itself {
                    if let Some(release) = api.configuration.requested_update(&grant).await? {
                        let release = release.parse().map_err(|_| ApiProblem::internal())?;
                        reply.headers_mut().insert(UPDATE_HEADER, release);
                    }
                }
                return Ok(reply);
            }
            stale_attempts += 1;
            if stale_attempts == MAX_STALE_CONFIG_ATTEMPTS {
                return Err(ApiProblem::unavailable());
            }
        }
        // Both a wake-up and a timeout release through a fresh authorization
        // and a fresh snapshot. Contact fences the revision again in the writer.
        api.reauthorize(&grant).await?;
    }
}

fn matches_etag(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(str::trim))
        .any(|value| value.strip_prefix("W/").unwrap_or(value) == tag)
}

async fn heartbeats(State(api): State<Arc<AgentApi>>, request: Request) -> Result<Response, ApiProblem> {
    let received_at = ReceiveClock(api.admin.now());
    let (parts, body) = request.into_parts();
    let (grant, _upload) = api.admit(&parts, Operation::Upload).await?;
    ProtocolVersion::from_upload_headers(&parts.headers)?;
    let media_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if media_type.is_none_or(|value| !value.eq_ignore_ascii_case("application/json")) {
        return Err(ProtocolError::UnsupportedMediaType.into());
    }
    let bytes = Bytes::from_request(Request::from_parts(parts, body), &())
        .await
        .map_err(|error| {
            if error.into_response().status() == StatusCode::PAYLOAD_TOO_LARGE {
                ProtocolError::BodyTooLarge
            } else {
                ProtocolError::InvalidBatch
            }
        })?;
    let batch: HeartbeatBatch = serde_json::from_slice(&bytes).map_err(|_| ProtocolError::InvalidBatch)?;
    let batch = received_at.validate(batch, bytes.len())?;
    api.reauthorize(&grant).await?;
    // The writer rechecks this exact grant and current assignments, records
    // contact even for an empty batch and returns terminal results in order.
    let ack = api.ingestion.ingest(&grant, batch).await?;
    Ok(Json(ack).into_response())
}
