use super::{
    create, delete, detail, list, rename, set_member, set_role, Account, Grant, Group, RoleChoice, Summary,
};
use crate::http::admin::contract::RoleKey;
use crate::http::admin::status_admin::StatusSection;
use crate::http::admin::{
    access::{role_label, workspace_navigation},
    AdminState, ApiProblem, AppShell, BrowserForm, NavigationLink, SessionRequest, Shell,
};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

const GROUPS: &str = "/platform/groups";
const ORGANISATIONS: &str = "/app/organisations";
type Reply = Result<Response, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(GROUPS, get(index).post(create_group))
        .route("/platform/groups/{id}", get(show))
        .route("/platform/groups/{id}/name", post(save_name))
        .route("/platform/groups/{id}/members", post(add_member))
        .route("/platform/groups/{id}/members/{account}/remove", post(remove_member))
        .route("/platform/groups/{id}/organisations", post(save_role))
        .route("/platform/groups/{id}/organisations/{organisation}/remove", post(remove_role))
        .route("/platform/groups/{id}/delete", post(delete_group))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    Created,
    Renamed,
    MemberAdded,
    MemberRemoved,
    RoleSaved,
    RoleRemoved,
    Deleted,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::Created => "platform.groups.notice.created",
            Self::Renamed => "platform.groups.notice.renamed",
            Self::MemberAdded => "platform.groups.notice.member_added",
            Self::MemberRemoved => "platform.groups.notice.member_removed",
            Self::RoleSaved => "platform.groups.notice.role_saved",
            Self::RoleRemoved => "platform.groups.notice.role_removed",
            Self::Deleted => "platform.groups.notice.deleted",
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
}

#[derive(Deserialize)]
struct NameForm {
    name: String,
}

#[derive(Deserialize)]
struct MemberForm {
    email: String,
}

/// One choice names both the organisation and the role, as `12:editor`.
#[derive(Deserialize)]
struct RoleForm {
    grant: String,
}

#[derive(Deserialize)]
struct Empty {}

struct FieldProblem {
    field: &'static str,
    message: &'static str,
}

/// A refused command, redisplayed with what was typed.
#[derive(Default)]
struct Feedback<'a> {
    problem: Option<&'a ApiProblem>,
    name: Option<&'a str>,
    email: Option<&'a str>,
}

impl Feedback<'_> {
    fn status(&self) -> StatusCode {
        self.problem.map_or(StatusCode::OK, ApiProblem::status)
    }

    /// The message of a refusal, attached to the submitted field when there is one.
    fn explain(&self, session: &SessionRequest) -> (Option<&'static str>, Option<FieldProblem>) {
        let Some(problem) = self.problem else {
            return (None, None);
        };
        let (field, key) = match problem.code() {
            "group_name_in_use" => (Some("name"), "platform.groups.error.name_in_use"),
            "reauthentication_required" => (None, "access.reauthentication_note"),
            "forbidden" => (None, "platform.groups.error.forbidden"),
            _ => match problem.field() {
                Some("name") => (Some("name"), "platform.groups.error.name"),
                Some("email") => (Some("email"), "platform.groups.error.email"),
                _ => (None, "platform.groups.error.failed"),
            },
        };
        let message = session.identity.locale.text(key);
        match field {
            Some(field) => (None, Some(FieldProblem { field, message })),
            None => (Some(message), None),
        }
    }
}

#[derive(Template)]
#[template(path = "admin/platform/groups.html")]
struct Index<'a> {
    shell: AppShell<'a>,
    groups: &'a [Summary],
    notice: Option<&'a str>,
    error: Option<&'a str>,
    refusal: Option<&'a FieldProblem>,
    name: &'a str,
}

#[derive(Template)]
#[template(path = "admin/platform/group.html")]
struct Screen<'a> {
    shell: AppShell<'a>,
    group: &'a Group,
    root: &'a str,
    notice: Option<&'a str>,
    error: Option<&'a str>,
    refusal: Option<&'a FieldProblem>,
    name: &'a str,
    email: &'a str,
    fresh: bool,
    reauth: &'a str,
}

impl Screen<'_> {
    fn grant_label<'a>(&self, grant: &'a Grant) -> &'a str {
        role_label(self.shell.page.locale, grant.role, grant.role_name.as_deref())
    }

    fn choice_label<'a>(&self, choice: &'a RoleChoice) -> &'a str {
        role_label(self.shell.page.locale, choice.role, choice.role_name.as_deref())
    }
}

fn notice_text(session: &SessionRequest, uri: &Uri) -> Result<Option<&'static str>, ApiProblem> {
    let query: PageQuery = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_parameters"))?;
    Ok(query.notice.map(|notice| session.identity.locale.text(notice.key())))
}

async fn index(State(state): State<AdminState>, session: SessionRequest, uri: Uri) -> Reply {
    let notice = notice_text(&session, &uri)?;
    render_index(&state, &session, notice, Feedback::default()).await
}

async fn show(State(state): State<AdminState>, session: SessionRequest, Path(id): Path<i64>, uri: Uri) -> Reply {
    let notice = notice_text(&session, &uri)?;
    render_group(&state, &session, id, notice, Feedback::default()).await
}

