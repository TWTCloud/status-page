//! Account-owned authentication and account settings. Initialise with the same
//! store and key as the administration router and provide socket connect info.

mod challenges;
mod factors;
mod password;
mod providers;
mod rate;
mod repository;
mod signup;
mod web;

pub(crate) use password::MIN_CHARS as PASSWORD_MIN_CHARS;
pub(crate) use rate::{
    admit_sms_code, admit_sms_request, admit_subscription, admit_subscription_share, purge as purge_limits, Admission,
};
pub use providers::Providers;
pub(crate) use signup::SignUp;
pub(super) use web::remember_browser_locale;
pub use web::{openapi, routes};

use super::contract::{AdapterFuture, IdentityLookup, SessionIdentity};
use super::{Locale, Zone};
use crate::crypto::{Key, Secret};
use crate::error::{invalid, Context, Error, Result};
use crate::http::admin::credential_digest;
use crate::store::{OrgScope, Store};
use aws_lc_rs::constant_time::verify_slices_are_equal;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ipnet::IpNet;
use rate::LoginFailures;
use repository::{Account, AccountBy, NewChallenge};
use rusqlite::Transaction;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroizing;

const IDLE_LIFETIME: i64 = 12 * 60 * 60;
const ABSOLUTE_LIFETIME: i64 = 7 * 24 * 60 * 60;
const PRE_SESSION_LIFETIME: i64 = 30 * 60;
const CODE_LIFETIME: i64 = 15 * 60;
const MFA: &str = "mfa";

type Digest = [u8; 32];

/// Use this adapter for both AdminState::identity and the router's Extension.
/// The proxy list is evaluated against axum's ConnectInfo<SocketAddr>.
pub struct Identity {
    store: Store,
    key: Key,
    trusted_proxies: Vec<IpNet>,
    invitations: Option<Arc<dyn InvitationAcceptance>>,
    providers: Providers,
}

/// One acceptance, with the verified address and a digest of the submitted
/// invitation code. The adapter verifies its binding, expiry and current
/// usability and records membership and acceptance in the supplied transaction.
pub struct InvitationClaim<'a> {
    pub account_id: i64,
    pub verified_email: &'a Secret,
    pub code_digest: [u8; 32],
    pub now: i64,
}

pub trait InvitationAcceptance: Send + Sync {
    /// Return false for an invalid or unavailable invitation. The transaction
    /// rolls back on rejection, including any newly created account.
    fn accept(&self, tx: &Transaction<'_>, claim: InvitationClaim<'_>) -> Result<bool>;
}

/// A validated first account whose password has already been hashed off the request executor.
#[derive(Clone)]
pub(crate) struct PreparedAdmin {
    email: String,
    hash: Secret,
    locale: Locale,
    zone: Zone,
}

impl PreparedAdmin {
    pub(crate) async fn new(email: &str, password: Secret, locale: Locale, zone: Zone) -> Result<Self> {
        let email = valid_email(email).ok_or_else(|| invalid("email"))?;
        let hash = password::hash(password).await?;
        Ok(Self { email, hash, locale, zone })
    }

    pub(crate) fn with_profile(&self, email: &str, locale: Locale, zone: Zone) -> Result<Self> {
        let email = valid_email(email).ok_or_else(|| invalid("email"))?;
        Ok(Self {
            email,
            hash: self.hash.clone(),
            locale,
            zone,
        })
    }

    pub(crate) fn create_in(self, tx: &Transaction<'_>, now: i64) -> Result<(i64, OrgScope)> {
        repository::bootstrap_in(tx, &self.email, &self.hash, self.locale, self.zone, now)
    }
}

/// Operator recovery of an active platform administrator with a local password.
/// The caller must have local access to the self-hosted instance's database.
pub async fn reset_admin_password_from_file(store: &Store, email: &str, path: &Path, now: i64) -> Result<()> {
    let email = valid_email(email).ok_or_else(|| invalid("email"))?;
    let password = password::from_file(path).await?;
    let hash = password::hash(password).await?;
    store.write(move |tx| {
        let account = repository::account(tx, AccountBy::Email(&email))?
            .filter(|account| account.platform_admin && password::usable(&account.password))
            .ok_or(Error::Code("active local platform administrator not found"))?;
        repository::update_password(tx, account.id, &hash, now)?;
        LoginFailures::for_email(&email).clear(tx)
    }).await
}

impl Identity {
    pub fn new(store: Store, key: Key, trusted_proxies: Vec<IpNet>) -> Self {
        Self { store, key, trusted_proxies, invitations: None, providers: Providers::default() }
    }

    pub fn with_invitations(mut self, invitations: Arc<dyn InvitationAcceptance>) -> Self {
        self.invitations = Some(invitations);
        self
    }

