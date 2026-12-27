mod providers;
mod spec;
mod ui;

use super::challenges::{EmailSubject, InvitationAccount, InvitationInput};
use super::factors::{Factor, SecurityAction, SecurityUpdate};
use super::repository::Account;
use super::signup::NewSignUp;
use super::{
    local_allowed, password, rate, Decision, Denied, Digest, Identity, PreAuthentication, SessionGrant, SignIn,
    CODE_LIFETIME, PRE_SESSION_LIFETIME,
};
use crate::crypto::Secret;
use crate::error::Error;
use crate::http::admin::contract::{IdentityLookup, MailKind};
use crate::http::admin::{
    credential_digest, credentials, csrf_token, AdminState, ApiJson, ApiProblem, BrowserForm, Credential, Locale,
    PreSessionRequest, SessionRequest, PRE_SESSION_COOKIE, SESSION_COOKIE,
};
use crate::http::console;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use ui::{AccountPanel, AccountScreen, AuthPage, Notice, Sources};

pub use spec::openapi;

const BODY_LIMIT: usize = 16 * 1024;
const ORGANISATIONS: &str = "/app/organisations";
const PRE_SESSION_API: &str = "/api/v1/auth/pre-session";
const LOCALE_COOKIE: &str = "__Host-sp_locale";
const LOCALE_LIFETIME: i64 = 365 * 86400;

#[derive(Clone, Copy)]
struct Paths {
    web: &'static str,
    api: &'static str,
}

const SIGN_IN: Paths = Paths { web: "/app/sign-in", api: "/api/v1/auth/sign-in" };
const SECOND_FACTOR: Paths = Paths { web: "/app/sign-in/second-factor", api: "/api/v1/auth/second-factor" };
const RECOVER: Paths = Paths { web: "/app/recover", api: "/api/v1/auth/recover" };
const RESET: Paths = Paths { web: "/app/recover/confirm", api: "/api/v1/auth/recover/confirm" };
const EMAIL_SIGN_IN: Paths = Paths { web: "/app/email-sign-in", api: "/api/v1/auth/email-sign-in" };
const EMAIL_CONFIRM: Paths = Paths { web: "/app/email-sign-in/confirm", api: "/api/v1/auth/email-sign-in/confirm" };
const SIGN_OUT: Paths = Paths { web: "/app/sign-out", api: "/api/v1/auth/sign-out" };
const INVITE: Paths = Paths { web: "/app/invitations/accept", api: "/api/v1/auth/invitations/accept" };
const INVITE_EXISTING: Paths = Paths { web: "/app/invitations/accept-existing", api: "/api/v1/account/invitations/accept" };
const SIGN_UP: Paths = Paths { web: "/app/sign-up", api: "/api/v1/auth/sign-up" };
const CONSOLE_SIGNED_UP: &str = "/console/#/sign-in?notice=account_created";
const SIGN_UP_CONFIRM: Paths = Paths { web: "/app/sign-up/confirm", api: "/api/v1/auth/sign-up/confirm" };
const ACCOUNT: Paths = Paths { web: "/app/account", api: "/api/v1/account" };
const PREFERENCES: Paths = Paths { web: "/app/account/preferences", api: "/api/v1/account/preferences" };
const VERIFY_SEND: Paths = Paths { web: "/app/account/verification/send", api: "/api/v1/account/verification/send" };
const VERIFY: Paths = Paths { web: "/app/account/verification", api: "/api/v1/account/verification" };
const REAUTH: Paths = Paths { web: "/app/account/reauthenticate", api: "/api/v1/account/reauthenticate" };
const TOTP_START: Paths = Paths { web: "/app/account/totp/start", api: "/api/v1/account/totp/start" };
const TOTP_CONFIRM: Paths = Paths { web: "/app/account/totp/confirm", api: "/api/v1/account/totp/confirm" };
const TOTP_DISABLE: Paths = Paths { web: "/app/account/totp/disable", api: "/api/v1/account/totp/disable" };
// The routes that read the trusted proxy's header stay under `/app/`, where proxies already
// authenticate people and overwrite that header: one under `/api/`, often left open to API tokens,
// would pass a forged one on. The console sends them JSON.
const PROXY_SIGN_IN: &str = "/app/sign-in/proxy";
const PROXY_INVITE: &str = "/app/invitations/accept/proxy";
const PROXY_LINK: &str = "/app/account/identities/proxy";
const UNLINK: Paths = Paths { web: "/app/account/identities/unlink", api: "/api/v1/account/identities/unlink" };
const OIDC_SIGN_IN: Paths = Paths {
    web: "/app/sign-in/oidc/{provider}",
    api: "/api/v1/auth/sign-in/oidc/{provider}",
};
const OIDC_INVITE: Paths = Paths {
    web: "/app/invitations/accept/oidc/{provider}",
    api: "/api/v1/auth/invitations/accept/oidc/{provider}",
};
const OIDC_LINK: Paths = Paths {
    web: "/app/account/identities/oidc/{provider}",
    api: "/api/v1/account/identities/oidc/{provider}",
};
const OIDC_REAUTH: Paths = Paths {
    web: "/app/account/reauthenticate/oidc/{provider}",
    api: "/api/v1/account/reauthenticate/oidc/{provider}",
};
const IDENTITIES_API: &str = "/api/v1/account/identities";

