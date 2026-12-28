//! Shared administration state, presentation helpers and scoped repositories.

pub mod contract;
mod live;
pub mod runtime;
pub mod status_admin;

use crate::clock;
use crate::collector_contract::{CollectorAdminActor, CollectorChange, CollectorCommand, CollectorSummary};
use crate::crypto::{open_with_aad, seal_with_aad, Key};
use crate::error::{invalid, Error, Result};
use crate::http::admin::ApiProblem;
use crate::http::console;
use crate::phase3::Phase3;
use crate::store::{OrgScope, Store};
use crate::target_policy::Targets;
use aws_lc_rs::digest::{self, SHA256};
use axum::http::{header, HeaderMap};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use contract::{
    AccessLookup, AccountMail, AdapterFuture, ChannelDelivery, CollectorAdministration, IdentityLookup, MailQueue,
    MaintenanceLookup, Membership, MonitorRuntime, SessionIdentity, TestProbe, TokenIdentity,
};
use jiff::civil::{datetime, Date, DateTime};
use jiff::tz::{Offset, TimeZone, TimeZoneDatabase};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Transaction;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use status_admin::{StatusAdmin, StatusNavigation};
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use tokio::sync::watch;
use url::Url;

include!(concat!(env!("OUT_DIR"), "/admin_features.rs"));

static BUNDLED_ZONES: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);
// Factory is IANA's placeholder for an unspecified local zone.
const EXCLUDED_ZONE_NAMES: &[&str] = &["Factory"];

pub(crate) struct ZoneName(String);

impl ZoneName {
    pub fn name(&self) -> &str {
        &self.0
    }
}

pub(crate) fn time_zone_names() -> &'static [ZoneName] {
    static NAMES: LazyLock<Vec<ZoneName>> = LazyLock::new(|| {
        let mut names: Vec<_> = BUNDLED_ZONES
            .available()
            .filter(|name| !EXCLUDED_ZONE_NAMES.contains(&name.as_str()))
            .map(|name| ZoneName(name.as_str().to_owned()))
            .collect();
        names.sort_unstable_by(|a, b| a.name().cmp(b.name()));
        names
    });
    &NAMES
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Zone(&'static str);

impl std::fmt::Display for Zone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}

impl FromStr for Zone {
    type Err = ();

    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        let names = time_zone_names();
        let index = names.binary_search_by(|zone| zone.name().cmp(name)).map_err(|_| ())?;
        Ok(Self(names[index].name()))
    }
}

impl Zone {
    pub const UTC: Self = Self("UTC");

    pub const fn name(self) -> &'static str {
        self.0
    }

    pub(crate) fn bundled(self) -> TimeZone {
        BUNDLED_ZONES.get(self.0).unwrap_or(TimeZone::UTC)
    }

    pub(crate) fn local_at(self, seconds: i64) -> Option<(DateTime, Offset)> {
        if !valid_timestamp(seconds) {
            return None;
        }
        // Jiff reserves room in Timestamp for every possible UTC offset.
        // Bundled zones have no transition in the remaining hours of 9999.
        let sample = Timestamp::from_second(seconds.min(Timestamp::MAX.as_second())).ok()?;
        let offset = self.bundled().to_offset(sample);
        Some((utc_datetime(seconds + i64::from(offset.seconds()))?, offset))
    }
}

pub(crate) const LAST_CIVIL_SECOND: i64 = 253_402_300_799;

pub(crate) fn valid_timestamp(seconds: i64) -> bool {
    (-62_135_596_800..=LAST_CIVIL_SECOND).contains(&seconds)
}

pub(crate) fn utc_datetime(seconds: i64) -> Option<DateTime> {
    datetime(1970, 1, 1, 0, 0, 0, 0)
        .checked_add(SignedDuration::from_secs(seconds))
        .ok()
}

pub(crate) fn civil_seconds(local: DateTime) -> i64 {
    local.duration_since(datetime(1970, 1, 1, 0, 0, 0, 0)).as_secs()
}

pub(crate) fn time_iso(seconds: i64) -> Option<String> {
    utc_datetime(seconds)
        .filter(|utc| utc.year() > 0)
        .map(|utc| format!("{utc}+00:00"))
}

