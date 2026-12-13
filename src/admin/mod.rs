//! Shared administration state, presentation helpers and scoped repositories.

pub mod contract;
pub mod runtime;
pub mod status_admin;

use crate::clock;
use crate::collector_contract::{CollectorAdminActor, CollectorChange, CollectorCommand, CollectorSummary};
use crate::crypto::{open_with_aad, seal_with_aad, Key};
use crate::error::{Error, Result};
use crate::http::admin::ApiProblem;
use crate::phase3::Phase3;
use crate::store::{OrgScope, Store};
use aws_lc_rs::digest::{self, SHA256};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::DateTime;
use chrono_tz::Tz;
use contract::{
    AccessLookup, AccountMail, AdapterFuture, ChannelDelivery, CollectorAdministration, IdentityLookup, MailQueue,
    MaintenanceLookup, Membership, MonitorRuntime, SessionIdentity, TestProbe, TokenIdentity,
};
use rusqlite::Transaction;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use status_admin::StatusAdmin;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;
use url::Url;

include!(concat!(env!("OUT_DIR"), "/admin_features.rs"));

#[derive(Clone)]
pub struct AdminState {
    pub store: Store,
    pub identity: Arc<dyn IdentityLookup>,
    pub access: Arc<dyn AccessLookup>,
    pub monitor_runtime: Arc<dyn MonitorRuntime>,
    pub maintenance: Arc<dyn MaintenanceLookup>,
    pub mail_queue: Arc<dyn MailQueue>,
    pub channel_delivery: Arc<dyn ChannelDelivery>,
    pub collectors: Arc<dyn CollectorAdministration>,
    status_admin: Option<StatusAdmin>,
    security: Option<(Key, Url)>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    token_limits: Arc<Mutex<TokenLimits>>,
    shutdown: Option<watch::Receiver<bool>>,
}

impl AdminState {
    /// Safe for partial integration. Install the real adapters and instance
    /// security configuration before accepting administrative operations.
    pub fn new(store: Store) -> Self {
        let disabled = Arc::new(Unavailable);
        Self {
            store,
            identity: disabled.clone(),
            access: disabled.clone(),
            monitor_runtime: disabled.clone(),
            maintenance: disabled.clone(),
            mail_queue: disabled.clone(),
            channel_delivery: disabled.clone(),
            collectors: disabled,
            status_admin: None,
            security: None,
            clock: Arc::new(clock::now),
            token_limits: Arc::default(),
            shutdown: None,
        }
    }

    pub fn with_security(mut self, key: Key, public_url: Url) -> Self {
        self.security = Some((key, public_url));
        self
    }

    pub fn instance_key(&self) -> std::result::Result<&Key, ApiProblem> {
        self.security
            .as_ref()
            .map(|(key, _)| key)
            .ok_or_else(ApiProblem::unavailable)
    }

    pub fn public_url(&self) -> std::result::Result<&Url, ApiProblem> {
        self.security
            .as_ref()
            .map(|(_, url)| url)
            .ok_or_else(ApiProblem::unavailable)
    }

    /// Install the same repositories used by the management API and public
    /// projection. Feature tests can install them without composing the server.
    pub fn with_status_admin(mut self, phase3: &Phase3) -> Self {
        self.status_admin = Some(StatusAdmin::from_phase3(phase3));
        self
    }

    pub fn status_admin(&self) -> std::result::Result<&StatusAdmin, ApiProblem> {
        self.status_admin.as_ref().ok_or_else(ApiProblem::not_found)
    }

    pub fn cursor_codec(&self) -> std::result::Result<CursorCodec, ApiProblem> {
        self.instance_key().map(|key| CursorCodec::new(key.clone()))
    }

    pub fn with_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(now);
        self
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    pub(crate) fn set_shutdown(&mut self, stop: watch::Receiver<bool>) {
        self.shutdown = Some(stop);
    }

    pub(crate) async fn shutting_down(&self) {
        if let Some(mut stop) = self.shutdown.clone() {
            let _ = stop.wait_for(|requested| *requested).await;
        } else {
            std::future::pending().await
        }
    }

