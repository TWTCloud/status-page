//! Sign-in through an identity provider or a trusted proxy. A link starts a sign-in; a form
//! starts the round trips that need a CSRF check, and a page then moves on to the provider,
//! because the administration's `form-action 'self'` forbids redirecting a form elsewhere.
//! The console asks for the same things in JSON and is given the provider's address.

use super::super::providers::{
    proxy_name, Invitation, Linked, Purpose, Refusal, RoundTrip, Started, Unlinked, PENDING_LIFETIME,
};
use super::super::factors::SecurityAction;
use super::super::{password_signs_in, secret_digest, valid_email, Denied, Digest, SessionGrant, SignIn};
use super::ui::{self, AccountPanel, AuthPage, Destination, Notice};
use super::{
    account_denied, account_panel, account_view, safe_return, session_cookie, set_cookie, Context, Empty, FactorForm,
    Input, Paths, Reply, ACCOUNT, OIDC_INVITE, OIDC_LINK, OIDC_REAUTH, OIDC_SIGN_IN, PROXY_INVITE, PROXY_LINK,
    PROXY_SIGN_IN, SIGN_IN, UNLINK,
};
use crate::crypto::Secret;
use crate::http::admin::{
    csrf_token, AdminState, ApiProblem, PreSessionRequest, SessionRequest, PRE_SESSION_COOKIE,
};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

pub(super) const PENDING_COOKIE: &str = "__Host-sp_oidc";
const CALLBACK: &str = "/app/sign-in/oidc/{provider}/callback";

pub(super) fn routes() -> Router<AdminState> {
    let router = Router::new()
        .route(OIDC_SIGN_IN.web, get(start_sign_in))
        .route(OIDC_SIGN_IN.api, post(start_sign_in_api))
        .route(PROXY_SIGN_IN, post(proxy_sign_in))
        .route(PROXY_INVITE, post(proxy_invitation))
        .route(PROXY_LINK, post(proxy_link))
        .route(CALLBACK, get(callback));
    let routes: [(Paths, MethodRouter<AdminState>); 4] = [
        (OIDC_INVITE, post(start_invitation)),
        (OIDC_LINK, post(start_link)),
        (UNLINK, post(unlink)),
        (OIDC_REAUTH, post(start_reauthentication)),
    ];
    routes
        .into_iter()
        .fold(router, |router, (paths, handler)| {
            router.route(paths.web, handler.clone()).route(paths.api, handler)
        })
        .route_layer(middleware::from_fn(query_on_callback_only))
}

/// The provider answers on the callback with a query string; no other route takes one.
async fn query_on_callback_only(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let callback = path.starts_with("/app/sign-in/oidc/") && path.ends_with("/callback");
    if request.uri().query().is_some() && !callback {
        return ApiProblem::bad_request("identity_query_not_supported").into_response();
    }
    next.run(request).await
}

/// The names one-auth accepts for a provider, checked before one reaches a log line or a URL.
fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn callback_url(state: &AdminState, provider: &str) -> Result<String, ApiProblem> {
    let origin = state.public_url()?.origin().ascii_serialization();
    Ok(format!("{origin}{}", CALLBACK.replace("{provider}", provider)))
}

#[derive(Deserialize)]
struct InvitationForm {
    email: String,
    code: Secret,
}

#[derive(Deserialize)]
struct UnlinkForm {
    identity: i64,
}

/// The account's credentials, which a link needs unless the session reauthenticated recently.
#[derive(Deserialize)]
struct LinkForm {
    password: Option<Secret>,
    #[serde(flatten)]
    factor: FactorForm,
}

#[derive(Deserialize)]
struct ReauthenticationForm {
    return_to: Option<String>,
}

fn round_trip_notice(trip: RoundTrip) -> (Notice, StatusCode) {
    match trip {
        RoundTrip::Unknown => (Notice::ProviderUnknown, StatusCode::NOT_FOUND),
        RoundTrip::Expired => (Notice::ExternalExpired, StatusCode::BAD_REQUEST),
        RoundTrip::Unreachable => (Notice::ExternalUnreachable, StatusCode::BAD_GATEWAY),
        RoundTrip::Denied => (Notice::ExternalDenied, StatusCode::FORBIDDEN),
        RoundTrip::Invalid => (Notice::ExternalInvalid, StatusCode::BAD_REQUEST),
        RoundTrip::NotReauthenticated => (Notice::NotReauthenticated, StatusCode::FORBIDDEN),
    }
}

