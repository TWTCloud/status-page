use super::{detail, list, set_quota, set_sign_up, set_suspended, set_target_policy, Organisation};
use crate::error::{invalid, Result as Parsed};
use crate::http::admin::identity::SignUp;
use crate::http::admin::status_admin::StatusSection;
use crate::http::admin::{
    access::workspace_navigation, AdminState, ApiProblem, AppShell, BrowserForm, Locale, NavigationLink, PageSize,
    SessionRequest, Shell,
};
use crate::store::quotas::{Quota, Usage};
use crate::target_policy::TargetPolicy;
use askama::Template;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

const ORGANISATIONS: &str = "/platform/organisations";
const HOME: &str = "/app/organisations";
/// Proposed until an administrator saves other values. The operator decides.
const SUGGESTED: Quota = Quota {
    max_monitors: Some(10),
    max_pages: Some(1),
    max_collectors: Some(0),
    min_interval_s: Some(300),
    max_emails_per_day: Some(50),
};
type Reply = Result<Response, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(ORGANISATIONS, get(index))
        .route("/platform/organisations/{id}", get(show))
        .route("/platform/organisations/{id}/quota", post(save_quota))
        .route("/platform/organisations/{id}/suspend", post(suspend))
        .route("/platform/organisations/{id}/resume", post(resume))
        .route("/platform/sign-up", post(save_sign_up))
        .route("/platform/target-policy", post(save_target_policy))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    QuotaSaved,
    Suspended,
    Resumed,
    SignUpSaved,
    TargetPolicySaved,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::QuotaSaved => "platform.organisations.notice.quota_saved",
            Self::Suspended => "platform.organisations.notice.suspended",
            Self::Resumed => "platform.organisations.notice.resumed",
            Self::SignUpSaved => "platform.organisations.notice.sign_up_saved",
            Self::TargetPolicySaved => "platform.organisations.notice.target_policy_saved",
        }
    }

    fn redirect(self, path: &str) -> Response {
        let code = self
            .key()
            .rsplit('.')
            .next()
            .expect("notice key contains its query value");
        Redirect::to(&format!("{path}?notice={code}")).into_response()
    }
}

#[derive(Deserialize, Default)]
struct PageQuery {
    notice: Option<Notice>,
    after: Option<i64>,
}

fn page_query(uri: &Uri) -> Result<PageQuery, ApiProblem> {
    serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_parameters"))
}

/// The limits as typed. An empty field is no limit.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Limits {
    max_monitors: String,
    max_pages: String,
    max_collectors: String,
    min_interval_s: String,
    max_emails_per_day: String,
}

impl Limits {
    fn quota(&self) -> Parsed<Quota> {
        let limit = |field, value: &str| match value.trim() {
            "" => Ok(None),
            value => value.parse().map(Some).map_err(|_| invalid(field)),
        };
        Ok(Quota {
            max_monitors: limit("max_monitors", &self.max_monitors)?,
            max_pages: limit("max_pages", &self.max_pages)?,
            max_collectors: limit("max_collectors", &self.max_collectors)?,
            min_interval_s: limit("min_interval_s", &self.min_interval_s)?,
            max_emails_per_day: limit("max_emails_per_day", &self.max_emails_per_day)?,
        })
    }
}

impl From<Quota> for Limits {
    fn from(quota: Quota) -> Self {
        let typed = |limit: Option<u32>| limit.map(|limit| limit.to_string()).unwrap_or_default();
        Self {
            max_monitors: typed(quota.max_monitors),
            max_pages: typed(quota.max_pages),
            max_collectors: typed(quota.max_collectors),
            min_interval_s: typed(quota.min_interval_s),
            max_emails_per_day: typed(quota.max_emails_per_day),
        }
    }
}

#[derive(Deserialize)]
struct SignUpForm {
    open: Option<String>,
    #[serde(flatten)]
    limits: Limits,
}

/// The target policy as typed, one network a line.
#[derive(Clone, Deserialize)]
struct TargetPolicyForm {
    enabled: Option<String>,
    denied_networks: String,
}

impl TargetPolicyForm {
    fn policy(&self) -> Parsed<TargetPolicy> {
        TargetPolicy::parse(self.enabled.is_some(), self.denied_networks.split_whitespace())
    }
}