    pub(crate) fn consume_token_quota(&self, digest: [u8; 32]) -> RateLimit {
        let now = self.now();
        let minute = now.div_euclid(60);
        let mut limits = self
            .token_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if limits.minute != minute {
            limits.minute = minute;
            limits.used.clear();
        }
        let count = limits.used.entry(digest).or_default();
        let allowed = *count < RateLimit::QUOTA;
        *count += u16::from(allowed);
        RateLimit {
            allowed,
            remaining: RateLimit::QUOTA - *count,
            reset_in: 60 - now.rem_euclid(60),
        }
    }
}

#[derive(Default)]
struct TokenLimits {
    minute: i64,
    used: HashMap<[u8; 32], u16>,
}

#[derive(Clone, Copy)]
pub(crate) struct RateLimit {
    pub allowed: bool,
    pub remaining: u16,
    pub reset_in: i64,
}

impl RateLimit {
    pub(crate) const QUOTA: u16 = 120;
}

struct Unavailable;

#[async_trait::async_trait]
impl CollectorAdministration for Unavailable {
    fn is_available(&self) -> bool {
        false
    }

    async fn list(&self, _: CollectorAdminActor<'_>, _: i64) -> std::result::Result<Vec<CollectorSummary>, ApiProblem> {
        Err(ApiProblem::unavailable())
    }

    async fn get(
        &self,
        _: CollectorAdminActor<'_>,
        _: i64,
        _: i64,
    ) -> std::result::Result<CollectorSummary, ApiProblem> {
        Err(ApiProblem::unavailable())
    }

    async fn apply(
        &self,
        _: CollectorAdminActor<'_>,
        _: CollectorCommand,
        _: i64,
    ) -> std::result::Result<CollectorChange, ApiProblem> {
        Err(ApiProblem::unavailable())
    }
}

impl IdentityLookup for Unavailable {
    fn session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async { Ok(None) })
    }

    fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl AccessLookup for Unavailable {
    fn membership(&self, _: i64, _: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        Box::pin(async { Ok(None) })
    }

    fn bearer(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async { Ok(None) })
    }
}

impl MonitorRuntime for Unavailable {
    fn reconcile(&self, _: OrgScope, _: Vec<i64>) -> AdapterFuture<'_, ()> {
        Box::pin(async { Err(Error::Code("monitor runtime unavailable")) })
    }

    fn test_now(&self, _: OrgScope, _: crate::monitor::Monitor) -> AdapterFuture<'_, TestProbe> {
        Box::pin(async { Err(Error::Code("monitor runtime unavailable")) })
    }
}

impl MaintenanceLookup for Unavailable {
    fn in_maintenance(&self, _: OrgScope, _: i64, _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Err(Error::Code("maintenance lookup unavailable")) })
    }
}

impl MailQueue for Unavailable {
    fn enqueue(&self, _: &Transaction<'_>, _: AccountMail<'_>) -> Result<i64> {
        Err(Error::Code("mail queue unavailable"))
    }
}