fn linked_notice(linked: Linked) -> Option<(Notice, StatusCode)> {
    match linked {
        Linked::Done => None,
        Linked::Already => Some((Notice::LinkAlready, StatusCode::OK)),
        Linked::Taken => Some((Notice::LinkTaken, StatusCode::CONFLICT)),
    }
}

/// A sign-in that did not open a session.
fn refused(ctx: &Context, notice: Notice, status: StatusCode) -> Reply {
    if ctx.api {
        return Err(ApiProblem::new(status, notice.code()));
    }
    ui::auth(
        &ctx.identity.providers,
        AuthPage::Refused,
        ctx.locale,
        None,
        notice,
        status,
    )
}

/// The page that moves on to the provider, or its address for the console, with the cookie that
/// binds the round trip to the browser.
fn continue_to(ctx: &Context, provider: &str, url: &str, token: &Secret) -> Reply {
    let mut response = if ctx.api {
        Json(json!({ "url": url })).into_response()
    } else {
        let label = ctx
            .identity
            .providers
            .entry(provider)
            .map_or(provider, |entry| entry.label.as_str());
        ui::auth_continue(&ctx.identity.providers, ctx.locale, Destination { label, url })?
    };
    pending_cookie(&mut response, token);
    Ok(response)
}

/// Back to a console screen, with the code of the refusal for it to explain.
fn console_redirect(screen: &str, refusal: Option<Notice>) -> Response {
    let query = refusal.map_or_else(String::new, |notice| format!("?notice={}", notice.code()));
    Redirect::to(&format!("/console/#{screen}{query}")).into_response()
}

/// A console screen, named by what follows `#` in its address.
fn safe_screen(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_'))
}

/// An account request that was refused: the account page with the message, or its code.
async fn account_refusal(
    ctx: &Context,
    state: &AdminState,
    guard: &SessionRequest,
    panel: AccountPanel<'_>,
    status: StatusCode,
) -> Reply {
    if ctx.api {
        return Err(ApiProblem::new(status, panel.notice().code()));
    }
    account_panel(ctx, state, guard, panel, status).await
}

fn pending_cookie(response: &mut Response, token: &Secret) {
    set_cookie(
        response,
        PENDING_COOKIE,
        token.expose(),
        PENDING_LIFETIME.as_secs() as i64,
    );
}

/// Any site can make a browser load the sign-in link, from an image for instance, and spend the
/// quota of its address: only a navigation from this site, or one the person started, begins a
/// round trip. Browsers that do not send `Sec-Fetch-Site` are let through.
fn from_this_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .is_none_or(|site| site == "same-origin" || site == "none")
}

async fn start_sign_in(
    ctx: Context,
    State(state): State<AdminState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
) -> Reply {
    if !from_this_site(&headers) {
        return Ok(Redirect::to(SIGN_IN.web).into_response());
    }
    begin_sign_in(&ctx, &state, &provider).await
}

/// The console starts the round trip with a request, which carries the CSRF token that the link of
/// the sign-in page cannot.
async fn start_sign_in_api(
    ctx: Context,
    State(state): State<AdminState>,
    Path(provider): Path<String>,
    Input(_, Empty {}): Input<PreSessionRequest, Empty>,
) -> Reply {
    begin_sign_in(&ctx, &state, &provider).await
}

async fn begin_sign_in(ctx: &Context, state: &AdminState, provider: &str) -> Reply {
    if !valid_name(provider) {
        return refused(ctx, Notice::ProviderUnknown, StatusCode::NOT_FOUND);
    }
    let admitted = ctx.identity.admit_round_trip(ctx.client, state.now()).await?;
    if let Some(denied) = admitted {
        return ctx.deny(denied, |status| refused(ctx, Notice::Failure, status));
    }
    let callback = callback_url(state, provider)?;
    let started = Started {
        purpose: Purpose::SignIn { invitation: None },
        console: ctx.api,
    };
    match ctx.identity.providers.begin(provider, &callback, None, started).await {
        Ok((url, token)) => {
            let mut response = if ctx.api {
                Json(json!({ "url": url })).into_response()
            } else {
                Redirect::to(&url).into_response()
            };
            pending_cookie(&mut response, &token);
            Ok(response)
        }
        Err(trip) => {
            let (notice, status) = round_trip_notice(trip);
            refused(ctx, notice, status)
        }
    }
}

