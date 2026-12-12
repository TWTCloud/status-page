//! Runtime seams used by the administration features. Adapters may be backed by
//! the production services or by fixtures. All times are UTC Unix seconds.

use super::Locale;
use crate::crypto::Secret;
use crate::error::Result;
use crate::monitor::Monitor;
use crate::store::OrgScope;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;

pub use crate::collector_contract::CollectorAdministration;

pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Clone)]
pub struct SessionIdentity {
    pub account_id: i64,
    pub locale: Locale,
    pub time_zone: String,
    pub platform_admin: bool,
    pub verified_email: Option<Secret>,
    /// Set only after password and second factor verification in this session.
    pub reauthenticated_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Owner,
    Admin,
    Editor,
    Viewer,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Editor => "editor",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    Read,
    Write,
    Admin,
    Pages,
    Agent,
    Push,
}

impl TokenScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
            Self::Pages => "pages",
            Self::Agent => "agent",
            Self::Push => "push",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Organisation {
    pub scope: OrgScope,
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Membership {
    pub organisation: Organisation,
    pub role: Role,
}

#[derive(Debug, Clone)]
pub struct TokenIdentity {
    pub id: i64,
    pub organisation: Organisation,
    pub scope: TokenScope,
    /// The issuer's current role. Imported push tokens can have no issuer.
    pub issuer_role: Option<Role>,
}

/// Account-owned authentication. Accepts only digests of the current cookies.
/// Resolve expiry, revocation and disabled accounts on every lookup.
pub trait IdentityLookup: Send + Sync {
    fn session(&self, digest: [u8; 32], now: i64) -> AdapterFuture<'_, Option<SessionIdentity>>;
    fn pre_session(&self, digest: [u8; 32], now: i64) -> AdapterFuture<'_, bool>;
}

/// Organisation-owned authentication. Resolve live membership and suspension,
/// and check token expiry, revocation and the live issuer before returning.
pub trait AccessLookup: Send + Sync {
    fn membership(&self, account_id: i64, slug: &str, now: i64) -> AdapterFuture<'_, Option<Membership>>;
    fn bearer(&self, digest: [u8; 32], now: i64) -> AdapterFuture<'_, Option<TokenIdentity>>;
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct TestProbe {
    pub up: bool,
    pub code: &'static str,
    pub ping_ms: Option<u32>,
}

pub trait MonitorRuntime: Send + Sync {
    /// Read committed configuration and converge the affected monitor tasks.
    fn reconcile(&self, scope: OrgScope, monitor_ids: Vec<i64>) -> AdapterFuture<'_, ()>;

    /// Run one bounded test and return an allow-listed outcome code. Never
    /// return target details or persist a heartbeat or an outbox event.
    fn test_now(&self, scope: OrgScope, monitor: Monitor) -> AdapterFuture<'_, TestProbe>;
}

pub trait MaintenanceLookup: Send + Sync {
    /// Include applicable targets on all ancestor groups.
    fn in_maintenance(&self, scope: OrgScope, monitor_id: i64, at: i64) -> AdapterFuture<'_, bool>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailKind {
    VerifyEmail,
    ResetPassword,
    EmailSignIn,
    Invitation,
    CollectorNotice,
}

impl MailKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifyEmail => "verify_email",
            Self::ResetPassword => "reset_password",
            Self::EmailSignIn => "email_sign_in",
            Self::Invitation => "invitation",
            Self::CollectorNotice => "collector_notice",
        }
    }
}

pub struct AccountMail<'a> {
    pub scope: Option<OrgScope>,
    pub account_id: Option<i64>,
    pub kind: MailKind,
    pub recipient: &'a Secret,
    pub code: &'a Secret,
    pub locale: Locale,
    pub created_at: i64,
    pub expires_at: i64,
}

pub trait MailQueue: Send + Sync {
    /// Seal the content and enqueue it in the challenge or invitation transaction.
    fn enqueue(&self, tx: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64>;
}

pub trait ChannelDelivery: Send + Sync {
    /// Resolve the enabled channel in scope and enqueue in the existing outbox.
    fn enqueue_test(&self, tx: &Transaction<'_>, scope: OrgScope, channel_id: i64, now: i64) -> Result<i64>;
}
