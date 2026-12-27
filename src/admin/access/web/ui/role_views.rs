use super::{scoped_read, Confirmation, Context, Empty, Notice, Parameters, Refusal, Section};
use crate::http::admin::access::{organisations, roles, CommandResult};
use crate::http::admin::contract::RoleKey;
use crate::http::admin::{AdminState, ApiProblem, AppShell, BrowserForm, Locale, OrgRequest, Permission, RoleUsage};
use askama::Template;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde::Deserialize;

use super::super::RolePath;

type Fields = Vec<(String, String)>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/app/o/{slug}/roles", get(index))
        .route("/app/o/{slug}/roles/new", get(new_form).post(create))
        .route("/app/o/{slug}/roles/{role}/edit", get(edit_form).post(update))
        .route("/app/o/{slug}/roles/{role}/duplicate", get(copy_form).post(duplicate))
        .route("/app/o/{slug}/roles/{role}/delete", get(delete_form).post(delete))
}

pub(super) fn label(locale: Locale, role: &roles::RoleDefinition) -> &str {
    organisations::role_label(locale, role.role, (!role.predefined).then_some(role.name.as_str()))
}

pub(super) fn permission_label(permission: Permission) -> &'static str {
    match permission {
        Permission::Read => "access.roles.permission.read",
        Permission::OperateMonitors => "access.roles.permission.operate_monitors",
        Permission::ManageMonitors => "access.roles.permission.manage_monitors",
        Permission::ManageMaintenance => "access.roles.permission.manage_maintenance",
        Permission::ManageIncidents => "access.roles.permission.manage_incidents",
        Permission::ManagePages => "access.roles.permission.manage_pages",
        Permission::ManageChannels => "access.roles.permission.manage_channels",
        Permission::ManageOrganisation => "access.roles.permission.manage_organisation",
        Permission::ManageMembers => "access.roles.permission.manage_members",
        Permission::ManageRoles => "access.roles.permission.manage_roles",
        Permission::ReadTokens => "access.roles.permission.read_tokens",
        Permission::IssueTokens => "access.roles.permission.issue_tokens",
        Permission::RevokeTokens => "access.roles.permission.revoke_tokens",
        Permission::ReadAudit => "access.roles.permission.read_audit",
        Permission::DeleteOrganisation => "access.roles.permission.delete_organisation",
        Permission::GrantOwner => "access.roles.permission.grant_owner",
    }
}

const PERMISSION_GROUPS: &[(&str, &[Permission])] = &[
    (
        "nav.monitors",
        &[Permission::OperateMonitors, Permission::ManageMonitors],
    ),
    ("nav.maintenance", &[Permission::ManageMaintenance]),
    ("nav.incidents", &[Permission::ManageIncidents]),
    ("nav.pages", &[Permission::ManagePages]),
    ("access.roles.channels", &[Permission::ManageChannels]),
    (
        "access.home",
        &[Permission::ManageOrganisation, Permission::ManageRoles],
    ),
    ("nav.members", &[Permission::ManageMembers]),
    (
        "nav.tokens",
        &[
            Permission::ReadTokens,
            Permission::IssueTokens,
            Permission::RevokeTokens,
        ],
    ),
    ("nav.audit", &[Permission::ReadAudit]),
];

#[derive(Template)]
#[template(path = "admin/access/roles.html")]
struct RoleIndex<'a> {
    shell: AppShell<'a>,
    base: String,
    predefined: &'a [RoleRow],
    custom: &'a [RoleRow],
    notice: Option<&'a str>,
}

struct RoleRow {
    key: RoleKey,
    name: String,
    description: Option<String>,
    members: i64,
    invitations: i64,
    groups: i64,
    can_duplicate: bool,
    can_edit: bool,
}