/// The target policy as displayed.
struct PolicyFields {
    enabled: bool,
    networks: String,
    error: Option<&'static str>,
}

#[derive(Deserialize)]
struct Empty {}

/// A limit in either form, with what is used now when there is an organisation.
struct LimitField {
    name: &'static str,
    label: &'static str,
    value: String,
    used: Option<String>,
    min: u32,
    max: u32,
    error: Option<&'static str>,
}

fn limit_fields(
    locale: Locale,
    limits: Limits,
    usage: Option<&Usage>,
    problem: Option<&ApiProblem>,
) -> [LimitField; 5] {
    let refused = problem.and_then(ApiProblem::field);
    let field = |name: &'static str,
                 label: &'static str,
                 value: String,
                 used: Option<String>,
                 (min, max): (u32, u32),
                 error: &'static str| LimitField {
        name,
        label: locale.text(label),
        error: (refused == Some(name)).then(|| {
            locale.text(if value.trim().is_empty() {
                "platform.organisations.error.required"
            } else {
                error
            })
        }),
        value,
        used,
        min,
        max,
    };
    let count = "platform.organisations.error.count";
    let counts = (0, u32::MAX);
    [
        field(
            "max_monitors",
            "platform.organisations.max_monitors",
            limits.max_monitors,
            usage.map(|usage| usage.monitors.to_string()),
            counts,
            count,
        ),
        field(
            "max_pages",
            "platform.organisations.max_pages",
            limits.max_pages,
            usage.map(|usage| usage.pages.to_string()),
            counts,
            count,
        ),
        field(
            "max_collectors",
            "platform.organisations.max_collectors",
            limits.max_collectors,
            usage.map(|usage| usage.collectors.to_string()),
            counts,
            count,
        ),
        field(
            "min_interval_s",
            "platform.organisations.min_interval",
            limits.min_interval_s,
            usage
                .and_then(|usage| usage.fastest_interval_s)
                .map(|seconds| seconds.to_string()),
            (20, 86_400),
            "platform.organisations.error.interval",
        ),
        field(
            "max_emails_per_day",
            "platform.organisations.max_emails",
            limits.max_emails_per_day,
            usage.map(|usage| usage.emails_today.to_string()),
            counts,
            count,
        ),
    ]
}

/// A refused command, redisplayed with what was typed.
struct Refused<'a> {
    problem: &'a ApiProblem,
    typed: Typed,
}

#[derive(Clone)]
enum Typed {
    Nothing,
    Quota(Limits),
    SignUp { open: bool, limits: Limits },
    TargetPolicy(TargetPolicyForm),
}

/// The message of a refusal that belongs to no field.
fn explain(locale: Locale, problem: &ApiProblem) -> Option<&'static str> {
    if problem.field().is_some() {
        return None;
    }
    Some(locale.text(match problem.code() {
        "reauthentication_required" => "access.reauthentication_note",
        "sign_up_needs_mail" => "platform.organisations.error.needs_mail",
        "sign_up_needs_local_sign_in" => "platform.organisations.error.needs_local_sign_in",
        _ => "platform.organisations.error.failed",
    }))
}

#[derive(Template)]
#[template(path = "admin/platform/organisations.html")]
struct Index<'a> {
    shell: AppShell<'a>,
    organisations: &'a [Organisation],
    next: Option<i64>,
    paged: bool,
    notice: Option<&'a str>,
    error: Option<&'a str>,
    open: bool,
    fields: &'a [LimitField],
    policy: &'a PolicyFields,
    /// Whether the policy is on, whatever the form shows.
    protected: bool,
    fresh: bool,
    reauth: &'a str,
}

impl Index<'_> {
    fn monitors(&self, organisation: &Organisation) -> String {
        against(organisation.usage.monitors, organisation.quota.max_monitors)
    }

    fn pages(&self, organisation: &Organisation) -> String {
        against(organisation.usage.pages, organisation.quota.max_pages)
    }

    fn collectors(&self, organisation: &Organisation) -> String {
        against(organisation.usage.collectors, organisation.quota.max_collectors)
    }
}

fn against(used: i64, limit: Option<u32>) -> String {
    limit.map_or_else(|| used.to_string(), |limit| format!("{used} / {limit}"))
}