pub fn routes() -> Router<AdminState> {
    let router = Router::new()
        .route(PRE_SESSION_API, get(pre_session_api))
        .route(IDENTITIES_API, get(account_identities))
        .route(SIGN_IN.web, get(sign_in_page))
        .route(SECOND_FACTOR.web, get(second_factor_page))
        .route(RECOVER.web, get(recover_page))
        .route(EMAIL_SIGN_IN.web, get(email_sign_in_page))
        .route(INVITE.web, get(invitation_page))
        .route(SIGN_UP.web, get(sign_up_page))
        .route(REAUTH.web, get(reauthentication_page));
    let routes: [(Paths, MethodRouter<AdminState>); 19] = [
        (SIGN_IN, post(sign_in)),
        (SECOND_FACTOR, post(second_factor)),
        (RECOVER, post(send_reset)),
        (RESET, post(reset)),
        (EMAIL_SIGN_IN, post(send_sign_in)),
        (EMAIL_CONFIRM, post(email_sign_in)),
        (SIGN_OUT, post(sign_out)),
        (INVITE, post(accept_invitation)),
        (INVITE_EXISTING, post(accept_existing)),
        (SIGN_UP, post(request_sign_up)),
        (SIGN_UP_CONFIRM, post(sign_up)),
        (ACCOUNT, get(account)),
        (PREFERENCES, post(preferences)),
        (VERIFY_SEND, post(send_verification)),
        (VERIFY, post(verify_email)),
        (REAUTH, post(reauthenticate)),
        (TOTP_START, post(start_totp)),
        (TOTP_CONFIRM, post(confirm_totp)),
        (TOTP_DISABLE, post(disable_totp)),
    ];
    routes.into_iter().fold(router, |router, (paths, handler)| {
        router.route(paths.web, handler.clone()).route(paths.api, handler)
    })
    .route_layer(middleware::from_fn(fixed_paths))
    .merge(providers::routes())
    .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

async fn fixed_paths(request: Request, next: Next) -> Response {
    // The reauthentication page may name the screen to return to, and nothing else.
    let return_only = request.uri().path() == REAUTH.web
        && request.uri().query().is_some_and(|query| {
            url::form_urlencoded::parse(query.as_bytes()).all(|(key, _)| key == "return_to")
        });
    let locale_only = request.method() == Method::GET && sign_in_locale(request.uri()).is_some();
    if request.uri().query().is_some() && !return_only && !locale_only {
        return ApiProblem::bad_request("identity_query_not_supported").into_response();
    }
    next.run(request).await
}

type Reply = Result<Response, ApiProblem>;

fn parse_locale(value: &str) -> Option<Locale> {
    match value {
        "en" => Some(Locale::En),
        "fr" => Some(Locale::Fr),
        _ => None,
    }
}

fn sign_in_locale(uri: &Uri) -> Option<Locale> {
    if uri.path() != SIGN_IN.web {
        return None;
    }
    parse_locale(uri.query()?.strip_prefix("lang=")?)
}

fn browser_locale(headers: &HeaderMap) -> Locale {
    match credentials(headers, LOCALE_COOKIE) {
        Ok(Credential::Cookie(value)) => parse_locale(value),
        _ => None,
    }
    .unwrap_or_else(|| Locale::from_accept_language(headers))
}

pub(in super::super) fn remember_browser_locale(response: &mut Response, locale: Locale) {
    set_cookie(response, LOCALE_COOKIE, locale.code(), LOCALE_LIFETIME);
}

struct Context {
    identity: Arc<Identity>,
    api: bool,
    client: IpAddr,
    /// The TCP peer, which one-auth checks against the trusted proxy networks.
    peer: IpAddr,
    locale: Locale,
    session: Option<Secret>,
    pre: Option<Secret>,
    /// The browser's round trip to an identity provider.
    pending: Option<Secret>,
}

impl FromRequestParts<AdminState> for Context {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, Self::Rejection> {
        state.instance_key()?;
        let Extension(identity) = Extension::<Arc<Identity>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::unavailable())?;
        let ConnectInfo(peer) = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::unavailable())?;
        let cookie = |name| match credentials(&parts.headers, name) {
            Ok(Credential::Cookie(secret)) => Ok(Some(Secret::new(secret))),
            Ok(Credential::Bearer(_)) => Err(ApiProblem::unauthorized()),
            Err(problem) if problem.status() == StatusCode::UNAUTHORIZED => Ok(None),
            Err(problem) => Err(problem),
        };
        Ok(Self {
            client: rate::address(peer.ip(), &identity.trusted_proxies, &parts.headers),
            peer: peer.ip(),
            locale: browser_locale(&parts.headers),
            identity,
            api: speaks_json(parts.uri.path(), &parts.headers),
            session: cookie(SESSION_COOKIE)?,
            pre: cookie(PRE_SESSION_COOKIE)?,
            pending: cookie(providers::PENDING_COOKIE)?,
        })
    }
}