impl ChannelDelivery for Unavailable {
    fn enqueue_test(&self, _: &Transaction<'_>, _: OrgScope, _: i64, _: i64) -> Result<i64> {
        Err(Error::Code("channel delivery unavailable"))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Locale {
    #[default]
    En,
    Fr,
}

impl Locale {
    pub fn from_language_tag(tag: &str) -> Self {
        if tag
            .split('-')
            .next()
            .is_some_and(|language| language.eq_ignore_ascii_case("fr"))
        {
            Self::Fr
        } else {
            Self::En
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Fr => "fr",
        }
    }

    pub fn messages(self) -> &'static BTreeMap<String, String> {
        static EN: OnceLock<BTreeMap<String, String>> = OnceLock::new();
        static FR: OnceLock<BTreeMap<String, String>> = OnceLock::new();
        let (parsed, source) = match self {
            Self::En => (&EN, include_str!("../../assets/admin/i18n/en.json")),
            Self::Fr => (&FR, include_str!("../../assets/admin/i18n/fr.json")),
        };
        parsed.get_or_init(|| {
            let mut messages: BTreeMap<String, String> =
                serde_json::from_str(source).expect("valid embedded message catalogue");
            for &(en, fr) in FEATURE_CATALOGUES {
                let local = match self {
                    Self::En => en,
                    Self::Fr => fr,
                };
                let local: BTreeMap<String, String> =
                    serde_json::from_str(local).expect("valid embedded feature catalogue");
                for (key, text) in local {
                    assert!(!messages.contains_key(&key), "duplicate message catalogue key {key}");
                    messages.insert(key, text);
                }
            }
            messages
        })
    }

    pub fn text(self, key: &str) -> &str {
        self.messages().get(key).map_or(key, String::as_str)
    }

    pub fn format_count(self, value: u64) -> String {
        let separator = match self {
            Self::En => ',',
            Self::Fr => '\u{202f}',
        };
        let digits = value.to_string();
        let mut result = String::new();
        for (index, digit) in digits.chars().enumerate() {
            if index > 0 && (digits.len() - index).is_multiple_of(3) {
                result.push(separator);
            }
            result.push(digit);
        }
        result
    }

    pub fn format_datetime(self, seconds: i64, zone: Tz) -> Option<String> {
        let format = match self {
            Self::En => "%b %d, %Y, %H:%M %:z",
            Self::Fr => "%d/%m/%Y %H:%M %:z",
        };
        Some(
            DateTime::from_timestamp(seconds, 0)?
                .with_timezone(&zone)
                .format(format)
                .to_string(),
        )
    }
}

/// Supply a `shell: Shell<'_>` field to an Askama template extending auth_base.html.
#[derive(Clone, Copy)]
pub struct Shell<'a> {
    pub locale: Locale,
    pub title: &'a str,
    pub home_href: &'a str,
    pub csrf_token: Option<&'a str>,
}

impl Shell<'_> {
    pub fn text<'a>(&self, key: &'a str) -> &'a str {
        self.locale.text(key)
    }
}

#[derive(Clone, Copy)]
pub struct NavigationLink<'a> {
    pub href: &'a str,
    pub label: &'a str,
    pub current: bool,
}

/// Supply a `shell: AppShell<'_>` field to an Askama template extending base.html.
/// Pass only links enabled for this actor and installed on this router.
pub struct AppShell<'a> {
    pub page: Shell<'a>,
    pub organisation: Option<NavigationLink<'a>>,
    pub navigation: &'a [NavigationLink<'a>],
    pub breadcrumbs: &'a [NavigationLink<'a>],
    pub account: Option<NavigationLink<'a>>,
    pub sign_out: Option<&'a str>,
}

#[derive(Clone)]
pub struct CursorCodec(Key);

impl CursorCodec {
    const MAX_TOKEN_BYTES: usize = 1024;

    pub fn new(key: Key) -> Self {
        Self(key)
    }

    /// The caller supplies a resource name and deterministic bytes for all
    /// filters and sort options. The position is typically the last ordered key.
    pub fn encode<T: Serialize>(
        &self,
        scope: OrgScope,
        resource: &str,
        query: &[u8],
        position: &T,
    ) -> std::result::Result<String, ApiProblem> {
        let position = serde_json::to_string(position).map_err(|_| ApiProblem::internal())?;
        let sealed = seal_with_aad(&self.0, &position, &cursor_aad(scope, resource, query))?;
        let token = URL_SAFE_NO_PAD.encode(sealed);
        if token.len() > Self::MAX_TOKEN_BYTES {
            return Err(ApiProblem::internal());
        }
        Ok(token)
    }

    /// Invalid positions and cursors from another scope or query have the same 404.
    pub fn decode<T: DeserializeOwned>(
        &self,
        scope: OrgScope,
        resource: &str,
        query: &[u8],
        token: &str,
    ) -> std::result::Result<T, ApiProblem> {
        if token.len() > Self::MAX_TOKEN_BYTES {
            return Err(ApiProblem::not_found());
        }
        let sealed = URL_SAFE_NO_PAD.decode(token).map_err(|_| ApiProblem::not_found())?;
        let position = open_with_aad(&self.0, &sealed, &cursor_aad(scope, resource, query))
            .map_err(|_| ApiProblem::not_found())?;
        serde_json::from_str(position.expose()).map_err(|_| ApiProblem::not_found())
    }
}

