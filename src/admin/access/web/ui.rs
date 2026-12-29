mod role_views;

use super::super::super::contract::{RoleKey, TokenScope};
use super::super::{account_roles, groups, members, organisations, random_secret, roles, tokens, CommandResult};
use super::{audit_author_permission, audit_page, delete_organisation, page, scoped_read, Id, Pagination, Parameters};
use crate::crypto::Secret;
use crate::error::{invalid, Result};
use crate::http::admin::status_admin::{DisplayDate, StatusNavigation, StatusSection};
use crate::http::admin::{
    embedded_asset, expiry_midnight, time_zone_names, write_once, Actor, AdminState, ApiProblem, AppShell, AuditDetail,
    BrowserForm, IdempotencyRequest, Locale, MutationResponse, NavigationLink, OrgRequest, Permission, SessionRequest,
    Shell, Zone, ZoneName, REGISTERED_FEATURES,
};
use crate::store::quotas;
use askama::Template;
use axum::extract::{DefaultBodyLimit, OriginalUri, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;

const CHOOSER: &str = "/app/organisations";
const CREATE_ORGANISATION: &str = "/app/organisations/new";
const REAUTH: &str = "/app/account/reauthenticate";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(CHOOSER, get(chooser).post(select))
        .route(CREATE_ORGANISATION, get(creation_form).post(create_organisation))
        .route("/app/o/{slug}", get(home))
        .route("/app/o/{slug}/settings", get(settings).post(save_settings))
        .route("/app/o/{slug}/settings/delete", post(remove_organisation))
        .route("/app/o/{slug}/members", get(members))
        .route("/app/o/{slug}/members/role", post(change_role))
        .route("/app/o/{slug}/members/{id}/remove", post(remove_member))
        .route("/app/o/{slug}/groups/{id}/remove", post(withdraw_group))
        .route("/app/o/{slug}/invitations", post(invite))
        .route("/app/o/{slug}/invitations/{id}/role", post(revise_invitation))
        .route("/app/o/{slug}/invitations/{id}/resend", post(resend))
        .route("/app/o/{slug}/invitations/{id}/revoke", post(revoke_invite))
        .route("/app/o/{slug}/tokens", get(tokens).post(issue))
        .route("/app/o/{slug}/tokens/{id}/revoke", post(revoke_token))
        .route("/app/o/{slug}/audit", get(audit))
        .merge(role_views::routes())
        .route(
            "/assets/admin/access.js",
            get(|| async {
                embedded_asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../../../../assets/admin/access.js"),
                )
            }),
        )
        .layer(DefaultBodyLimit::max(16 * 1024))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Home,
    Settings,
    Members,
    Roles,
    Tokens,
    Audit,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "access.home",
            Self::Settings => "access.settings.title",
            Self::Members => "access.members.title",
            Self::Roles => "access.roles.title",
            Self::Tokens => "nav.tokens",
            Self::Audit => "nav.audit",
        }
    }

    fn navigation(self) -> Option<StatusSection> {
        match self {
            Self::Home => None,
            Self::Settings => Some(StatusSection::Settings),
            Self::Members => Some(StatusSection::Members),
            Self::Roles => Some(StatusSection::Roles),
            Self::Tokens => Some(StatusSection::Tokens),
            Self::Audit => Some(StatusSection::Audit),
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Home => "",
            Self::Settings => "/settings",
            Self::Members => "/members",
            Self::Roles => "/roles",
            Self::Tokens => "/tokens",
            Self::Audit => "/audit",
        }
    }
}

/// Confirms the change on the page that follows it.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    RoleChanged,
    RoleSaved,
    RoleDeleted,
    InvitationRoleChanged,
    MemberRemoved,
    Invited,
    Resent,
    InvitationRevoked,
    Saved,
    TokenRevoked,
    GroupWithdrawn,
}

impl Notice {
    fn code(self) -> &'static str {
        match self {
            Self::RoleChanged => "role_changed",
            Self::RoleSaved => "role_saved",
            Self::RoleDeleted => "role_deleted",
            Self::InvitationRoleChanged => "invitation_role_changed",
            Self::MemberRemoved => "member_removed",
            Self::Invited => "invited",
            Self::Resent => "resent",
            Self::InvitationRevoked => "invitation_revoked",
            Self::Saved => "saved",
            Self::TokenRevoked => "token_revoked",
            Self::GroupWithdrawn => "group_withdrawn",
        }
    }
}

#[derive(Default, Deserialize)]
struct Confirmation {
    notice: Option<Notice>,
}

/// Why a form is shown again with the values that were sent.
struct Refusal {
    field: &'static str,
    message: &'static str,
}

