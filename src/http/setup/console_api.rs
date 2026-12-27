//! Setup for the React console: the session, draft and submissions of `/setup`, in JSON.
//! Not served with `TWT_STATUS_CONSOLE=0`, and under the same checks as the page.

use super::forms::SetupForm;
use super::session::{Browser, BrowserAccess, SessionError};
use super::{
    apply, forget_browser, session_feedback, setup_request, url_origin, with_browser_cookie, CollectorSetupError,
    Draft, Feedback, Outcome, SetupAccessError, SetupRequest, Step, Wizard,
};
use crate::error::invalid;
use crate::http::admin::{single_header, ApiProblem, Locale, Zone, CSRF_HEADER};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde_json::{json, Value};

pub(super) const PATH: &str = "/api/v1/setup";

pub(super) fn routes() -> Router<Wizard> {
    Router::new()
        .route(PATH, get(show).post(submit))
        .route_layer(middleware::from_fn(require_https))
}

async fn require_https(mut request: Request, next: Next) -> Response {
    match setup_request(&request) {
        Ok(setup) => request.extensions_mut().insert(setup),
        Err(SetupAccessError::Origin) => return refused(SessionError::Origin),
        Err(SetupAccessError::Http(_)) => return rejected(StatusCode::FORBIDDEN, Feedback::OpenHttps),
    };
    next.run(request).await
}

async fn show(
    State(wizard): State<Wizard>,
    Extension(request): Extension<SetupRequest>,
    headers: HeaderMap,
) -> Response {
    let locale = Locale::from_accept_language(&headers);
    let origin = url_origin(&request.url);
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return configured(wizard.destination()),
        Err(_) => return refused(SessionError::Unavailable),
    }
    let draft = wizard.0.draft.lock().await;
    let browser = match wizard.0.session.visit(&headers, &origin, (wizard.0.now)()) {
        Ok(browser) => browser,
        Err(error) => return refused(error),
    };
    with_browser_cookie(Json(document(&draft, locale, &browser)).into_response(), &browser)
}

async fn submit(
    State(wizard): State<Wizard>,
    Extension(request): Extension<SetupRequest>,
    headers: HeaderMap,
    form: Result<Json<SetupForm>, JsonRejection>,
) -> Response {
    let locale = Locale::from_accept_language(&headers);
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return configured(wizard.destination()),
        Err(_) => return refused(SessionError::Unavailable),
    }
    let mut form = match form {
        Ok(Json(form)) => form,
        Err(rejection) => return ApiProblem::new(rejection.status(), "invalid_json").into_response(),
    };
    // As for every write of the console, the token travels in its header, whatever the body says.
    form.csrf_token = match single_header(&headers, CSRF_HEADER) {
        Ok(token) => token.unwrap_or_default().into(),
        Err(problem) => return problem.into_response(),
    };
    let mut draft = wizard.0.draft.lock().await;
    match apply(&wizard, &mut draft, &request, &headers, &mut form, locale).await {
        Outcome::Step => StatusCode::NO_CONTENT.into_response(),
        Outcome::Paired => forget_browser(configured("/collector")),
        Outcome::Completed(_, sign_in) => forget_browser(configured(sign_in.as_str())),
        Outcome::Refused(_, error, _) => refused(error),
        Outcome::OtherBrowser(browser) => {
            with_browser_cookie(rejected(StatusCode::FORBIDDEN, Feedback::OtherBrowser), &browser)
        }
        Outcome::Rejected(_, status, notice) => rejected(status, notice),
    }
}

/// What the page would draw. Only the browser that gave the code sees what was entered.
fn document(draft: &Draft, locale: Locale, browser: &Browser) -> Value {
    let csrf_token = browser.csrf.expose();
    if browser.access != BrowserAccess::Owner {
        return json!({
            "configured": false,
            "csrf_token": csrf_token,
            "resume": browser.access == BrowserAccess::Other,
            "step": Step::Code.name(),
            "locale": locale.code(),
        });
    }
    let review = (draft.step == Step::Review).then(|| {
        json!({
            "email": draft.email,
            "time_zone": draft.time_zone.unwrap_or(Zone::UTC).to_string(),
            "organisation": draft.organisation,
            "public_url": draft.settings.public_url.as_ref().map(url_origin),
            "trusted_proxies": draft.detected_proxy.is_none().then(|| draft.proxies()),
            "detected_proxy": draft.detected_proxy.map(|proxy| proxy.to_string()),
        })
    });
    json!({
        "configured": false,
        "csrf_token": csrf_token,
        "resume": false,
        "step": draft.step.name(),
        "furthest_step": draft.furthest_step.name(),
        "editing": draft.editing,
        "locale": draft.locale.unwrap_or(locale).code(),
        "values": draft.values(),
        "has_password": draft.admin.is_some(),
        "review": review,
    })
}

fn configured(destination: &str) -> Response {
    Json(json!({"configured": true, "destination": destination})).into_response()
}

fn refused(error: SessionError) -> Response {
    let (status, notice) = session_feedback(error);
    rejected(status, notice)
}

/// The refusal the page would show, as a problem the console words itself.
fn rejected(status: StatusCode, notice: Feedback) -> Response {
    let code = match notice {
        Feedback::Invalid(field) => return ApiProblem::from(invalid(field)).into_response(),
        Feedback::Collector(CollectorSetupError::Address) => {
            return ApiProblem::from(invalid("server_url")).into_response()
        }
        Feedback::Collector(CollectorSetupError::Code) => {
            return ApiProblem::from(invalid("pairing_code")).into_response()
        }
        Feedback::Collector(CollectorSetupError::Connection) => "setup_collector_connection",
        Feedback::Collector(CollectorSetupError::Storage) => "setup_collector_storage",
        Feedback::InvalidCode => "setup_code_invalid",
        Feedback::RateLimited(_) => "setup_rate_limited",
        Feedback::Expired => "setup_expired",
        Feedback::Forbidden => "setup_forbidden",
        Feedback::OpenHttps => "setup_https_required",
        Feedback::OtherBrowser => "setup_other_browser",
        Feedback::Unavailable => "setup_unavailable",
        Feedback::FinishFailed => "setup_finish_failed",
    };
    let mut response = ApiProblem::new(status, code).into_response();
    if let Feedback::RateLimited(wait) = notice {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(wait));
    }
    response
}