fn invitation(form: InvitationForm) -> Option<Invitation> {
    Some(Invitation {
        email: valid_email(&form.email)?,
        code: secret_digest(&form.code),
    })
}

async fn start_invitation(
    ctx: Context,
    State(state): State<AdminState>,
    Path(provider): Path<String>,
    Input(_, form): Input<PreSessionRequest, InvitationForm>,
) -> Reply {
    if !valid_name(&provider) {
        return refused(&ctx, Notice::ProviderUnknown, StatusCode::NOT_FOUND);
    }
    if let Some(denied) = ctx.admit(&state).await? {
        return ctx.deny(denied, |status| refused(&ctx, Notice::Failure, status));
    }
    let Some(invitation) = invitation(form) else {
        return refused(&ctx, Notice::ExternalInvitation, StatusCode::UNPROCESSABLE_ENTITY);
    };
    let callback = callback_url(&state, &provider)?;
    let started = Started {
        purpose: Purpose::SignIn {
            invitation: Some(invitation),
        },
        console: ctx.api,
    };
    match ctx.identity.providers.begin(&provider, &callback, None, started).await {
        Ok((url, token)) => continue_to(&ctx, &provider, &url, &token),
        Err(trip) => {
            let (notice, status) = round_trip_notice(trip);
            refused(&ctx, notice, status)
        }
    }
}

async fn proxy_sign_in(
    ctx: Context,
    State(state): State<AdminState>,
    headers: HeaderMap,
    Input(_, Empty {}): Input<PreSessionRequest, Empty>,
) -> Reply {
    proxy_session(&ctx, &state, &headers, None).await
}

async fn proxy_invitation(
    ctx: Context,
    State(state): State<AdminState>,
    headers: HeaderMap,
    Input(_, form): Input<PreSessionRequest, InvitationForm>,
) -> Reply {
    let Some(invitation) = invitation(form) else {
        return refused(&ctx, Notice::ExternalInvitation, StatusCode::UNPROCESSABLE_ENTITY);
    };
    proxy_session(&ctx, &state, &headers, Some(invitation)).await
}

async fn proxy_session(
    ctx: &Context,
    state: &AdminState,
    headers: &HeaderMap,
    invitation: Option<Invitation>,
) -> Reply {
    if let Some(denied) = ctx.admit(state).await? {
        return ctx.deny(denied, |status| refused(ctx, Notice::Failure, status));
    }
    match ctx.identity.providers.proxy_identity(ctx.peer, headers).await {
        Ok(Some(identity)) => open_session(ctx, state, proxy_name(&identity).to_owned(), identity, invitation).await,
        Ok(None) => refused(ctx, Notice::ProxyMissing, StatusCode::UNAUTHORIZED),
        Err(trip) => {
            let (notice, status) = round_trip_notice(trip);
            refused(ctx, notice, status)
        }
    }
}

async fn open_session(
    ctx: &Context,
    state: &AdminState,
    provider: String,
    identity: one_auth::Identity,
    invitation: Option<Invitation>,
) -> Reply {
    match external_grant(ctx, state, provider, identity, invitation).await? {
        Ok(grant) => Ok(ctx.sign_in(SignIn::Authenticated(grant))),
        Err(notice) => refused(ctx, notice, StatusCode::FORBIDDEN),
    }
}