impl Refusal {
    /// Returns a message for input the reader can correct.
    fn for_problem(locale: Locale, problem: &ApiProblem) -> Option<Self> {
        let (field, key) = match problem.code() {
            code @ ("already_a_member" | "invitation_pending") => ("email", code),
            code @ "last_owner" => ("account_id", code),
            code @ "slug_in_use" => ("slug", code),
            code @ "push_token_exists" => ("monitor_id", code),
            _ => match problem.field()? {
                "mail.recipient" => ("email", "email"),
                field @ quotas::FIELD => ("email", field),
                field => (field, field),
            },
        };
        let message = locale.messages().get(&format!("access.error.{key}"))?.as_str();
        Some(Self { field, message })
    }
}

#[derive(Clone)]
struct Context {
    actor: Actor,
    csrf: Secret,
    root: String,
    state: AdminState,
}

impl Context {
    fn new(state: &AdminState, scoped: &OrgRequest) -> CommandResult<Self> {
        let csrf = scoped.csrf_token().ok_or_else(ApiProblem::unauthorized)?;
        let actor = scoped.actor().clone();
        let root = format!("/app/o/{}", actor.organisation().slug);
        actor.session().ok_or_else(ApiProblem::unauthorized)?;
        Ok(Self {
            actor,
            csrf,
            root,
            state: state.clone(),
        })
    }

    fn locale(&self) -> Locale {
        self.actor.session().expect("browser session").locale
    }

    fn locale_time(&self, at: i64) -> Option<DisplayDate> {
        let zone = self
            .actor
            .session()
            .and_then(|identity| identity.time_zone.parse::<Zone>().ok())
            .unwrap_or(Zone::UTC);
        DisplayDate::new(self.locale(), zone, at)
    }

    fn identity_routes(&self) -> bool {
        REGISTERED_FEATURES.contains(&"identity")
    }

    fn reauthentication(&self, section: Section) -> Option<String> {
        self.reauthentication_for(&format!("{}{}", self.root, section.path()))
    }

    fn reauthentication_for(&self, path: &str) -> Option<String> {
        self.identity_routes().then(|| format!("{REAUTH}?return_to={path}"))
    }

    fn confirm(&self, section: Section, notice: Notice) -> Response {
        Redirect::to(&format!("{}{}?notice={}", self.root, section.path(), notice.code())).into_response()
    }

    fn notice(&self, notice: Option<Notice>) -> Option<&'static str> {
        notice.and_then(|notice| self.message(&format!("access.notice.{}", notice.code())))
    }

    fn message(&self, key: &str) -> Option<&'static str> {
        self.locale().messages().get(key).map(String::as_str)
    }

    fn refusal(&self, problem: &ApiProblem) -> Option<Refusal> {
        Refusal::for_problem(self.locale(), problem)
    }

    fn render(
        &self,
        section: Section,
        render: impl FnOnce(AppShell<'_>, &str) -> askama::Result<String>,
    ) -> CommandResult<Response> {
        let locale = self.locale();
        let title = locale.text(section.title());
        let name = &self.actor.organisation().name;
        let navigation = StatusNavigation::new(&self.state, &self.actor, locale, section.navigation());
        let breadcrumbs = [
            NavigationLink {
                href: &self.root,
                label: name,
                current: section == Section::Home,
            },
            NavigationLink {
                href: "",
                label: title,
                current: true,
            },
        ];
        let shell = AppShell {
            page: Shell {
                locale,
                title,
                home_href: CHOOSER,
                csrf_token: Some(self.csrf.expose()),
            },
            navigation: &navigation,
            breadcrumbs: if section == Section::Home {
                &breadcrumbs[..1]
            } else {
                &breadcrumbs
            },
            account: self.identity_routes().then_some(NavigationLink {
                href: "/app/account",
                label: locale.text("nav.account"),
                current: false,
            }),
            sign_out: self.identity_routes().then_some("/app/sign-out"),
        };
        html(render(shell, &self.root))
    }

    fn failure(&self, section: Section, problem: ApiProblem) -> CommandResult<Response> {
        let reauthenticate = problem.code() == "reauthentication_required";
        if !reauthenticate
            && !matches!(
                problem.status(),
                StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
            )
        {
            return Err(problem);
        }
        let message = self
            .message(&format!("access.error.{}", problem.code()))
            .or_else(|| self.refusal(&problem).map(|refusal| refusal.message))
            .unwrap_or_else(|| self.locale().text("access.error.invalid"));
        let link = self.reauthentication(section).filter(|_| reauthenticate);
        let response = self.render(section, |shell, root| {
            Failure {
                shell,
                back: &format!("{root}{}", section.path()),
                message,
                reauth: link.as_deref(),
            }
            .render()
        })?;
        Ok((problem.status(), response).into_response())
    }
}

fn html(render: askama::Result<String>) -> CommandResult<Response> {
    render
        .map(|html| Html(html).into_response())
        .map_err(|_| ApiProblem::internal())
}