impl RoleRow {
    fn new(context: &Context, role: roles::RoleDefinition) -> Self {
        let name = label(context.locale(), &role).to_owned();
        let description = if role.predefined {
            let key = format!("access.role.{}.detail", role.key);
            context.message(&key).map(str::to_owned)
        } else {
            role.description
        };
        Self {
            key: role.key,
            name,
            description,
            members: role.members,
            invitations: role.invitations,
            groups: role.groups,
            can_duplicate: roles::can_duplicate(&context.actor, role.role),
            can_edit: !role.predefined && roles::can_delegate(&context.actor, role.role),
        }
    }
}

async fn index(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(confirm): Parameters<Confirmation>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &request)?;
    context.actor.require(Permission::ManageRoles)?;
    let now = state.now();
    let items = scoped_read(&state, &context.actor, move |conn, scope| roles::list(conn, scope, now)).await?;
    let (predefined, custom): (Vec<_>, Vec<_>) = items.into_iter().partition(|role| role.predefined);
    let predefined = predefined
        .into_iter()
        .map(|role| RoleRow::new(&context, role))
        .collect::<Vec<_>>();
    let custom = custom
        .into_iter()
        .map(|role| RoleRow::new(&context, role))
        .collect::<Vec<_>>();
    context.render(Section::Roles, |shell, root| {
        RoleIndex {
            shell,
            base: format!("{root}/roles"),
            predefined: &predefined,
            custom: &custom,
            notice: context.notice(confirm.notice),
        }
        .render()
    })
}

#[derive(Clone, Copy)]
enum Editor {
    Create,
    Edit(RoleKey),
    Duplicate(RoleKey),
}

impl Editor {
    fn action(self, root: &str) -> String {
        match self {
            Self::Create => format!("{root}/roles/new"),
            Self::Edit(key) => format!("{root}/roles/{key}/edit"),
            Self::Duplicate(key) => format!("{root}/roles/{key}/duplicate"),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Create => "access.roles.new",
            Self::Edit(_) => "access.roles.edit",
            Self::Duplicate(_) => "access.roles.duplicate",
        }
    }
}

#[derive(Default)]
struct Values {
    name: String,
    description: String,
    permissions: Vec<Permission>,
}

impl Values {
    fn parse(fields: Fields) -> CommandResult<Self> {
        let mut name = None;
        let mut description = None;
        let mut permissions = Vec::new();
        for (field, value) in fields {
            match field.as_str() {
                "name" if name.is_none() => name = Some(value),
                "description" if description.is_none() => description = Some(value),
                "permissions" => permissions.push(
                    Permission::DELEGABLE
                        .iter()
                        .copied()
                        .find(|permission| permission.as_str() == value)
                        .ok_or_else(|| ApiProblem::bad_request("invalid_form"))?,
                ),
                _ => return Err(ApiProblem::bad_request("invalid_form")),
            }
        }
        Ok(Self {
            name: name.unwrap_or_default(),
            description: description.unwrap_or_default(),
            permissions,
        })
    }

    fn input(&self) -> roles::Input {
        roles::Input {
            name: self.name.clone(),
            description: Some(self.description.clone()),
            permissions: self.permissions.clone(),
        }
    }
}

struct PermissionGroup {
    label: &'static str,
    choices: Vec<PermissionChoice>,
}

struct PermissionChoice {
    key: &'static str,
    label: &'static str,
    checked: bool,
}

#[derive(Template)]
#[template(path = "admin/access/role_form.html")]
struct RoleForm<'a> {
    shell: AppShell<'a>,
    title: &'static str,
    action: String,
    back: String,
    values: &'a Values,
    source: Option<&'a str>,
    groups: &'a [PermissionGroup],
    refusal: Option<&'a Refusal>,
    duplicate: bool,
    needs_reauth: bool,
    reauth: Option<&'a str>,
}

async fn role(context: &Context, key: RoleKey) -> CommandResult<roles::RoleDefinition> {
    context.actor.require(Permission::ManageRoles)?;
    let now = context.state.now();
    scoped_read(&context.state, &context.actor, move |conn, scope| {
        roles::get(conn, scope, key, now)
    })
    .await
}