impl Context {
    fn session_digest(&self) -> Result<Digest, ApiProblem> {
        self.session.as_ref().map(super::secret_digest).ok_or_else(ApiProblem::unauthorized)
    }

    fn pre_auth(&self, guard: &PreSessionRequest) -> PreAuthentication {
        PreAuthentication { digest: guard.digest, previous: self.session.as_ref().map(super::secret_digest) }
    }

    async fn admit(&self, state: &AdminState) -> Result<Option<Denied>, ApiProblem> {
        Ok(self.identity.admit(self.client, state.now()).await?)
    }

    fn status(&self, status: StatusCode, destination: &str) -> Response {
        if self.api {
            status.into_response()
        } else {
            Redirect::to(destination).into_response()
        }
    }

    fn deny(&self, denied: Denied, render: impl FnOnce(StatusCode) -> Reply) -> Reply {
        let status = match denied {
            Denied::Invalid => StatusCode::UNAUTHORIZED,
            Denied::Delayed(_) => StatusCode::TOO_MANY_REQUESTS,
        };
        let mut response = if self.api {
            ApiProblem::new(status, "invalid_credentials").into_response()
        } else {
            render(status)?
        };
        if let Denied::Delayed(delay) = denied {
            response.headers_mut().insert(header::RETRY_AFTER, delay.into());
        }
        Ok(response)
    }

    fn sign_in(&self, outcome: SignIn) -> Response {
        match outcome {
            SignIn::SecondFactor(token) => {
                let mut response = if self.api {
                    Json(json!({"next": "second_factor"})).into_response()
                } else {
                    Redirect::to(SECOND_FACTOR.web).into_response()
                };
                set_cookie(&mut response, PRE_SESSION_COOKIE, token.expose(), CODE_LIFETIME);
                if self.session.is_some() {
                    clear_cookie(&mut response, SESSION_COOKIE);
                }
                response
            }
            SignIn::Authenticated(grant) => {
                let mut response = if self.api {
                    Json(json!({"next": "authenticated"})).into_response()
                } else {
                    Redirect::to(ORGANISATIONS).into_response()
                };
                session_cookie(&mut response, grant);
                clear_cookie(&mut response, PRE_SESSION_COOKIE);
                response
            }
        }
    }
}

/// Whether the caller is the console: every JSON route, and JSON sent to a route of the proxy.
fn speaks_json(path: &str, headers: &HeaderMap) -> bool {
    let json = || {
        headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"application/json"))
    };
    path.starts_with("/api/v1/") || ([PROXY_SIGN_IN, PROXY_INVITE, PROXY_LINK].contains(&path) && json())
}

// Choose the shared A0 guard for each transport. A normal form uses its hidden
// CSRF field; the JSON representation uses the same guard with a CSRF header.
struct Input<G, T>(G, T);

impl<G, T> FromRequest<AdminState> for Input<G, T>
where
    G: FromRequestParts<AdminState, Rejection = ApiProblem> + Send,
    T: DeserializeOwned + Send,
    BrowserForm<G, T>: FromRequest<AdminState, Rejection = ApiProblem>,
{
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, ApiProblem> {
        if speaks_json(request.uri().path(), request.headers()) {
            let (mut parts, body) = request.into_parts();
            let guard = G::from_request_parts(&mut parts, state).await?;
            let ApiJson(input) = ApiJson::<T>::from_request(Request::from_parts(parts, body), state).await?;
            Ok(Self(guard, input))
        } else {
            let BrowserForm { guard, form } = BrowserForm::<G, T>::from_request(request, state).await?;
            Ok(Self(guard, form))
        }
    }
}

#[derive(Deserialize)]
struct Empty {}

#[derive(Deserialize)]
struct EmailForm {
    email: String,
}

#[derive(Deserialize)]
struct PasswordForm {
    email: String,
    password: Secret,
}