#[derive(Template)]
#[template(path = "admin/platform/organisation.html")]
struct Screen<'a> {
    shell: AppShell<'a>,
    organisation: &'a Organisation,
    root: &'a str,
    notice: Option<&'a str>,
    error: Option<&'a str>,
    fields: &'a [LimitField],
    fresh: bool,
    reauth: &'a str,
}

async fn index(State(state): State<AdminState>, session: SessionRequest, uri: Uri) -> Reply {
    render_index(&state, &session, page_query(&uri)?, None).await
}

async fn show(State(state): State<AdminState>, session: SessionRequest, Path(id): Path<i64>, uri: Uri) -> Reply {
    render_organisation(&state, &session, id, page_query(&uri)?.notice, None).await
}

async fn render_index(
    state: &AdminState,
    session: &SessionRequest,
    query: PageQuery,
    refused: Option<Refused<'_>>,
) -> Reply {
    let page = list(state, session, query.after, PageSize::default()).await?;
    let locale = session.identity.locale;
    let problem = refused.as_ref().map(|refused| refused.problem);
    let status = problem.map_or(StatusCode::OK, ApiProblem::status);
    let error = problem.and_then(|problem| explain(locale, problem));
    let stored = if page.sign_up == SignUp::default() {
        SUGGESTED
    } else {
        page.sign_up.quota
    };
    let mut open = page.sign_up.open;
    let mut limits = Limits::from(stored);
    let networks = page.target_policy.denied_networks.iter().map(ToString::to_string);
    let mut policy = PolicyFields {
        enabled: page.target_policy.enabled,
        networks: networks.collect::<Vec<_>>().join("\n"),
        error: None,
    };
    match refused.as_ref().map(|refused| refused.typed.clone()) {
        Some(Typed::SignUp {
            open: typed_open,
            limits: typed,
        }) => (open, limits) = (typed_open, typed),
        Some(Typed::TargetPolicy(typed)) => {
            policy = PolicyFields {
                enabled: typed.enabled.is_some(),
                networks: typed.denied_networks,
                error: problem
                    .and_then(ApiProblem::field)
                    .map(|_| locale.text("platform.organisations.error.networks")),
            };
        }
        Some(Typed::Nothing | Typed::Quota(_)) | None => {}
    }
    let fields = limit_fields(locale, limits, None, problem);
    let fresh = session.identity.require_recent_reauthentication(state.now()).is_ok();
    let reauth = format!("/app/account/reauthenticate?return_to={ORGANISATIONS}");
    with_shell(state, session, None, status, |shell| {
        Index {
            shell,
            organisations: &page.items,
            next: page.next_after,
            paged: query.after.is_some(),
            notice: query.notice.map(|notice| locale.text(notice.key())),
            error,
            open,
            fields: &fields,
            policy: &policy,
            protected: page.target_policy.enabled,
            fresh,
            reauth: &reauth,
        }
        .render()
    })
    .await
}

async fn render_organisation(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    notice: Option<Notice>,
    refused: Option<Refused<'_>>,
) -> Reply {
    let organisation = detail(state, session, id).await?;
    let locale = session.identity.locale;
    let problem = refused.as_ref().map(|refused| refused.problem);
    let status = problem.map_or(StatusCode::OK, ApiProblem::status);
    let error = problem.and_then(|problem| explain(locale, problem));
    let limits = match refused.as_ref().map(|refused| refused.typed.clone()) {
        Some(Typed::Quota(limits)) => limits,
        _ => organisation.quota.into(),
    };
    let fields = limit_fields(locale, limits, Some(&organisation.usage), problem);
    let root = format!("{ORGANISATIONS}/{id}");
    let reauth = format!("/app/account/reauthenticate?return_to={root}");
    let fresh = session.identity.require_recent_reauthentication(state.now()).is_ok();
    let current = (root.as_str(), organisation.name.as_str());
    with_shell(state, session, Some(current), status, |shell| {
        Screen {
            shell,
            organisation: &organisation,
            root: &root,
            notice: notice.map(|notice| locale.text(notice.key())),
            error,
            fields: &fields,
            fresh,
            reauth: &reauth,
        }
        .render()
    })
    .await
}

