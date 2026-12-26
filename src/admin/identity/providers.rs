//! Sign-in through an identity provider (OpenID Connect, GitHub) or a trusted proxy, with
//! one-auth. The library verifies identities; links to accounts, sessions and the audit stay here.

use super::repository::{self, Linking};
use super::{password_signs_in, Decision, Denied, Digest, Identity, InvitationClaim, SessionGrant};
use crate::crypto::Secret;
use crate::error::{Error, Result};
use crate::http::admin::{append_identity_audit, AuditAction, Locale};
use one_auth::oidc::{BeginOptions, Login, Oidc, PendingLogin};
use one_auth::proxy::{Proxy, PROXY_ISSUER};
use one_auth::settings::ProviderKind;
use one_auth::{AuthSettings, HttpRequest, HttpResponse};
use reqwest::redirect::Policy;
use rusqlite::Transaction;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// one-auth refuses a pending login after 10 minutes: the entry and its cookie live as long.
pub(super) const PENDING_LIFETIME: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 1024;
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PROVIDER_RESPONSE: usize = 1 << 20;
/// The name links and audit events give to identities asserted by a trusted proxy.
pub(super) const PROXY: &str = "proxy";
const CLOUDFLARE_ACCESS: &str = "cloudflare-access";

/// The identity providers and the trusted proxy configured for the instance, and whether
/// password sign-in stays open to every account.
pub struct Providers {
    oidc: Oidc,
    proxy: Proxy,
    local_enabled: bool,
    entries: Vec<Provider>,
    client: Option<reqwest::Client>,
    pending: Mutex<HashMap<Digest, Pending>>,
}

#[derive(Serialize)]
pub(super) struct Provider {
    pub name: String,
    pub label: String,
    /// GitHub cannot ask a person to authenticate again.
    pub reauthenticates: bool,
}

/// What a round trip to a provider is for, kept with the pending login.
pub(super) enum Purpose {
    SignIn { invitation: Option<Invitation> },
    Link { session: Digest },
    Reauthenticate { session: Digest, return_to: Option<String> },
}

/// A round trip as this browser started it.
pub(super) struct Started {
    pub purpose: Purpose,
    /// Started from the console, which the callback then goes back to.
    pub console: bool,
}

/// An invitation carried through the round trip: the invited address and the code's digest.
pub(super) struct Invitation {
    pub email: String,
    pub code: Digest,
}

struct Pending {
    login: PendingLogin,
    started: Started,
    created: Instant,
}

/// Why a round trip failed, as the person is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RoundTrip {
    /// The provider is not configured.
    Unknown,
    /// No pending login for this browser: expired, used, or started elsewhere.
    Expired,
    Unreachable,
    Denied,
    Invalid,
    /// The provider did not prove a recent authentication of the person signed in.
    NotReauthenticated,
}

impl Default for Providers {
    /// Password sign-in only.
    fn default() -> Self {
        Self::build(&AuthSettings::default(), None).expect("the default authentication settings are valid")
    }
}

impl Providers {
    /// Reads the client secret files and checks every setting; no network access.
    pub fn new(settings: &AuthSettings) -> Result<Self> {
        if let Some(provider) = settings.oidc.providers.iter().find(|provider| is_proxy(&provider.name)) {
            // Links and audit events give this name to proxy identities.
            tracing::error!(event = "auth_settings", provider = %provider.name, error = "name kept for the proxy");
            return Err(Error::Code("invalid authentication settings"));
        }
        let needs_http = !settings.oidc.providers.is_empty() || settings.proxy.cloudflare_access.is_some();
        let client = needs_http.then(provider_client).transpose()?;
        Self::build(settings, client).map_err(|error| {
            // one-auth names the setting at fault and never prints a secret.
            tracing::error!(event = "auth_settings", error = %error);
            Error::Code("invalid authentication settings")
        })
    }

