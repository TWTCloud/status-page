//! Runtime seams used by the administration features. Adapters may be backed by
//! the production services or by fixtures. All times are UTC Unix seconds.

use super::Locale;
use crate::crypto::Secret;
use crate::error::Result;
use crate::http::admin::Permissions;
use crate::monitor::Monitor;
use crate::store::OrgScope;
use rusqlite::{ToSql, Transaction};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Admin,
    Editor,
    Viewer,
    Custom { id: i64, permissions: Permissions },
}

impl Role {
    pub const BUILT_INS: [Self; 4] = [Self::Owner, Self::Admin, Self::Editor, Self::Viewer];

    pub const fn key(self) -> RoleKey {
        match self {
            Self::Owner => RoleKey::Owner,
            Self::Admin => RoleKey::Admin,
            Self::Editor => RoleKey::Editor,
            Self::Viewer => RoleKey::Viewer,
            Self::Custom { id, .. } => RoleKey::Custom(id),
        }
    }
}

impl Serialize for Role {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.key().serialize(serializer)
    }
}

/// Stable API and storage identifier. A custom key must be resolved in the
/// active organisation before it is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleKey {
    Owner,
    Admin,
    Editor,
    Viewer,
    Custom(i64),
}

impl RoleKey {
    pub const fn builtin(self) -> Option<Role> {
        match self {
            Self::Owner => Some(Role::Owner),
            Self::Admin => Some(Role::Admin),
            Self::Editor => Some(Role::Editor),
            Self::Viewer => Some(Role::Viewer),
            Self::Custom(_) => None,
        }
    }

    pub const fn as_builtin_str(self) -> Option<&'static str> {
        match self {
            Self::Owner => Some("owner"),
            Self::Admin => Some("admin"),
            Self::Editor => Some("editor"),
            Self::Viewer => Some("viewer"),
            Self::Custom(_) => None,
        }
    }
}

impl FromStr for RoleKey {
    type Err = &'static str;

    fn from_str(key: &str) -> std::result::Result<Self, Self::Err> {
        let role = match key {
            "owner" => Self::Owner,
            "admin" => Self::Admin,
            "editor" => Self::Editor,
            "viewer" => Self::Viewer,
            _ => {
                let id = key
                    .strip_prefix("role-")
                    .filter(|id| {
                        id.starts_with(|c: char| ('1'..='9').contains(&c)) && id.bytes().all(|b| b.is_ascii_digit())
                    })
                    .and_then(|id| id.parse().ok())
                    .ok_or("invalid role key")?;
                Self::Custom(id)
            }
        };
        Ok(role)
    }
}

impl fmt::Display for RoleKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Custom(id) => write!(formatter, "role-{id}"),
            key => formatter.write_str(key.as_builtin_str().expect("predefined role key")),
        }
    }
}

impl Serialize for RoleKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for RoleKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl ToSql for RoleKey {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::Owned(self.to_string().into()))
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