async fn with_shell(
    state: &AdminState,
    session: &SessionRequest,
    organisation: Option<(&str, &str)>,
    status: StatusCode,
    render: impl FnOnce(AppShell<'_>) -> askama::Result<String>,
) -> Reply {
    let locale = session.identity.locale;
    let csrf = session.csrf_token();
    // Reached from the accounts screen, which stays the current entry of the menu.
    let navigation = workspace_navigation(
        state,
        session.identity.account_id,
        session.credential_digest(),
        session.identity.platform_admin,
        locale,
        Some(StatusSection::PlatformUsers),
    )
    .await?;
    let title = locale.text("platform.organisations.title");
    let mut breadcrumbs = vec![NavigationLink {
        href: ORGANISATIONS,
        label: title,
        current: organisation.is_none(),
    }];
    breadcrumbs.extend(organisation.map(|(href, label)| NavigationLink {
        href,
        label,
        current: true,
    }));
    let html = render(AppShell {
        page: Shell {
            locale,
            title: organisation.map_or(title, |(_, name)| name),
            home_href: HOME,
            csrf_token: Some(csrf.expose()),
        },
        navigation: &navigation,
        breadcrumbs: &breadcrumbs,
        account: Some(NavigationLink {
            href: "/app/account",
            label: locale.text("nav.account"),
            current: false,
        }),
        sign_out: Some("/app/sign-out"),
    })
    .map_err(|_| ApiProblem::internal())?;
    Ok((status, Html(html)).into_response())
}

/// Refusals a person can act on are shown on the screen they came from.
fn redisplayable(problem: &ApiProblem) -> bool {
    matches!(
        problem.status(),
        StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
    )
}

async fn save_quota(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, Limits>,
) -> Reply {
    let outcome = match form.quota() {
        Ok(quota) => set_quota(&state, &guard, id, quota).await,
        Err(error) => Err(error.into()),
    };
    finish(&state, &guard, id, outcome, Notice::QuotaSaved, Typed::Quota(form)).await
}

async fn suspend(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    let outcome = set_suspended(&state, &guard, id, true).await;
    finish(&state, &guard, id, outcome, Notice::Suspended, Typed::Nothing).await
}

async fn resume(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    let outcome = set_suspended(&state, &guard, id, false).await;
    finish(&state, &guard, id, outcome, Notice::Resumed, Typed::Nothing).await
}

async fn finish(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    outcome: Result<Organisation, ApiProblem>,
    notice: Notice,
    typed: Typed,
) -> Reply {
    match outcome {
        Ok(_) => Ok(notice.redirect(&format!("{ORGANISATIONS}/{id}"))),
        Err(problem) if redisplayable(&problem) => {
            let refused = Refused {
                problem: &problem,
                typed,
            };
            render_organisation(state, session, id, None, Some(refused)).await
        }
        Err(problem) => Err(problem),
    }
}

async fn save_sign_up(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, SignUpForm>,
) -> Reply {
    let open = form.open.is_some();
    let outcome = match form.limits.quota() {
        Ok(quota) => set_sign_up(&state, &guard, SignUp { open, quota }).await,
        Err(error) => Err(error.into()),
    };
    let typed = Typed::SignUp {
        open,
        limits: form.limits,
    };
    finish_index(&state, &guard, outcome, Notice::SignUpSaved, typed).await
}

async fn save_target_policy(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, TargetPolicyForm>,
) -> Reply {
    let outcome = match form.policy() {
        Ok(policy) => set_target_policy(&state, &guard, policy).await,
        Err(error) => Err(error.into()),
    };
    finish_index(
        &state,
        &guard,
        outcome,
        Notice::TargetPolicySaved,
        Typed::TargetPolicy(form),
    )
    .await
}

async fn finish_index<T>(
    state: &AdminState,
    session: &SessionRequest,
    outcome: Result<T, ApiProblem>,
    notice: Notice,
    typed: Typed,
) -> Reply {
    match outcome {
        Ok(_) => Ok(notice.redirect(ORGANISATIONS)),
        Err(problem) if redisplayable(&problem) => {
            let refused = Refused {
                problem: &problem,
                typed,
            };
            render_index(state, session, PageQuery::default(), Some(refused)).await
        }
        Err(problem) => Err(problem),
    }
}