pub(crate) fn minute_offset(offset: Offset) -> String {
    // The existing labels round historical offsets containing seconds.
    let seconds = offset.seconds();
    let minutes = ((seconds.unsigned_abs() + 30) / 60).min(24 * 60 - 1);
    let sign = if seconds < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

pub(crate) fn civil_pair(value: &str) -> Option<i8> {
    let value = value.trim_start();
    if value.len() > 2 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

pub(crate) fn parse_civil_date(value: &str) -> Option<Date> {
    let (year_month, day) = value.rsplit_once('-')?;
    let (year, month) = year_month.rsplit_once('-')?;
    let year = year.trim_start();
    if !year.starts_with(['-', '+']) && year.len() > 4 {
        return None;
    }
    let year = year.parse().ok().filter(|year| (1..=9999).contains(year))?;
    Date::new(year, civil_pair(month)?, civil_pair(day)?).ok()
}

pub(crate) fn expiry_midnight(value: &str) -> Result<Option<i64>> {
    if value.is_empty() {
        return Ok(None);
    }
    let end = parse_civil_date(value)
        .ok_or_else(|| invalid("expires_at"))?
        .at(23, 59, 59, 0);
    // The usual exclusive midnight falls outside the range on its final day.
    Ok(Some((civil_seconds(end) + 1).min(LAST_CIVIL_SECOND)))
}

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
    pub(crate) targets: Targets,
    updates: Option<crate::updates::UpdateService>,
    smtp_configured: bool,
    oidc_configured: bool,
    platform_settings_available: bool,
    public_url_configured: bool,
    status_admin: Option<StatusAdmin>,
    security: Option<(Key, Url)>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    token_limits: Arc<Mutex<TokenLimits>>,
    live_updates: live::LiveUpdates,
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
            targets: Targets::default(),
            updates: None,
            smtp_configured: false,
            oidc_configured: false,
            platform_settings_available: false,
            public_url_configured: false,
            status_admin: None,
            security: None,
            clock: Arc::new(clock::now),
            token_limits: Arc::default(),
            live_updates: live::LiveUpdates::default(),
            shutdown: None,
        }
    }

    pub fn with_security(mut self, key: Key, public_url: Url) -> Self {
        self.security = Some((key, public_url));
        self.public_url_configured = true;
        self
    }

    pub fn with_updates(mut self, updates: crate::updates::UpdateService) -> Self {
        self.updates = Some(updates);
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

    /// Preferred supported language of a browser without a session.
    pub fn from_accept_language(headers: &HeaderMap) -> Self {
        let mut best = (0.0, Self::En);
        for (tag, quality) in headers
            .get_all(header::ACCEPT_LANGUAGE)
            .iter()
            .filter_map(|header| header.to_str().ok())
            .flat_map(|header| header.split(','))
            .map(|language| {
                let (tag, quality) = language.trim().split_once(';').unwrap_or((language.trim(), "q=1"));
                let quality = quality
                    .trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.parse::<f32>().ok())
                    .unwrap_or_default();
                (tag.split('-').next().unwrap_or_default(), quality)
            })
        {
            if quality > best.0 && quality <= 1.0 && (tag.eq_ignore_ascii_case("fr") || tag.eq_ignore_ascii_case("en"))
            {
                best = (quality, Self::from_language_tag(tag));
            }
        }
        best.1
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

    pub fn format_datetime(self, seconds: i64, zone: Zone) -> Option<String> {
        let (local, offset) = zone.local_at(seconds)?;
        let format = match self {
            Self::En => "%b %d, %Y, %H:%M",
            Self::Fr => "%d/%m/%Y %H:%M",
        };
        Some(format!("{} {}", local.strftime(format), minute_offset(offset)))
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
    /// Common document metadata for the authentication and workspace layouts.
    pub fn page(&self) -> &Shell<'_> {
        self
    }

    pub fn text<'a>(&self, key: &'a str) -> &'a str {
        self.locale.text(key)
    }

    /// Shown in the signature under every administration screen.
    pub fn version(&self) -> &'static str {
        crate::updates::installed_version()
    }

    pub fn source_url(&self) -> &'static str {
        crate::updates::SOURCE_URL
    }

    pub fn console(&self) -> Option<&'static str> {
        console::enabled().then_some(console::HOME)
    }
}

#[derive(Clone, Copy)]
pub struct NavigationLink<'a> {
    pub href: &'a str,
    pub label: &'a str,
    pub current: bool,
}

/// Supply a `shell: AppShell<'_>` field to an Askama template extending base.html.
/// Build navigation through the shared policy for the current actor or account.
pub struct AppShell<'a> {
    pub page: Shell<'a>,
    pub navigation: &'a StatusNavigation,
    pub breadcrumbs: &'a [NavigationLink<'a>],
    pub account: Option<NavigationLink<'a>>,
    pub sign_out: Option<&'a str>,
}

impl AppShell<'_> {
    pub fn page(&self) -> &Shell<'_> {
        &self.page
    }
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
    append_audit, append_identity_audit, list_audit, prune_audit, write_once, AuditAction, AuditDetail, AuditEntry,
    AuditFilter, AuditPage, AuditResource, IdempotencyRequest, MutationOutcome, MutationResponse,
};
pub(crate) use mutations::{append_audit_detail, append_audit_for};