#[derive(Template)]
#[template(path = "admin/access/chooser.html")]
struct Chooser<'a> {
    shell: AppShell<'a>,
    email: Option<&'a str>,
    choices: &'a [organisations::Choice],
    identity: bool,
    can_create: bool,
}

impl Chooser<'_> {
    fn role(&self, choice: &organisations::Choice) -> String {
        organisations::role_labels(self.shell.page.locale, &choice.roles)
    }
}

async fn chooser(State(state): State<AdminState>, session: SessionRequest) -> CommandResult<Response> {
    let choices = organisations::choices(&state.store, &session).await?;
    let can_create = organisations::can_create(&state, &session).await?;
    let token = session.csrf_token();
    let locale = session.identity.locale;
    let status_navigation =
        organisations::selected_navigation(&state, &choices, session.identity.platform_admin, locale, None);
    let mut response = html(
        Chooser {
            shell: workspace_shell(locale, locale.text("access.choose"), &token, &status_navigation, &[]),
            email: session.identity.verified_email.as_ref().map(Secret::expose),
            choices: &choices,
            identity: REGISTERED_FEATURES.contains(&"identity"),
            can_create,
        }
        .render(),
    )?;
    super::super::super::identity::remember_browser_locale(&mut response, locale);
    Ok(response)
}

fn workspace_shell<'a>(
    locale: Locale,
    title: &'a str,
    token: &'a Secret,
    navigation: &'a StatusNavigation,
    breadcrumbs: &'a [NavigationLink<'a>],
) -> AppShell<'a> {
    let identity = REGISTERED_FEATURES.contains(&"identity");
    AppShell {
        page: Shell {
            locale,
            title,
            home_href: CHOOSER,
            csrf_token: Some(token.expose()),
        },
        navigation,
        breadcrumbs,
        account: identity.then_some(NavigationLink {
            href: "/app/account",
            label: locale.text("nav.account"),
            current: false,
        }),
        sign_out: identity.then_some("/app/sign-out"),
    }
}

#[derive(Template)]
#[template(path = "admin/access/organisation_create.html")]
struct OrganisationCreate<'a> {
    shell: AppShell<'a>,
    form: &'a organisations::Create,
    zones: &'static [ZoneName],
    refusal: Option<&'a Refusal>,
}

async fn creation_page(
    state: &AdminState,
    session: &SessionRequest,
    form: &organisations::Create,
    refusal: Option<&Refusal>,
) -> CommandResult<Response> {
    let choices = organisations::choices(&state.store, session).await?;
    let locale = session.identity.locale;
    let title = locale.text("access.create.title");
    let token = session.csrf_token();
    let navigation = organisations::selected_navigation(state, &choices, session.identity.platform_admin, locale, None);
    let breadcrumbs = [
        NavigationLink {
            href: CHOOSER,
            label: locale.text("access.choose"),
            current: false,
        },
        NavigationLink {
            href: "",
            label: title,
            current: true,
        },
    ];
    html(
        OrganisationCreate {
            shell: workspace_shell(locale, title, &token, &navigation, &breadcrumbs),
            form,
            zones: time_zone_names(),
            refusal,
        }
        .render(),
    )
}

async fn creation_form(State(state): State<AdminState>, session: SessionRequest) -> CommandResult<Response> {
    if !organisations::can_create(&state, &session).await? {
        return Err(ApiProblem::forbidden());
    }
    let form = organisations::Create {
        name: String::new(),
        slug: String::new(),
        time_zone: session.identity.time_zone.clone(),
    };
    creation_page(&state, &session, &form, None).await
}

async fn create_organisation(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, organisations::Create>,
) -> CommandResult<Response> {
    match organisations::create(&state, guard.clone(), form.clone()).await {
        Ok(settings) => Ok(Redirect::to(&format!("/app/o/{}", settings.slug)).into_response()),
        Err(problem) => {
            let Some(refusal) = Refusal::for_problem(guard.identity.locale, &problem) else {
                return Err(problem);
            };
            let page = creation_page(&state, &guard, &form, Some(&refusal)).await?;
            Ok((problem.status(), page).into_response())
        }
    }
}

#[derive(Deserialize)]
struct SelectForm {
    slug: String,
}

async fn select(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, SelectForm>,
) -> CommandResult<Redirect> {
    organisations::select(&state.store, &guard, form.slug.clone()).await?;
    Ok(Redirect::to(&format!("/app/o/{}", form.slug)))
}

#[derive(Template)]
#[template(path = "admin/access/home.html")]
struct Home<'a> {
    shell: AppShell<'a>,
    name: &'a str,
    role: &'a str,
}