fn cursor_aad(scope: OrgScope, resource: &str, query: &[u8]) -> [u8; 32] {
    fingerprint(&[
        b"status-page admin cursor v1",
        &scope.org_id.to_be_bytes(),
        resource.as_bytes(),
        query,
    ])
}

pub(crate) fn fingerprint(fields: &[&[u8]]) -> [u8; 32] {
    let mut hash = digest::Context::new(&SHA256);
    for field in fields {
        hash.update(&(field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hash.finish().as_ref().try_into().expect("SHA-256 size")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSize(u32);

impl PageSize {
    pub fn new(requested: Option<u32>) -> std::result::Result<Self, ApiProblem> {
        match requested {
            None => Ok(Self::default()),
            Some(size @ 1..=100) => Ok(Self(size)),
            Some(_) => Err(ApiProblem::bad_request("invalid_page_size")),
        }
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl Default for PageSize {
    fn default() -> Self {
        Self(50)
    }
}

pub use mutations::{
    append_audit, list_audit, prune_audit, write_once, AuditAction, AuditEntry, AuditFilter, AuditPage, AuditResource,
    IdempotencyRequest, MutationOutcome, MutationResponse,
};

mod mutations {
    use super::{fingerprint, PageSize};
    use crate::error::{Error, Result};
    use crate::http::admin::{single_header, Actor, ApiProblem};
    use crate::store::{OrgScope, Store};
    use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::Json;
    use rusqlite::{params, OptionalExtension, Transaction};
    use serde::Serialize;
    use serde_json::Value;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuditResource {
        Organisation,
        Membership,
        Invitation,
        Token,
        Monitor,
        Group,
        Tag,
        Maintenance,
        Channel,
        Page,
        Component,
        Incident,
        Collector,
    }

    impl AuditResource {
        fn code(self) -> &'static str {
            match self {
                Self::Organisation => "organisation",
                Self::Membership => "membership",
                Self::Invitation => "invitation",
                Self::Token => "token",
                Self::Monitor => "monitor",
                Self::Group => "group",
                Self::Tag => "tag",
                Self::Maintenance => "maintenance",
                Self::Channel => "channel",
                Self::Page => "page",
                Self::Component => "component",
                Self::Incident => "incident",
                Self::Collector => "collector",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuditAction {
        Created,
        Updated,
        Deleted,
        Revoked,
        Accepted,
        Paused,
        Resumed,
        Started,
        Ended,
        Tested,
    }

    impl AuditAction {
        pub(crate) fn code(self) -> &'static str {
            match self {
                Self::Created => "created",
                Self::Updated => "updated",
                Self::Deleted => "deleted",
                Self::Revoked => "revoked",
                Self::Accepted => "accepted",
                Self::Paused => "paused",
                Self::Resumed => "resumed",
                Self::Started => "started",
                Self::Ended => "ended",
                Self::Tested => "tested",
            }
        }
    }

    /// Audit rows contain only fixed codes and numeric identifiers. Write in
    /// the same transaction as the action so it is recorded only on commit.
    pub fn append_audit(
        tx: &Transaction<'_>,
        actor: &Actor,
        resource: AuditResource,
        resource_id: Option<i64>,
        action: AuditAction,
        occurred_at: i64,
    ) -> Result<()> {
        let (actor_kind, actor_id) = actor.id().parts();
        tx.execute(
            "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                actor.scope().org_id,
                actor_kind,
                actor_id,
                resource.code(),
                resource_id,
                action.code(),
                occurred_at
            ],
        )?;
        Ok(())
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct AuditFilter {
        pub resource: Option<AuditResource>,
        pub action: Option<AuditAction>,
    }

    impl AuditFilter {
        /// Stable filter bytes for the audit cursor.
        pub fn cursor_query(self) -> String {
            format!(
                "{}:{}",
                self.resource.map_or("", AuditResource::code),
                self.action.map_or("", AuditAction::code)
            )
        }
    }

    #[derive(Debug, Serialize)]
    pub struct AuditEntry {
        pub id: i64,
        pub actor_kind: String,
        pub actor_id: i64,
        pub resource: String,
        pub resource_id: Option<i64>,
        pub action: String,
        pub occurred_at: i64,
    }

    pub struct AuditPage {
        pub entries: Vec<AuditEntry>,
        pub next_position: Option<i64>,
    }

    pub async fn list_audit(
        store: &Store,
        scope: OrgScope,
        filter: AuditFilter,
        before_id: Option<i64>,
        size: PageSize,
    ) -> Result<AuditPage> {
        store
            .read(move |conn| {
                let resource = filter.resource.map(AuditResource::code);
                let action = filter.action.map(AuditAction::code);
                let mut query = conn.prepare(
                    "SELECT id, actor_kind, actor_id, resource, resource_id, action, occurred_at
                 FROM audit_event WHERE org_id = ?1 AND (?2 IS NULL OR id < ?2)
                   AND (?3 IS NULL OR resource = ?3) AND (?4 IS NULL OR action = ?4)
                 ORDER BY id DESC LIMIT ?5",
                )?;
                let rows = query.query_map(
                    params![scope.org_id, before_id, resource, action, size.get() + 1],
                    |row| {
                        Ok(AuditEntry {
                            id: row.get(0)?,
                            actor_kind: row.get(1)?,
                            actor_id: row.get(2)?,
                            resource: row.get(3)?,
                            resource_id: row.get(4)?,
                            action: row.get(5)?,
                            occurred_at: row.get(6)?,
                        })
                    },
                )?;
                let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                let next_position = if entries.len() > size.get() as usize {
                    entries.pop();
                    entries.last().map(|row| row.id)
                } else {
                    None
                };
                Ok(AuditPage { entries, next_position })
            })
            .await
    }

    pub async fn prune_audit(store: &Store, scope: OrgScope, before: i64) -> Result<usize> {
        store
            .write(move |tx| {
                Ok(tx.execute(
                    "DELETE FROM audit_event WHERE org_id = ?1 AND occurred_at < ?2",
                    params![scope.org_id, before],
                )?)
            })
            .await
    }

    pub struct IdempotencyRequest {
        scope: OrgScope,
        actor: (&'static str, i64),
        method: Method,
        path: String,
        key_hash: [u8; 32],
        fingerprint: [u8; 32],
    }

    impl IdempotencyRequest {
        /// Supply the original method, URI and exact body bytes (before decoding).
        /// Run scoped lookups and permission checks before calling write_once.
        pub fn from_request(
            actor: &Actor,
            method: &Method,
            uri: &Uri,
            headers: &HeaderMap,
            body: &[u8],
        ) -> std::result::Result<Option<Self>, ApiProblem> {
            let Some(key) = single_header(headers, "idempotency-key")? else {
                return Ok(None);
            };
            if key.is_empty() || key.len() > 128 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(ApiProblem::bad_request("invalid_idempotency_key"));
            }
            Ok(Some(Self {
                scope: actor.scope(),
                actor: actor.id().parts(),
                method: method.clone(),
                path: uri.path().to_owned(),
                // Account keys span session rotations. Distinguish a replacement
                // bearer even if SQLite reuses the deleted token's numeric ID.
                key_hash: fingerprint(&[key.as_bytes(), actor.token_digest().map_or(&[], <[u8; 32]>::as_slice)]),
                fingerprint: fingerprint(&[
                    uri.query().unwrap_or_default().as_bytes(),
                    headers.get(header::CONTENT_TYPE).map_or(&[], HeaderValue::as_bytes),
                    body,
                ]),
            }))
        }
    }

    /// Only successful, safe JSON is replayable. Use OneTime for any response
    /// with a credential, cookie or one-time code, including HTML.
    pub enum MutationResponse {
        Json { status: StatusCode, body: Option<Value> },
        OneTime(Response),
    }

    impl MutationResponse {
        pub fn json(status: StatusCode, body: Value) -> Self {
            Self::Json {
                status,
                body: Some(body),
            }
        }

        pub fn no_content() -> Self {
            Self::Json {
                status: StatusCode::NO_CONTENT,
                body: None,
            }
        }

        fn status(&self) -> StatusCode {
            match self {
                Self::Json { status, .. } => *status,
                Self::OneTime(response) => response.status(),
            }
        }

        fn into_response(self) -> Response {
            let mut response = match self {
                Self::OneTime(response) => response,
                Self::Json { status, body: None } => status.into_response(),
                Self::Json {
                    status,
                    body: Some(body),
                } => (status, Json(body)).into_response(),
            };
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
    }

    pub struct MutationOutcome {
        pub response: Response,
        /// Run post-commit hooks only for the request that performed the write.
        pub committed: bool,
    }

    /// Execute the command, audit row and idempotency record in one immediate
    /// writer transaction. The command must keep external side effects out of the transaction.
    pub async fn write_once(
        store: &Store,
        request: Option<IdempotencyRequest>,
        now: i64,
        mutate: impl FnOnce(&mut Transaction<'_>) -> std::result::Result<MutationResponse, ApiProblem> + Send + 'static,
    ) -> std::result::Result<MutationOutcome, ApiProblem> {
        let (reply, committed) = store
            .write_with(move |tx| {
                if let Some(request) = &request {
                    if let Some(previous) = find_reply(tx, request)? {
                        return Ok((previous, false));
                    }
                }
                let reply = mutate(tx)?;
                if !(reply.status().is_success() || reply.status().is_redirection()) {
                    return Err(ApiProblem::internal());
                }
                if let Some(request) = &request {
                    save_reply(tx, request, &reply, now)?;
                }
                Ok((reply, true))
            })
            .await?;
        Ok(MutationOutcome {
            response: reply.into_response(),
            committed,
        })
    }

    fn find_reply(
        tx: &Transaction<'_>,
        request: &IdempotencyRequest,
    ) -> std::result::Result<Option<MutationResponse>, ApiProblem> {
        let record = tx
            .query_row(
                "SELECT fingerprint, status, response_json, one_time FROM idempotency_record
             WHERE org_id = ?1 AND actor_kind = ?2 AND actor_id = ?3 AND method = ?4 AND path = ?5 AND key_hash = ?6",
                params![
                    request.scope.org_id,
                    request.actor.0,
                    request.actor.1,
                    request.method.as_str(),
                    request.path,
                    request.key_hash,
                ],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, u16>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(Error::from)?;
        let Some((fingerprint, status, body, one_time)) = record else {
            return Ok(None);
        };
        if fingerprint != request.fingerprint {
            return Err(ApiProblem::conflict("idempotency_conflict"));
        }
        if one_time {
            return Err(ApiProblem::conflict("already_issued"));
        }
        let status = StatusCode::from_u16(status).map_err(|_| ApiProblem::internal())?;
        let body = body
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|_| ApiProblem::internal())?;
        Ok(Some(MutationResponse::Json { status, body }))
    }

    fn save_reply(
        tx: &Transaction<'_>,
        request: &IdempotencyRequest,
        reply: &MutationResponse,
        now: i64,
    ) -> Result<()> {
        let (body, one_time) = match reply {
            MutationResponse::Json { body, .. } => (body.as_ref().map(Value::to_string), false),
            MutationResponse::OneTime(_) => (None, true),
        };
        if body.as_ref().is_some_and(|body| body.len() > 256 * 1024) {
            return Err(Error::Code("idempotent response exceeds the storage limit"));
        }
        // When the command deletes its organisation, access checks prevent any replay.
        tx.execute(
            "INSERT INTO idempotency_record
                (org_id, actor_kind, actor_id, method, path, key_hash, fingerprint, status, response_json, one_time, created_at)
             SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 FROM organization WHERE id = ?1",
            params![
                request.scope.org_id, request.actor.0, request.actor.1, request.method.as_str(), request.path,
                request.key_hash, request.fingerprint, reply.status().as_u16(), body, one_time, now,
            ],
        )?;
        Ok(())
    }
}