/// A session for the person a provider or the proxy named, or why they are refused one.
async fn external_grant(
    ctx: &Context,
    state: &AdminState,
    provider: String,
    identity: one_auth::Identity,
    invitation: Option<Invitation>,
) -> Result<Result<SessionGrant, Notice>, ApiProblem> {
    let previous = ctx.session.as_ref().map(secret_digest);
    let invited = invitation.is_some();
    let outcome = ctx
        .identity
        .sign_in_external(
            previous,
            provider.clone(),
            identity,
            invitation,
            ctx.locale,
            state.now(),
        )
        .await?;
    Ok(outcome.map_err(|refusal| {
        tracing::info!(event = "external_sign_in", provider, invited, refusal = ?refusal);
        match refusal {
            Refusal::Unknown => Notice::ExternalUnknown,
            Refusal::Invitation => Notice::ExternalInvitation,
            Refusal::ExistingAccount => Notice::ExternalExisting,
        }
    }))
}

/// Ends every round trip, successful or not: the pending login is used once, and its cookie goes.
async fn callback(ctx: Context, State(state): State<AdminState>, Path(provider): Path<String>, uri: Uri) -> Reply {
    let mut response = if valid_name(&provider) {
        finish(&ctx, &state, provider, uri.query().unwrap_or_default()).await?
    } else {
        refused(&ctx, Notice::ProviderUnknown, StatusCode::NOT_FOUND)?
    };
    super::clear_cookie(&mut response, PENDING_COOKIE);
    Ok(response)
}

async fn finish(ctx: &Context, state: &AdminState, provider: String, query: &str) -> Reply {
    match ctx
        .identity
        .providers
        .finish(&provider, ctx.pending.as_ref(), query)
        .await
    {
        Ok((login, Started { purpose, console })) => match purpose {
            Purpose::SignIn { invitation } if console => {
                match external_grant(ctx, state, provider, login.identity, invitation).await? {
                    Ok(grant) => {
                        let mut response = console_redirect("/", None);
                        session_cookie(&mut response, grant);
                        super::clear_cookie(&mut response, PRE_SESSION_COOKIE);
                        Ok(response)
                    }
                    Err(notice) => Ok(console_redirect("/sign-in", Some(notice))),
                }
            }
            Purpose::SignIn { invitation } => open_session(ctx, state, provider, login.identity, invitation).await,
            Purpose::Link { session } => {
                if ctx.session.as_ref().map(secret_digest) != Some(session) {
                    return expired_link(ctx, console);
                }
                let linked = ctx
                    .identity
                    .link_external(session, provider, login.identity, state.now())
                    .await?;
                match linked.map(linked_notice) {
                    Ok(None) if console => Ok(console_redirect("/account", None)),
                    Ok(None) => Ok(Redirect::to(ACCOUNT.web).into_response()),
                    Ok(Some((notice, _))) if console => Ok(console_redirect("/account", Some(notice))),
                    Ok(Some((notice, status))) => {
                        in_account(ctx, state, session, AccountPanel::Settings(notice), status).await
                    }
                    Err(_) => expired_link(ctx, console),
                }
            }
            Purpose::Reauthenticate { session, return_to } => {
                if ctx.session.as_ref().map(secret_digest) != Some(session) {
                    return expired_link(ctx, console);
                }
                let decision = if login.reauthenticated {
                    ctx.identity
                        .reauthenticate_external(session, login.identity, state.now())
                        .await?
                } else {
                    Err(Denied::Invalid)
                };
                match decision {
                    Ok(grant) => {
                        let mut response = if console {
                            console_redirect(return_to.as_deref().unwrap_or("/account"), None)
                        } else {
                            Redirect::to(return_to.as_deref().unwrap_or(ACCOUNT.web)).into_response()
                        };
                        session_cookie(&mut response, grant);
                        Ok(response)
                    }
                    Err(_) if console => Ok(console_redirect("/account", Some(Notice::NotReauthenticated))),
                    Err(_) => {
                        let panel = AccountPanel::Reauthenticate(Notice::NotReauthenticated, return_to.as_deref());
                        in_account(ctx, state, session, panel, StatusCode::FORBIDDEN).await
                    }
                }
            }
        },
        Err((trip, started)) => {
            let (notice, status) = round_trip_notice(trip);
            match started {
                Some(Started {
                    purpose: Purpose::SignIn { .. },
                    console: true,
                }) => Ok(console_redirect("/sign-in", Some(notice))),
                Some(Started { console: true, .. }) => Ok(console_redirect("/account", Some(notice))),
                Some(Started {
                    purpose: Purpose::Link { session },
                    ..
                }) => in_account(ctx, state, session, AccountPanel::Settings(notice), status).await,
                Some(Started {
                    purpose: Purpose::Reauthenticate { session, return_to },
                    ..
                }) => {
                    let panel = AccountPanel::Reauthenticate(notice, return_to.as_deref());
                    in_account(ctx, state, session, panel, status).await
                }
                Some(Started {
                    purpose: Purpose::SignIn { .. },
                    ..
                })
                | None => refused(ctx, notice, status),
            }
        }
    }
}

