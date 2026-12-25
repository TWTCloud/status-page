//! HTTP contracts for administration. Resource handlers must do a scoped lookup
//! before checking role permissions so a foreign identifier returns the same
//! response as a missing identifier.

#[path = "../admin/mod.rs"]
mod foundation;

pub use foundation::*;

use crate::crypto::Secret;
use crate::error::Error;
use crate::store::OrgScope;
use askama::Template;
use aws_lc_rs::digest::{digest, SHA256};
use aws_lc_rs::hmac;
use axum::body::Body;
use axum::extract::{FromRequest, FromRequestParts, OriginalUri, Path, RawForm, Request};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use contract::{Confirmation, Organisation, Role, SessionIdentity, TokenIdentity, TokenScope};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

pub const SESSION_COOKIE: &str = "__Host-sp_session";
pub const PRE_SESSION_COOKIE: &str = "__Host-sp_pre_session";
pub const CSRF_HEADER: &str = "x-csrf-token";
pub const CSRF_FORM_FIELD: &str = "csrf_token";
pub const ORGANISATION_HEADER: &str = "x-organisation";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiProblem {
    status: StatusCode,
    code: &'static str,
    fields: Vec<ProblemField>,
    role_usage: Option<RoleUsage>,
}

/// What still holds a custom role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoleUsage {
    pub members: i64,
    pub invitations: i64,
    pub groups: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProblemField {
    field: &'static str,
    code: &'static str,
}

impl ApiProblem {
    pub fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            fields: Vec::new(),
            role_usage: None,
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The first submitted field that was refused.
    pub(crate) fn field(&self) -> Option<&'static str> {
        self.fields.first().map(|refused| refused.field)
    }

    pub fn bad_request(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }

    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized")
    }

    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden")
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found")
    }

    pub fn conflict(code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }

    pub(crate) fn with_role_usage(mut self, usage: RoleUsage) -> Self {
        self.role_usage = Some(usage);
        self
    }

    pub(crate) fn role_usage(&self) -> Option<RoleUsage> {
        self.role_usage
    }

    pub fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    }

    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
    }
}

impl From<Error> for ApiProblem {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::not_found(),
            Error::Validation(fields) => Self {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                code: "validation_failed",
                role_usage: None,
                fields: fields
                    .into_iter()
                    .map(|f| ProblemField {
                        field: f.field,
                        code: f.code,
                    })
                    .collect(),
            },
            Error::Code(_) => Self::internal(),
        }
    }
}

impl IntoResponse for ApiProblem {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ProblemBody {
            #[serde(rename = "type")]
            kind: &'static str,
            title: &'static str,
            status: u16,
            code: &'static str,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            errors: Vec<ProblemField>,
            #[serde(skip_serializing_if = "Option::is_none")]
            members: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            invitations: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            groups: Option<i64>,
        }

        let code = ProblemCode(self.code);
        let body = ProblemBody {
            kind: "about:blank",
            title: self.status.canonical_reason().unwrap_or("Request failed"),
            status: self.status.as_u16(),
            code: self.code,
            errors: self.fields,
            members: self.role_usage.map(|usage| usage.members),
            invitations: self.role_usage.map(|usage| usage.invitations),
            groups: self.role_usage.map(|usage| usage.groups),
        };
        let mut response = (self.status, Json(body)).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if self.status == StatusCode::UNAUTHORIZED {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response.extensions_mut().insert(code);
        response
    }
}

#[derive(Clone, Copy)]
struct ProblemCode(&'static str);

#[derive(Template)]
#[template(path = "admin/error.html")]
struct ErrorPage<'a> {
    shell: Shell<'a>,
    help: &'a str,
    action: &'a str,
}

/// Navigation and native forms accept HTML. API clients and htmx keep the problem response.
fn wants_page(request: &Request) -> bool {
    let headers = request.headers();
    !request.uri().path().starts_with("/api/")
        && !headers.contains_key("hx-request")
        && headers
            .get_all(header::ACCEPT)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.contains("text/html"))
}