    fn build(settings: &AuthSettings, client: Option<reqwest::Client>) -> std::result::Result<Self, one_auth::Error> {
        let oidc = Oidc::new(&settings.oidc)?;
        let proxy = Proxy::new(&settings.proxy)?;
        let entries = settings
            .oidc
            .providers
            .iter()
            .map(|provider| Provider {
                name: provider.name.clone(),
                label: provider.label.clone().unwrap_or_else(|| provider.name.clone()),
                reauthenticates: provider.kind == ProviderKind::Oidc,
            })
            .collect();
        Ok(Self {
            oidc,
            proxy,
            local_enabled: settings.local.enabled,
            entries,
            client,
            pending: Mutex::default(),
        })
    }

    /// Whether every account may sign in with a password. When it is off, only platform
    /// administrators may: the break-glass accounts that `create-admin` makes.
    pub(super) fn local_enabled(&self) -> bool {
        self.local_enabled
    }

    pub(super) fn entries(&self) -> &[Provider] {
        &self.entries
    }

    pub(crate) fn has_oidc(&self) -> bool {
        self.entries.iter().any(|provider| provider.reauthenticates)
    }

    pub(super) fn entry(&self, name: &str) -> Option<&Provider> {
        self.entries.iter().find(|provider| provider.name == name)
    }

    pub(super) fn proxy_enabled(&self) -> bool {
        self.proxy.is_enabled()
    }

    /// Starts a round trip to `provider`, whose callback is `callback`. Gives the authorization
    /// URL and the secret of the browser's pending login cookie.
    pub(super) async fn begin(
        &self,
        provider: &str,
        callback: &str,
        reauthenticate: Option<String>,
        started: Started,
    ) -> std::result::Result<(String, Secret), RoundTrip> {
        let (Some(client), Some(_)) = (&self.client, self.entry(provider)) else {
            return Err(RoundTrip::Unknown);
        };
        let http = |request| fetch(client.clone(), request);
        let options = BeginOptions {
            reauthenticate,
            data: None,
        };
        let begin = self
            .oidc
            .begin(&http, provider, callback, options)
            .await
            .map_err(|error| refused(provider, "begin", &error))?;
        let token = super::random_secret::<32>().map_err(|_| RoundTrip::Unreachable)?;
        self.keep(
            super::secret_digest(&token),
            Pending {
                login: begin.pending,
                started,
                created: Instant::now(),
            },
        );
        Ok((begin.authorization_url, token))
    }

    /// Finishes the round trip this browser started. The pending login is found through the
    /// browser's cookie, never through `state`, and used once whatever the outcome. A failure
    /// still gives what was started when there was a pending login, to answer where it came from.
    pub(super) async fn finish(
        &self,
        provider: &str,
        cookie: Option<&Secret>,
        query: &str,
    ) -> std::result::Result<(Login, Started), (RoundTrip, Option<Started>)> {
        let Some(client) = &self.client else {
            return Err((RoundTrip::Unknown, None));
        };
        let Some(pending) = cookie.and_then(|cookie| self.take(&super::secret_digest(cookie))) else {
            tracing::warn!(event = "external_sign_in", provider, step = "finish", error = "no pending login");
            return Err((RoundTrip::Expired, None));
        };
        let http = |request| fetch(client.clone(), request);
        match self.oidc.finish(&http, provider, pending.login, query).await {
            Ok(login) => Ok((login, pending.started)),
            Err(error) => Err((refused(provider, "finish", &error), Some(pending.started))),
        }
    }

    /// The identity a trusted proxy asserts for this request. `peer` is the TCP peer address.
    pub(super) async fn proxy_identity(
        &self,
        peer: IpAddr,
        headers: &axum::http::HeaderMap,
    ) -> std::result::Result<Option<one_auth::Identity>, RoundTrip> {
        let result = match &self.client {
            Some(client) => {
                let http = |request| fetch(client.clone(), request);
                self.proxy.authenticate(&http, peer, headers).await
            }
            None => self.proxy.header_identity(peer, headers),
        };
        result.map_err(|error| refused(PROXY, "proxy", &error))
    }

