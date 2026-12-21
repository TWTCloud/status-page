use super::{invite, list, set_enabled, update_rights, Rights, User, UserMembership, UserStatus};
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

const USERS: &str = "/platform/users";
const ORGANISATIONS: &str = "/app/organisations";
const REAUTH: &str = "/app/account/reauthenticate?return_to=/platform/users";
type Reply = Result<Response, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(USERS, get(show))
        .route("/platform/users/invitations", post(send_invitation))
        .route("/platform/users/{id}/rights", post(save_rights))
        .route("/platform/users/{id}/disable", post(disable))
        .route("/platform/users/{id}/reactivate", post(reactivate))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    Invited,
    RightsSaved,
    Disabled,
    Reactivated,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::Invited => "platform.users.invited",
            Self::RightsSaved => "platform.users.rights_saved",
            Self::Disabled => "platform.users.disabled",
            Self::Reactivated => "platform.users.reactivated",
        }
    }

    fn redirect(self) -> Response {
        let query = self
            .key()
            .rsplit('.')
            .next()
            .expect("notice key contains its query value");
        Redirect::to(&format!("{USERS}?notice={query}")).into_response()
    }
}

#[derive(Deserialize, Default)]
struct ListQuery {
    after: Option<i64>,
    notice: Option<Notice>,
}

#[derive(Deserialize)]
struct InviteForm {
    email: String,
}

#[derive(Deserialize)]
struct RightsForm {
    #[serde(default)]
    platform_admin: bool,
    #[serde(default)]
    can_create_organisations: bool,
}

#[derive(Deserialize)]
struct Empty {}

struct Row<'a> {
    user: &'a User,
    self_account: bool,
}

impl Row<'_> {
    fn status(&self) -> (&'static str, &'static str) {
        match self.user.status {
            UserStatus::Active => ("up", "access.members.active"),
            UserStatus::Pending => ("pending", "access.members.pending"),
            UserStatus::Disabled => ("paused", "access.members.disabled"),
        }
    }

    fn disabled(&self) -> bool {
        matches!(self.user.status, UserStatus::Disabled)
    }
}

struct FieldProblem {
    field: &'static str,
    message: &'static str,
}

#[derive(Template)]
#[template(path = "admin/platform/users.html")]
struct Screen<'a> {
    shell: AppShell<'a>,
    rows: &'a [Row<'a>],
    notice: Option<&'a str>,
    error: Option<&'a str>,
    refusal: Option<&'a FieldProblem>,
    email: &'a str,
    next: Option<i64>,
    paged: bool,
    fresh: bool,
    reauth: &'static str,
}

impl Screen<'_> {
    fn role_label<'a>(&self, membership: &'a UserMembership) -> &'a str {
        role_label(self.shell.page.locale, membership.role, membership.role_name.as_deref())
    }
}

#[derive(Template)]
#[template(path = "admin/platform/users_invited.html")]
struct Invited<'a> {
    shell: AppShell<'a>,
    email: &'a str,
    code: &'a str,
}

#[derive(Default)]
struct Feedback<'a> {
    problem: Option<&'a ApiProblem>,
    email: Option<&'a str>,
}

async fn show(State(state): State<AdminState>, session: SessionRequest, uri: Uri) -> Reply {
    let query = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_parameters"))?;
    render(&state, &session, query, Feedback::default()).await
}

