use super::super::super::contract::{Role, TokenScope};
use super::super::{members, organisations, random_secret, tokens, CommandResult};
use super::{audit_page, delete_organisation, page, scoped_read, Id, Pagination, Parameters};
use crate::crypto::Secret;
use crate::error::invalid;
use crate::http::admin::status_admin::StatusNavigation;
use crate::http::admin::{
    embedded_asset, write_once, Actor, AdminState, ApiProblem, AppShell, BrowserForm, IdempotencyRequest, Locale,
    MutationResponse, NavigationLink, OrgRequest, Permission, SessionRequest, Shell, REGISTERED_FEATURES,
};
use askama::Template;
use axum::extract::{DefaultBodyLimit, OriginalUri, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use chrono::NaiveDate;
use chrono_tz::Tz;
use serde::Deserialize;

const CHOOSER: &str = "/app/organisations";
const REAUTH: &str = "/app/account/reauthenticate";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(CHOOSER, get(chooser).post(select))
        .route("/app/o/{slug}", get(home))
        .route("/app/o/{slug}/settings", get(settings).post(save_settings))
        .route("/app/o/{slug}/settings/delete", post(remove_organisation))
        .route("/app/o/{slug}/members", get(members))
        .route("/app/o/{slug}/members/role", post(change_role))
        .route("/app/o/{slug}/members/{id}/remove", post(remove_member))
        .route("/app/o/{slug}/invitations", post(invite))
        .route("/app/o/{slug}/invitations/{id}/resend", post(resend))
        .route("/app/o/{slug}/invitations/{id}/revoke", post(revoke_invite))
        .route("/app/o/{slug}/tokens", get(tokens).post(issue))
        .route("/app/o/{slug}/tokens/{id}/revoke", post(revoke_token))
        .route("/app/o/{slug}/audit", get(audit))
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
    Tokens,
    Audit,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Self::Home => "access.home",
            Self::Settings => "access.settings.title",
            Self::Members => "access.members.title",
            Self::Tokens => "nav.tokens",
            Self::Audit => "nav.audit",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Home => "",
            Self::Settings => "/settings",
            Self::Members => "/members",
            Self::Tokens => "/tokens",
            Self::Audit => "/audit",
        }
    }
}

#[derive(Clone)]
struct Context {
    actor: Actor,
    csrf: Secret,
    root: String,
    status_navigation: StatusNavigation,
}

impl Context {
    fn new(state: &AdminState, scoped: &OrgRequest) -> CommandResult<Self> {
        let csrf = scoped.csrf_token().ok_or_else(ApiProblem::unauthorized)?;
        let actor = scoped.actor().clone();
        let root = format!("/app/o/{}", actor.organisation().slug);
        let locale = actor.session().ok_or_else(ApiProblem::unauthorized)?.locale;
        let status_navigation = StatusNavigation::for_actor(state, &actor, locale);
        Ok(Self { actor, csrf, root, status_navigation })
    }

    fn locale(&self) -> Locale {
        self.actor.session().expect("browser session").locale
    }

    fn locale_time(&self, at: i64) -> String {
        let zone = self
            .actor
            .session()
            .and_then(|identity| identity.time_zone.parse::<Tz>().ok())
            .unwrap_or(chrono_tz::UTC);
        self.locale().format_datetime(at, zone).unwrap_or_else(|| "—".into())
    }

    fn role_options(&self) -> Vec<(&'static str, &'static str)> {
        [Role::Viewer, Role::Editor, Role::Admin, Role::Owner]
            .into_iter()
            .filter(|role| *role != Role::Owner || self.actor.allows(Permission::GrantOwner))
            .map(|role| (role.as_str(), self.locale().text(organisations::role_label(role))))
            .collect()
    }

    fn identity_routes(&self) -> bool {
        REGISTERED_FEATURES.contains(&"identity")
    }

    fn redirect(&self, section: Section) -> Response {
        Redirect::to(&format!("{}{}", self.root, section.path())).into_response()
    }

