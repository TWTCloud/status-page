use super::super::contract::{Role, RoleKey};
use super::super::{append_audit_detail, AuditAction, AuditDetail, AuditResource, Locale};
use super::lookup::{current_permissions, scoped};
use super::organisations::role_label;
use super::CommandResult;
use crate::error::{invalid, Error, Result};
use crate::http::admin::identity::session_in;
use crate::http::admin::{Actor, ApiProblem, Permission, Permissions, RoleUsage};
use crate::store::OrgScope;
use rusqlite::{params, Connection, Row, Transaction};
use serde::{Deserialize, Serialize};

pub(super) const MAX_NAME: usize = 64;
pub(super) const MAX_DESCRIPTION: usize = 240;

#[derive(Serialize)]
pub(super) struct RoleDefinition {
    pub key: RoleKey,
    pub name: String,
    pub description: Option<String>,
    #[serde(skip)]
    pub role: Role,
    pub permissions: Vec<Permission>,
    pub members: i64,
    pub invitations: i64,
    pub groups: i64,
    pub predefined: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    pub name: String,
    pub description: Option<String>,
    pub permissions: Vec<Permission>,
}

fn custom_role(row: &Row<'_>) -> rusqlite::Result<Role> {
    Ok(Role::Custom {
        id: row.get(0)?,
        permissions: Permissions::from_mask(row.get(3)?).ok_or(rusqlite::Error::InvalidQuery)?,
    })
}

fn custom_definition(row: &Row<'_>) -> rusqlite::Result<RoleDefinition> {
    let role = custom_role(row)?;
    Ok(RoleDefinition {
        key: role.key(),
        name: row.get(1)?,
        description: row.get(2)?,
        role,
        permissions: role.permissions().iter().collect(),
        members: row.get(4)?,
        invitations: row.get(5)?,
        groups: row.get(6)?,
        predefined: false,
    })
}