mod mutations {
    use super::{fingerprint, PageSize};
    use crate::error::{Error, Result};
    use crate::http::admin::contract::RoleKey;
    use crate::http::admin::{single_header, Actor, ActorId, ApiProblem, Permission};
    use crate::store::{OrgScope, Store};
    use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::Json;
    use rusqlite::{params, OptionalExtension, Transaction};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuditResource {
        Organisation,
        Role,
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
        Identity,
        UserGroup,
    }

    impl AuditResource {
        fn code(self) -> &'static str {
            match self {
                Self::Organisation => "organisation",
                Self::Role => "role",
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
                Self::Identity => "identity",
                Self::UserGroup => "user_group",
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
        Linked,
        Unlinked,
        SignedIn,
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
                Self::Linked => "linked",
                Self::Unlinked => "unlinked",
                Self::SignedIn => "signed_in",
            }
        }
    }

    /// Write in the same transaction as the action so it is recorded only on commit.
    pub fn append_audit(
        tx: &Transaction<'_>,
        actor: &Actor,
        resource: AuditResource,
        resource_id: Option<i64>,
        action: AuditAction,
        occurred_at: i64,
    ) -> Result<()> {
        append_audit_for(
            tx,
            actor.scope(),
            actor.id(),
            resource,
            resource_id,
            action,
            occurred_at,
        )
    }

    pub(crate) fn append_audit_for(
        tx: &Transaction<'_>,
        scope: OrgScope,
        actor: ActorId,
        resource: AuditResource,
        resource_id: Option<i64>,
        action: AuditAction,
        occurred_at: i64,
    ) -> Result<()> {
        insert_audit(tx, scope, actor, (resource, resource_id), action, occurred_at, None)
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum AuditDetail {
        RoleChanged {
            name: String,
            before: Vec<Permission>,
            after: Vec<Permission>,
        },
        RoleAssigned {
            before: Option<RoleKey>,
            after: Option<RoleKey>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            before_name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_name: Option<String>,
        },
        /// A role gained or lost through a user group.
        GroupAccess {
            name: String,
            before: Option<RoleKey>,
            after: Option<RoleKey>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            before_name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            after_name: Option<String>,
        },
    }

    pub(crate) fn append_audit_detail(
        tx: &Transaction<'_>,
        scope: OrgScope,
        actor: ActorId,
        target: (AuditResource, Option<i64>),
        action: AuditAction,
        occurred_at: i64,
        detail: AuditDetail,
    ) -> Result<()> {
        let detail = serde_json::to_string(&detail).map_err(|_| Error::Code("cannot encode audit detail"))?;
        insert_audit(tx, scope, actor, target, action, occurred_at, Some(&detail))
    }

    fn insert_audit(
        tx: &Transaction<'_>,
        scope: OrgScope,
        actor: ActorId,
        (resource, resource_id): (AuditResource, Option<i64>),
        action: AuditAction,
        occurred_at: i64,
        detail: Option<&str>,
    ) -> Result<()> {
        let (actor_kind, actor_id) = actor.parts();
        tx.execute(
            "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                scope.org_id,
                actor_kind,
                actor_id,
                resource.code(),
                resource_id,
                action.code(),
                occurred_at,
                detail
            ],
        )?;
        Ok(())
    }

    /// Records an identity event in the audit of every organisation the account belongs to: a
    /// sign-in or a link concerns them all, and none of them alone.
    pub fn append_identity_audit(
        tx: &Transaction<'_>,
        account_id: i64,
        identity_id: i64,
        action: AuditAction,
        provider: &str,
        occurred_at: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at, provider)
             SELECT DISTINCT org_id, 'account', ?1, ?2, ?3, ?4, ?5, ?6 FROM account_access WHERE account_id = ?1",
            params![
                account_id,
                AuditResource::Identity.code(),
                identity_id,
                action.code(),
                occurred_at,
                provider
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
        /// The identity provider of an identity event.
        #[serde(skip_serializing_if = "Option::is_none")]
        pub provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub detail: Option<AuditDetail>,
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
                    "SELECT id, actor_kind, actor_id, resource, resource_id, action, occurred_at, provider, detail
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
                            provider: row.get(7)?,
                            detail: row
                                .get::<_, Option<String>>(8)?
                                .map(|detail| {
                                    serde_json::from_str(&detail).map_err(|error| {
                                        rusqlite::Error::FromSqlConversionFailure(
                                            8,
                                            rusqlite::types::Type::Text,
                                            Box::new(error),
                                        )
                                    })
                                })
                                .transpose()?,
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
