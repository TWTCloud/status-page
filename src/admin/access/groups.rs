//! Group roles as seen by an organisation: who may give or withdraw one, and what a change
//! does to the accounts concerned. Groups themselves are managed by the platform.

use super::super::contract::{Role, RoleKey};
use super::super::{append_audit_detail, AuditAction, AuditDetail, AuditResource};
use super::lookup::{account_permissions, current_permissions, read_role, scoped};
use super::members::revoke_sessions;
use super::{roles, CommandResult};
use crate::error::{invalid, Error, Result};
use crate::http::admin::{Actor, ActorId, ApiProblem, Permission, Permissions};
use crate::store::OrgScope;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

/// A group with access to the organisation being viewed.
#[derive(Serialize)]
pub(super) struct OrganisationGroup {
    pub id: i64,
    pub name: String,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_name: Option<String>,
    pub members: Vec<String>,
}

pub(super) fn list(conn: &Connection, scope: OrgScope) -> Result<Vec<OrganisationGroup>> {
    let mut query = conn.prepare(
        "SELECT g.id, g.name, x.role, r.permissions, r.name FROM user_group_role x
         JOIN user_group g ON g.id = x.group_id
         LEFT JOIN organization_role r ON r.org_id = x.org_id AND r.id = x.custom_role_id
         WHERE x.org_id = ?1 ORDER BY g.name_key, g.id",
    )?;
    let mut groups = query
        .query_map([scope.org_id], |row| {
            Ok(OrganisationGroup {
                id: row.get(0)?,
                name: row.get(1)?,
                role: read_role(row, 2, 3)?,
                role_name: row.get(4)?,
                members: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut members = conn.prepare(
        "SELECT a.email FROM user_group_member m JOIN account a ON a.id = m.account_id
         WHERE m.group_id = ?1 ORDER BY a.email",
    )?;
    for group in &mut groups {
        group.members = members
            .query_map([group.id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(groups)
}

fn group_members(conn: &Connection, group_id: i64) -> Result<Vec<i64>> {
    let mut query = conn.prepare("SELECT account_id FROM user_group_member WHERE group_id = ?1 ORDER BY account_id")?;
    let members = query.query_map([group_id], |row| row.get(0))?;
    Ok(members.collect::<rusqlite::Result<_>>()?)
}

/// Every organisation where the group holds a role, with the name of a custom role.
pub(crate) fn group_roles(conn: &Connection, group_id: i64) -> Result<Vec<(OrgScope, Role, Option<String>)>> {
    let mut query = conn.prepare(
        "SELECT x.org_id, x.role, r.permissions, r.name FROM user_group_role x
         LEFT JOIN organization_role r ON r.org_id = x.org_id AND r.id = x.custom_role_id
         WHERE x.group_id = ?1 ORDER BY x.org_id",
    )?;
    let roles = query.query_map([group_id], |row| {
        Ok((OrgScope { org_id: row.get(0)? }, read_role(row, 1, 2)?, row.get(3)?))
    })?;
    Ok(roles.collect::<rusqlite::Result<_>>()?)
}

/// Nobody gives or withdraws through a group more than they could assign to a member.
/// Ownership stays nominative and is never given to a group.
pub(crate) fn may_assign(rights: Permissions, role: Role) -> bool {
    !role.allows(Permission::GrantOwner)
        && rights.contains(Permission::ManageMembers)
        && role.permissions().is_subset_of(rights)
}

/// The roles an actor holding `rights` may give a group, with the name of a custom role.
pub(crate) fn assignable_roles(
    conn: &Connection,
    scope: OrgScope,
    rights: Permissions,
    now: i64,
) -> Result<Vec<(Role, Option<String>)>> {
    Ok(roles::list(conn, scope, now)?
        .into_iter()
        .filter(|definition| may_assign(rights, definition.role))
        .map(|definition| (definition.role, (!definition.predefined).then_some(definition.name)))
        .collect())
}

fn group_name(conn: &Connection, group_id: i64) -> Result<String> {
    scoped(conn.query_row("SELECT name FROM user_group WHERE id = ?1", [group_id], |row| {
        row.get(0)
    }))
}

fn rights_in(conn: &Connection, org_id: i64, account_id: i64) -> Result<Permissions> {
    Ok(account_permissions(conn, org_id, account_id)?.unwrap_or(Permissions::NONE))
}

/// Changing who is in a group gives or takes away each of its roles.
fn require_every_role(
    conn: &Connection,
    account_id: i64,
    roles: &[(OrgScope, Role, Option<String>)],
) -> CommandResult<()> {
    for (scope, role, _) in roles {
        if !may_assign(rights_in(conn, scope.org_id, account_id)?, *role) {
            return Err(ApiProblem::forbidden());
        }
    }
    Ok(())
}

/// Applies `change`, then signs out every `(organisation, account)` whose rights it altered. An
/// account left without any role there also loses the tokens it issued for that organisation.
fn change_access(
    tx: &Transaction<'_>,
    concerned: &[(i64, i64)],
    now: i64,
    change: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let before = concerned
        .iter()
        .map(|&(org, account)| account_permissions(tx, org, account))
        .collect::<Result<Vec<_>>>()?;
    change()?;
    for (&(org, account), before) in concerned.iter().zip(before) {
        let after = account_permissions(tx, org, account)?;
        if after == before {
            continue;
        }
        if after.is_none() {
            tx.execute(
                "UPDATE api_token SET revoked_at = ?3 WHERE org_id = ?1 AND issued_by = ?2 AND revoked_at IS NULL",
                params![org, account, now],
            )?;
        }
        revoke_sessions(tx, account, now)?;
    }
    Ok(())
}

/// The role held by a group, and its name when it is a custom one.
type Held = (RoleKey, Option<String>);

fn audit(
    tx: &Transaction<'_>,
    actor: ActorId,
    scope: OrgScope,
    target: (AuditResource, i64),
    group: &str,
    (before, after): (Option<Held>, Option<Held>),
    now: i64,
) -> Result<()> {
    let action = match (&before, &after) {
        (None, _) => AuditAction::Created,
        (_, None) => AuditAction::Deleted,
        _ => AuditAction::Updated,
    };
    let (before, before_name) = before.map_or((None, None), |(role, name)| (Some(role), name));
    let (after, after_name) = after.map_or((None, None), |(role, name)| (Some(role), name));
    append_audit_detail(
        tx,
        scope,
        actor,
        (target.0, Some(target.1)),
        action,
        now,
        AuditDetail::GroupAccess {
            name: group.into(),
            before,
            after,
            before_name,
            after_name,
        },
    )
}

/// Gives, changes or withdraws (`desired` is `None`) the role a group holds in an organisation.
/// `rights` are the ones the actor holds there.
fn change_group_role(
    tx: &Transaction<'_>,
    actor: ActorId,
    rights: Permissions,
    scope: OrgScope,
    group_id: i64,
    desired: Option<RoleKey>,
    now: i64,
) -> CommandResult<()> {
    let group = group_name(tx, group_id)?;
    let current = group_roles(tx, group_id)?
        .into_iter()
        .find(|(held, ..)| held.org_id == scope.org_id)
        .map(|(_, role, name)| (role, name));
    if current.is_none() && desired.is_none() {
        return Err(ApiProblem::not_found());
    }
    let role = desired.map(|key| roles::resolve(tx, scope, key)).transpose()?;
    if role.is_some_and(|role| role.allows(Permission::GrantOwner)) {
        return Err(invalid("role").into());
    }
    let allowed = current
        .iter()
        .map(|(role, _)| *role)
        .chain(role)
        .all(|role| may_assign(rights, role));
    if !allowed {
        return Err(ApiProblem::forbidden());
    }
    let before = current.map(|(role, name)| (role.key(), name));
    if before.as_ref().map(|(role, _)| *role) == desired {
        return Ok(());
    }
    let concerned: Vec<_> = group_members(tx, group_id)?
        .into_iter()
        .map(|account| (scope.org_id, account))
        .collect();
    change_access(tx, &concerned, now, || {
        match desired {
            Some(key) => tx.execute(
                "INSERT INTO user_group_role (group_id, org_id, role, created_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(group_id, org_id) DO UPDATE SET role = excluded.role",
                params![group_id, scope.org_id, key, now],
            )?,
            None => tx.execute(
                "DELETE FROM user_group_role WHERE group_id = ?1 AND org_id = ?2",
                params![group_id, scope.org_id],
            )?,
        };
        Ok(())
    })?;
    let after = match desired {
        Some(key @ RoleKey::Custom(_)) => Some((key, Some(roles::get(tx, scope, key, now)?.name))),
        Some(key) => Some((key, None)),
        None => None,
    };
    let target = (AuditResource::UserGroup, group_id);
    Ok(audit(tx, actor, scope, target, &group, (before, after), now)?)
}

/// An organisation manager withdraws a group's access to their organisation.
pub(super) fn withdraw(tx: &Transaction<'_>, actor: &Actor, group_id: i64, now: i64) -> CommandResult<()> {
    let rights = current_permissions(tx, actor, now)?;
    change_group_role(tx, actor.id(), rights, actor.scope(), group_id, None, now)
}

/// A platform administrator sets a group's role, within their own rights in that organisation.
pub(crate) fn assign_group_role(
    tx: &Transaction<'_>,
    account_id: i64,
    org_id: i64,
    group_id: i64,
    desired: Option<RoleKey>,
    now: i64,
) -> CommandResult<()> {
    if desired.is_some() {
        let active = tx
            .query_row(
                "SELECT 1 FROM organization WHERE id = ?1 AND suspended_at IS NULL",
                [org_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(Error::from)?;
        active.ok_or_else(ApiProblem::not_found)?;
    }
    let rights = rights_in(tx, org_id, account_id)?;
    let actor = ActorId::Account(account_id);
    change_group_role(tx, actor, rights, OrgScope { org_id }, group_id, desired, now)
}

/// Adds or removes an account. Returns whether the group changed.
pub(crate) fn set_group_membership(
    tx: &Transaction<'_>,
    actor_account: i64,
    group_id: i64,
    account_id: i64,
    member: bool,
    now: i64,
) -> CommandResult<bool> {
    let group = group_name(tx, group_id)?;
    let roles = group_roles(tx, group_id)?;
    require_every_role(tx, actor_account, &roles)?;
    if group_members(tx, group_id)?.contains(&account_id) == member {
        return Ok(false);
    }
    let concerned: Vec<_> = roles.iter().map(|(scope, ..)| (scope.org_id, account_id)).collect();
    change_access(tx, &concerned, now, || {
        if member {
            tx.execute(
                "INSERT INTO user_group_member (group_id, account_id, created_at) VALUES (?1, ?2, ?3)",
                params![group_id, account_id, now],
            )?;
        } else {
            tx.execute(
                "DELETE FROM user_group_member WHERE group_id = ?1 AND account_id = ?2",
                params![group_id, account_id],
            )?;
        }
        Ok(())
    })?;
    for (scope, role, name) in roles {
        let held = Some((role.key(), name));
        let change = if member { (None, held) } else { (held, None) };
        let target = (AuditResource::Membership, account_id);
        audit(tx, ActorId::Account(actor_account), scope, target, &group, change, now)?;
    }
    Ok(true)
}

pub(crate) fn delete_group(tx: &Transaction<'_>, actor_account: i64, group_id: i64, now: i64) -> CommandResult<()> {
    let group = group_name(tx, group_id)?;
    let roles = group_roles(tx, group_id)?;
    require_every_role(tx, actor_account, &roles)?;
    let members = group_members(tx, group_id)?;
    let concerned: Vec<_> = roles
        .iter()
        .flat_map(|(scope, ..)| members.iter().map(|&account| (scope.org_id, account)))
        .collect();
    change_access(tx, &concerned, now, || {
        tx.execute("DELETE FROM user_group WHERE id = ?1", [group_id])?;
        Ok(())
    })?;
    for (scope, role, name) in roles {
        let target = (AuditResource::UserGroup, group_id);
        let change = (Some((role.key(), name)), None);
        audit(tx, ActorId::Account(actor_account), scope, target, &group, change, now)?;
    }
    Ok(())
}