/// A link or a confirmation that came back to a browser signed out, or signed in as someone else.
fn expired_link(ctx: &Context, console: bool) -> Reply {
    if console {
        return Ok(console_redirect("/account", Some(Notice::ExternalExpired)));
    }
    refused(ctx, Notice::ExternalExpired, StatusCode::UNAUTHORIZED)
}

/// The account page of the session that started a round trip, while this browser still holds it.
async fn in_account(
    ctx: &Context,
    state: &AdminState,
    session: Digest,
    panel: AccountPanel<'_>,
    status: StatusCode,
) -> Reply {
    match ctx.session.as_ref().filter(|cookie| secret_digest(cookie) == session) {
        Some(cookie) => account_view(ctx, state, session, &csrf_token(cookie.expose()), panel, status).await,
        None => refused(ctx, Notice::ExternalExpired, StatusCode::UNAUTHORIZED),
    }
}

/// A session alone never adds a way to sign in, or a stolen one could plant its own: linking takes
/// the account's password and second factor. Only an account with neither a password it signs in
/// with nor a second factor may rely on a confirmation from the last five minutes, which can have
/// taken less than both. Gives the answer that refuses, or nothing once confirmed.
async fn unconfirmed(
    ctx: &Context,
    state: &AdminState,
    guard: &SessionRequest,
    form: LinkForm,
) -> Result<Option<Response>, ApiProblem> {
    let session = guard.credential_digest();
    if guard.identity.recently_reauthenticated(state.now()) {
        let account = ctx.identity.account(session, state.now()).await?.ok_or_else(ApiProblem::unauthorized)?;
        if !password_signs_in(ctx.identity.providers.local_enabled(), &account) && account.seed.is_none() {
            return Ok(None);
        }
    }
    let Some(password) = form.password.filter(|password| !password.expose().is_empty()) else {
        let panel = AccountPanel::Settings(Notice::LinkNotFresh);
        return account_refusal(ctx, state, guard, panel, StatusCode::FORBIDDEN)
            .await
            .map(Some);
    };
    let factor = form.factor.factor()?;
    let decision = match ctx.admit(state).await? {
        Some(denied) => Err(denied),
        None => {
            ctx.identity
                .manage_security(session, password, factor, SecurityAction::ConfirmLink, state.now())
                .await?
        }
    };
    match decision {
        Ok(_) => Ok(None),
        Err(denied) => account_denied(ctx, state, guard, AccountPanel::Settings(Notice::Failure), denied)
            .await
            .map(Some),
    }
}

async fn start_link(
    ctx: Context,
    State(state): State<AdminState>,
    Path(provider): Path<String>,
    Input(guard, form): Input<SessionRequest, LinkForm>,
) -> Reply {
    let session = guard.credential_digest();
    let (notice, status) = if !valid_name(&provider) || ctx.identity.providers.entry(&provider).is_none() {
        (Notice::ProviderUnknown, StatusCode::NOT_FOUND)
    } else if let Some(refusal) = unconfirmed(&ctx, &state, &guard, form).await? {
        return Ok(refusal);
    } else {
        let callback = callback_url(&state, &provider)?;
        let started = Started {
            purpose: Purpose::Link { session },
            console: ctx.api,
        };
        match ctx.identity.providers.begin(&provider, &callback, None, started).await {
            Ok((url, token)) => return continue_to(&ctx, &provider, &url, &token),
            Err(trip) => round_trip_notice(trip),
        }
    };
    account_refusal(&ctx, &state, &guard, AccountPanel::Settings(notice), status).await
}