    fn keep(&self, key: Digest, pending: Pending) {
        let mut entries = self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.retain(|_, entry| entry.created.elapsed() < PENDING_LIFETIME);
        if entries.len() >= MAX_PENDING {
            // Under a flood of starts, the oldest round trip gives way rather than every new one.
            let oldest = entries.iter().min_by_key(|(_, entry)| entry.created).map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(key, pending);
    }

    fn take(&self, key: &Digest) -> Option<Pending> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key)
            .filter(|entry| entry.created.elapsed() < PENDING_LIFETIME)
    }
}

/// The text that names a linked provider: its configured label, or a fixed name for the proxy.
pub(super) fn label<'a>(providers: &'a Providers, name: &'a str) -> &'a str {
    match name {
        PROXY => "Proxy",
        CLOUDFLARE_ACCESS => "Cloudflare Access",
        _ => providers.entry(name).map_or(name, |provider| provider.label.as_str()),
    }
}

/// Whether a linked provider name is one the proxy gives.
pub(super) fn is_proxy(name: &str) -> bool {
    matches!(name, PROXY | CLOUDFLARE_ACCESS)
}

/// The name a link and the audit give to an identity from the proxy.
pub(super) fn proxy_name(identity: &one_auth::Identity) -> &'static str {
    if identity.issuer == PROXY_ISSUER {
        PROXY
    } else {
        CLOUDFLARE_ACCESS
    }
}

fn refused(provider: &str, step: &'static str, error: &one_auth::Error) -> RoundTrip {
    // one-auth errors never hold a secret, a token, a code or an email address.
    tracing::warn!(event = "external_sign_in", provider, step, error = %error);
    match error {
        one_auth::Error::UnknownProvider => RoundTrip::Unknown,
        one_auth::Error::LoginExpired => RoundTrip::Expired,
        one_auth::Error::Unreachable { .. }
        | one_auth::Error::Status { .. }
        | one_auth::Error::Unreadable { .. }
        | one_auth::Error::InsecureUrl { .. } => RoundTrip::Unreachable,
        one_auth::Error::Denied { .. } => RoundTrip::Denied,
        one_auth::Error::ReauthenticationNotProven
        | one_auth::Error::ReauthenticationUnsupported
        | one_auth::Error::WrongAccount => RoundTrip::NotReauthenticated,
        _ => RoundTrip::Invalid,
    }
}

/// Requests to providers: no redirection, no proxy, 10 seconds and 1 MiB per response, and the
/// public certificate authorities.
fn provider_client() -> Result<reqwest::Client> {
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::Code("cannot configure identity provider TLS"))?
        .with_root_certificates(rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        })
        .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(Policy::none())
        .referer(false)
        .no_proxy()
        .retry(reqwest::retry::never())
        .connect_timeout(PROVIDER_TIMEOUT)
        .timeout(PROVIDER_TIMEOUT)
        .build()
        .map_err(|_| Error::Code("cannot configure the identity provider HTTP client"))
}

#[derive(Debug)]
pub(super) struct FetchError(String);

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FetchError {}

impl From<reqwest::Error> for FetchError {
    fn from(error: reqwest::Error) -> Self {
        let error = error.without_url();
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Self(message)
    }
}

/// The HTTP client one-auth calls, as a closure over the shared `reqwest` client.
async fn fetch(client: reqwest::Client, request: HttpRequest) -> std::result::Result<HttpResponse, FetchError> {
    let request = reqwest::Request::try_from(request)?;
    let mut response = client.execute(request).await?;
    let mut answer = http::Response::builder().status(response.status());
    if let Some(headers) = answer.headers_mut() {
        *headers = response.headers().clone();
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_PROVIDER_RESPONSE {
            return Err(FetchError("the response is larger than 1 MiB".into()));
        }
        body.extend_from_slice(&chunk);
    }
    answer
        .body(body)
        .map_err(|_| FetchError("unreadable response".into()))
}

