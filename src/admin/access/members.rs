use super::super::contract::{AccountMail, MailKind, MailQueue, Role, RoleKey};
use super::super::{append_audit, append_audit_detail, AuditAction, AuditDetail, AuditResource, Locale, PageSize};
use super::lookup::{current_permissions, read_role, scoped};
use super::{random_secret, roles, CommandResult};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::{credential_digest, Actor, ActorId, ApiProblem, Permission, Permissions};
use crate::store::{quotas, OrgScope};
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(in super::super) const INVITATION_LIFETIME: i64 = 7 * 86_400;

#[derive(Serialize)]
pub(super) struct Member {
    pub account_id: i64,
    pub email: String,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_name: Option<String>,
    pub created_at: i64,
    pub active: bool,
}

fn read_member(row: &Row<'_>) -> rusqlite::Result<Member> {
    Ok(Member {
        account_id: row.get(0)?,
        email: row.get(1)?,
        role: read_role(row, 2, 5)?,
        role_name: row.get(6)?,
        created_at: row.get(3)?,
        active: row.get(4)?,
    })
}

pub(super) fn member(conn: &Connection, scope: OrgScope, id: i64) -> Result<Member> {
    scoped(conn.query_row(
        "SELECT m.account_id, a.email, m.role, m.created_at, a.disabled_at IS NULL, r.permissions, r.name
         FROM membership m JOIN account a ON a.id = m.account_id
         LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
         WHERE m.org_id = ?1 AND m.account_id = ?2",
        params![scope.org_id, id],
        read_member,
    ))
}

pub(super) fn list_members(conn: &Connection, scope: OrgScope, after: i64, size: PageSize) -> Result<Vec<Member>> {
    let mut statement = conn.prepare(
        "SELECT m.account_id, a.email, m.role, m.created_at, a.disabled_at IS NULL, r.permissions, r.name
         FROM membership m JOIN account a ON a.id = m.account_id
         LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
         WHERE m.org_id = ?1 AND m.account_id > ?2 ORDER BY m.account_id LIMIT ?3",
    )?;
    let rows = statement.query_map(params![scope.org_id, after, size.get() + 1], read_member)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn role_permission(current: Role, desired: Option<Role>) -> Permission {
    if current.allows(Permission::GrantOwner) || desired.is_some_and(|role| role.allows(Permission::GrantOwner)) {
        Permission::GrantOwner
    } else {
        Permission::ManageMembers
    }
}

fn require_assignment(
    tx: &Transaction<'_>,
    actor: &Actor,
    current: Role,
    desired: Option<Role>,
    now: i64,
) -> CommandResult<()> {
    let rights = current_permissions(tx, actor, now)?;
    let may_assign = rights.contains(role_permission(current, desired))
        && current.permissions().is_subset_of(rights)
        && desired.is_none_or(|role| role.permissions().is_subset_of(rights));
    may_assign.then_some(()).ok_or_else(ApiProblem::forbidden)
}

fn preserve_owner(tx: &Transaction<'_>, scope: OrgScope, member: &Member) -> CommandResult<()> {
    if !member.role.allows(Permission::GrantOwner) {
        return Ok(());
    }
    let another_owner = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM membership m JOIN account a ON a.id = m.account_id
         WHERE m.org_id = ?1 AND m.role = ?3 AND m.account_id <> ?2 AND a.disabled_at IS NULL)",
            params![scope.org_id, member.account_id, member.role.key()],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    another_owner
        .then_some(())
        .ok_or_else(|| ApiProblem::conflict("last_owner"))
}

pub(super) fn revoke_sessions(tx: &Transaction<'_>, account_id: i64, now: i64) -> Result<()> {
    // The target must authenticate again so an existing cookie does not inherit new privileges.
    tx.execute(
        "UPDATE account_session SET revoked_at = ?2 WHERE account_id = ?1 AND revoked_at IS NULL",
        params![account_id, now],
    )?;
    Ok(())
}

pub(super) fn change_role(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    key: RoleKey,
    now: i64,
) -> CommandResult<Member> {
    let scope = actor.scope();
    let current = member(tx, scope, id)?;
    let role = roles::resolve(tx, scope, key)?;
    require_assignment(tx, actor, current.role, Some(role), now)?;
    if key == current.role.key() {
        return Ok(current);
    }
    preserve_owner(tx, scope, &current)?;
    tx.execute(
        "UPDATE membership SET role = ?3 WHERE org_id = ?1 AND account_id = ?2",
        params![scope.org_id, id, key],
    )
    .map_err(Error::from)?;
    revoke_sessions(tx, id, now)?;
    let updated = member(tx, scope, id)?;
    append_audit_detail(
        tx,
        scope,
        actor.id(),
        (AuditResource::Membership, Some(id)),
        AuditAction::Updated,
        now,
        AuditDetail::RoleAssigned {
            before: Some(current.role.key()),
            after: Some(key),
            before_name: current.role_name,
            after_name: updated.role_name.clone(),
        },
    )?;
    Ok(updated)
}