async fn proxy_link(
    ctx: Context,
    State(state): State<AdminState>,
    headers: HeaderMap,
    Input(guard, form): Input<SessionRequest, LinkForm>,
) -> Reply {
    if let Some(refusal) = unconfirmed(&ctx, &state, &guard, form).await? {
        return Ok(refusal);
    }
    let session = guard.credential_digest();
    let (notice, status) = match ctx.identity.providers.proxy_identity(ctx.peer, &headers).await {
        Ok(Some(identity)) => {
            let provider = proxy_name(&identity).to_owned();
            match ctx
                .identity
                .link_external(session, provider, identity, state.now())
                .await?
                .map(linked_notice)
            {
                Ok(None) if ctx.api => return Ok(Json(json!({"result": "linked"})).into_response()),
                Ok(None) => return Ok(Redirect::to(ACCOUNT.web).into_response()),
                Ok(Some((Notice::LinkAlready, _))) if ctx.api => {
                    return Ok(Json(json!({"result": "already_linked"})).into_response())
                }
                Ok(Some(failure)) => failure,
                Err(_) => return Err(ApiProblem::unauthorized()),
            }
        }
        // The console would read a 401 as the end of its session.
        Ok(None) if ctx.api => (Notice::ProxyMissing, StatusCode::FORBIDDEN),
        Ok(None) => (Notice::ProxyMissing, StatusCode::UNAUTHORIZED),
        Err(trip) => round_trip_notice(trip),
    };
    account_refusal(&ctx, &state, &guard, AccountPanel::Settings(notice), status).await
}

async fn unlink(
    ctx: Context,
    State(state): State<AdminState>,
    Input(guard, form): Input<SessionRequest, UnlinkForm>,
) -> Reply {
    let session = guard.credential_digest();
    match ctx
        .identity
        .unlink_external(session, form.identity, state.now())
        .await?
    {
        Ok(Unlinked::Done) => Ok(ctx.status(StatusCode::NO_CONTENT, ACCOUNT.web)),
        Ok(Unlinked::LastWay) => {
            let panel = AccountPanel::Settings(Notice::UnlinkLast);
            account_refusal(&ctx, &state, &guard, panel, StatusCode::CONFLICT).await
        }
        Err(_) => Err(ApiProblem::unauthorized()),
    }
}

async fn start_reauthentication(
    ctx: Context,
    State(state): State<AdminState>,
    Path(provider): Path<String>,
    Input(guard, form): Input<SessionRequest, ReauthenticationForm>,
) -> Reply {
    let session = guard.credential_digest();
    let return_to = form
        .return_to
        .filter(|path| if ctx.api { safe_screen(path) } else { safe_return(path) });
    let capable = valid_name(&provider)
        && ctx
            .identity
            .providers
            .entry(&provider)
            .is_some_and(|entry| entry.reauthenticates);
    let subject = if capable {
        ctx.identity
            .linked_subject(session, provider.clone(), state.now())
            .await?
    } else {
        None
    };
    let (notice, status) = match subject {
        None => (Notice::NotReauthenticated, StatusCode::FORBIDDEN),
        Some(subject) => {
            let callback = callback_url(&state, &provider)?;
            let started = Started {
                purpose: Purpose::Reauthenticate {
                    session,
                    return_to: return_to.clone(),
                },
                console: ctx.api,
            };
            match ctx
                .identity
                .providers
                .begin(&provider, &callback, Some(subject), started)
                .await
            {
                Ok((url, token)) => return continue_to(&ctx, &provider, &url, &token),
                Err(trip) => round_trip_notice(trip),
            }
        }
    };
    let panel = AccountPanel::Reauthenticate(notice, return_to.as_deref());
    account_refusal(&ctx, &state, &guard, panel, status).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_names_follow_one_auth() {
        assert!(valid_name("keycloak"));
        assert!(valid_name("corp-sso-2"));
        assert!(!valid_name(""));
        assert!(!valid_name("Keycloak"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(&"a".repeat(33)));
    }

    #[test]
    fn callback_route_names_the_provider() {
        assert_eq!(
            CALLBACK.replace("{provider}", "keycloak"),
            "/app/sign-in/oidc/keycloak/callback"
        );
    }
}