#[derive(Deserialize)]
struct CodeForm {
    code: Secret,
}

#[derive(Deserialize)]
struct ResetForm {
    code: Secret,
    password: Secret,
}

#[derive(Deserialize)]
struct TotpForm {
    totp: Secret,
}

#[derive(Deserialize)]
struct FactorForm {
    totp: Option<Secret>,
    recovery_code: Option<Secret>,
}

impl FactorForm {
    fn factor(self) -> Result<Option<Factor>, ApiProblem> {
        let totp = self.totp.filter(|code| !code.expose().trim().is_empty());
        let recovery = self.recovery_code.filter(|code| !code.expose().trim().is_empty());
        match (totp, recovery) {
            (Some(code), None) => Ok(Some(Factor::Totp(code))),
            (None, Some(code)) => Ok(Some(Factor::Recovery(code))),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => Err(ApiProblem::bad_request("provide_one_second_factor")),
        }
    }
}

#[derive(Deserialize)]
struct SecurityForm {
    /// Absent when the confirmation asks for a code only.
    password: Option<Secret>,
    #[serde(flatten)]
    factor: FactorForm,
}

#[derive(Deserialize)]
struct NewInvitationForm {
    email: String,
    code: Secret,
    password: Secret,
}

#[derive(Deserialize)]
struct SignUpForm {
    email: String,
    code: Secret,
    password: Secret,
    organisation: String,
}

#[derive(Deserialize)]
struct ExistingInvitationForm {
    email: String,
    code: Secret,
}

#[derive(Deserialize)]
struct PreferencesForm {
    locale: Locale,
    time_zone: String,
}

fn session_cookie(response: &mut Response, grant: SessionGrant) {
    set_cookie(response, SESSION_COOKIE, grant.token.expose(), grant.max_age);
}

fn clear_cookie(response: &mut Response, name: &'static str) {
    set_cookie(response, name, "", 0);
}

fn set_cookie(response: &mut Response, name: &'static str, token: &str, max_age: i64) {
    let mut value = HeaderValue::from_str(&format!(
        "{name}={token}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Lax"
    )).expect("fixed cookie format with a base64url credential");
    value.set_sensitive(true);
    response.headers_mut().append(header::SET_COOKIE, value);
}

async fn open_pre_session(ctx: Context, state: &AdminState, page: AuthPage) -> Reply {
    let mut issued = None;
    let csrf = if let Some(token) = &ctx.pre {
        let digest = super::secret_digest(token);
        if ctx.identity.pre_session(digest, state.now()).await? {
            Some(csrf_token(token.expose()))
        } else {
            None
        }
    } else {
        None
    };
    let csrf = match csrf {
        Some(csrf) => csrf,
        None => match ctx.identity.create_pre_session(ctx.client, state.now()).await? {
            Ok(token) => {
                let csrf = csrf_token(token.expose());
                issued = Some(token);
                csrf
            }
            Err(denied) => return ctx.deny(denied, |status| {
                ui::auth(&ctx.identity.providers, page, ctx.locale, None, Notice::Failure, status)
            }),
        },
    };
    let mut response = if ctx.api {
        // What the sign-in page shows anyone, for the console to draw its own.
        let providers = &ctx.identity.providers;
        Json(json!({
            "csrf_token": csrf.expose(), "providers": providers.entries(),
            "proxy": providers.proxy_enabled(), "local": providers.local_enabled(),
            "sign_up": matches!(page, AuthPage::SignIn { sign_up: true }),
        }))
        .into_response()
    } else {
        ui::auth(&ctx.identity.providers, page, ctx.locale, Some(&csrf), Notice::None, StatusCode::OK)?
    };
    if let Some(token) = issued {
        set_cookie(&mut response, PRE_SESSION_COOKIE, token.expose(), PRE_SESSION_LIFETIME);
    }
    Ok(response)
}

async fn pre_session_api(ctx: Context, State(state): State<AdminState>) -> Reply {
    let page = AuthPage::SignIn { sign_up: sign_up_open(&ctx, &state).await? };
    open_pre_session(ctx, &state, page).await
}

/// Without a mail relay nobody could receive a code, whatever the setting says.
async fn sign_up_open(ctx: &Context, state: &AdminState) -> Result<bool, ApiProblem> {
    Ok(state.smtp_configured && ctx.identity.sign_up_open().await?)
}

async fn sign_in_page(mut ctx: Context, State(state): State<AdminState>, uri: Uri) -> Reply {
    let selected = sign_in_locale(&uri);
    if let Some(locale) = selected {
        ctx.locale = locale;
    }
    let page = AuthPage::SignIn { sign_up: sign_up_open(&ctx, &state).await? };
    let mut response = open_pre_session(ctx, &state, page).await?;
    if let Some(locale) = selected {
        remember_browser_locale(&mut response, locale);
    }
    Ok(response)
}