fn builtin_definition(conn: &Connection, scope: OrgScope, role: Role, now: i64) -> Result<RoleDefinition> {
    let key = role.key();
    let (members, invitations, groups) = conn.query_row(
        "SELECT
            (SELECT count(*) FROM membership WHERE org_id = ?1 AND role = ?2),
            (SELECT count(*) FROM invitation WHERE org_id = ?1 AND role = ?2
               AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > ?3),
            (SELECT count(*) FROM user_group_role WHERE org_id = ?1 AND role = ?2)",
        params![scope.org_id, key, now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(RoleDefinition {
        key,
        name: role_label(Locale::En, role, None).into(),
        description: None,
        role,
        permissions: role.permissions().iter().collect(),
        members,
        invitations,
        groups,
        predefined: true,
    })
}

const CUSTOM_DEFINITIONS: &str = "SELECT r.id, r.name, r.description, r.permissions,
        (SELECT count(*) FROM membership m WHERE m.org_id = r.org_id AND m.custom_role_id = r.id),
        (SELECT count(*) FROM invitation i WHERE i.org_id = r.org_id AND i.role = 'role-' || r.id
           AND i.accepted_at IS NULL AND i.revoked_at IS NULL AND i.expires_at > ?2),
        (SELECT count(*) FROM user_group_role x WHERE x.org_id = r.org_id AND x.custom_role_id = r.id)
    FROM organization_role r WHERE r.org_id = ?1";

pub(super) fn list(conn: &Connection, scope: OrgScope, now: i64) -> Result<Vec<RoleDefinition>> {
    let mut roles = Role::BUILT_INS
        .into_iter()
        .map(|role| builtin_definition(conn, scope, role, now))
        .collect::<Result<Vec<_>>>()?;
    let mut query = conn.prepare(&format!("{CUSTOM_DEFINITIONS} ORDER BY r.name_key, r.id"))?;
    let custom = query.query_map(params![scope.org_id, now], custom_definition)?;
    for role in custom {
        roles.push(role?);
    }
    Ok(roles)
}

pub(super) fn get(conn: &Connection, scope: OrgScope, key: RoleKey, now: i64) -> Result<RoleDefinition> {
    match key {
        RoleKey::Custom(id) => scoped(conn.query_row(
            &format!("{CUSTOM_DEFINITIONS} AND r.id = ?3"),
            params![scope.org_id, now, id],
            custom_definition,
        )),
        _ => builtin_definition(conn, scope, key.builtin().ok_or(Error::NotFound)?, now),
    }
}

pub(super) fn resolve(conn: &Connection, scope: OrgScope, key: RoleKey) -> Result<Role> {
    match key {
        RoleKey::Custom(id) => scoped(conn.query_row(
            "SELECT id, name, description, permissions FROM organization_role WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id],
            custom_role,
        )),
        _ => key.builtin().ok_or(Error::NotFound),
    }
}

pub(super) fn can_delegate(actor: &Actor, role: Role) -> bool {
    role.permissions().iter().all(|permission| actor.allows(permission))
}

pub(super) fn can_duplicate(actor: &Actor, role: Role) -> bool {
    actor.allows(Permission::ManageRoles)
        && role
            .permissions()
            .delegable()
            .iter()
            .all(|permission| actor.allows(permission))
}

fn require_manage(tx: &Transaction<'_>, actor: &Actor, now: i64) -> CommandResult<Permissions> {
    let current = current_permissions(tx, actor, now)?;
    current
        .contains(Permission::ManageRoles)
        .then_some(current)
        .ok_or_else(ApiProblem::forbidden)
}

fn require_subset(requested: Permissions, current: Permissions) -> CommandResult<()> {
    requested
        .is_subset_of(current)
        .then_some(())
        .ok_or_else(ApiProblem::forbidden)
}

pub(super) fn require_recent(tx: &Transaction<'_>, actor: &Actor, now: i64) -> CommandResult<()> {
    let digest = actor.session_digest().ok_or_else(ApiProblem::forbidden)?;
    session_in(tx, digest, now)?
        .filter(|identity| {
            actor
                .session()
                .is_some_and(|session| session.account_id == identity.account_id)
        })
        .ok_or_else(ApiProblem::unauthorized)?
        .require_recent_reauthentication(now)
}

struct ValidRole {
    name: String,
    name_key: String,
    description: Option<String>,
    permissions: Permissions,
}

fn validate(input: Input) -> Result<ValidRole> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(invalid("name"));
    }
    let name_key = name.to_lowercase();
    if Role::BUILT_INS.into_iter().any(|role| {
        role.key().as_builtin_str() == Some(name_key.as_str())
            || [Locale::En, Locale::Fr]
                .into_iter()
                .any(|locale| role_label(locale, role, None).to_lowercase() == name_key)
    }) {
        return Err(invalid("name"));
    }
    let description = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if description.is_some_and(|text| {
        text.chars().count() > MAX_DESCRIPTION
            || text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t'))
    }) {
        return Err(invalid("description"));
    }
    if input
        .permissions
        .iter()
        .any(|permission| *permission != Permission::Read && !Permission::DELEGABLE.contains(permission))
    {
        return Err(invalid("permissions"));
    }
    Ok(ValidRole {
        name: name.into(),
        name_key,
        description: description.map(str::to_owned),
        permissions: Permissions::from_permissions(input.permissions.into_iter().chain([Permission::Read])),
    })
}

fn require_unique_name(conn: &Connection, scope: OrgScope, name_key: &str, except: Option<i64>) -> CommandResult<()> {
    let taken = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM organization_role WHERE org_id = ?1 AND name_key = ?2
           AND (?3 IS NULL OR id <> ?3))",
            params![scope.org_id, name_key, except],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    (!taken)
        .then_some(())
        .ok_or_else(|| ApiProblem::conflict("role_name_in_use"))
}

fn audit(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    action: AuditAction,
    now: i64,
    detail: AuditDetail,
) -> Result<()> {
    append_audit_detail(
        tx,
        actor.scope(),
        actor.id(),
        (AuditResource::Role, Some(id)),
        action,
        now,
        detail,
    )
}