    /// The caller obtains the password through a hidden prompt or a private
    /// input file. Bootstrap is restricted to the first self-hosted account.
    pub async fn bootstrap_admin(&self, email: &str, password: Secret, now: i64) -> Result<i64> {
        let admin = PreparedAdmin::new(email, password, Locale::En, Zone::UTC).await?;
        self.store.write(move |tx| admin.create_in(tx, now).map(|(id, _)| id)).await
    }

    /// Read a password from a private file, removing a final line ending.
    pub async fn bootstrap_admin_from_file(&self, email: &str, path: &Path, now: i64) -> Result<i64> {
        let password = password::from_file(path).await?;
        self.bootstrap_admin(email, password, now).await
    }

    async fn create_pre_session(&self, ip: IpAddr, now: i64) -> Result<Decision<Secret>> {
        let token = random_secret::<32>()?;
        let digest = secret_digest(&token);
        let decision = self.store.write(move |tx| {
            if let Some(wait) = rate::admit_pre_session(tx, ip, now)? {
                return Ok(Err(Denied::Delayed(wait)));
            }
            rate::purge(tx, now)?;
            repository::create_pre_session(tx, digest, now, now + PRE_SESSION_LIFETIME)?;
            Ok(Ok(()))
        }).await?;
        Ok(decision.map(|()| token))
    }

    async fn admit(&self, client: IpAddr, now: i64) -> Result<Option<Denied>> {
        let wait = self.store.write(move |tx| rate::admit_address(tx, client, now)).await?;
        Ok(wait.map(Denied::Delayed))
    }

    async fn admit_round_trip(&self, client: IpAddr, now: i64) -> Result<Option<Denied>> {
        let wait = self.store.write(move |tx| rate::admit_round_trip(tx, client, now)).await?;
        Ok(wait.map(Denied::Delayed))
    }

    async fn password_sign_in(
        &self,
        browser: PreAuthentication,
        email: String,
        password: Secret,
        now: i64,
    ) -> Result<Decision<SignIn>> {
        let email = normalize_email(&email);
        let failures = LoginFailures::for_email(&email);
        let lookup = email.clone();
        let (stored, blocked) = self.store.read(move |db| {
            let blocked = failures.blocked(db, now)?;
            let account = if blocked.is_none() {
                repository::account(db, AccountBy::Email(&lookup))?
            } else {
                None
            };
            Ok((account, blocked))
        }).await?;
        if let Some(denied) = blocked {
            return Ok(Err(denied));
        }
        let accepted = password::verify(password, stored.as_ref().map(|account| account.password.clone())).await?;
        let local = self.providers.local_enabled();
        self.store.write(move |tx| {
            let Some(pre_id) = repository::pre_session(tx, browser.digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            if let Some(denied) = failures.blocked(tx, now)? {
                return Ok(Err(denied));
            }
            let account = repository::account(tx, AccountBy::Email(&email))?.filter(|account| {
                accepted && stored.as_ref().is_some_and(|prior| same_password(account, prior)) && local_allowed(local, account)
            });
            match account {
                Some(account) => complete_primary(tx, browser, pre_id, account, now).map(Ok),
                None => record_failure(tx, &failures, now),
            }
        }).await
    }

    async fn logout(&self, digest: Digest, pre: Option<Digest>, now: i64) -> Result<()> {
        self.store.write(move |tx| {
            repository::revoke_session(tx, digest, now)?;
            if let Some(pre) = pre {
                if let Some(id) = repository::pre_session(tx, pre, now)? {
                    repository::delete_pre_session(tx, id)?;
                }
            }
            Ok(())
        }).await
    }

    async fn account(&self, digest: Digest, now: i64) -> Result<Option<Account>> {
        self.store.read(move |db| Ok(repository::active_session(db, digest, now)?.map(|session| session.account))).await
    }

    async fn preferences(&self, digest: Digest, locale: Locale, time_zone: String, now: i64) -> Result<Decision<()>> {
        let zone = time_zone.parse::<crate::http::admin::Zone>().map_err(|_| invalid("time_zone"))?;
        self.store.write(move |tx| {
            let Some(session) = repository::active_session(tx, digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            repository::set_preferences(tx, session.account.id, locale, zone.name())?;
            Ok(Ok(()))
        }).await
    }
}

pub(crate) fn session_in(
    conn: &rusqlite::Connection,
    digest: Digest,
    now: i64,
) -> Result<Option<SessionIdentity>> {
    Ok(repository::active_session(conn, digest, now)?.map(repository::ActiveSession::identity))
}

pub(super) fn revoke_account_sessions(tx: &Transaction<'_>, account_id: i64, now: i64) -> Result<()> {
    repository::revoke_other_sessions(tx, account_id, None, now)?;
    tx.execute("DELETE FROM account_challenge WHERE account_id = ?1", [account_id])?;
    Ok(())
}

impl IdentityLookup for Identity {
    fn session(&self, digest: Digest, now: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            self.store.write(move |tx| {
                let Some(session) = repository::active_session(tx, digest, now)? else {
                    return Ok(None);
                };
                repository::touch(tx, session.id, now)?;
                Ok(Some(session.identity()))
            }).await
        })
    }