async fn recover_page(ctx: Context, State(state): State<AdminState>) -> Reply {
    open_pre_session(ctx, &state, AuthPage::Recover).await
}

async fn email_sign_in_page(ctx: Context, State(state): State<AdminState>) -> Reply {
    open_pre_session(ctx, &state, AuthPage::EmailSignIn).await
}

async fn invitation_page(ctx: Context, State(state): State<AdminState>) -> Reply {
    if let Some(session) = &ctx.session {
        if let Some(identity) = state.identity.session(super::secret_digest(session), state.now()).await? {
            return ui::auth(&ctx.identity.providers, AuthPage::InviteExisting, identity.locale,
                Some(&csrf_token(session.expose())), Notice::None, StatusCode::OK);
        }
    }
    open_pre_session(ctx, &state, AuthPage::Invite).await
}

async fn second_factor_page(ctx: Context, State(state): State<AdminState>) -> Reply {
    if let Some(cookie) = &ctx.pre {
        if ctx.identity.has_pending_mfa(super::secret_digest(cookie), state.now()).await? {
            return ui::auth(&ctx.identity.providers, AuthPage::SecondFactor, ctx.locale,
                Some(&csrf_token(cookie.expose())), Notice::None, StatusCode::OK);
        }
    }
    Ok(ctx.status(StatusCode::UNAUTHORIZED, SIGN_IN.web))
}

fn pre_denied(ctx: &Context, csrf: &Secret, page: AuthPage, denied: Denied) -> Reply {
    ctx.deny(denied, |status| ui::auth(&ctx.identity.providers, page, ctx.locale, Some(csrf), Notice::Failure, status))
}

async fn sign_in(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, PasswordForm>) -> Reply {
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.password_sign_in(ctx.pre_auth(&guard), form.email, form.password, state.now()).await?,
    };
    let page = AuthPage::SignIn { sign_up: sign_up_open(&ctx, &state).await? };
    finish_pre_auth(&ctx, &guard, page, decision)
}

fn finish_pre_auth(ctx: &Context, guard: &PreSessionRequest, page: AuthPage, decision: Decision<SignIn>) -> Reply {
    match decision {
        Ok(outcome) => Ok(ctx.sign_in(outcome)),
        Err(denied) => pre_denied(ctx, &guard.csrf_token(), page, denied),
    }
}

async fn second_factor(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, FactorForm>) -> Reply {
    let decision = match (ctx.admit(&state).await?, form.factor()?) {
        (Some(denied), _) => Err(denied),
        (None, Some(factor)) => ctx.identity.second_factor(guard.digest, factor, state.now()).await?.map(SignIn::Authenticated),
        (None, None) => Err(Denied::Invalid),
    };
    finish_pre_auth(&ctx, &guard, AuthPage::SecondFactor, decision)
}

async fn send_reset(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, EmailForm>) -> Reply {
    send_code(ctx, state, guard, form, MailKind::ResetPassword, AuthPage::Recover).await
}

async fn send_sign_in(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, EmailForm>) -> Reply {
    send_code(ctx, state, guard, form, MailKind::EmailSignIn, AuthPage::EmailSignIn).await
}

async fn send_code(
    ctx: Context, state: AdminState, guard: PreSessionRequest, form: EmailForm, kind: MailKind, page: AuthPage,
) -> Reply {
    if ctx.admit(&state).await?.is_none() {
        ctx.identity.request_code(state.mail_queue.clone(), EmailSubject::Browser {
            pre: guard.digest, email: form.email,
        }, kind, state.now()).await?;
    }
    if ctx.api {
        Ok((StatusCode::ACCEPTED, Json(json!({"result": "accepted"}))).into_response())
    } else {
        let csrf = guard.csrf_token();
        ui::auth(&ctx.identity.providers, page, ctx.locale, Some(&csrf), Notice::CodeRequested, StatusCode::ACCEPTED)
    }
}

async fn reset(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, ResetForm>) -> Reply {
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.reset_password(guard.digest, form.code, form.password, state.now()).await?,
    };
    if let Err(denied) = decision {
        return pre_denied(&ctx, &guard.csrf_token(), AuthPage::Recover, denied);
    }
    let mut response = if ctx.api {
        StatusCode::NO_CONTENT.into_response()
    } else {
        ui::auth(&ctx.identity.providers, AuthPage::ResetDone, ctx.locale, None, Notice::None, StatusCode::OK)?
    };
    clear_cookie(&mut response, SESSION_COOKIE);
    clear_cookie(&mut response, PRE_SESSION_COOKIE);
    Ok(response)
}