async fn editor(
    context: &Context,
    mode: Editor,
    submitted: Option<Values>,
    problem: Option<&ApiProblem>,
) -> CommandResult<Response> {
    context.actor.require(Permission::ManageRoles)?;
    let (definition, duplicate) = match mode {
        Editor::Create => (None, false),
        Editor::Edit(key) => {
            let definition = role(context, key).await?;
            if definition.predefined || !roles::can_delegate(&context.actor, definition.role) {
                return Err(ApiProblem::forbidden());
            }
            (Some(definition), false)
        }
        Editor::Duplicate(key) => {
            let definition = role(context, key).await?;
            if !roles::can_duplicate(&context.actor, definition.role) {
                return Err(ApiProblem::forbidden());
            }
            (Some(definition), true)
        }
    };
    let values = submitted.unwrap_or_else(|| {
        definition.as_ref().map_or_else(Values::default, |definition| Values {
            name: if duplicate {
                String::new()
            } else {
                definition.name.clone()
            },
            description: definition.description.clone().unwrap_or_default(),
            permissions: definition.permissions.clone(),
        })
    });
    let selected = if duplicate {
        definition.as_ref().map_or(&[][..], |role| role.permissions.as_slice())
    } else {
        values.permissions.as_slice()
    };
    let groups = PERMISSION_GROUPS
        .iter()
        .filter_map(|(label, permissions)| {
            let choices = permissions
                .iter()
                .copied()
                .filter(|permission| context.actor.allows(*permission) && (!duplicate || selected.contains(permission)))
                .map(|permission| PermissionChoice {
                    key: permission.as_str(),
                    label: permission_label(permission),
                    checked: selected.contains(&permission),
                })
                .collect::<Vec<_>>();
            (!choices.is_empty()).then_some(PermissionGroup { label, choices })
        })
        .collect::<Vec<_>>();
    let action = mode.action(&context.root);
    let needs_reauth = matches!(mode, Editor::Edit(_))
        && (context
            .actor
            .require_recent_reauthentication(context.state.now())
            .is_err()
            || problem.is_some_and(|problem| problem.code() == "reauthentication_required"));
    let reauth = context.reauthentication_for(&action);
    let refusal = problem.and_then(|problem| match problem.code() {
        "role_name_in_use" => Some(Refusal {
            field: "name",
            message: context.locale().text("access.error.role_name_in_use"),
        }),
        _ if problem.field() == Some("name") => Some(Refusal {
            field: "name",
            message: context.locale().text("access.roles.invalid_name"),
        }),
        _ => context.refusal(problem),
    });
    let mut response = context.render(Section::Roles, |shell, root| {
        RoleForm {
            shell,
            title: mode.title(),
            action,
            back: format!("{root}/roles"),
            values: &values,
            source: definition.as_ref().map(|role| label(context.locale(), role)),
            groups: &groups,
            refusal: refusal.as_ref(),
            duplicate,
            needs_reauth,
            reauth: reauth.as_deref(),
        }
        .render()
    })?;
    if let Some(problem) = problem {
        *response.status_mut() = problem.status();
    }
    Ok(response)
}

async fn new_form(State(state): State<AdminState>, request: OrgRequest) -> CommandResult<Response> {
    editor(&Context::new(&state, &request)?, Editor::Create, None, None).await
}

async fn edit_form(
    State(state): State<AdminState>,
    request: OrgRequest,
    RolePath(key): RolePath,
) -> CommandResult<Response> {
    editor(&Context::new(&state, &request)?, Editor::Edit(key), None, None).await
}

async fn copy_form(
    State(state): State<AdminState>,
    request: OrgRequest,
    RolePath(key): RolePath,
) -> CommandResult<Response> {
    editor(&Context::new(&state, &request)?, Editor::Duplicate(key), None, None).await
}

async fn create(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, Fields>,
) -> CommandResult<Response> {
    save(&Context::new(&state, &guard)?, Editor::Create, Values::parse(form)?).await
}