/// Why a verified identity did not open a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// No account is linked to the identity, and no invitation names it.
    Unknown,
    /// The invitation is not valid, or the provider did not vouch for the invited address.
    Invitation,
    /// An account already uses the invited address: it must sign in and link the provider.
    ExistingAccount,
}

pub(super) enum Linked {
    Done,
    Already,
    /// The identity belongs to another account, or this account has one at the same issuer.
    Taken,
}

pub(super) enum Unlinked {
    Done,
    /// The account has no other identity, and no password it may sign in with: it could no
    /// longer sign in.
    LastWay,
}

enum Rejected {
    Refused(Refusal),
    Failed(Error),
}

impl From<Error> for Rejected {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl Identity {
    pub fn with_providers(mut self, providers: Providers) -> Self {
        self.providers = providers;
        self
    }

    /// Opens a session for the account linked to `identity`, or for the account an invitation
    /// creates for it. A person who is neither linked nor invited is refused.
    pub(super) async fn sign_in_external(
        &self,
        previous: Option<Digest>,
        provider: String,
        identity: one_auth::Identity,
        invitation: Option<Invitation>,
        locale: Locale,
        now: i64,
    ) -> Result<std::result::Result<SessionGrant, Refusal>> {
        let adapter = self.invitations.clone();
        let outcome = self
            .store
            .write_with(move |tx| {
                let linked = repository::identity_account(tx, &identity.issuer, &identity.subject)?;
                let (account_id, identity_id) = match (linked, invitation) {
                    (Some(linked), None) => (linked.account_id, linked.id),
                    (None, None) => return Err(Rejected::Refused(Refusal::Unknown)),
                    (linked, Some(invitation)) => {
                        let vouched = identity.email_verified && identity.email.as_deref() == Some(&invitation.email);
                        let adapter = adapter.as_ref().ok_or(Error::Code("invitation adapter unavailable"))?;
                        if !vouched {
                            return Err(Rejected::Refused(Refusal::Invitation));
                        }
                        let (account_id, identity_id, created) = match linked {
                            Some(linked) => (linked.account_id, linked.id, false),
                            None => {
                                // No password: the account signs in through its provider.
                                let account_id = repository::create_account(
                                    tx, &invitation.email, &Secret::new(String::new()), locale, now, false,
                                )?
                                .ok_or(Rejected::Refused(Refusal::ExistingAccount))?;
                                let Linking::Linked(identity_id) =
                                    repository::link_identity(tx, account_id, &provider, &identity, now)?
                                else {
                                    return Err(Rejected::Refused(Refusal::ExistingAccount));
                                };
                                (account_id, identity_id, true)
                            }
                        };
                        let email = Secret::new(invitation.email);
                        let claim = InvitationClaim { account_id, verified_email: &email, code_digest: invitation.code, now };
                        if !adapter.accept(tx, claim)? {
                            return Err(Rejected::Refused(Refusal::Invitation));
                        }
                        // After the membership, so that the organisation's audit records the link.
                        if created {
                            append_identity_audit(tx, account_id, identity_id, AuditAction::Linked, &provider, now)?;
                        }
                        (account_id, identity_id)
                    }
                };
                let grant = open_session(tx, account_id, previous, now)?;
                append_identity_audit(tx, account_id, identity_id, AuditAction::SignedIn, &provider, now)?;
                Ok(grant)
            })
            .await;
        match outcome {
            Ok(grant) => Ok(Ok(grant)),
            Err(Rejected::Refused(refusal)) => Ok(Err(refusal)),
            Err(Rejected::Failed(error)) => Err(error),
        }
    }