async fn email_sign_in(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, CodeForm>) -> Reply {
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.email_sign_in(ctx.pre_auth(&guard), form.code, state.now()).await?,
    };
    finish_pre_auth(&ctx, &guard, AuthPage::EmailSignIn, decision)
}

async fn accept_invitation(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, NewInvitationForm>,
) -> Reply {
    if ctx.identity.invitations.is_none() {
        return Err(ApiProblem::unavailable());
    }
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.accept_invitation(InvitationInput {
            email: form.email, code: form.code,
            account: InvitationAccount::New { password: form.password, pre: guard.digest, locale: ctx.locale },
        }, state.now()).await?,
    };
    if let Err(denied) = decision {
        return pre_denied(&ctx, &guard.csrf_token(), AuthPage::Invite, denied);
    }
    let mut response = ctx.status(StatusCode::NO_CONTENT, SIGN_IN.web);
    clear_cookie(&mut response, PRE_SESSION_COOKIE);
    Ok(response)
}

async fn accept_existing(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, ExistingInvitationForm>,
) -> Reply {
    if ctx.identity.invitations.is_none() {
        return Err(ApiProblem::unavailable());
    }
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.accept_invitation(InvitationInput {
            email: form.email, code: form.code,
            account: InvitationAccount::Existing(ctx.session_digest()?),
        }, state.now()).await?,
    };
    match decision {
        Ok(grant) => {
            let mut response = ctx.status(StatusCode::NO_CONTENT, ORGANISATIONS);
            if let Some(grant) = grant {
                session_cookie(&mut response, grant);
            }
            Ok(response)
        }
        Err(denied) => ctx.deny(denied, |status| ui::auth(
            &ctx.identity.providers, AuthPage::InviteExisting, guard.identity.locale, Some(&guard.csrf_token()),
            Notice::Failure, status,
        )),
    }
}

async fn sign_up_page(ctx: Context, State(state): State<AdminState>) -> Reply {
    if !sign_up_open(&ctx, &state).await? {
        return Err(ApiProblem::not_found());
    }
    open_pre_session(ctx, &state, AuthPage::SignUp).await
}

async fn request_sign_up(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, EmailForm>,
) -> Reply {
    if !sign_up_open(&ctx, &state).await? {
        return Err(ApiProblem::not_found());
    }
    if ctx.admit(&state).await?.is_none() {
        ctx.identity
            .request_sign_up(state.mail_queue.clone(), guard.digest, ctx.client, &form.email, ctx.locale, state.now())
            .await?;
    }
    if ctx.api {
        Ok((StatusCode::ACCEPTED, Json(json!({"result": "accepted"}))).into_response())
    } else {
        let csrf = guard.csrf_token();
        ui::auth(&ctx.identity.providers, AuthPage::SignUp, ctx.locale, Some(&csrf), Notice::SignUpRequested,
            StatusCode::ACCEPTED)
    }
}

async fn sign_up(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<PreSessionRequest, SignUpForm>,
) -> Reply {
    if !sign_up_open(&ctx, &state).await? {
        return Err(ApiProblem::not_found());
    }
    let outcome = match ctx.admit(&state).await? {
        Some(denied) => Ok(Err(denied)),
        None => ctx.identity.sign_up(NewSignUp {
            email: form.email, code: form.code, password: form.password, organisation: form.organisation,
            locale: ctx.locale, pre: guard.digest, client: ctx.client,
        }, state.now()).await,
    };
    match outcome {
        Ok(Ok(())) => {
            let sign_in = if console::enabled() { CONSOLE_SIGNED_UP } else { SIGN_IN.web };
            let mut response = ctx.status(StatusCode::NO_CONTENT, sign_in);
            clear_cookie(&mut response, PRE_SESSION_COOKIE);
            Ok(response)
        }
        Ok(Err(denied)) => pre_denied(&ctx, &guard.csrf_token(), AuthPage::SignUp, denied),
        Err(Error::Validation(_)) if !ctx.api => ui::auth(&ctx.identity.providers, AuthPage::SignUp, ctx.locale,
            Some(&guard.csrf_token()), Notice::SignUpInvalid, StatusCode::UNPROCESSABLE_ENTITY),
        Err(error) => Err(error.into()),
    }
}

async fn sign_out(ctx: Context, State(state): State<AdminState>, Input(guard, _): Input<SessionRequest, Empty>) -> Reply {
    ctx.identity.logout(ctx.session_digest()?, ctx.pre.as_ref().map(super::secret_digest), state.now()).await?;
    let mut response = ctx.status(StatusCode::NO_CONTENT, SIGN_IN.web);
    clear_cookie(&mut response, SESSION_COOKIE);
    clear_cookie(&mut response, PRE_SESSION_COOKIE);
    if !ctx.api {
        remember_browser_locale(&mut response, guard.identity.locale);
    }
    Ok(response)
}

