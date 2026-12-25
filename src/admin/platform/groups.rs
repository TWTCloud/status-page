//! User groups, managed by platform administrators. What a group may be given in an
//! organisation is the organisation's rule and lives in `access`.

mod api;
mod web;

use super::permissions::{self, Rights};
use crate::error::{invalid, Error, Result};
use crate::http::admin::access::{
    account_permissions, assign_group_role, assignable_roles, delete_group, group_roles, may_assign,
    set_group_membership,
};
use crate::http::admin::contract::{Role, RoleKey};
use crate::http::admin::identity;
use crate::http::admin::{AdminState, ApiProblem, OpenApiOperation, Permissions, SessionRequest};
use crate::store::OrgScope;
use axum::extract::DefaultBodyLimit;
use axum::Router;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

type CommandResult<T> = std::result::Result<T, ApiProblem>;

const MAX_NAME: usize = 64;

pub(super) fn routes() -> Router<AdminState> {
    api::routes()
        .merge(web::routes())
        .layer(DefaultBodyLimit::max(16 * 1024))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    api::openapi()
}

#[derive(Serialize)]
struct Summary {
    id: i64,
    name: String,
    members: i64,
    organisations: i64,
}

#[derive(Serialize)]
struct Member {
    account_id: i64,
    email: String,
    active: bool,
}

/// The role a group holds in one organisation.
#[derive(Serialize)]
struct Grant {
    id: i64,
    name: String,
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_name: Option<String>,
    removable: bool,
}

#[derive(Serialize)]
struct RoleChoice {
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_name: Option<String>,
}

/// An organisation where the current administrator may set the group's role.
#[derive(Serialize)]
struct Assignable {
    id: i64,
    name: String,
    roles: Vec<RoleChoice>,
}

#[derive(Serialize)]
struct Group {
    id: i64,
    name: String,
    /// Whether the current administrator may change the members or delete the group.
    manageable: bool,
    members: Vec<Member>,
    organisations: Vec<Grant>,
    assignable: Vec<Assignable>,
}

/// An account named by the screen (email address) or by the API (identifier).
enum Account {
    Email(String),
    Id(i64),
}

async fn list(state: &AdminState, session: &SessionRequest) -> CommandResult<Vec<Summary>> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            if let Err(problem) = permissions::current(&snapshot, &session, now).and_then(Rights::require_admin) {
                return Ok(Err(problem));
            }
            let mut query = snapshot.prepare(
                "SELECT g.id, g.name,
                    (SELECT count(*) FROM user_group_member m WHERE m.group_id = g.id),
                    (SELECT count(*) FROM user_group_role r WHERE r.group_id = g.id)
                 FROM user_group g ORDER BY g.name_key, g.id",
            )?;
            let groups = query
                .query_map([], |row| {
                    Ok(Summary {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        members: row.get(2)?,
                        organisations: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(Ok(groups))
        })
        .await?
}

async fn detail(state: &AdminState, session: &SessionRequest, id: i64) -> CommandResult<Group> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            if let Err(problem) = permissions::current(&snapshot, &session, now).and_then(Rights::require_admin) {
                return Ok(Err(problem));
            }
            Ok(read_group(&snapshot, session.identity.account_id, id, now)?.ok_or_else(ApiProblem::not_found))
        })
        .await?
}

fn read_group(conn: &Connection, admin: i64, id: i64, now: i64) -> Result<Option<Group>> {
    let Some(name) = conn
        .query_row("SELECT name FROM user_group WHERE id = ?1", [id], |row| row.get(0))
        .optional()?
    else {
        return Ok(None);
    };
    let rights_in = |org_id: i64| -> Result<Permissions> {
        Ok(account_permissions(conn, org_id, admin)?.unwrap_or(Permissions::NONE))
    };
    let mut query = conn.prepare(
        "SELECT a.id, a.email, a.disabled_at IS NULL FROM user_group_member m
         JOIN account a ON a.id = m.account_id WHERE m.group_id = ?1 ORDER BY a.email",
    )?;
    let members = query
        .query_map([id], |row| {
            Ok(Member {
                account_id: row.get(0)?,
                email: row.get(1)?,
                active: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let held = group_roles(conn, id)?;
    let mut organisations = Vec::with_capacity(held.len());
    for (scope, role, role_name) in &held {
        organisations.push(Grant {
            id: scope.org_id,
            name: conn.query_row("SELECT name FROM organization WHERE id = ?1", [scope.org_id], |row| {
                row.get(0)
            })?,
            role: *role,
            role_name: role_name.clone(),
            removable: may_assign(rights_in(scope.org_id)?, *role),
        });
    }
    organisations.sort_by_cached_key(|grant| (grant.name.to_lowercase(), grant.id));

    let mut query = conn.prepare(
        "SELECT o.id, o.name FROM organization o
         WHERE o.suspended_at IS NULL
           AND EXISTS (SELECT 1 FROM account_access x WHERE x.org_id = o.id AND x.account_id = ?1)
         ORDER BY o.name COLLATE NOCASE, o.id",
    )?;
    let own = query
        .query_map([admin], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut assignable = Vec::new();
    for (org_id, name) in own {
        // Replacing a role takes the rights to withdraw it.
        if organisations.iter().any(|grant| grant.id == org_id && !grant.removable) {
            continue;
        }
        let roles: Vec<_> = assignable_roles(conn, OrgScope { org_id }, rights_in(org_id)?, now)?
            .into_iter()
            .map(|(role, role_name)| RoleChoice { role, role_name })
            .collect();
        if !roles.is_empty() {
            assignable.push(Assignable {
                id: org_id,
                name,
                roles,
            });
        }
    }
    Ok(Some(Group {
        id,
        name,
        manageable: organisations.iter().all(|grant| grant.removable),
        members,
        organisations,
        assignable,
    }))
}

/// Runs a command as a platform administrator. Changes to anyone's access also ask for a recent
/// confirmation of identity.
async fn command<T: Send + 'static>(
    state: &AdminState,
    session: &SessionRequest,
    changes_access: bool,
    run: impl FnOnce(&Transaction<'_>, i64, i64) -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .write_with(move |tx| {
            permissions::current(tx, &session, now)?.require_admin()?;
            if changes_access {
                session.identity.require_recent_reauthentication(now)?;
            }
            run(tx, session.identity.account_id, now)
        })
        .await
}

fn valid_name(name: &str) -> Result<(String, String)> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(invalid("name"));
    }
    Ok((name.into(), name.to_lowercase()))
}

fn require_unique_name(conn: &Connection, name_key: &str, except: Option<i64>) -> CommandResult<()> {
    let taken = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM user_group WHERE name_key = ?1 AND (?2 IS NULL OR id <> ?2))",
            params![name_key, except],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    (!taken)
        .then_some(())
        .ok_or_else(|| ApiProblem::conflict("group_name_in_use"))
}