async fn update(
    State(state): State<AdminState>,
    RolePath(key): RolePath,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, Fields>,
) -> CommandResult<Response> {
    save(&Context::new(&state, &guard)?, Editor::Edit(key), Values::parse(form)?).await
}

#[derive(Deserialize)]
struct Duplicate {
    name: String,
}

async fn duplicate(
    State(state): State<AdminState>,
    RolePath(key): RolePath,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, Duplicate>,
) -> CommandResult<Response> {
    let values = Values {
        name: form.name,
        ..Values::default()
    };
    save(&Context::new(&state, &guard)?, Editor::Duplicate(key), values).await
}

async fn save(context: &Context, mode: Editor, values: Values) -> CommandResult<Response> {
    let actor = context.actor.clone();
    let now = context.state.now();
    let input = values.input();
    let result = context
        .state
        .store
        .write_with(move |tx| match mode {
            Editor::Create => roles::create(tx, &actor, input, now),
            Editor::Edit(key) => roles::update(tx, &actor, key, input, now),
            Editor::Duplicate(key) => roles::duplicate(tx, &actor, key, input.name, now),
        })
        .await;
    match result {
        Ok(_) => Ok(context.confirm(Section::Roles, Notice::RoleSaved)),
        Err(problem)
            if problem.field().is_some()
                || matches!(problem.code(), "role_name_in_use" | "reauthentication_required") =>
        {
            editor(context, mode, Some(values), Some(&problem)).await
        }
        Err(problem) => context.failure(Section::Roles, problem),
    }
}

#[derive(Template)]
#[template(path = "admin/access/role_delete.html")]
struct DeleteForm<'a> {
    shell: AppShell<'a>,
    name: &'a str,
    action: String,
    back: String,
    in_use: bool,
    members: i64,
    invitations: i64,
    groups: i64,
    needs_reauth: bool,
    reauth: Option<&'a str>,
}

async fn delete_form(
    State(state): State<AdminState>,
    request: OrgRequest,
    RolePath(key): RolePath,
) -> CommandResult<Response> {
    deleting(&Context::new(&state, &request)?, key, None).await
}

async fn deleting(context: &Context, key: RoleKey, problem: Option<&ApiProblem>) -> CommandResult<Response> {
    let definition = role(context, key).await?;
    if definition.predefined || !roles::can_delegate(&context.actor, definition.role) {
        return Err(ApiProblem::forbidden());
    }
    let RoleUsage {
        members,
        invitations,
        groups,
    } = problem.and_then(ApiProblem::role_usage).unwrap_or(RoleUsage {
        members: definition.members,
        invitations: definition.invitations,
        groups: definition.groups,
    });
    let action = format!("{}/roles/{key}/delete", context.root);
    let needs_reauth = context
        .actor
        .require_recent_reauthentication(context.state.now())
        .is_err()
        || problem.is_some_and(|problem| problem.code() == "reauthentication_required");
    let reauth = context.reauthentication_for(&action);
    let mut response = context.render(Section::Roles, |shell, root| {
        DeleteForm {
            shell,
            name: &definition.name,
            action,
            back: format!("{root}/roles"),
            in_use: members > 0 || invitations > 0 || groups > 0,
            members,
            invitations,
            groups,
            needs_reauth,
            reauth: reauth.as_deref(),
        }
        .render()
    })?;
    if let Some(problem) = problem {
        *response.status_mut() = problem.status();
    }
    Ok(response)
}

async fn delete(
    State(state): State<AdminState>,
    RolePath(key): RolePath,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Empty>,
) -> CommandResult<Response> {
    let context = Context::new(&state, &guard)?;
    let actor = context.actor.clone();
    let now = state.now();
    match state
        .store
        .write_with(move |tx| roles::delete(tx, &actor, key, now))
        .await
    {
        Ok(()) => Ok(context.confirm(Section::Roles, Notice::RoleDeleted)),
        Err(problem) if matches!(problem.code(), "role_in_use" | "reauthentication_required") => {
            deleting(&context, key, Some(&problem)).await
        }
        Err(problem) => context.failure(Section::Roles, problem),
    }
}