async fn home(State(state): State<AdminState>, request: OrgRequest) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    context.actor.require(Permission::Read)?;
    if REGISTERED_FEATURES.contains(&"monitors") {
        return Ok(Redirect::to(&format!("{}/monitors", context.root)).into_response());
    }
    let account = context.actor.session().ok_or_else(ApiProblem::unauthorized)?.account_id;
    let held = scoped_read(&state, &context.actor, move |conn, scope| {
        account_roles(conn, scope.org_id, account)
    })
    .await?;
    let role = organisations::role_labels(context.locale(), &held);
    context.render(Section::Home, |shell, _| {
        Home {
            shell,
            name: &context.actor.organisation().name,
            role: &role,
        }
        .render()
    })
}

#[derive(Template)]
#[template(path = "admin/access/failure.html")]
struct Failure<'a> {
    shell: AppShell<'a>,
    back: &'a str,
    message: &'a str,
    reauth: Option<&'a str>,
}

#[derive(Template)]
#[template(path = "admin/access/members.html")]
struct Members<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    members: &'a [MemberRow],
    invites: &'a [InviteRow],
    options: &'a [(String, String)],
    groups: &'a [GroupRow],
    next_members: Option<String>,
    next_invitations: Option<String>,
    identity: bool,
    notice: Option<&'a str>,
    forms: &'a MemberForms,
    refusal: Option<&'a Refusal>,
    manage_roles: bool,
}

/// The values shown in the invitation and role forms.
struct MemberForms {
    email: String,
    invite_role: String,
    account_id: Option<i64>,
    role: String,
}

impl Default for MemberForms {
    fn default() -> Self {
        Self {
            email: String::new(),
            invite_role: RoleKey::Viewer.to_string(),
            account_id: None,
            role: String::new(),
        }
    }
}

struct MemberRow {
    member: members::Member,
    role: String,
    role_key: String,
    editable: bool,
}

struct InviteRow {
    invite: members::Invitation,
    role: String,
    role_key: String,
    pending: bool,
    status: &'static str,
    editable: bool,
}

struct GroupRow {
    group: groups::OrganisationGroup,
    role: String,
    removable: bool,
}

#[derive(Default, Deserialize)]
struct MemberPagination {
    member_cursor: Option<String>,
    invitation_cursor: Option<String>,
}

async fn members(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<MemberPagination>,
    Parameters(confirmation): Parameters<Confirmation>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    members_page(&context, p, confirmation.notice, &MemberForms::default(), None).await
}

async fn members_page(
    context: &Context,
    p: MemberPagination,
    notice: Option<Notice>,
    forms: &MemberForms,
    refusal: Option<&Refusal>,
) -> CommandResult<Response> {
    let state = &context.state;
    let member_page = page(
        state,
        &context.actor,
        "members",
        Permission::ManageMembers,
        Pagination {
            limit: None,
            cursor: p.member_cursor.clone(),
        },
        members::list_members,
        |member| member.account_id,
    )
    .await?;
    let invites_page = page(
        state,
        &context.actor,
        "invitations",
        Permission::ManageMembers,
        Pagination {
            limit: None,
            cursor: p.invitation_cursor.clone(),
        },
        members::list_invitations,
        |invite| invite.id,
    )
    .await?;
    let now = state.now();
    let options = scoped_read(state, &context.actor, move |conn, scope| roles::list(conn, scope, now))
        .await?
        .into_iter()
        .filter(|definition| roles::can_delegate(&context.actor, definition.role))
        .map(|definition| {
            (
                definition.key.to_string(),
                role_views::label(context.locale(), &definition).to_owned(),
            )
        })
        .collect::<Vec<_>>();
    let members = member_page
        .items
        .into_iter()
        .map(|member| MemberRow {
            role: organisations::role_label(context.locale(), member.role, member.role_name.as_deref()).to_owned(),
            role_key: member.role.key().to_string(),
            editable: roles::can_delegate(&context.actor, member.role),
            member,
        })
        .collect::<Vec<_>>();
    let invites = invites_page
        .items
        .into_iter()
        .map(|invite| InviteRow {
            role: organisations::role_label(context.locale(), invite.role, invite.role_name.as_deref()).to_owned(),
            role_key: invite.role.key().to_string(),
            pending: invite.open() && invite.expires_at > now,
            status: if invite.accepted_at.is_some() {
                "access.members.accepted"
            } else if invite.revoked_at.is_some() {
                "access.members.revoked"
            } else if invite.expires_at <= now {
                "access.members.expired"
            } else {
                "access.members.pending"
            },
            editable: invite.open() && invite.role_available && roles::can_delegate(&context.actor, invite.role),
            invite,
        })
        .collect::<Vec<_>>();
    let groups = scoped_read(state, &context.actor, groups::list)
        .await?
        .into_iter()
        .map(|group| GroupRow {
            role: organisations::role_label(context.locale(), group.role, group.role_name.as_deref()).to_owned(),
            removable: roles::can_delegate(&context.actor, group.role),
            group,
        })
        .collect::<Vec<_>>();
    // A refused form answers from its own address, which lists nothing.
    let link = |member, invitation| {
        format!(
            "{}{}?{}",
            context.root,
            Section::Members.path(),
            serde_urlencoded::to_string(
                [("member_cursor", member), ("invitation_cursor", invitation),]
                    .into_iter()
                    .filter_map(|(key, value): (_, Option<&str>)| value.map(|value| (key, value)))
                    .collect::<Vec<_>>()
            )
            .expect("encode cursor parameters")
        )
    };
    let next_members = member_page
        .next_cursor
        .as_deref()
        .map(|cursor| link(Some(cursor), p.invitation_cursor.as_deref()));
    let next_invitations = invites_page
        .next_cursor
        .as_deref()
        .map(|cursor| link(p.member_cursor.as_deref(), Some(cursor)));
    context.render(Section::Members, |shell, root| {
        Members {
            shell,
            root,
            members: &members,
            invites: &invites,
            options: &options,
            groups: &groups,
            next_members,
            next_invitations,
            identity: context.identity_routes(),
            notice: context.notice(notice),
            forms,
            refusal,
            manage_roles: context.actor.allows(Permission::ManageRoles),
        }
        .render()
    })
}