async fn load_account(ctx: &Context, state: &AdminState) -> Result<Account, ApiProblem> {
    ctx.identity.account(ctx.session_digest()?, state.now()).await?.ok_or_else(ApiProblem::unauthorized)
}

async fn account(ctx: Context, State(state): State<AdminState>, guard: SessionRequest) -> Reply {
    let account = load_account(&ctx, &state).await?;
    let csrf = guard.csrf_token();
    if ctx.api {
        Ok(Json(json!({
            "email": account.email.expose(), "email_verified": account.verified, "locale": account.locale,
            "time_zone": account.time_zone, "two_factor_enabled": account.seed.is_some(),
            "reauthenticated": guard.identity.require_recent_reauthentication(state.now()).is_ok(),
            "csrf_token": csrf.expose(),
        })).into_response())
    } else {
        let screen = AccountScreen::load(&ctx.identity, &state, account, guard.credential_digest()).await?;
        screen.render(&ctx.identity.providers, &csrf, AccountPanel::Settings(Notice::None), StatusCode::OK)
    }
}

#[derive(Serialize)]
struct Identities<'a> {
    #[serde(flatten)]
    sources: Sources<'a>,
    /// Whether a password signs this account in, or would once set.
    password_sign_in: bool,
}

/// The linked identities of the account page, for the console.
async fn account_identities(ctx: Context, State(state): State<AdminState>, _guard: SessionRequest) -> Reply {
    let account = load_account(&ctx, &state).await?;
    let linked = ctx.identity.linked_identities(account.id).await?;
    let providers = &ctx.identity.providers;
    Ok(Json(Identities {
        sources: Sources::new(providers, &linked, password::usable(&account.password)),
        password_sign_in: local_allowed(providers.local_enabled(), &account),
    })
    .into_response())
}

async fn preferences(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, PreferencesForm>,
) -> Reply {
    match ctx.identity.preferences(ctx.session_digest()?, form.locale, form.time_zone, state.now()).await? {
        Ok(()) if ctx.api => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(()) => {
            let mut response = account_panel(&ctx, &state, &guard, AccountPanel::Settings(Notice::PreferencesSaved), StatusCode::OK).await?;
            remember_browser_locale(&mut response, form.locale);
            Ok(response)
        }
        Err(_) => Err(ApiProblem::unauthorized()),
    }
}

async fn send_verification(
    ctx: Context, State(state): State<AdminState>, Input(guard, _): Input<SessionRequest, Empty>,
) -> Reply {
    if ctx.admit(&state).await?.is_none() {
        ctx.identity.request_code(state.mail_queue.clone(), EmailSubject::Session(ctx.session_digest()?),
            MailKind::VerifyEmail, state.now()).await?;
    }
    if ctx.api {
        Ok((StatusCode::ACCEPTED, Json(json!({"result": "accepted"}))).into_response())
    } else {
        account_panel(&ctx, &state, &guard, AccountPanel::Settings(Notice::CodeRequested), StatusCode::ACCEPTED).await
    }
}

async fn verify_email(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, CodeForm>) -> Reply {
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.verify_email(ctx.session_digest()?, form.code, state.now()).await?,
    };
    match decision {
        Ok(grant) => {
            let mut response = ctx.status(StatusCode::NO_CONTENT, ACCOUNT.web);
            session_cookie(&mut response, grant);
            Ok(response)
        }
        Err(denied) => account_denied(&ctx, &state, &guard, AccountPanel::Settings(Notice::Failure), denied).await,
    }
}

/// The screen that asked for reauthentication, limited to administration routes.
fn return_path(uri: &Uri) -> Option<String> {
    let (_, path) = url::form_urlencoded::parse(uri.query()?.as_bytes()).find(|(key, _)| key == "return_to")?;
    safe_return(&path).then(|| path.into_owned())
}

fn safe_return(path: &str) -> bool {
    (matches!(path, "/platform/settings" | "/platform/users" | "/platform/organisations")
        || path.starts_with("/platform/groups/")
        || path.starts_with("/platform/organisations/")
        || path.starts_with("/app/"))
        && !path.contains("//")
        && !path.contains("..")
        && path.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_'))
}

async fn reauthentication_page(ctx: Context, State(state): State<AdminState>, uri: Uri, guard: SessionRequest) -> Reply {
    let destination = return_path(&uri);
    let panel = AccountPanel::Reauthenticate(Notice::None, destination.as_deref());
    account_panel(&ctx, &state, &guard, panel, StatusCode::OK).await
}

