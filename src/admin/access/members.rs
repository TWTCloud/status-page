use super::super::contract::{AccountMail, MailKind, MailQueue, Role};
use super::super::{append_audit, AuditAction, AuditResource, Locale, PageSize};
use super::lookup::{read_role, require_current, scoped};
use super::{random_secret, CommandResult};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::{credential_digest, Actor, ApiProblem, Permission};
use crate::store::OrgScope;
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
    pub created_at: i64,
    pub active: bool,
}

fn read_member(row: &Row<'_>) -> rusqlite::Result<Member> {
    Ok(Member {
        account_id: row.get(0)?,
        email: row.get(1)?,
        role: read_role(row, 2)?,
        created_at: row.get(3)?,
        active: row.get(4)?,
    })
}

pub(super) fn member(conn: &Connection, scope: OrgScope, id: i64) -> Result<Member> {
    scoped(conn.query_row(
        "SELECT m.account_id, a.email, m.role, m.created_at, a.disabled_at IS NULL
         FROM membership m JOIN account a ON a.id = m.account_id
         WHERE m.org_id = ?1 AND m.account_id = ?2",
        params![scope.org_id, id],
        read_member,
    ))
}

pub(super) fn list_members(conn: &Connection, scope: OrgScope, after: i64, size: PageSize) -> Result<Vec<Member>> {
    let mut statement = conn.prepare(
        "SELECT m.account_id, a.email, m.role, m.created_at, a.disabled_at IS NULL
         FROM membership m JOIN account a ON a.id = m.account_id
         WHERE m.org_id = ?1 AND m.account_id > ?2 ORDER BY m.account_id LIMIT ?3",
    )?;
    let rows = statement.query_map(params![scope.org_id, after, size.get() + 1], read_member)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn role_permission(current: Role, desired: Option<Role>) -> Permission {
    if current == Role::Owner || desired == Some(Role::Owner) {
        Permission::GrantOwner
    } else {
        Permission::ManageMembers
    }
}

fn preserve_owner(tx: &Transaction<'_>, scope: OrgScope, member: &Member) -> CommandResult<()> {
    if member.role != Role::Owner {
        return Ok(());
    }
    let another_owner = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM membership m JOIN account a ON a.id = m.account_id
         WHERE m.org_id = ?1 AND m.role = 'owner' AND m.account_id <> ?2 AND a.disabled_at IS NULL)",
            params![scope.org_id, member.account_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Error::from)?;
    another_owner
        .then_some(())
        .ok_or_else(|| ApiProblem::conflict("last_owner"))
}

fn revoke_sessions(tx: &Transaction<'_>, account_id: i64, now: i64) -> Result<()> {
    // The target must authenticate again so an existing cookie does not inherit new privileges.
    tx.execute(
        "UPDATE account_session SET revoked_at = ?2 WHERE account_id = ?1 AND revoked_at IS NULL",
        params![account_id, now],
    )?;
    Ok(())
}

pub(super) fn change_role(tx: &Transaction<'_>, actor: &Actor, id: i64, role: Role, now: i64) -> CommandResult<Member> {
    let scope = actor.scope();
    let mut current = member(tx, scope, id)?;
    require_current(tx, actor, role_permission(current.role, Some(role)), now)?;
    if role == current.role {
        return Ok(current);
    }
    preserve_owner(tx, scope, &current)?;
    tx.execute(
        "UPDATE membership SET role = ?3 WHERE org_id = ?1 AND account_id = ?2",
        params![scope.org_id, id, role.as_str()],
    )
    .map_err(Error::from)?;
    revoke_sessions(tx, id, now)?;
    append_audit(
        tx,
        actor,
        AuditResource::Membership,
        Some(id),
        AuditAction::Updated,
        now,
    )?;
    current.role = role;
    Ok(current)
}