#[derive(Deserialize)]
struct ChangeRole {
    account_id: i64,
    role: RoleKey,
}

async fn change_role(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, ChangeRole>,
) -> CommandResult<Response> {
    let forms = MemberForms {
        account_id: Some(form.account_id),
        role: form.role.to_string(),
        ..MemberForms::default()
    };
    members_command(state, guard, Notice::RoleChanged, Some(forms), move |tx, actor, now| {
        members::change_role(tx, actor, form.account_id, form.role, now).map(|_| ())
    })
    .await
}

async fn remove_member(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    members_command(state, guard, Notice::MemberRemoved, None, move |tx, actor, now| {
        members::remove_member(tx, actor, id, now)
    })
    .await
}

async fn withdraw_group(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    members_command(state, guard, Notice::GroupWithdrawn, None, move |tx, actor, now| {
        groups::withdraw(tx, actor, id, now)
    })
    .await
}

async fn invite(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, members::Invite>,
) -> CommandResult<Response> {
    let mail = state.mail_queue.clone();
    let forms = MemberForms {
        email: form.email.clone(),
        invite_role: form.role.to_string(),
        ..MemberForms::default()
    };
    members_command(state, guard, Notice::Invited, Some(forms), move |tx, actor, now| {
        members::invite(tx, actor, form, mail.as_ref(), now).map(|_| ())
    })
    .await
}

#[derive(Deserialize)]
struct ReviseInvitation {
    role: RoleKey,
}

async fn revise_invitation(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, ReviseInvitation>,
) -> CommandResult<Response> {
    members_command(
        state,
        guard,
        Notice::InvitationRoleChanged,
        None,
        move |tx, actor, now| members::revise_invitation(tx, actor, id, form.role, now).map(|_| ()),
    )
    .await
}

async fn resend(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    let mail = state.mail_queue.clone();
    members_command(state, guard, Notice::Resent, None, move |tx, actor, now| {
        members::resend_invitation(tx, actor, id, mail.as_ref(), now).map(|_| ())
    })
    .await
}

async fn revoke_invite(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    members_command(state, guard, Notice::InvitationRevoked, None, move |tx, actor, now| {
        members::revoke_invitation(tx, actor, id, now)
    })
    .await
}

#[derive(Deserialize)]
struct Empty {}

async fn members_command(
    state: AdminState,
    request: OrgRequest,
    notice: Notice,
    forms: Option<MemberForms>,
    command: impl FnOnce(&rusqlite::Transaction<'_>, &Actor, i64) -> CommandResult<()> + Send + 'static,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let actor = context.actor.clone();
    let now = state.now();
    let Err(problem) = state.store.write_with(move |tx| command(tx, &actor, now)).await else {
        return Ok(context.confirm(Section::Members, notice));
    };
    match (forms, context.refusal(&problem)) {
        (Some(forms), Some(refusal)) => {
            let page = members_page(&context, MemberPagination::default(), None, &forms, Some(&refusal)).await?;
            Ok((problem.status(), page).into_response())
        }
        _ => context.failure(Section::Members, problem),
    }
}

#[derive(Template)]
#[template(path = "admin/access/settings.html")]
struct Settings<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    settings: &'a organisations::Settings,
    form: &'a SettingsForm,
    confirm: &'a str,
    notice: Option<&'a str>,
    refusal: Option<&'a Refusal>,
    channels: &'a [(i64, String)],
    zones: &'a [ZoneName],
    owner: bool,
    fresh: bool,
    reauth: Option<&'a str>,
}

impl Settings<'_> {
    fn chosen(&self, channel: &i64) -> bool {
        self.form.default_channel_id == channel.to_string()
    }

    fn deleting(&self) -> bool {
        self.refusal.is_some_and(|refusal| refusal.field == "confirm")
    }
}