    fn pre_session(&self, digest: Digest, now: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async move {
            self.store.read(move |db| Ok(repository::pre_session(db, digest, now)?.is_some())).await
        })
    }

    fn local_sign_in(&self) -> bool {
        self.providers.local_enabled()
    }
}

#[derive(Clone, Copy)]
enum Denied {
    Invalid,
    Delayed(i64),
}

type Decision<T> = std::result::Result<T, Denied>;

#[derive(Clone, Copy)]
struct PreAuthentication {
    digest: Digest,
    previous: Option<Digest>,
}

struct SessionGrant {
    token: Secret,
    max_age: i64,
}

impl SessionGrant {
    fn new(authenticated_at: i64, now: i64) -> Result<Self> {
        Ok(Self {
            token: random_secret::<32>()?,
            max_age: ABSOLUTE_LIFETIME - now.saturating_sub(authenticated_at),
        })
    }
}

enum SignIn {
    SecondFactor(Secret),
    Authenticated(SessionGrant),
}

fn complete_primary(
    tx: &Transaction<'_>,
    browser: PreAuthentication,
    pre_id: i64,
    account: Account,
    now: i64,
) -> Result<SignIn> {
    if let Some(session) = browser.previous {
        repository::revoke_session(tx, session, now)?;
    }
    if account.seed.is_none() {
        return complete_sign_in(tx, pre_id, &account, now).map(SignIn::Authenticated);
    }
    repository::delete_pre_session(tx, pre_id)?;
    let token = random_secret::<32>()?;
    let digest = secret_digest(&token);
    let expires = now + CODE_LIFETIME;
    let pending = repository::create_pre_session(tx, digest, now, expires)?;
    repository::insert_challenge(tx, NewChallenge {
        account_id: account.id,
        pre_session_id: Some(pending),
        kind: MFA,
        digest,
        sealed: None,
        now,
        expires,
    })?;
    Ok(SignIn::SecondFactor(token))
}

fn complete_sign_in(tx: &Transaction<'_>, pre_id: i64, account: &Account, now: i64) -> Result<SessionGrant> {
    let grant = SessionGrant::new(now, now)?;
    repository::new_session(tx, account.id, secret_digest(&grant.token), now)?;
    repository::delete_pre_session(tx, pre_id)?;
    LoginFailures::for_email(&normalize_email(account.email.expose())).clear(tx)?;
    Ok(grant)
}

/// With `auth.local.enabled` off, passwords and emailed codes stay open to the break-glass
/// accounts only: platform administrators, such as the one `create-admin` makes.
fn local_allowed(local_enabled: bool, account: &Account) -> bool {
    local_enabled || account.platform_admin
}

/// Whether the account has a password it may use on this instance.
fn password_signs_in(local_enabled: bool, account: &Account) -> bool {
    password::usable(&account.password) && local_allowed(local_enabled, account)
}

fn record_failure<T>(tx: &Transaction<'_>, failures: &LoginFailures, now: i64) -> Result<Decision<T>> {
    failures.record(tx, now)?;
    Ok(Err(Denied::Invalid))
}

fn same_password(current: &Account, prior: &Account) -> bool {
    current.id == prior.id
        && verify_slices_are_equal(current.password.expose().as_bytes(), prior.password.expose().as_bytes()).is_ok()
}

fn random_bytes<const N: usize>() -> Result<Zeroizing<[u8; N]>> {
    let mut bytes = Zeroizing::new([0; N]);
    aws_lc_rs::rand::fill(&mut bytes[..]).or_code("cannot generate credentials")?;
    Ok(bytes)
}

fn random_secret<const N: usize>() -> Result<Secret> {
    let bytes = random_bytes::<N>()?;
    Ok(Secret::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

fn secret_digest(secret: &Secret) -> Digest {
    credential_digest(secret.expose())
}

fn normalize_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

pub(crate) fn valid_email(email: &str) -> Option<String> {
    let email = normalize_email(email);
    let (local, domain) = email.split_once('@')?;
    let atom = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_{}|~.".contains(&byte);
    (email.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.bytes().all(atom)
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }))
        .then_some(email)
}