async fn reauthenticate(
    ctx: Context, State(state): State<AdminState>, uri: Uri, Input(guard, form): Input<SessionRequest, SecurityForm>,
) -> Reply {
    let destination = return_path(&uri);
    security(ctx, state, guard, form, SecurityAction::Reauthenticate, destination.as_deref()).await
}

async fn start_totp(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, SecurityForm>,
) -> Reply {
    security(ctx, state, guard, form, SecurityAction::StartEnrolment, None).await
}

async fn disable_totp(
    ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, SecurityForm>,
) -> Reply {
    security(ctx, state, guard, form, SecurityAction::Disable, None).await
}

async fn security(
    ctx: Context, state: AdminState, guard: SessionRequest, form: SecurityForm, action: SecurityAction,
    destination: Option<&str>,
) -> Reply {
    let denied_panel = if matches!(action, SecurityAction::Reauthenticate) {
        AccountPanel::Reauthenticate(Notice::Failure, destination)
    } else {
        AccountPanel::Settings(Notice::Failure)
    };
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => {
            let password = form.password.unwrap_or_else(|| Secret::new(""));
            ctx.identity.manage_security(ctx.session_digest()?, password, form.factor.factor()?, action, state.now()).await?
        }
    };
    match decision {
        Ok(SecurityUpdate::Enrolment(seed)) if ctx.api => Ok(Json(json!({"setup_key": seed.expose()})).into_response()),
        Ok(SecurityUpdate::Enrolment(seed)) => account_panel(&ctx, &state, &guard,
            AccountPanel::Enrolment { setup: Some(&seed), notice: Notice::None }, StatusCode::OK).await,
        Ok(SecurityUpdate::Rotated(grant)) => {
            let mut response = ctx.status(StatusCode::NO_CONTENT, destination.unwrap_or(ACCOUNT.web));
            session_cookie(&mut response, grant);
            Ok(response)
        }
        Ok(SecurityUpdate::Confirmed) => Ok(ctx.status(StatusCode::NO_CONTENT, destination.unwrap_or(ACCOUNT.web))),
        Err(denied) => account_denied(&ctx, &state, &guard, denied_panel, denied).await,
    }
}

async fn confirm_totp(ctx: Context, State(state): State<AdminState>, Input(guard, form): Input<SessionRequest, TotpForm>) -> Reply {
    let decision = match ctx.admit(&state).await? {
        Some(denied) => Err(denied),
        None => ctx.identity.confirm_totp(ctx.session_digest()?, form.totp, state.now()).await?,
    };
    let (grant, codes) = match decision {
        Ok(value) => value,
        Err(denied) => return account_denied(&ctx, &state, &guard,
            AccountPanel::Enrolment { setup: None, notice: Notice::Failure }, denied).await,
    };
    let mut response = if ctx.api {
        let codes: Vec<_> = codes.iter().map(Secret::expose).collect();
        Json(json!({"recovery_codes": codes})).into_response()
    } else {
        let digest = credential_digest(grant.token.expose());
        let csrf = csrf_token(grant.token.expose());
        account_view(&ctx, &state, digest, &csrf, AccountPanel::RecoveryCodes(&codes), StatusCode::OK).await?
    };
    session_cookie(&mut response, grant);
    Ok(response)
}

async fn account_panel(
    ctx: &Context, state: &AdminState, guard: &SessionRequest, panel: AccountPanel<'_>, status: StatusCode,
) -> Reply {
    account_view(ctx, state, guard.credential_digest(), &guard.csrf_token(), panel, status).await
}

/// The account page of the session `digest`, whose CSRF token is `csrf`.
async fn account_view(
    ctx: &Context, state: &AdminState, digest: Digest, csrf: &Secret, panel: AccountPanel<'_>, status: StatusCode,
) -> Reply {
    let account = ctx.identity.account(digest, state.now()).await?.ok_or_else(ApiProblem::unauthorized)?;
    let screen = AccountScreen::load(&ctx.identity, state, account, digest).await?;
    screen.render(&ctx.identity.providers, csrf, panel, status)
}

async fn account_denied(
    ctx: &Context, state: &AdminState, guard: &SessionRequest, panel: AccountPanel<'_>, denied: Denied,
) -> Reply {
    if ctx.api {
        return ctx.deny(denied, |_| unreachable!("HTML is rendered only for browser routes"));
    }
    let account = load_account(ctx, state).await?;
    let screen = AccountScreen::load(&ctx.identity, state, account, guard.credential_digest()).await?;
    ctx.deny(denied, |status| screen.render(&ctx.identity.providers, &guard.csrf_token(), panel, status))
}