async fn settings(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(confirmation): Parameters<Confirmation>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    settings_page(&context, confirmation.notice, None, "", None).await
}

async fn settings_page(
    context: &Context,
    notice: Option<Notice>,
    form: Option<SettingsForm>,
    confirm: &str,
    refusal: Option<&Refusal>,
) -> CommandResult<Response> {
    let state = &context.state;
    let actor = &context.actor;
    actor.require(Permission::ManageOrganisation)?;
    let settings = scoped_read(state, actor, organisations::settings).await?;
    let channels = organisations::channels(&state.store, actor.scope()).await?;
    let form = form.unwrap_or_else(|| SettingsForm::from(&settings));
    let reauth = context.reauthentication(Section::Settings);
    context.render(Section::Settings, |shell, root| {
        Settings {
            shell,
            root,
            settings: &settings,
            form: &form,
            confirm,
            notice: context.notice(notice),
            refusal,
            channels: &channels,
            zones: time_zone_names(),
            owner: actor.allows(Permission::DeleteOrganisation),
            fresh: actor.require_recent_reauthentication(state.now()).is_ok(),
            reauth: reauth.as_deref(),
        }
        .render()
    })
}

#[derive(Deserialize)]
struct SettingsForm {
    slug: String,
    name: String,
    time_zone: String,
    audit_retention_days: String,
    default_channel_id: String,
}

impl From<&organisations::Settings> for SettingsForm {
    fn from(settings: &organisations::Settings) -> Self {
        Self {
            slug: settings.slug.clone(),
            name: settings.name.clone(),
            time_zone: settings.time_zone.clone(),
            audit_retention_days: settings.audit_retention_days.to_string(),
            default_channel_id: settings
                .default_channel_id
                .map_or_else(|| "keep".into(), |id| id.to_string()),
        }
    }
}

impl SettingsForm {
    fn patch(&self) -> Result<organisations::UpdateSettings> {
        Ok(organisations::UpdateSettings {
            slug: Some(self.slug.clone()),
            name: Some(self.name.clone()),
            time_zone: Some(self.time_zone.clone()),
            audit_retention_days: Some(
                self.audit_retention_days
                    .parse()
                    .map_err(|_| invalid("audit_retention_days"))?,
            ),
            default_channel_id: match self.default_channel_id.as_str() {
                "keep" => None,
                "" => Some(None),
                id => Some(Some(id.parse().map_err(|_| invalid("default_channel_id"))?)),
            },
        })
    }
}

async fn save_settings(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, SettingsForm>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let now = state.now();
    let actor = context.actor.clone();
    let result = match form.patch() {
        Ok(patch) => {
            state
                .store
                .write_with(move |tx| organisations::update(tx, &actor, patch, now))
                .await
        }
        Err(error) => Err(error.into()),
    };
    match result {
        // The address holds the identifier, which may just have changed.
        Ok(settings) => Ok(Redirect::to(&format!(
            "/app/o/{}/settings?notice={}",
            settings.slug,
            Notice::Saved.code()
        ))
        .into_response()),
        Err(problem) => settings_refused(&context, Some(form), "", problem).await,
    }
}

async fn settings_refused(
    context: &Context,
    form: Option<SettingsForm>,
    confirm: &str,
    problem: ApiProblem,
) -> CommandResult<Response> {
    let Some(refusal) = context.refusal(&problem) else {
        return context.failure(Section::Settings, problem);
    };
    let page = settings_page(context, None, form, confirm, Some(&refusal)).await?;
    Ok((problem.status(), page).into_response())
}

async fn remove_organisation(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, super::api::ConfirmDelete>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    match delete_organisation(&state, context.actor.clone(), form.confirm.clone()).await {
        Ok(()) => Ok(Redirect::to(CHOOSER).into_response()),
        Err(problem) => settings_refused(&context, None, &form.confirm, problem).await,
    }
}

#[derive(Template)]
#[template(path = "admin/access/tokens.html")]
struct Tokens<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    tokens: &'a [TokenRow],
    next: Option<&'a str>,
    scopes: &'a [(TokenScope, &'static str)],
    push_monitors: &'a [(i64, String)],
    fresh: bool,
    reauth: Option<&'a str>,
    request_key: &'a str,
    form: &'a TokenForm,
    notice: Option<&'a str>,
    refusal: Option<&'a Refusal>,
    can_read: bool,
    can_issue: bool,
    can_revoke: bool,
}

impl Tokens<'_> {
    fn bound(&self, monitor: &i64) -> bool {
        self.form.monitor_id == monitor.to_string()
    }
}

/// The values shown in the token form.
#[derive(Default)]
struct TokenForm {
    name: String,
    scope: &'static str,
    expires_on: String,
    monitor_id: String,
}

struct TokenRow {
    token: tokens::TokenMetadata,
    scope_label: &'static str,
    expiry: Option<DisplayDate>,
    last_used: Option<DisplayDate>,
}