async fn render(state: &AdminState, session: &SessionRequest, query: ListQuery, feedback: Feedback<'_>) -> Reply {
    let users = list(state, session, query.after).await?;
    let locale = session.identity.locale;
    let rows = users
        .items
        .iter()
        .map(|user| Row {
            user,
            self_account: user.id == Some(session.identity.account_id),
        })
        .collect::<Vec<_>>();
    let fresh = session.identity.require_recent_reauthentication(state.now()).is_ok();
    let notice = query.notice.map(|notice| locale.text(notice.key()));
    let message = feedback.problem.map(|problem| {
        locale.text(match problem.code() {
            "account_exists" => "platform.users.account_exists",
            "invitation_pending" => "platform.users.invitation_pending",
            "last_platform_admin" => "platform.users.last_platform_admin",
            "cannot_disable_self" => "platform.users.cannot_disable_self",
            "reauthentication_required" => "access.reauthentication_note",
            _ if matches!(problem.field(), Some("email" | "mail.recipient")) => "access.error.email",
            _ => "platform.users.failed",
        })
    });
    let refusal = message
        .filter(|_| feedback.email.is_some())
        .map(|message| FieldProblem {
            field: "email",
            message,
        });
    let status = feedback.problem.map_or(StatusCode::OK, ApiProblem::status);
    with_shell(state, session, status, |shell| {
        Screen {
            shell,
            rows: &rows,
            notice,
            error: message.filter(|_| refusal.is_none()),
            refusal: refusal.as_ref(),
            email: feedback.email.unwrap_or_default(),
            next: users.next_after,
            paged: query.after.is_some(),
            fresh,
            reauth: REAUTH,
        }
        .render()
    })
    .await
}

async fn with_shell(
    state: &AdminState,
    session: &SessionRequest,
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
        Some(StatusSection::PlatformUsers),
    )
    .await?;
    let title = locale.text("platform.users.title");
    let breadcrumbs = [NavigationLink {
        href: USERS,
        label: title,
        current: true,
    }];
    let html = render(AppShell {
        page: Shell {
            locale,
            title,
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

async fn send_invitation(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, InviteForm>,
) -> Reply {
    match invite(&state, &guard, form.email.clone()).await {
        Ok(invitation) => {
            let Some(code) = invitation.code.as_ref() else {
                return Ok(Notice::Invited.redirect());
            };
            with_shell(&state, &guard, StatusCode::CREATED, |shell| {
                Invited {
                    shell,
                    email: &invitation.email,
                    code: code.expose(),
                }
                .render()
            })
            .await
        }
        Err(problem)
            if matches!(
                problem.status(),
                StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
            ) =>
        {
            render(
                &state,
                &guard,
                ListQuery::default(),
                Feedback {
                    problem: Some(&problem),
                    email: Some(&form.email),
                },
            )
            .await
        }
        Err(problem) => Err(problem),
    }
}

async fn save_rights(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, RightsForm>,
) -> Reply {
    let rights = Rights {
        platform_admin: form.platform_admin,
        can_create_organisations: form.can_create_organisations,
    };
    match update_rights(&state, &guard, id, rights).await {
        Ok(user) if user.id == Some(guard.identity.account_id) && !user.rights.platform_admin => {
            Ok(Redirect::to(ORGANISATIONS).into_response())
        }
        Ok(_) => Ok(Notice::RightsSaved.redirect()),
        Err(problem) => command_failure(&state, &guard, problem).await,
    }
}

async fn disable(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    change_state(&state, &guard, id, false).await
}

async fn reactivate(
    State(state): State<AdminState>,
    Path(id): Path<i64>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, Empty>,
) -> Reply {
    change_state(&state, &guard, id, true).await
}

async fn change_state(state: &AdminState, session: &SessionRequest, id: i64, enabled: bool) -> Reply {
    match set_enabled(state, session, id, enabled).await {
        Ok(_) if enabled => Ok(Notice::Reactivated.redirect()),
        Ok(_) => Ok(Notice::Disabled.redirect()),
        Err(problem) => command_failure(state, session, problem).await,
    }
}

async fn command_failure(state: &AdminState, session: &SessionRequest, problem: ApiProblem) -> Reply {
    if matches!(
        problem.code(),
        "last_platform_admin" | "cannot_disable_self" | "reauthentication_required"
    ) {
        render(
            state,
            session,
            ListQuery::default(),
            Feedback {
                problem: Some(&problem),
                email: None,
            },
        )
        .await
    } else {
        Err(problem)
    }
}