async fn render_index(
    state: &AdminState,
    session: &SessionRequest,
    notice: Option<&str>,
    feedback: Feedback<'_>,
) -> Reply {
    let groups = list(state, session).await?;
    let (error, refusal) = feedback.explain(session);
    with_shell(state, session, None, feedback.status(), |shell| {
        Index {
            shell,
            groups: &groups,
            notice,
            error,
            refusal: refusal.as_ref(),
            name: feedback.name.unwrap_or_default(),
        }
        .render()
    })
    .await
}

async fn render_group(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    notice: Option<&str>,
    feedback: Feedback<'_>,
) -> Reply {
    let group = detail(state, session, id).await?;
    let root = format!("{GROUPS}/{id}");
    let reauth = format!("/app/account/reauthenticate?return_to={root}");
    let fresh = session.identity.require_recent_reauthentication(state.now()).is_ok();
    let (error, refusal) = feedback.explain(session);
    let current = (root.as_str(), group.name.as_str());
    with_shell(state, session, Some(current), feedback.status(), |shell| {
        Screen {
            shell,
            group: &group,
            root: &root,
            notice,
            error,
            refusal: refusal.as_ref(),
            name: feedback.name.unwrap_or(&group.name),
            email: feedback.email.unwrap_or_default(),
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
    group: Option<(&str, &str)>,
    status: StatusCode,
    render: impl FnOnce(AppShell<'_>) -> askama::Result<String>,
) -> Reply {
    let locale = session.identity.locale;
    let csrf = session.csrf_token();
    let navigation = workspace_navigation(
        state,
        session.identity.account_id,
        session.credential_digest(),
        session.identity.platform_admin,
        locale,
        Some(StatusSection::PlatformGroups),
    )
    .await?;
    let title = locale.text("platform.groups.title");
    let mut breadcrumbs = vec![NavigationLink {
        href: GROUPS,
        label: title,
        current: group.is_none(),
    }];
    breadcrumbs.extend(group.map(|(href, label)| NavigationLink {
        href,
        label,
        current: true,
    }));
    let html = render(AppShell {
        page: Shell {
            locale,
            title: group.map_or(title, |(_, name)| name),
            home_href: ORGANISATIONS,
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

async fn create_group(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, NameForm>,
) -> Reply {
    match create(&state, &guard, form.name.clone()).await {
        Ok(id) => Ok(Notice::Created.redirect(&format!("{GROUPS}/{id}"))),
        Err(problem) if redisplayable(&problem) => {
            let feedback = Feedback {
                problem: Some(&problem),
                name: Some(&form.name),
                email: None,
            };
            render_index(&state, &guard, None, feedback).await
        }
        Err(problem) => Err(problem),
    }
}

/// Redirects after a command on one group, or shows why it was refused.
async fn finish(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    outcome: Result<(), ApiProblem>,
    notice: Notice,
    name: Option<&str>,
    email: Option<&str>,
) -> Reply {
    match outcome {
        Ok(()) => Ok(notice.redirect(&format!("{GROUPS}/{id}"))),
        Err(problem) if redisplayable(&problem) => {
            let feedback = Feedback {
                problem: Some(&problem),
                name,
                email,
            };
            render_group(state, session, id, None, feedback).await
        }
        Err(problem) => Err(problem),
    }
}

async fn save_name(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, NameForm>,
) -> Reply {
    let outcome = rename(&state, &guard, id, form.name.clone()).await;
    finish(&state, &guard, id, outcome, Notice::Renamed, Some(&form.name), None).await
}

async fn add_member(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, MemberForm>,
) -> Reply {
    let account = Account::Email(form.email.clone());
    let outcome = set_member(&state, &guard, id, account, true).await;
    finish(&state, &guard, id, outcome, Notice::MemberAdded, None, Some(&form.email)).await
}

async fn remove_member(
    State(state): State<AdminState>,
    Path((id, account)): Path<(i64, i64)>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    let outcome = set_member(&state, &guard, id, Account::Id(account), false).await;
    finish(&state, &guard, id, outcome, Notice::MemberRemoved, None, None).await
}

async fn save_role(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, RoleForm>,
) -> Reply {
    let (organisation, role) = form
        .grant
        .split_once(':')
        .and_then(|(organisation, role)| Some((organisation.parse::<i64>().ok()?, role.parse::<RoleKey>().ok()?)))
        .ok_or_else(|| ApiProblem::bad_request("invalid_parameters"))?;
    let outcome = set_role(&state, &guard, id, organisation, Some(role)).await;
    finish(&state, &guard, id, outcome, Notice::RoleSaved, None, None).await
}

async fn remove_role(
    State(state): State<AdminState>,
    Path((id, organisation)): Path<(i64, i64)>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    let outcome = set_role(&state, &guard, id, organisation, None).await;
    finish(&state, &guard, id, outcome, Notice::RoleRemoved, None, None).await
}

async fn delete_group(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    match delete(&state, &guard, id).await {
        Ok(()) => Ok(Notice::Deleted.redirect(GROUPS)),
        outcome => finish(&state, &guard, id, outcome, Notice::Deleted, None, None).await,
    }
}