pub(super) fn remove_member(tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64) -> CommandResult<()> {
    let scope = actor.scope();
    let current = member(tx, scope, id)?;
    require_current(tx, actor, role_permission(current.role, None), now)?;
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
    append_audit(
        tx,
        actor,
        AuditResource::Membership,
        Some(id),
        AuditAction::Deleted,
        now,
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Invite {
    pub email: String,
    pub role: Role,
}

#[derive(Serialize)]
pub(super) struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: Role,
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
    Ok(Invitation {
        id: row.get(0)?,
        email: row.get(1)?,
        role: read_role(row, 2)?,
        created_at: row.get(3)?,
        expires_at: row.get(4)?,
        accepted_at: row.get(5)?,
        revoked_at: row.get(6)?,
    })
}

pub(super) fn invitation(conn: &Connection, scope: OrgScope, id: i64) -> Result<Invitation> {
    scoped(conn.query_row(
        "SELECT id, email, role, created_at, expires_at, accepted_at, revoked_at
         FROM invitation WHERE org_id = ?1 AND id = ?2",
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
        "SELECT id, email, role, created_at, expires_at, accepted_at, revoked_at
         FROM invitation WHERE org_id = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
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
    require_current(tx, actor, role_permission(input.role, None), now)?;
    let scope = actor.scope();
    let email = valid_email(&input.email).ok_or_else(|| invalid("email"))?;
    eligible_recipient(tx, scope, &email, None, now)?;
    let code = random_secret("")?;
    let digest = credential_digest(code.expose());
    let expires_at = now.saturating_add(INVITATION_LIFETIME);
    let id = tx
        .query_row(
            "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
            params![
                scope.org_id,
                email,
                input.role.as_str(),
                digest.as_slice(),
                now,
                expires_at
            ],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    let invite = invitation(tx, scope, id)?;
    queue_invitation(tx, actor, mail, &invite, &code)?;
    append_audit(
        tx,
        actor,
        AuditResource::Invitation,
        Some(id),
        AuditAction::Created,
        now,
    )?;
    Ok(invite)
}

/// The address or token name behind each audit actor that still exists.
pub(super) fn authors(
    conn: &Connection,
    scope: OrgScope,
    actors: HashSet<(String, i64)>,
) -> Result<HashMap<(String, i64), String>> {
    let mut accounts = conn.prepare("SELECT email FROM account WHERE id = ?1")?;
    let mut tokens = conn.prepare("SELECT name FROM api_token WHERE org_id = ?1 AND id = ?2")?;
    let mut authors = HashMap::new();
    for actor in actors {
        let name = if actor.0 == "token" {
            tokens.query_row([scope.org_id, actor.1], |row| row.get(0))
        } else {
            accounts.query_row([actor.1], |row| row.get(0))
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
    require_current(tx, actor, role_permission(invite.role, desired), now)?;
    if !invite.open() {
        return Err(ApiProblem::conflict("invitation_closed"));
    }
    Ok(invite)
}

pub(super) fn revise_invitation(
    tx: &Transaction<'_>,
    actor: &Actor,
    id: i64,
    role: Role,
    now: i64,
) -> CommandResult<Invitation> {
    let mut invite = open_invitation(tx, actor, id, Some(role), now)?;
    if invite.role != role {
        tx.execute(
            "UPDATE invitation SET role = ?3 WHERE org_id = ?1 AND id = ?2",
            params![actor.scope().org_id, id, role.as_str()],
        )
        .map_err(Error::from)?;
        append_audit(
            tx,
            actor,
            AuditResource::Invitation,
            Some(id),
            AuditAction::Updated,
            now,
        )?;
        invite.role = role;
    }
    Ok(invite)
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
    open_invitation(tx, actor, id, None, now)?;
    tx.execute(
        "UPDATE invitation SET revoked_at = ?3 WHERE org_id = ?1 AND id = ?2",
        params![actor.scope().org_id, id, now],
    )
    .map_err(Error::from)?;
    append_audit(
        tx,
        actor,
        AuditResource::Invitation,
        Some(id),
        AuditAction::Revoked,
        now,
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
            "SELECT i.org_id, i.id, i.role, i.code_hash FROM invitation i
         JOIN organization o ON o.id = i.org_id AND o.suspended_at IS NULL
         JOIN account a ON a.id = ?1 AND a.email = i.email AND a.email_verified_at IS NOT NULL AND a.disabled_at IS NULL
         WHERE i.email = ?2 AND i.code_hash = ?3 AND i.expires_at > ?4
           AND i.accepted_at IS NULL AND i.revoked_at IS NULL",
            params![account_id, email, code_digest.as_slice(), now],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    read_role(row, 2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((org_id, id, role, stored)) = candidate else {
        return Ok(false);
    };
    if verify_slices_are_equal(&stored, &code_digest).is_err() {
        return Ok(false);
    }
    let written = tx.execute(
        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(org_id, account_id) DO NOTHING",
        params![org_id, account_id, role.as_str(), now],
    )?;
    if written == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE invitation SET accepted_at = ?3 WHERE org_id = ?1 AND id = ?2",
        params![org_id, id, now],
    )?;
    tx.execute(
        "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at)
         VALUES (?1, 'account', ?2, 'invitation', ?3, 'accepted', ?4)",
        params![org_id, account_id, id, now],
    )?;
    Ok(true)
}