    fn render(
        &self,
        section: Section,
        render: impl FnOnce(AppShell<'_>, &str) -> askama::Result<String>,
    ) -> CommandResult<Response> {
        let locale = self.locale();
        let title = locale.text(section.title());
        let name = &self.actor.organisation().name;
        let nav_config = [
            ("/monitors", "nav.monitors", "monitors", None, None),
            ("/collectors", "nav.collectors", "collectors", None, None),
            ("/maintenances", "nav.maintenance", "maintenance", None, None),
            ("/notifications", "nav.notifications", "channels", None, None),
            (
                "/members",
                "nav.members",
                "access",
                Some(Section::Members),
                Some(Permission::ManageMembers),
            ),
            (
                "/tokens",
                "nav.tokens",
                "access",
                Some(Section::Tokens),
                Some(Permission::ReadTokens),
            ),
            (
                "/audit",
                "nav.audit",
                "access",
                Some(Section::Audit),
                Some(Permission::ReadAudit),
            ),
            (
                "/settings",
                "nav.settings",
                "access",
                Some(Section::Settings),
                Some(Permission::ManageOrganisation),
            ),
        ];
        let nav: Vec<_> = nav_config
            .iter()
            .filter(|(_, _, feature, _, permission)| {
                REGISTERED_FEATURES.contains(feature)
                    && permission.is_none_or(|permission| self.actor.allows(permission))
            })
            .map(|(path, key, _, active, _)| (format!("{}{path}", self.root), locale.text(key), *active))
            .collect();
        let mut links: Vec<_> = nav
            .iter()
            .map(|(href, label, active)| NavigationLink {
                href,
                label,
                current: *active == Some(section),
            })
            .collect();
        let position = usize::from(REGISTERED_FEATURES.contains(&"monitors"));
        links.splice(position..position, self.status_navigation.links());
        if REGISTERED_FEATURES.contains(&"collectors")
            && self.actor.session().is_some_and(|identity| identity.platform_admin)
        {
            links.push(NavigationLink {
                href: "/platform/collectors",
                label: locale.text("nav.platform_collectors"),
                current: false,
            });
        }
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
            organisation: Some(NavigationLink {
                href: CHOOSER,
                label: name,
                current: false,
            }),
            navigation: &links,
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

    fn feedback(&self, section: Section, result: CommandResult<()>) -> CommandResult<Response> {
        match result {
            Ok(()) => Ok(self.redirect(section)),
            Err(problem)
                if matches!(
                    problem.status(),
                    StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY
                ) || problem.code() == "reauthentication_required" =>
            {
                let key = format!("access.error.{}", problem.code());
                let message = self
                    .locale()
                    .messages()
                    .get(&key)
                    .map(String::as_str)
                    .unwrap_or_else(|| self.locale().text("access.error.invalid"));
                let mut response = self.render(section, |shell, root| {
                    Failure {
                        shell,
                        back: &format!("{root}{}", section.path()),
                        message,
                        reauth: self
                            .identity_routes()
                            .then_some(REAUTH)
                            .filter(|_| problem.code() == "reauthentication_required"),
                    }
                    .render()
                })?;
                *response.status_mut() = problem.status();
                Ok(response)
            }
            Err(problem) => Err(problem),
        }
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
}

impl Chooser<'_> {
    fn role(&self, role: &Role) -> &str {
        self.shell.page.text(organisations::role_label(*role))
    }
}

async fn chooser(State(state): State<AdminState>, session: SessionRequest) -> CommandResult<Response> {
    let choices = organisations::choices(&state.store, &session).await?;
    let token = session.csrf_token();
    let locale = session.identity.locale;
    let status_navigation = organisations::selected_status_navigation(&state, &choices, locale);
    html(
        Chooser {
            shell: AppShell {
                page: Shell {
                    locale,
                    title: locale.text("access.choose"),
                    home_href: CHOOSER,
                    csrf_token: Some(token.expose()),
                },
                organisation: None,
                navigation: &status_navigation.links(),
                breadcrumbs: &[],
                account: REGISTERED_FEATURES.contains(&"identity").then_some(NavigationLink {
                    href: "/app/account",
                    label: locale.text("nav.account"),
                    current: false,
                }),
                sign_out: REGISTERED_FEATURES.contains(&"identity").then_some("/app/sign-out"),
            },
            email: session.identity.verified_email.as_ref().map(Secret::expose),
            choices: &choices,
            identity: REGISTERED_FEATURES.contains(&"identity"),
        }
        .render(),
    )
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
    let role = context.actor.role().ok_or_else(ApiProblem::unauthorized)?;
    context.render(Section::Home, |shell, _| {
        Home {
            shell,
            name: &context.actor.organisation().name,
            role: context.locale().text(organisations::role_label(role)),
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
    options: &'a [(&'static str, &'static str)],
    next_members: Option<String>,
    next_invitations: Option<String>,
    identity: bool,
}

struct MemberRow {
    member: members::Member,
    role: &'static str,
    editable: bool,
}

struct InviteRow {
    invite: members::Invitation,
    role: &'static str,
    status: &'static str,
    editable: bool,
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
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let member_page = page(
        &state,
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
        &state,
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
    let members = member_page
        .items
        .into_iter()
        .map(|member| MemberRow {
            role: context.locale().text(organisations::role_label(member.role)),
            editable: context.actor.allows(members::role_permission(member.role, None)),
            member,
        })
        .collect::<Vec<_>>();
    let invites = invites_page
        .items
        .into_iter()
        .map(|invite| InviteRow {
            role: context.locale().text(organisations::role_label(invite.role)),
            status: if invite.accepted_at.is_some() {
                "access.members.accepted"
            } else if invite.revoked_at.is_some() {
                "access.members.revoked"
            } else if invite.expires_at <= now {
                "access.members.expired"
            } else {
                "access.members.pending"
            },
            editable: invite.open() && context.actor.allows(members::role_permission(invite.role, None)),
            invite,
        })
        .collect::<Vec<_>>();
    let link = |member, invitation| {
        format!(
            "?{}",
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
            options: &context.role_options(),
            next_members,
            next_invitations,
            identity: context.identity_routes(),
        }
        .render()
    })
}

#[derive(Deserialize)]
struct ChangeRole {
    account_id: i64,
    role: Role,
}

async fn change_role(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, ChangeRole>,
) -> CommandResult<Response> {
    members_command(state, guard, move |tx, actor, now| {
        members::change_role(tx, actor, form.account_id, form.role, now).map(|_| ())
    })
    .await
}

async fn remove_member(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    members_command(state, guard, move |tx, actor, now| {
        members::remove_member(tx, actor, id, now)
    })
    .await
}

async fn invite(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, members::Invite>,
) -> CommandResult<Response> {
    let mail = state.mail_queue.clone();
    members_command(state, guard, move |tx, actor, now| {
        members::invite(tx, actor, form, mail.as_ref(), now).map(|_| ())
    })
    .await
}

async fn resend(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    let mail = state.mail_queue.clone();
    members_command(state, guard, move |tx, actor, now| {
        members::resend_invitation(tx, actor, id, mail.as_ref(), now).map(|_| ())
    })
    .await
}

async fn revoke_invite(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    members_command(state, guard, move |tx, actor, now| {
        members::revoke_invitation(tx, actor, id, now)
    })
    .await
}

#[derive(Deserialize)]
struct Empty {}

async fn members_command(
    state: AdminState,
    request: OrgRequest,
    command: impl FnOnce(&rusqlite::Transaction<'_>, &Actor, i64) -> CommandResult<()> + Send + 'static,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let actor = context.actor.clone();
    let now = state.now();
    let result = state.store.write_with(move |tx| command(tx, &actor, now)).await;
    context.feedback(Section::Members, result)
}

#[derive(Template)]
#[template(path = "admin/access/settings.html")]
struct Settings<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    settings: &'a organisations::Settings,
    channels: &'a [(i64, String)],
    zones: &'a [Tz],
    owner: bool,
    fresh: bool,
    reauth: Option<&'a str>,
}

async fn settings(State(state): State<AdminState>, request: OrgRequest) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let actor = &context.actor;
    actor.require(Permission::ManageOrganisation)?;
    let settings = scoped_read(&state, actor, organisations::settings).await?;
    let channels = organisations::channels(&state.store, actor.scope()).await?;
    context.render(Section::Settings, |shell, root| {
        Settings {
            shell,
            root,
            settings: &settings,
            channels: &channels,
            zones: &chrono_tz::TZ_VARIANTS,
            owner: actor.allows(Permission::DeleteOrganisation),
            fresh: actor.require_recent_reauthentication(state.now()).is_ok(),
            reauth: context.identity_routes().then_some(REAUTH),
        }
        .render()
    })
}

#[derive(Deserialize)]
struct SettingsForm {
    slug: String,
    name: String,
    time_zone: String,
    audit_retention_days: i64,
    default_channel_id: String,
}

async fn save_settings(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, SettingsForm>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let default_channel_id = match form.default_channel_id.as_str() {
        "keep" => None,
        "" => Some(None),
        id => Some(Some(id.parse().map_err(|_| invalid("default_channel_id"))?)),
    };
    let patch = organisations::UpdateSettings {
        slug: Some(form.slug),
        name: Some(form.name),
        time_zone: Some(form.time_zone),
        audit_retention_days: Some(form.audit_retention_days),
        default_channel_id,
    };
    let now = state.now();
    let actor = context.actor.clone();
    match state
        .store
        .write_with(move |tx| organisations::update(tx, &actor, patch, now))
        .await
    {
        Ok(settings) => Ok(Redirect::to(&format!("/app/o/{}/settings", settings.slug)).into_response()),
        Err(problem) => context.feedback(Section::Settings, Err(problem)),
    }
}

async fn remove_organisation(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, super::api::ConfirmDelete>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    match delete_organisation(&state, context.actor.clone(), form.confirm).await {
        Ok(()) => Ok(Redirect::to(CHOOSER).into_response()),
        Err(problem) => context.feedback(Section::Settings, Err(problem)),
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
}

struct TokenRow {
    token: tokens::TokenMetadata,
    scope_label: &'static str,
    expiry: String,
    last_used: String,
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
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let now = state.now();
    let result = page(
        &state,
        &context.actor,
        "tokens",
        Permission::ReadTokens,
        p,
        move |conn, scope, after, size| tokens::list_tokens(conn, scope, now, after, size),
        |token| token.id,
    )
    .await?;
    let monitors = tokens::push_monitors(&state.store, context.actor.scope()).await?;
    let rows = result
        .items
        .into_iter()
        .map(|token| TokenRow {
            scope_label: context.locale().text(scope_key(token.scope)),
            expiry: token.expires_at.map_or_else(
                || context.locale().text("access.none").into(),
                |at| context.locale_time(at),
            ),
            last_used: token.last_used_at.map_or_else(
                || context.locale().text("access.tokens.never_used").into(),
                |at| context.locale_time(at),
            ),
            token,
        })
        .collect::<Vec<_>>();
    let scopes = [TokenScope::Read, TokenScope::Write, TokenScope::Admin, TokenScope::Push]
        .into_iter()
        .filter(|scope| *scope != TokenScope::Push || !monitors.is_empty())
        .map(|scope| (scope, context.locale().text(scope_key(scope))))
        .collect::<Vec<_>>();
    let request_key = random_secret("")?;
    context.render(Section::Tokens, |shell, root| {
        Tokens {
            shell,
            root,
            tokens: &rows,
            next: result.next_cursor.as_deref(),
            scopes: &scopes,
            push_monitors: &monitors,
            fresh: context.actor.require_recent_reauthentication(now).is_ok(),
            reauth: context.identity_routes().then_some(REAUTH),
            request_key: request_key.expose(),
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
    let now = state.now();
    let expires_at = if form.expires_on.is_empty() {
        None
    } else {
        let end = NaiveDate::parse_from_str(&form.expires_on, "%Y-%m-%d")
            .ok()
            .and_then(|day| day.succ_opt())
            .ok_or_else(|| invalid("expires_at"))?;
        Some(end.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp())
    };
    let monitor_id = if form.monitor_id.is_empty() {
        None
    } else {
        Some(form.monitor_id.parse().map_err(|_| invalid("monitor_id"))?)
    };
    if let Some(id) = monitor_id {
        scoped_read(&state, &context.actor, move |conn, scope| {
            tokens::monitor_kind(conn, scope, id)
        })
        .await?;
    }
    context.actor.require(Permission::IssueTokens)?;
    if let Err(problem) = context.actor.require_recent_reauthentication(now) {
        return context.feedback(Section::Tokens, Err(problem));
    }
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
    let key = IdempotencyRequest::from_request(&context.actor, &Method::POST, &uri, &headers, &canonical)?;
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
    .await;
    match outcome {
        Ok(outcome) => Ok(outcome.response),
        Err(problem) => context.feedback(Section::Tokens, Err(problem)),
    }
}

async fn revoke_token(
    State(state): State<AdminState>,
    Id(id): Id,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let actor = context.actor.clone();
    let now = state.now();
    let result = state
        .store
        .write_with(move |tx| tokens::revoke(tx, &actor, id, now))
        .await;
    context.feedback(Section::Tokens, result)
}

#[derive(Template)]
#[template(path = "admin/access/audit.html")]
struct Audit<'a> {
    shell: AppShell<'a>,
    events: &'a [AuditRow],
    next: Option<&'a str>,
}

struct AuditRow {
    date: String,
    resource: String,
    action: String,
}

async fn audit(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    let result = audit_page(&state, &context.actor, p).await?;
    let locale = context.locale();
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
        .map(|entry| AuditRow {
            date: context.locale_time(entry.occurred_at),
            resource: label("resource", &entry.resource),
            action: label("action", &entry.action),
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