fn show_problem(response: &mut Response, code: &str, locale: Locale) {
    const ORGANISATIONS: (&str, &str) = ("/app/organisations", "error.organisations");
    let (title, help, (href, action)) = match (response.status(), code) {
        (StatusCode::UNAUTHORIZED, _) => (
            "error.unauthorized",
            "error.unauthorized.help",
            ("/app/sign-in", "error.sign_in"),
        ),
        (_, "reauthentication_required") => (
            "error.reauthenticate",
            "error.reauthenticate.help",
            ("/app/account/reauthenticate", "error.reauthenticate"),
        ),
        (_, "invalid_csrf") => ("error.invalid_csrf", "error.invalid_csrf.help", ORGANISATIONS),
        (_, "branding_payload_too_large") => ("error.branding_size", "error.branding_size.help", ORGANISATIONS),
        (StatusCode::FORBIDDEN, _) => ("error.forbidden", "error.forbidden.help", ORGANISATIONS),
        (StatusCode::NOT_FOUND, _) => ("error.not_found", "error.not_found.help", ORGANISATIONS),
        (StatusCode::BAD_REQUEST, _) => ("error.invalid", "error.invalid.help", ORGANISATIONS),
        _ => ("error.failed", "error.failed.help", ORGANISATIONS),
    };
    let page = ErrorPage {
        shell: Shell {
            locale,
            title: locale.text(title),
            home_href: href,
            csrf_token: None,
        },
        help: locale.text(help),
        action: locale.text(action),
    };
    if let Ok(html) = page.render() {
        *response.body_mut() = Body::from(html);
        let headers = response.headers_mut();
        headers.remove(header::CONTENT_LENGTH);
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
}

/// JSON body extraction with a problem response for malformed input.
pub struct ApiJson<T>(pub T);

impl<T: DeserializeOwned> FromRequest<AdminState> for ApiJson<T> {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_json"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Permission {
    // Discriminants are bits in persisted custom roles. Keep them stable.
    Read = 0,
    OperateMonitors = 1,
    ManageMonitors = 2,
    ManageMaintenance = 3,
    ManagePages = 4,
    ManageIncidents = 5,
    ManageChannels = 6,
    ManageOrganisation = 7,
    ManageMembers = 8,
    GrantOwner = 9,
    ReadTokens = 10,
    IssueTokens = 11,
    RevokeTokens = 12,
    ReadAudit = 13,
    DeleteOrganisation = 14,
    ManageRoles = 15,
}

impl Permission {
    pub const DELEGABLE: [Self; 13] = [
        Self::OperateMonitors,
        Self::ManageMonitors,
        Self::ManageMaintenance,
        Self::ManagePages,
        Self::ManageIncidents,
        Self::ManageChannels,
        Self::ManageOrganisation,
        Self::ManageMembers,
        Self::ReadTokens,
        Self::IssueTokens,
        Self::RevokeTokens,
        Self::ReadAudit,
        Self::ManageRoles,
    ];

    const ALL: [Self; 16] = [
        Self::Read,
        Self::OperateMonitors,
        Self::ManageMonitors,
        Self::ManageMaintenance,
        Self::ManagePages,
        Self::ManageIncidents,
        Self::ManageChannels,
        Self::ManageOrganisation,
        Self::ManageMembers,
        Self::GrantOwner,
        Self::ReadTokens,
        Self::IssueTokens,
        Self::RevokeTokens,
        Self::ReadAudit,
        Self::DeleteOrganisation,
        Self::ManageRoles,
    ];

    const fn bit(self) -> i64 {
        1 << (self as u8)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::OperateMonitors => "operate_monitors",
            Self::ManageMonitors => "manage_monitors",
            Self::ManageMaintenance => "manage_maintenance",
            Self::ManagePages => "manage_pages",
            Self::ManageIncidents => "manage_incidents",
            Self::ManageChannels => "manage_channels",
            Self::ManageOrganisation => "manage_organisation",
            Self::ManageMembers => "manage_members",
            Self::GrantOwner => "grant_owner",
            Self::ReadTokens => "read_tokens",
            Self::IssueTokens => "issue_tokens",
            Self::RevokeTokens => "revoke_tokens",
            Self::ReadAudit => "read_audit",
            Self::DeleteOrganisation => "delete_organisation",
            Self::ManageRoles => "manage_roles",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions(i64);

impl Permissions {
    const NONE: Self = Self(0);

    pub fn from_mask(mask: i64) -> Option<Self> {
        let all = Self::from_permissions(Permission::ALL);
        Self(mask).is_subset_of(all).then_some(Self(mask))
    }

    pub const fn mask(self) -> i64 {
        self.0
    }

    pub fn from_permissions(permissions: impl IntoIterator<Item = Permission>) -> Self {
        permissions.into_iter().fold(Self::NONE, Self::including)
    }

    pub fn iter(self) -> impl Iterator<Item = Permission> {
        Permission::ALL
            .into_iter()
            .filter(move |permission| self.contains(*permission))
    }

    pub const fn contains(self, permission: Permission) -> bool {
        self.0 & permission.bit() != 0
    }

    pub const fn is_subset_of(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn delegable(self) -> Self {
        self.without(Permission::Read)
            .without(Permission::GrantOwner)
            .without(Permission::DeleteOrganisation)
    }

    const fn including(self, permission: Permission) -> Self {
        Self(self.0 | permission.bit())
    }

    const fn without(self, permission: Permission) -> Self {
        Self(self.0 & !permission.bit())
    }
}

impl Role {
    pub fn permissions(self) -> Permissions {
        use Permission::*;
        match self {
            Self::Owner => Permissions::from_permissions(Permission::ALL),
            Self::Admin => Permissions::from_permissions(Permission::DELEGABLE).including(Read),
            Self::Editor => {
                Permissions::from_permissions([Read, OperateMonitors, ManageMaintenance, ManagePages, ManageIncidents])
            }
            Self::Viewer => Permissions::from_permissions([Read]),
            Self::Custom { permissions, .. } => permissions.delegable().including(Read),
        }
    }

    pub fn allows(self, permission: Permission) -> bool {
        self.permissions().contains(permission)
    }
}

impl TokenScope {
    pub(crate) fn permissions(self, issuer: Option<Permissions>) -> Permissions {
        let ceiling = match self {
            Self::Read => Role::Viewer.permissions(),
            Self::Write => Role::Editor.permissions(),
            Self::Admin => Role::Admin
                .permissions()
                .without(Permission::IssueTokens)
                .without(Permission::ManageRoles),
            Self::Pages | Self::Agent | Self::Push => Permissions::NONE,
        };
        issuer.map_or(Permissions::NONE, |issuer| ceiling.intersect(issuer))
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    #[test]
    fn predefined_permissions_match_their_contract() {
        use Permission::*;
        // Order is owner, admin, editor, viewer. Spell out each permission so
        // changes to the predefined permission groups cannot change the oracle.
        let expected = [
            (Read, [true, true, true, true]),
            (OperateMonitors, [true, true, true, false]),
            (ManageMonitors, [true, true, false, false]),
            (ManageMaintenance, [true, true, true, false]),
            (ManagePages, [true, true, true, false]),
            (ManageIncidents, [true, true, true, false]),
            (ManageChannels, [true, true, false, false]),
            (ManageOrganisation, [true, true, false, false]),
            (ManageMembers, [true, true, false, false]),
            (GrantOwner, [true, false, false, false]),
            (ReadTokens, [true, true, false, false]),
            (IssueTokens, [true, true, false, false]),
            (RevokeTokens, [true, true, false, false]),
            (ReadAudit, [true, true, false, false]),
            (DeleteOrganisation, [true, false, false, false]),
            (ManageRoles, [true, true, false, false]),
        ];
        assert_eq!(expected.map(|(permission, _)| permission), Permission::ALL);
        for (permission, allowed) in expected {
            assert_eq!(
                Role::BUILT_INS.map(|role| role.allows(permission)),
                allowed,
                "{permission:?}"
            );
            assert_eq!(serde_json::to_value(permission).unwrap(), permission.as_str());
        }
    }

    #[test]
    fn custom_role_grants_and_token_ceiling_are_intersected() {
        use Permission::*;
        let role = Role::Custom {
            id: 1,
            permissions: Permissions::from_permissions([
                ManageIncidents,
                ManageRoles,
                IssueTokens,
                GrantOwner,
                DeleteOrganisation,
            ]),
        };
        assert_eq!(
            role.permissions().iter().collect::<Vec<_>>(),
            [Read, ManageIncidents, IssueTokens, ManageRoles]
        );
        for (scope, allowed) in [
            (TokenScope::Read, &[Read][..]),
            (TokenScope::Write, &[Read, ManageIncidents]),
            (TokenScope::Admin, &[Read, ManageIncidents]),
            (TokenScope::Push, &[]),
        ] {
            assert_eq!(
                scope.permissions(Some(role.permissions())).iter().collect::<Vec<_>>(),
                allowed
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorId {
    Account(i64),
    Token(i64),
}

impl ActorId {
    pub(crate) fn parts(self) -> (&'static str, i64) {
        match self {
            Self::Account(id) => ("account", id),
            Self::Token(id) => ("token", id),
        }
    }
}

#[derive(Clone)]
enum Authority {
    Session {
        identity: SessionIdentity,
        permissions: Permissions,
    },
    Token {
        id: i64,
        scope: TokenScope,
        issuer_permissions: Option<Permissions>,
    },
}

#[derive(Clone)]
pub struct Actor {
    organisation: Organisation,
    authority: Authority,
    credential_digest: [u8; 32],
}

impl Actor {
    pub fn scope(&self) -> OrgScope {
        self.organisation.scope
    }

    pub fn organisation(&self) -> &Organisation {
        &self.organisation
    }

    pub fn id(&self) -> ActorId {
        match &self.authority {
            Authority::Session { identity, .. } => ActorId::Account(identity.account_id),
            Authority::Token { id, .. } => ActorId::Token(*id),
        }
    }

    pub fn session(&self) -> Option<&SessionIdentity> {
        match &self.authority {
            Authority::Session { identity, .. } => Some(identity),
            Authority::Token { .. } => None,
        }
    }

    pub(crate) fn session_digest(&self) -> Option<[u8; 32]> {
        self.session().map(|_| self.credential_digest)
    }

    pub(crate) fn token_digest(&self) -> Option<&[u8; 32]> {
        matches!(self.authority, Authority::Token { .. }).then_some(&self.credential_digest)
    }

    pub fn allows(&self, permission: Permission) -> bool {
        self.permissions().contains(permission)
    }

    pub fn permissions(&self) -> Permissions {
        match self.authority {
            Authority::Session { permissions, .. } => permissions,
            Authority::Token {
                scope,
                issuer_permissions,
                ..
            } => scope.permissions(issuer_permissions),
        }
    }

    /// Check only after checking resource ownership with `scope()`.
    pub fn require(&self, permission: Permission) -> Result<(), ApiProblem> {
        self.allows(permission).then_some(()).ok_or_else(ApiProblem::forbidden)
    }

    pub fn require_recent_reauthentication(&self, now: i64) -> Result<(), ApiProblem> {
        self.session()
            .ok_or_else(ApiProblem::forbidden)?
            .require_recent_reauthentication(now)
    }

    /// Refresh the credentials and organisation scope of an open stream before
    /// delivering events. Apply the operation's permission to the returned actor.
    pub async fn revalidate(&self, state: &AdminState) -> Result<Self, ApiProblem> {
        let actor = match &self.authority {
            Authority::Session { .. } => session_actor(state, self.credential_digest, &self.organisation.slug).await?,
            Authority::Token { .. } => {
                token_actor(state, self.credential_digest, Some(&self.organisation.slug)).await?
            }
        };
        if actor.scope() != self.scope() || actor.id() != self.id() {
            return Err(ApiProblem::not_found());
        }
        Ok(actor)
    }
}

impl SessionIdentity {
    /// Guards a sensitive action, unless the platform asks for no confirmation.
    pub fn require_recent_reauthentication(&self, now: i64) -> Result<(), ApiProblem> {
        if self.confirmation == Confirmation::Nothing || self.recently_reauthenticated(now) {
            Ok(())
        } else {
            Err(ApiProblem::new(StatusCode::FORBIDDEN, "reauthentication_required"))
        }
    }

    /// Whether this session confirmed its identity in the last five minutes, whatever the platform
    /// asks for.
    pub fn recently_reauthenticated(&self, now: i64) -> bool {
        self.reauthenticated_at
            .is_some_and(|at| (now.saturating_sub(300)..=now).contains(&at))
    }
}

pub struct OrgRequest {
    actor: Actor,
    csrf: Option<Csrf>,
}

impl OrgRequest {
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    pub fn csrf_token(&self) -> Option<Secret> {
        self.csrf.as_ref().map(Csrf::token)
    }
}

#[derive(Clone)]
pub struct SessionRequest {
    pub identity: SessionIdentity,
    csrf: Csrf,
    digest: [u8; 32],
}

impl SessionRequest {
    pub fn csrf_token(&self) -> Secret {
        self.csrf.token()
    }

    pub(crate) fn credential_digest(&self) -> [u8; 32] {
        self.digest
    }
}

pub struct PreSessionRequest {
    /// Digest for binding actions to the pre-session row.
    pub digest: [u8; 32],
    csrf: Csrf,
}

impl PreSessionRequest {
    pub fn csrf_token(&self) -> Secret {
        self.csrf.token()
    }
}

/// Use as the final handler extractor for normal form posts. The scoped,
/// session or pre-session guard is resolved before accepting the submitted CSRF token.
pub struct BrowserForm<G, T> {
    pub guard: G,
    pub form: T,
}

impl OrgRequest {
    pub(crate) async fn multipart(
        request: Request,
        state: &AdminState,
    ) -> Result<(Self, axum::extract::Multipart), ApiProblem> {
        let (mut parts, body) = request.into_parts();
        let guard = Self::resolve(&mut parts, state).await?;
        let csrf = guard.csrf().ok_or_else(ApiProblem::forbidden)?;
        let headers = parts.headers.clone();
        let mut multipart = axum::extract::Multipart::from_request(Request::from_parts(parts, body), state)
            .await
            .map_err(|_| ApiProblem::bad_request("invalid_form"))?;
        // The form emits the CSRF field before the image.
        let csrf_field_error = |error: axum::extract::multipart::MultipartError| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiProblem::new(StatusCode::PAYLOAD_TOO_LARGE, "branding_payload_too_large")
            } else {
                csrf_denied()
            }
        };
        let field = multipart
            .next_field()
            .await
            .map_err(csrf_field_error)?
            .ok_or_else(csrf_denied)?;
        if field.name() != Some(CSRF_FORM_FIELD) {
            return Err(csrf_denied());
        }
        let token = Secret::new(field.text().await.map_err(csrf_field_error)?);
        csrf.verify(state, &headers, Some(token.expose()))?;
        Ok((guard, multipart))
    }
}

impl<G, T> FromRequest<AdminState> for BrowserForm<G, T>
where
    G: Guard,
    T: DeserializeOwned,
{
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = request.into_parts();
        if parts.method.is_safe() {
            return Err(ApiProblem::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "form_requires_mutation",
            ));
        }
        let guard = G::resolve(&mut parts, state).await?;
        let headers = parts.headers.clone();
        let RawForm(raw) = RawForm::from_request(Request::from_parts(parts, body), state)
            .await
            .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_form"))?;
        let mut fields = url::form_urlencoded::Serializer::new(String::new());
        let mut token = None;
        for (key, value) in url::form_urlencoded::parse(&raw) {
            if key == CSRF_FORM_FIELD {
                if token.replace(Secret::new(value)).is_some() {
                    return Err(csrf_denied());
                }
            } else {
                fields.append_pair(&key, &value);
            }
        }
        if let Some(csrf) = guard.csrf() {
            csrf.verify(state, &headers, token.as_ref().map(Secret::expose))?;
        }
        let encoded = zeroize::Zeroizing::new(fields.finish());
        let form = serde_urlencoded::from_str(&encoded).map_err(|_| ApiProblem::bad_request("invalid_form"))?;
        Ok(Self { guard, form })
    }
}

trait Guard: Sized + Send {
    fn resolve(parts: &mut Parts, state: &AdminState) -> impl Future<Output = Result<Self, ApiProblem>> + Send;
    fn csrf(&self) -> Option<&Csrf>;

    fn verify_header(&self, parts: &Parts, state: &AdminState) -> Result<(), ApiProblem> {
        if let Some(csrf) = self.csrf().filter(|_| !parts.method.is_safe()) {
            csrf.verify(state, &parts.headers, None)?;
        }
        Ok(())
    }
}

macro_rules! header_guard {
    ($guard:ty) => {
        impl FromRequestParts<AdminState> for $guard {
            type Rejection = ApiProblem;

            async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, Self::Rejection> {
                let guard = Self::resolve(parts, state).await?;
                guard.verify_header(parts, state)?;
                Ok(guard)
            }
        }
    };
}

header_guard!(OrgRequest);
header_guard!(SessionRequest);
header_guard!(PreSessionRequest);

impl Guard for OrgRequest {
    async fn resolve(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        reject_query_credentials(parts)?;
        let (digest, csrf) = match credentials(&parts.headers, SESSION_COOKIE)? {
            Credential::Cookie(secret) => (credential_digest(secret), Some(Csrf::new(secret))),
            Credential::Bearer(secret) => (credential_digest(secret), None),
        };
        let selected = selected_organisation(parts, state).await?;
        match csrf {
            Some(csrf) => {
                let slug = selected
                    .as_deref()
                    .ok_or_else(|| ApiProblem::bad_request("organisation_required"))?;
                let actor = session_actor(state, digest, slug).await?;
                if let Some(identity) = actor.session() {
                    keep_locale(parts, identity.locale);
                }
                Ok(Self {
                    actor,
                    csrf: Some(csrf),
                })
            }
            None => {
                let actor = token_actor(state, digest, selected.as_deref()).await?;
                enforce_token_quota(parts, state, digest)?;
                Ok(Self { actor, csrf: None })
            }
        }
    }

    fn csrf(&self) -> Option<&Csrf> {
        self.csrf.as_ref()
    }
}

impl Guard for SessionRequest {
    async fn resolve(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        reject_query_credentials(parts)?;
        let Credential::Cookie(secret) = credentials(&parts.headers, SESSION_COOKIE)? else {
            return Err(ApiProblem::unauthorized());
        };
        let digest = credential_digest(secret);
        let csrf = Csrf::new(secret);
        let identity = state
            .identity
            .session(digest, state.now())
            .await?
            .ok_or_else(ApiProblem::unauthorized)?;
        keep_locale(parts, identity.locale);
        Ok(Self { identity, csrf, digest })
    }

    fn csrf(&self) -> Option<&Csrf> {
        Some(&self.csrf)
    }
}

impl Guard for PreSessionRequest {
    async fn resolve(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        reject_query_credentials(parts)?;
        let Credential::Cookie(secret) = credentials(&parts.headers, PRE_SESSION_COOKIE)? else {
            return Err(ApiProblem::unauthorized());
        };
        let digest = credential_digest(secret);
        let csrf = Csrf::new(secret);
        if !state.identity.pre_session(digest, state.now()).await? {
            return Err(ApiProblem::unauthorized());
        }
        Ok(Self { digest, csrf })
    }

    fn csrf(&self) -> Option<&Csrf> {
        Some(&self.csrf)
    }
}

async fn selected_organisation(parts: &mut Parts, state: &AdminState) -> Result<Option<String>, ApiProblem> {
    let OriginalUri(uri) = OriginalUri::from_request_parts(parts, state).await.expect("infallible");
    let path_slug = if uri.path().starts_with("/app/o/") {
        let Path(mut params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::not_found())?;
        Some(params.remove("slug").ok_or_else(ApiProblem::not_found)?)
    } else {
        None
    };
    let header = single_header(&parts.headers, ORGANISATION_HEADER)?;
    if path_slug
        .as_deref()
        .zip(header)
        .is_some_and(|(path, header)| path != header)
    {
        return Err(ApiProblem::not_found());
    }
    let slug = path_slug.or_else(|| header.map(str::to_owned));
    if slug.as_deref().is_some_and(|slug| {
        slug.is_empty()
            || slug.starts_with('-')
            || slug.ends_with('-')
            || !slug
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    }) {
        return Err(ApiProblem::not_found());
    }
    Ok(slug)
}

async fn session_actor(state: &AdminState, digest: [u8; 32], slug: &str) -> Result<Actor, ApiProblem> {
    let now = state.now();
    let identity = state
        .identity
        .session(digest, now)
        .await?
        .ok_or_else(ApiProblem::unauthorized)?;
    let membership = state
        .access
        .membership(identity.account_id, slug, now)
        .await?
        .filter(|membership| membership.organisation.slug == slug)
        .ok_or_else(ApiProblem::not_found)?;
    Ok(Actor {
        organisation: membership.organisation,
        authority: Authority::Session {
            identity,
            permissions: membership.permissions,
        },
        credential_digest: digest,
    })
}

async fn token_actor(state: &AdminState, digest: [u8; 32], slug: Option<&str>) -> Result<Actor, ApiProblem> {
    let TokenIdentity {
        id,
        organisation,
        scope,
        issuer_permissions,
    } = state
        .access
        .bearer(digest, state.now())
        .await?
        .ok_or_else(ApiProblem::unauthorized)?;
    if slug.is_some_and(|slug| slug != organisation.slug) {
        return Err(ApiProblem::not_found());
    }
    if issuer_permissions.is_none() || matches!(scope, TokenScope::Pages | TokenScope::Agent | TokenScope::Push) {
        return Err(ApiProblem::forbidden());
    }
    Ok(Actor {
        organisation,
        authority: Authority::Token {
            id,
            scope,
            issuer_permissions,
        },
        credential_digest: digest,
    })
}

/// Reject credential fields even when their names are form-encoded.
pub fn reject_query_credentials(parts: &Parts) -> Result<(), ApiProblem> {
    let query = parts.uri.query().unwrap_or_default();
    for (name, _) in url::form_urlencoded::parse(query.as_bytes()) {
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "token"
                | "access_token"
                | "api_token"
                | "auth_token"
                | "authorization"
                | "secret"
                | "session"
                | "session_token"
                | "code"
                | "challenge"
                | "invitation_code"
                | "csrf_token"
                | "recovery_code"
                | "password"
        ) {
            return Err(ApiProblem::bad_request("credentials_in_query"));
        }
    }
    Ok(())
}

pub(crate) fn single_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, ApiProblem> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(ApiProblem::bad_request("duplicate_header"));
    }
    value
        .to_str()
        .map(Some)
        .map_err(|_| ApiProblem::bad_request("invalid_header"))
}

enum Credential<'a> {
    Cookie(&'a str),
    Bearer(&'a str),
}

fn credentials<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Result<Credential<'a>, ApiProblem> {
    let auth = single_header(headers, "authorization")?;
    let mut cookie = None;
    for value in headers.get_all(header::COOKIE) {
        let value = value.to_str().map_err(|_| ApiProblem::bad_request("invalid_cookie"))?;
        for (name, value) in value.split(';').filter_map(|pair| pair.trim().split_once('=')) {
            if name == cookie_name && cookie.replace(value).is_some() {
                return Err(ApiProblem::bad_request("ambiguous_credentials"));
            }
        }
    }
    match (cookie, auth) {
        (Some(_), Some(_)) => Err(ApiProblem::bad_request("ambiguous_credentials")),
        (Some(secret), None) if valid_credential(secret) => Ok(Credential::Cookie(secret)),
        (None, Some(header)) => header
            .split_once(' ')
            .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && valid_credential(token))
            .map(|(_, token)| Credential::Bearer(token))
            .ok_or_else(ApiProblem::unauthorized),
        _ => Err(ApiProblem::unauthorized()),
    }
}

fn valid_credential(secret: &str) -> bool {
    !secret.is_empty() && secret.len() <= 512 && secret.bytes().all(|byte| byte.is_ascii_graphic() && byte != b',')
}

pub fn credential_digest(secret: &str) -> [u8; 32] {
    digest(&SHA256, secret.as_bytes())
        .as_ref()
        .try_into()
        .expect("SHA-256 size")
}

/// Extract bearer credentials for the agent authorization port. The lookup
/// must establish a live collector binding before the caller uses its grant.
pub fn agent_bearer_digest(parts: &Parts) -> Result<[u8; 32], ApiProblem> {
    if parts.uri.query().is_some() {
        return Err(ApiProblem::bad_request("unexpected_agent_query"));
    }
    if parts.headers.contains_key(header::COOKIE) {
        return Err(ApiProblem::unauthorized());
    }
    let Credential::Bearer(secret) = credentials(&parts.headers, SESSION_COOKIE)? else {
        return Err(ApiProblem::unauthorized());
    };
    Ok(credential_digest(secret))
}

/// Call only after a successful bearer lookup. Shares the existing quota and
/// RFC 9457 response with the agent endpoints when they are mounted.
pub fn enforce_token_quota(parts: &Parts, state: &AdminState, digest: [u8; 32]) -> Result<(), ApiProblem> {
    let limit = state.consume_token_quota(digest);
    if let Some(slot) = parts.extensions.get::<RateLimitSlot>() {
        *slot.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(limit);
    }
    if !limit.allowed {
        return Err(ApiProblem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    Ok(())
}

const CSRF_CONTEXT: &[u8] = b"status-page browser CSRF v1";

/// Derive a form token for a newly issued cookie. Rotating the cookie also
/// rotates its CSRF token. Send the cookie with Secure, HttpOnly and SameSite=Lax.
pub fn csrf_token(cookie: &str) -> Secret {
    Csrf::new(cookie).token()
}

#[derive(Clone)]
struct Csrf(hmac::Key);

impl Csrf {
    fn new(secret: &str) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
    }

    fn token(&self) -> Secret {
        Secret::new(URL_SAFE_NO_PAD.encode(hmac::sign(&self.0, CSRF_CONTEXT)))
    }

    fn verify(&self, state: &AdminState, headers: &HeaderMap, submitted: Option<&str>) -> Result<(), ApiProblem> {
        let public_url = state.public_url()?;
        let origin = public_url.origin().ascii_serialization();
        if !matches!(public_url.scheme(), "http" | "https")
            || public_url.host().is_none()
            || single_header(headers, "origin")? != Some(origin.as_str())
        {
            return Err(csrf_denied());
        }
        let header = single_header(headers, CSRF_HEADER)?;
        if header.is_none() && submitted.is_none() {
            return Err(csrf_denied());
        }
        for token in [header, submitted].into_iter().flatten() {
            let mut decoded = [0; 32];
            if URL_SAFE_NO_PAD.decode_slice(token, &mut decoded).ok() != Some(decoded.len())
                || hmac::verify(&self.0, CSRF_CONTEXT, &decoded).is_err()
            {
                return Err(csrf_denied());
            }
        }
        Ok(())
    }
}

fn csrf_denied() -> ApiProblem {
    ApiProblem::new(StatusCode::FORBIDDEN, "invalid_csrf")
}

/// Each module exposes `openapi() -> Vec<OpenApiOperation>` with absolute API paths.
pub struct OpenApiOperation {
    pub method: Method,
    pub path: &'static str,
    pub operation: Value,
}

pub fn router(state: AdminState) -> Router {
    router_with_operations(state, Vec::new())
}

pub(super) fn router_with_operations(state: AdminState, additional: Vec<OpenApiOperation>) -> Router {
    let (features, mut operations) = foundation::registered_features();
    operations.extend(additional);
    let document = Arc::new(openapi_document(operations));
    features
        .route(
            "/api/v1/openapi.json",
            get(move || async move { Json((*document).clone()) }),
        )
        .route("/assets/admin/{*asset}", get(asset_handler))
        .route("/app", get(app_home))
        .route("/app/{*path}", any(|| async { ApiProblem::not_found() }))
        .merge(super::console::routes(super::console::enabled(), super::console::FILES))
        .route_layer(middleware::from_fn(admin_headers))
        .with_state(state)
}

async fn app_home(session: Result<SessionRequest, ApiProblem>) -> Result<Redirect, ApiProblem> {
    match session {
        Ok(_) => Ok(Redirect::to("/app/organisations")),
        Err(error) if error.status() == StatusCode::UNAUTHORIZED => Ok(Redirect::to("/app/sign-in")),
        Err(error) => Err(error),
    }
}

fn openapi_document(operations: Vec<OpenApiOperation>) -> Value {
    let mut paths = Map::new();
    for OpenApiOperation {
        method,
        path,
        operation,
    } in operations
    {
        let methods = paths.entry(path).or_insert_with(|| Value::Object(Map::new()));
        let previous = methods
            .as_object_mut()
            .expect("OpenAPI path object")
            .insert(method.as_str().to_ascii_lowercase(), operation);
        assert!(previous.is_none(), "duplicate OpenAPI operation for {method} {path}");
    }
    let mut schemas = Map::new();
    if paths.contains_key("/api/v1/monitors") {
        schemas.insert(
            "MonitorProbeWrite".into(),
            crate::collector_contract::schemas::admin_probe(),
        );
        schemas.insert(
            "MonitorProbeView".into(),
            crate::collector_contract::schemas::admin_probe_view(),
        );
    }
    if paths.contains_key("/api/v1/roles") || paths.contains_key("/api/v1/platform/users") {
        schemas.insert(
            "OrganisationRoleKey".into(),
            json!({"type": "string", "oneOf": [
                {"enum": Role::BUILT_INS.map(Role::key)},
                {"pattern": "^role-[1-9][0-9]*$", "description": "A custom role belonging to the addressed organisation"}
            ]}),
        );
    }
    let responses = if paths.contains_key("/api/v1/roles") {
        schemas.extend(access::openapi_schemas());
        access::openapi_responses()
    } else {
        Map::new()
    };
    json!({
        "openapi": "3.1.0",
        "info": {"title": "status-page API", "version": crate::updates::installed_version()},
        "paths": paths,
        "security": [{"bearerAuth": []}, {"sessionAuth": []}],
        "components": {
            "schemas": schemas,
            "responses": responses,
            "securitySchemes": {
                "bearerAuth": {"type": "http", "scheme": "bearer"},
                "sessionAuth": {"type": "apiKey", "in": "cookie", "name": SESSION_COOKIE},
                "preSessionAuth": {"type": "apiKey", "in": "cookie", "name": PRE_SESSION_COOKIE}
            },
            "parameters": {
                "Organisation": {"in": "header", "name": "X-Organisation", "schema": {"type": "string"}},
                "CsrfToken": {"in": "header", "name": "X-CSRF-Token", "schema": {"type": "string"}},
                "IdempotencyKey": {"in": "header", "name": "Idempotency-Key", "schema": {"type": "string", "maxLength": 128}}
            }
        }
    })
}

/// Embed feature assets with `include_bytes!` and return them at fixed paths.
pub fn embedded_asset(content_type: &'static str, bytes: &'static [u8]) -> Response {
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

pub(super) async fn asset_handler(Path(asset): Path<String>) -> Result<Response, ApiProblem> {
    const CSS: &str = "text/css; charset=utf-8";
    const JS: &str = "text/javascript; charset=utf-8";
    const TEXT: &str = "text/plain; charset=utf-8";
    let (content_type, bytes): (&str, &[u8]) = match asset.as_str() {
        "ui-tokens.css" => (CSS, crate::page_files::UI_TOKENS),
        "admin.css" => (CSS, include_bytes!("../../assets/admin/admin.css")),
        "base.js" => (JS, include_bytes!("../../assets/admin/base.js")),
        "htmx/htmx.min.js" => (JS, include_bytes!("../../assets/admin/htmx/htmx.min.js")),
        "htmx/LICENSE" => (TEXT, include_bytes!("../../assets/admin/htmx/LICENSE")),
        "uplot/uPlot.iife.min.js" => (JS, include_bytes!("../../assets/admin/uplot/uPlot.iife.min.js")),
        "uplot/uPlot.min.css" => (CSS, include_bytes!("../../assets/admin/uplot/uPlot.min.css")),
        "uplot/LICENSE" => (TEXT, include_bytes!("../../assets/admin/uplot/LICENSE")),
        _ => return Err(ApiProblem::not_found()),
    };
    Ok(embedded_asset(content_type, bytes))
}

#[derive(Clone, Default)]
struct RateLimitSlot(Arc<Mutex<Option<RateLimit>>>);

/// Language of the signed-in account, for an error page rendered after the handler.
#[derive(Clone, Default)]
struct LocaleSlot(Arc<OnceLock<Locale>>);

fn keep_locale(parts: &Parts, locale: Locale) {
    if let Some(slot) = parts.extensions.get::<LocaleSlot>() {
        let _ = slot.0.set(locale);
    }
}

/// Apply the shared security and quota headers to authenticated route sets.
pub async fn admin_headers(mut request: Request, next: Next) -> Response {
    let slot = RateLimitSlot::default();
    request.extensions_mut().insert(slot.clone());
    let browser = wants_page(&request).then(|| Locale::from_accept_language(request.headers()));
    let account = LocaleSlot::default();
    request.extensions_mut().insert(account.clone());
    let mut response = next.run(request).await;
    if let (Some(browser), Some(&ProblemCode(code))) = (browser, response.extensions().get()) {
        show_problem(&mut response, code, account.0.get().copied().unwrap_or(browser));
    }
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'; object-src 'none'",
        ),
    );
    // Browsers send `Origin: null` with native forms under `no-referrer`, which the CSRF check refuses.
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    let limit = *slot.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(limit) = limit {
        headers.insert(
            "ratelimit-policy",
            format!("\"admin\";q={};w=60", RateLimit::QUOTA).parse().unwrap(),
        );
        headers.insert(
            "ratelimit",
            format!("\"admin\";a={};w={}", limit.remaining, limit.reset_in)
                .parse()
                .unwrap(),
        );
        if !limit.allowed {
            headers.insert(header::RETRY_AFTER, limit.reset_in.to_string().parse().unwrap());
        }
    }
    response
}