    /// Links `identity` to the account of the session, from the account page, once the web layer
    /// checked the account's credentials or a recent reauthentication.
    pub(super) async fn link_external(
        &self,
        session: Digest,
        provider: String,
        identity: one_auth::Identity,
        now: i64,
    ) -> Result<Decision<Linked>> {
        self.store
            .write(move |tx| {
                let Some(current) = repository::active_session(tx, session, now)? else {
                    return Ok(Err(Denied::Invalid));
                };
                let account_id = current.account.id;
                Ok(Ok(match repository::link_identity(tx, account_id, &provider, &identity, now)? {
                    Linking::Linked(id) => {
                        append_identity_audit(tx, account_id, id, AuditAction::Linked, &provider, now)?;
                        Linked::Done
                    }
                    Linking::Already => Linked::Already,
                    Linking::Taken => Linked::Taken,
                }))
            })
            .await
    }

    /// Records a reauthentication the provider proved for an identity of the session's account.
    pub(super) async fn reauthenticate_external(
        &self,
        session: Digest,
        identity: one_auth::Identity,
        now: i64,
    ) -> Result<Decision<SessionGrant>> {
        self.store
            .write(move |tx| {
                let Some(current) = repository::active_session(tx, session, now)? else {
                    return Ok(Err(Denied::Invalid));
                };
                let linked = repository::identity_account(tx, &identity.issuer, &identity.subject)?;
                if linked.is_none_or(|linked| linked.account_id != current.account.id) {
                    return Ok(Err(Denied::Invalid));
                }
                let grant = SessionGrant::new(current.authenticated_at, now)?;
                repository::rotate(tx, &current, super::secret_digest(&grant.token), now, Some(now))?;
                Ok(Ok(grant))
            })
            .await
    }

    /// The subject to reauthenticate at `provider` for the account of the session.
    pub(super) async fn linked_subject(&self, session: Digest, provider: String, now: i64) -> Result<Option<String>> {
        self.store
            .read(move |db| {
                let Some(current) = repository::active_session(db, session, now)? else {
                    return Ok(None);
                };
                repository::identity_subject(db, current.account.id, &provider)
            })
            .await
    }

    pub(super) async fn linked_identities(&self, account_id: i64) -> Result<Vec<repository::LinkedIdentity>> {
        self.store.read(move |db| repository::identities(db, account_id)).await
    }

    pub(super) async fn unlink_external(&self, session: Digest, identity_id: i64, now: i64) -> Result<Decision<Unlinked>> {
        let local_enabled = self.providers.local_enabled();
        self.store
            .write(move |tx| {
                let Some(current) = repository::active_session(tx, session, now)? else {
                    return Ok(Err(Denied::Invalid));
                };
                let account = &current.account;
                let others = repository::identities(tx, account.id)?
                    .iter()
                    .filter(|linked| linked.id != identity_id)
                    .count();
                if others == 0 && !password_signs_in(local_enabled, account) {
                    return Ok(Ok(Unlinked::LastWay));
                }
                if let Some(provider) = repository::unlink_identity(tx, account.id, identity_id)? {
                    append_identity_audit(tx, account.id, identity_id, AuditAction::Unlinked, &provider, now)?;
                }
                Ok(Ok(Unlinked::Done))
            })
            .await
    }
}

fn open_session(tx: &Transaction<'_>, account_id: i64, previous: Option<Digest>, now: i64) -> Result<SessionGrant> {
    if let Some(previous) = previous {
        repository::revoke_session(tx, previous, now)?;
    }
    let grant = SessionGrant::new(now, now)?;
    repository::new_session(tx, account_id, super::secret_digest(&grant.token), now)?;
    Ok(grant)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_provider_takes_a_name_kept_for_the_proxy() {
        let settings = |name: &str| -> AuthSettings {
            serde_json::from_value(serde_json::json!({"oidc": {"providers": [{
                "name": name, "issuer": "https://sso.example.com", "client_id": "status-page",
                "client_secret": "unit-test-secret",
            }]}}))
            .unwrap()
        };
        assert!(Providers::new(&settings("keycloak")).is_ok());
        for name in [PROXY, CLOUDFLARE_ACCESS] {
            assert!(Providers::new(&settings(name)).is_err(), "{name}");
        }
    }
}