fn scope_key(scope: TokenScope) -> &'static str {
    match scope {
        TokenScope::Read => "access.scope.read",
        TokenScope::Write => "access.scope.write",
        TokenScope::Admin => "access.scope.admin",
        TokenScope::Push => "access.scope.push",
        TokenScope::Pages => "access.scope.pages",
        TokenScope::Agent => "access.scope.agent",
    }
}

async fn tokens(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
    Parameters(confirmation): Parameters<Confirmation>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    tokens_page(&context, p, confirmation.notice, &TokenForm::default(), None).await
}

async fn tokens_page(
    context: &Context,
    p: Pagination,
    notice: Option<Notice>,
    form: &TokenForm,
    refusal: Option<&Refusal>,
) -> CommandResult<Response> {
    let state = &context.state;
    let now = state.now();
    let can_read = context.actor.allows(Permission::ReadTokens);
    let can_issue = context.actor.allows(Permission::IssueTokens);
    let can_revoke = context.actor.allows(Permission::RevokeTokens);
    if !can_read && !can_issue {
        return Err(ApiProblem::forbidden());
    }
    let (items, next) = if can_read {
        let result = page(
            state,
            &context.actor,
            "tokens",
            Permission::ReadTokens,
            p,
            move |conn, scope, after, size| tokens::list_tokens(conn, scope, now, after, size),
            |token| token.id,
        )
        .await?;
        (result.items, result.next_cursor)
    } else {
        (Vec::new(), None)
    };
    let monitors = if can_issue {
        tokens::push_monitors(&state.store, context.actor.scope()).await?
    } else {
        Vec::new()
    };
    let rows = items
        .into_iter()
        .map(|token| TokenRow {
            scope_label: context.locale().text(scope_key(token.scope)),
            expiry: token.expires_at.and_then(|at| context.locale_time(at)),
            last_used: token.last_used_at.and_then(|at| context.locale_time(at)),
            token,
        })
        .collect::<Vec<_>>();
    let scopes = [TokenScope::Read, TokenScope::Write, TokenScope::Admin, TokenScope::Push]
        .into_iter()
        .filter(|scope| *scope != TokenScope::Push || !monitors.is_empty())
        .map(|scope| (scope, context.locale().text(scope_key(scope))))
        .collect::<Vec<_>>();
    let request_key = random_secret("")?;
    let reauth = context.reauthentication(Section::Tokens);
    context.render(Section::Tokens, |shell, root| {
        Tokens {
            shell,
            root,
            tokens: &rows,
            next: next.as_deref(),
            scopes: &scopes,
            push_monitors: &monitors,
            fresh: context.actor.require_recent_reauthentication(now).is_ok(),
            reauth: reauth.as_deref(),
            request_key: request_key.expose(),
            form,
            notice: context.notice(notice),
            refusal,
            can_read,
            can_issue,
            can_revoke,
        }
        .render()
    })
}

#[derive(Deserialize)]
struct IssueForm {
    name: String,
    scope: TokenScope,
    expires_on: String,
    #[serde(default)]
    monitor_id: String,
    request_key: String,
}

#[derive(Template)]
#[template(path = "admin/access/issued.html")]
struct Issued<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    secret: &'a str,
}

async fn issue(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, IssueForm>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let sent = TokenForm {
        name: form.name.clone(),
        scope: form.scope.as_str(),
        expires_on: form.expires_on.clone(),
        monitor_id: form.monitor_id.clone(),
    };
    let problem = match issue_once(&context, &uri, form).await {
        Ok(response) => return Ok(response),
        Err(problem) => problem,
    };
    let Some(refusal) = context.refusal(&problem) else {
        return context.failure(Section::Tokens, problem);
    };
    let page = tokens_page(&context, Pagination::default(), None, &sent, Some(&refusal)).await?;
    Ok((problem.status(), page).into_response())
}

async fn issue_once(context: &Context, uri: &Uri, form: IssueForm) -> CommandResult<Response> {
    let state = &context.state;
    let now = state.now();
    let expires_at = expiry_midnight(&form.expires_on)?;
    let monitor_id = if form.monitor_id.is_empty() {
        None
    } else {
        Some(form.monitor_id.parse().map_err(|_| invalid("monitor_id"))?)
    };
    if let Some(id) = monitor_id {
        scoped_read(state, &context.actor, move |conn, scope| {
            tokens::monitor_kind(conn, scope, id)
        })
        .await?;
    }
    context.actor.require(Permission::IssueTokens)?;
    context.actor.require_recent_reauthentication(now)?;
    let command = tokens::IssueToken {
        name: form.name,
        scope: form.scope,
        monitor_id,
        expires_at,
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        "idempotency-key",
        form.request_key
            .parse()
            .map_err(|_| ApiProblem::bad_request("invalid_idempotency_key"))?,
    );
    let canonical = serde_json::to_vec(&command).map_err(|_| ApiProblem::internal())?;
    let key = IdempotencyRequest::from_request(&context.actor, &Method::POST, uri, &headers, &canonical)?;
    let outcome = write_once(&state.store, key, now, {
        let context = context.clone();
        move |tx| {
            let (_, secret) = tokens::issue(tx, &context.actor, command, now)?;
            let mut response = context.render(Section::Tokens, |shell, root| {
                Issued {
                    shell,
                    root,
                    secret: secret.expose(),
                }
                .render()
            })?;
            *response.status_mut() = StatusCode::CREATED;
            Ok(MutationResponse::OneTime(response))
        }
    })
    .await?;
    Ok(outcome.response)
}