pub(super) fn create(tx: &Transaction<'_>, actor: &Actor, input: Input, now: i64) -> CommandResult<RoleDefinition> {
    let current = require_manage(tx, actor, now)?;
    let ValidRole {
        name,
        name_key,
        description,
        permissions,
    } = validate(input)?;
    require_subset(permissions, current)?;
    let scope = actor.scope();
    require_unique_name(tx, scope, &name_key, None)?;
    let id = tx
        .query_row(
            "INSERT INTO organization_role (org_id, name, name_key, description, permissions)
         VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            params![scope.org_id, name, name_key, description, permissions.mask()],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    let role = get(tx, scope, RoleKey::Custom(id), now)?;
    audit(
        tx,
        actor,
        id,
        AuditAction::Created,
        now,
        AuditDetail::RoleChanged {
            name,
            before: Vec::new(),
            after: role.permissions.clone(),
        },
    )?;
    Ok(role)
}

pub(super) fn duplicate(
    tx: &Transaction<'_>,
    actor: &Actor,
    key: RoleKey,
    name: String,
    now: i64,
) -> CommandResult<RoleDefinition> {
    let source = get(tx, actor.scope(), key, now)?;
    create(
        tx,
        actor,
        Input {
            name,
            description: source.description,
            permissions: source.role.permissions().delegable().iter().collect(),
        },
        now,
    )
}

pub(super) fn update(
    tx: &Transaction<'_>,
    actor: &Actor,
    key: RoleKey,
    input: Input,
    now: i64,
) -> CommandResult<RoleDefinition> {
    let scope = actor.scope();
    let old = get(tx, scope, key, now)?;
    let current = require_manage(tx, actor, now)?;
    let RoleKey::Custom(id) = key else {
        return Err(ApiProblem::conflict("predefined_role"));
    };
    require_subset(old.role.permissions(), current)?;
    let ValidRole {
        name,
        name_key,
        description,
        permissions,
    } = validate(input)?;
    require_subset(permissions, current)?;
    require_recent(tx, actor, now)?;
    require_unique_name(tx, scope, &name_key, Some(id))?;
    if old.name == name && old.description == description && old.role.permissions() == permissions {
        return Ok(old);
    }
    tx.execute(
        "UPDATE organization_role SET name = ?3, name_key = ?4, description = ?5, permissions = ?6
         WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id, name, name_key, description, permissions.mask()],
    )
    .map_err(Error::from)?;
    let role = get(tx, scope, key, now)?;
    audit(
        tx,
        actor,
        id,
        AuditAction::Updated,
        now,
        AuditDetail::RoleChanged {
            name,
            before: old.permissions,
            after: role.permissions.clone(),
        },
    )?;
    Ok(role)
}

pub(super) fn delete(tx: &Transaction<'_>, actor: &Actor, key: RoleKey, now: i64) -> CommandResult<()> {
    let scope = actor.scope();
    let role = get(tx, scope, key, now)?;
    let current = require_manage(tx, actor, now)?;
    let RoleKey::Custom(id) = key else {
        return Err(ApiProblem::conflict("predefined_role"));
    };
    require_subset(role.role.permissions(), current)?;
    require_recent(tx, actor, now)?;
    if role.members > 0 || role.invitations > 0 || role.groups > 0 {
        return Err(ApiProblem::conflict("role_in_use").with_role_usage(RoleUsage {
            members: role.members,
            invitations: role.invitations,
            groups: role.groups,
        }));
    }
    tx.execute(
        "UPDATE invitation SET role_name = ?3 WHERE org_id = ?1 AND role = ?2",
        params![scope.org_id, key, role.name],
    )
    .map_err(Error::from)?;
    tx.execute(
        "DELETE FROM organization_role WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id],
    )
    .map_err(Error::from)?;
    audit(
        tx,
        actor,
        id,
        AuditAction::Deleted,
        now,
        AuditDetail::RoleChanged {
            name: role.name,
            before: role.permissions,
            after: Vec::new(),
        },
    )?;
    Ok(())
}