pub(super) fn remove_member(tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64) -> CommandResult<()> {
    let scope = actor.scope();
    let current = member(tx, scope, id)?;
    require_assignment(tx, actor, current.role, None, now)?;
    preserve_owner(tx, scope, &current)?;
    tx.execute(
        "DELETE FROM membership WHERE org_id = ?1 AND account_id = ?2",
        params![scope.org_id, id],
    )
    .map_err(Error::from)?;
    // A later invitation must not reactivate credentials from the old membership.
    tx.execute(
        "UPDATE api_token SET revoked_at = ?3 WHERE org_id = ?1 AND issued_by = ?2 AND revoked_at IS NULL",
        params![scope.org_id, id, now],
    )
    .map_err(Error::from)?;
    revoke_sessions(tx, id, now)?;
    append_audit_detail(
        tx,
        scope,
        actor.id(),
        (AuditResource::Membership, Some(id)),
        AuditAction::Deleted,
        now,
        AuditDetail::RoleAssigned {
            before: Some(current.role.key()),
            after: None,
            before_name: current.role_name,
            after_name: None,
        },
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Invite {
    pub email: String,
    pub role: RoleKey,
}

#[derive(Serialize)]
pub(super) struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_name: Option<String>,
    #[serde(skip)]
    pub role_available: bool,
    pub created_at: i64,
    pub expires_at: i64,
    pub accepted_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl Invitation {
    pub(super) fn open(&self) -> bool {
        self.accepted_at.is_none() && self.revoked_at.is_none()
    }
}

fn read_invitation(row: &Row<'_>) -> rusqlite::Result<Invitation> {
    let unavailable_role = row.get::<_, Option<i64>>(9)?;
    let role = match unavailable_role {
        Some(id) => Role::Custom {
            id,
            permissions: Permissions::from_permissions([Permission::Read]),
        },
        None => read_role(row, 2, 7)?,
    };
    Ok(Invitation {
        id: row.get(0)?,
        email: row.get(1)?,
        role,
        role_name: row.get(8)?,
        role_available: unavailable_role.is_none(),
        created_at: row.get(3)?,
        expires_at: row.get(4)?,
        accepted_at: row.get(5)?,
        revoked_at: row.get(6)?,
    })
}

pub(super) fn invitation(conn: &Connection, scope: OrgScope, id: i64) -> Result<Invitation> {
    scoped(conn.query_row(
        "SELECT i.id, i.email, i.role, i.created_at, i.expires_at, i.accepted_at, i.revoked_at, r.permissions,
                coalesce(r.name, i.role_name), CASE WHEN r.id IS NULL THEN i.custom_role_id END
         FROM invitation i LEFT JOIN organization_role r ON r.org_id = i.org_id AND r.id = i.custom_role_id
         WHERE i.org_id = ?1 AND i.id = ?2",
        params![scope.org_id, id],
        read_invitation,
    ))
}

pub(super) fn list_invitations(
    conn: &Connection,
    scope: OrgScope,
    after: i64,
    size: PageSize,
) -> Result<Vec<Invitation>> {
    let mut statement = conn.prepare(
        "SELECT i.id, i.email, i.role, i.created_at, i.expires_at, i.accepted_at, i.revoked_at, r.permissions,
                coalesce(r.name, i.role_name), CASE WHEN r.id IS NULL THEN i.custom_role_id END
         FROM invitation i LEFT JOIN organization_role r ON r.org_id = i.org_id AND r.id = i.custom_role_id
         WHERE i.org_id = ?1 AND i.id > ?2 ORDER BY i.id LIMIT ?3",
    )?;
    let rows = statement.query_map(params![scope.org_id, after, size.get() + 1], read_invitation)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn invite(
    tx: &Transaction<'_>,
    actor: &Actor,
    input: Invite,
    mail: &dyn MailQueue,
    now: i64,
) -> CommandResult<Invitation> {
    let scope = actor.scope();
    let role = roles::resolve(tx, scope, input.role)?;
    require_assignment(tx, actor, role, None, now)?;
    let email = valid_email(&input.email).ok_or_else(|| invalid("email"))?;
    eligible_recipient(tx, scope, &email, None, now)?;
    let code = random_secret("")?;
    let digest = credential_digest(code.expose());
    let expires_at = now.saturating_add(INVITATION_LIFETIME);
    let id = tx
        .query_row(
            "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
            params![scope.org_id, email, input.role, digest.as_slice(), now, expires_at],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    let invite = invitation(tx, scope, id)?;
    queue_invitation(tx, actor, mail, &invite, &code)?;
    append_audit_detail(
        tx,
        scope,
        actor.id(),
        (AuditResource::Invitation, Some(id)),
        AuditAction::Created,
        now,
        AuditDetail::RoleAssigned {
            before: None,
            after: Some(input.role),
            before_name: None,
            after_name: invite.role_name.clone(),
        },
    )?;
    Ok(invite)
}

/// The address or token name behind each audit actor still in the organisation.
pub(super) fn authors(
    conn: &Connection,
    scope: OrgScope,
    actors: HashSet<(String, i64)>,
) -> Result<HashMap<(String, i64), String>> {
    let mut accounts = conn.prepare(
        "SELECT a.email FROM membership m JOIN account a ON a.id = m.account_id
         WHERE m.org_id = ?1 AND m.account_id = ?2",
    )?;
    let mut tokens = conn.prepare("SELECT name FROM api_token WHERE org_id = ?1 AND id = ?2")?;
    let mut authors = HashMap::new();
    for actor in actors {
        let name = match actor.0.as_str() {
            "account" => accounts.query_row([scope.org_id, actor.1], |row| row.get(0)),
            "token" => tokens.query_row([scope.org_id, actor.1], |row| row.get(0)),
            _ => continue,
        };
        if let Some(name) = name.optional()? {
            authors.insert(actor, name);
        }
    }
    Ok(authors)
}

fn eligible_recipient(
    conn: &Connection,
    scope: OrgScope,
    email: &str,
    except: Option<i64>,
    now: i64,
) -> CommandResult<()> {
    let is_member = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM membership m JOIN account a ON a.id = m.account_id
                       WHERE m.org_id = ?1 AND a.email = ?2)",
            params![scope.org_id, email],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    if is_member {
        return Err(ApiProblem::conflict("already_a_member"));
    }
    let pending = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM invitation WHERE org_id = ?1 AND email = ?2
                       AND (?3 IS NULL OR id <> ?3) AND expires_at > ?4
                       AND accepted_at IS NULL AND revoked_at IS NULL)",
            params![scope.org_id, email, except, now],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    if pending {
        return Err(ApiProblem::conflict("invitation_pending"));
    }
    Ok(())
}

fn queue_invitation(
    tx: &Transaction<'_>,
    actor: &Actor,
    mail: &dyn MailQueue,
    invite: &Invitation,
    code: &Secret,
) -> CommandResult<()> {
    quotas::admit_email(tx, actor.scope(), invite.created_at)?;
    mail.enqueue(
        tx,
        AccountMail {
            scope: Some(actor.scope()),
            account_id: None,
            kind: MailKind::Invitation,
            recipient: &Secret::new(&invite.email),
            code,
            locale: actor.session().map_or(Locale::En, |identity| identity.locale),
            created_at: invite.created_at,
            expires_at: invite.expires_at,
        },
    )?;
    Ok(())
}

fn open_invitation(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    desired: Option<Role>,
    now: i64,
) -> CommandResult<Invitation> {
    let invite = invitation(tx, actor.scope(), id)?;
    if !invite.role_available || !invite.open() {
        return Err(ApiProblem::conflict("invitation_closed"));
    }
    require_assignment(tx, actor, invite.role, desired, now)?;
    Ok(invite)
}

pub(super) fn revise_invitation(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    key: RoleKey,
    now: i64,
) -> CommandResult<Invitation> {
    let scope = actor.scope();
    let role = roles::resolve(tx, scope, key)?;
    let invite = open_invitation(tx, actor, id, Some(role), now)?;
    if invite.role.key() == key {
        return Ok(invite);
    }
    tx.execute(
        "UPDATE invitation SET role = ?3 WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id, key],
    )
    .map_err(Error::from)?;
    let updated = invitation(tx, scope, id)?;
    append_audit_detail(
        tx,
        scope,
        actor.id(),
        (AuditResource::Invitation, Some(id)),
        AuditAction::Updated,
        now,
        AuditDetail::RoleAssigned {
            before: Some(invite.role.key()),
            after: Some(key),
            before_name: invite.role_name,
            after_name: updated.role_name.clone(),
        },
    )?;
    Ok(updated)
}

pub(super) fn resend_invitation(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    mail: &dyn MailQueue,
    now: i64,
) -> CommandResult<Invitation> {
    let mut invite = open_invitation(tx, actor, id, None, now)?;
    let scope = actor.scope();
    eligible_recipient(tx, scope, &invite.email, Some(id), now)?;
    let code = random_secret("")?;
    let digest = credential_digest(code.expose());
    invite.created_at = now;
    invite.expires_at = now.saturating_add(INVITATION_LIFETIME);
    tx.execute(
        "UPDATE invitation SET code_hash = ?3, created_at = ?4, expires_at = ?5 WHERE org_id = ?1 AND id = ?2",
        params![
            scope.org_id,
            id,
            digest.as_slice(),
            invite.created_at,
            invite.expires_at
        ],
    )
    .map_err(Error::from)?;
    queue_invitation(tx, actor, mail, &invite, &code)?;
    append_audit(
        tx,
        actor,
        AuditResource::Invitation,
        Some(id),
        AuditAction::Updated,
        now,
    )?;
    Ok(invite)
}

pub(super) fn revoke_invitation(tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64) -> CommandResult<()> {
    let invite = open_invitation(tx, actor, id, None, now)?;
    tx.execute(
        "UPDATE invitation SET revoked_at = ?3 WHERE org_id = ?1 AND id = ?2",
        params![actor.scope().org_id, id, now],
    )
    .map_err(Error::from)?;
    append_audit_detail(
        tx,
        actor.scope(),
        actor.id(),
        (AuditResource::Invitation, Some(id)),
        AuditAction::Revoked,
        now,
        AuditDetail::RoleAssigned {
            before: Some(invite.role.key()),
            after: None,
            before_name: invite.role_name,
            after_name: None,
        },
    )?;
    Ok(())
}

fn valid_email(email: &str) -> Option<String> {
    let email = email.trim().to_ascii_lowercase();
    let (local, domain) = email.split_once('@')?;
    let atom = |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_{}|~.".contains(&byte);
    (email.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.bytes().all(atom)
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }))
    .then_some(email)
}