async fn create(state: &AdminState, session: &SessionRequest, name: String) -> CommandResult<i64> {
    command(state, session, false, move |tx, admin, now| {
        let (name, name_key) = valid_name(&name)?;
        require_unique_name(tx, &name_key, None)?;
        let id = tx
            .query_row(
                "INSERT INTO user_group (name, name_key, created_at) VALUES (?1, ?2, ?3) RETURNING id",
                params![name, name_key, now],
                |row| row.get(0),
            )
            .map_err(Error::from)?;
        audit(tx, admin, "user_group", id, "created", now)?;
        Ok(id)
    })
    .await
}

async fn rename(state: &AdminState, session: &SessionRequest, id: i64, name: String) -> CommandResult<()> {
    command(state, session, false, move |tx, admin, now| {
        let (name, name_key) = valid_name(&name)?;
        require_unique_name(tx, &name_key, Some(id))?;
        let current: String = tx
            .query_row("SELECT name FROM user_group WHERE id = ?1", [id], |row| row.get(0))
            .optional()
            .map_err(Error::from)?
            .ok_or_else(ApiProblem::not_found)?;
        if current == name {
            return Ok(());
        }
        tx.execute(
            "UPDATE user_group SET name = ?2, name_key = ?3 WHERE id = ?1",
            params![id, name, name_key],
        )
        .map_err(Error::from)?;
        Ok(audit(tx, admin, "user_group", id, "updated", now)?)
    })
    .await
}

async fn delete(state: &AdminState, session: &SessionRequest, id: i64) -> CommandResult<()> {
    command(state, session, true, move |tx, admin, now| {
        delete_group(tx, admin, id, now)?;
        Ok(audit(tx, admin, "user_group", id, "deleted", now)?)
    })
    .await
}

async fn set_member(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    account: Account,
    member: bool,
) -> CommandResult<()> {
    command(state, session, true, move |tx, admin, now| {
        let account: i64 = match account {
            Account::Id(account) => tx
                .query_row("SELECT id FROM account WHERE id = ?1", [account], |row| row.get(0))
                .optional()
                .map_err(Error::from)?
                .ok_or_else(ApiProblem::not_found)?,
            Account::Email(email) => {
                let email = identity::valid_email(&email).ok_or_else(|| invalid("email"))?;
                tx.query_row("SELECT id FROM account WHERE email = ?1", [email], |row| row.get(0))
                    .optional()
                    .map_err(Error::from)?
                    .ok_or_else(|| invalid("email"))?
            }
        };
        if set_group_membership(tx, admin, id, account, member, now)? {
            let (group_action, account_action) = if member {
                ("member_added", "group_added")
            } else {
                ("member_removed", "group_removed")
            };
            audit(tx, admin, "user_group", id, group_action, now)?;
            audit(tx, admin, "account", account, account_action, now)?;
        } else if !member {
            return Err(ApiProblem::not_found());
        }
        Ok(())
    })
    .await
}

async fn set_role(
    state: &AdminState,
    session: &SessionRequest,
    id: i64,
    org_id: i64,
    role: Option<RoleKey>,
) -> CommandResult<()> {
    command(state, session, true, move |tx, admin, now| {
        assign_group_role(tx, admin, org_id, id, role, now)?;
        let action = if role.is_some() { "role_set" } else { "role_removed" };
        Ok(audit(tx, admin, "user_group", id, action, now)?)
    })
    .await
}

fn audit(tx: &Transaction<'_>, actor_id: i64, resource: &str, id: i64, action: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO platform_audit_event (actor_id, resource, resource_id, action, occurred_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_id, resource, id, action, now],
    )?;
    Ok(())
}