async fn revoke_token(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let actor = context.actor.clone();
    let now = state.now();
    match state
        .store
        .write_with(move |tx| tokens::revoke(tx, &actor, id, now))
        .await
    {
        Ok(()) => Ok(context.confirm(Section::Tokens, Notice::TokenRevoked)),
        Err(problem) => context.failure(Section::Tokens, problem),
    }
}

#[derive(Template)]
#[template(path = "admin/access/audit.html")]
struct Audit<'a> {
    shell: AppShell<'a>,
    events: &'a [AuditRow],
    next: Option<&'a str>,
}

struct AuditRow {
    date: Option<DisplayDate>,
    author: String,
    resource: String,
    action: String,
    detail: Option<AuditRowDetail>,
}

struct AuditRowDetail {
    name: Option<String>,
    before: String,
    after: String,
}

async fn audit(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let result = audit_page(&state, &context.actor, p, true).await?;
    let locale = context.locale();
    let role_name = |key: Option<RoleKey>| match key {
        None => locale.text("access.audit.no_role").to_owned(),
        Some(key) => key.builtin().map_or_else(
            || key.to_string(),
            |role| organisations::role_label(locale, role, None).to_owned(),
        ),
    };
    let permission_names = |permissions: Vec<Permission>| {
        if permissions.is_empty() {
            locale.text("access.none").to_owned()
        } else {
            permissions
                .into_iter()
                .map(|permission| locale.text(role_views::permission_label(permission)))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let label = |field: &str, code: &str| {
        locale
            .messages()
            .get(&format!("access.audit.{field}.{code}"))
            .cloned()
            .unwrap_or_else(|| locale.text("access.audit.unknown").into())
    };
    let events = result
        .items
        .into_iter()
        .map(|item| {
            let entry = item.entry;
            // A dotted code names its own family: an announcement is stored as an incident.
            let (resource, _) = entry.action.split_once('.').unwrap_or((&entry.resource, ""));
            let token = entry.actor_kind == "token";
            let automation = entry.actor_kind == "automation";
            let may_name =
                audit_author_permission(&entry.actor_kind).is_some_and(|permission| context.actor.allows(permission));
            let author = match item.actor_name {
                Some(name) if token => format!("{} · {name}", locale.text("access.audit.resource.token")),
                Some(email) => email,
                None if automation => locale.text("access.audit.author.automation").into(),
                None if !may_name => {
                    let label = if token {
                        "access.audit.author.token_number"
                    } else {
                        "access.audit.author.account_number"
                    };
                    format!("{} {}", locale.text(label), entry.actor_id)
                }
                None if token => locale.text("access.audit.author.deleted_token").into(),
                None => locale.text("access.audit.author.deleted_account").into(),
            };
            AuditRow {
                date: context.locale_time(entry.occurred_at),
                author,
                resource: match &entry.provider {
                    Some(provider) => format!("{} · {provider}", label("resource", resource)),
                    None => label("resource", resource),
                },
                action: label("action", &entry.action),
                detail: entry.detail.map(|detail| match detail {
                    AuditDetail::RoleChanged { name, before, after } => AuditRowDetail {
                        name: Some(name),
                        before: permission_names(before),
                        after: permission_names(after),
                    },
                    AuditDetail::RoleAssigned {
                        before,
                        after,
                        before_name,
                        after_name,
                    } => AuditRowDetail {
                        name: None,
                        before: before_name.unwrap_or_else(|| role_name(before)),
                        after: after_name.unwrap_or_else(|| role_name(after)),
                    },
                    AuditDetail::GroupAccess {
                        name,
                        before,
                        after,
                        before_name,
                        after_name,
                    } => AuditRowDetail {
                        name: Some(name),
                        before: before_name.unwrap_or_else(|| role_name(before)),
                        after: after_name.unwrap_or_else(|| role_name(after)),
                    },
                }),
            }
        })
        .collect::<Vec<_>>();
    context.render(Section::Audit, |shell, _| {
        Audit {
            shell,
            events: &events,
            next: result.next_cursor.as_deref(),
        }
        .render()
    })
}