/// Join the invitation's organisation within the identity transaction. For a
/// new account the caller must insert the verified account in this transaction
/// and roll it back if the invitation cannot be claimed.
pub fn accept_invitation(
    tx: &Transaction<'_>,
    account_id: i64,
    verified_email: &Secret,
    code_digest: [u8; 32],
    now: i64,
) -> Result<bool> {
    let Some(email) = valid_email(verified_email.expose()) else {
        return Ok(false);
    };
    // An invite code, like a bearer digest, bootstraps the scope for this lookup.
    let candidate = tx
        .query_row(
            "SELECT i.org_id, i.id, i.role, i.code_hash, r.permissions, r.name FROM invitation i
         JOIN organization o ON o.id = i.org_id AND o.suspended_at IS NULL
         JOIN account a ON a.id = ?1 AND a.email = i.email AND a.email_verified_at IS NOT NULL AND a.disabled_at IS NULL
         LEFT JOIN organization_role r ON r.org_id = i.org_id AND r.id = i.custom_role_id
         WHERE i.email = ?2 AND i.code_hash = ?3 AND i.expires_at > ?4
           AND i.accepted_at IS NULL AND i.revoked_at IS NULL
           AND (i.custom_role_id IS NULL OR r.id IS NOT NULL)",
            params![account_id, email, code_digest.as_slice(), now],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    read_role(row, 2, 4)?.key(),
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((org_id, id, key, stored, role_name)) = candidate else {
        return Ok(false);
    };
    if verify_slices_are_equal(&stored, &code_digest).is_err() {
        return Ok(false);
    }
    let written = tx.execute(
        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(org_id, account_id) DO NOTHING",
        params![org_id, account_id, key, now],
    )?;
    if written == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE invitation SET accepted_at = ?3 WHERE org_id = ?1 AND id = ?2",
        params![org_id, id, now],
    )?;
    append_audit_detail(
        tx,
        OrgScope { org_id },
        ActorId::Account(account_id),
        (AuditResource::Invitation, Some(id)),
        AuditAction::Accepted,
        now,
        AuditDetail::RoleAssigned {
            before: None,
            after: Some(key),
            before_name: None,
            after_name: role_name,
        },
    )?;
    Ok(true)
}
