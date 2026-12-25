mod api;
mod web;

use super::permissions::{self, Rights};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::access::{random_secret, read_role, INVITATION_LIFETIME};
use crate::http::admin::contract::{AccountMail, MailKind, Role};
use crate::http::admin::identity::{self, InvitationClaim};
use crate::http::admin::{credential_digest, AdminState, ApiProblem, OpenApiOperation, PageSize, SessionRequest};
use axum::extract::DefaultBodyLimit;
use axum::Router;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::Serialize;

type CommandResult<T> = std::result::Result<T, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    api::routes()
        .merge(web::routes())
        .layer(DefaultBodyLimit::max(16 * 1024))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    api::openapi()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum UserStatus {
    Active,
    Pending,
    Disabled,
}

#[derive(Serialize)]
struct UserMembership {
    id: i64,
    name: String,
    slug: String,
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_name: Option<String>,
}

#[derive(Serialize)]
struct User {
    id: Option<i64>,
    email: String,
    status: UserStatus,
    rights: Rights,
    organisations: Vec<UserMembership>,
    groups: Vec<UserGroup>,
}

/// A group the account belongs to. Its roles come on top of the direct memberships.
#[derive(Serialize)]
struct UserGroup {
    id: i64,
    name: String,
}

struct UserPage {
    items: Vec<User>,
    next_after: Option<i64>,
}

struct InvitationDelivery {
    email: String,
    code: Option<Secret>,
}

async fn list(state: &AdminState, session: &SessionRequest, after: Option<i64>) -> CommandResult<UserPage> {
    list_page(state, session, after, PageSize::default()).await
}

async fn list_page(
    state: &AdminState,
    session: &SessionRequest,
    after: Option<i64>,
    size: PageSize,
) -> CommandResult<UserPage> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            if let Err(problem) = permissions::current(&snapshot, &session, now).and_then(Rights::require_admin) {
                return Ok(Err(problem));
            }
            Ok(Ok(read_page(&snapshot, now, after, size)?))
        })
        .await?
}

fn read_page(conn: &Connection, now: i64, after: Option<i64>, size: PageSize) -> Result<UserPage> {
    let limit = size.get() as usize;
    // Negative positions distinguish pending invitations from real account IDs.
    let mut statement = conn.prepare(
        "SELECT -i.id AS position, NULL AS account_id, i.email, 0, 0, 0
         FROM platform_invitation i
         WHERE i.accepted_at IS NULL AND i.expires_at > ?1 AND -i.id > ?2
           AND NOT EXISTS (SELECT 1 FROM account a WHERE a.email = i.email)
         UNION ALL
         SELECT a.id, a.id, a.email, a.platform_admin, a.can_create_organisations, a.disabled_at IS NOT NULL
         FROM account a WHERE a.id > ?2
         ORDER BY position LIMIT ?3",
    )?;
    let mut rows = statement
        .query_map(params![now, after.unwrap_or(i64::MIN), size.get() + 1], |row| {
            Ok((row.get::<_, i64>(0)?, read_user(row)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_after = if rows.len() > limit {
        rows.pop();
        rows.last().map(|(position, _)| *position)
    } else {
        None
    };
    let mut items = Vec::with_capacity(rows.len());
    for (_, mut user) in rows {
        load_memberships(conn, &mut user)?;
        items.push(user);
    }
    Ok(UserPage { items, next_after })
}

fn read_user(row: &Row<'_>) -> rusqlite::Result<User> {
    let id = row.get::<_, Option<i64>>(1)?;
    let status = if id.is_none() {
        UserStatus::Pending
    } else if row.get::<_, bool>(5)? {
        UserStatus::Disabled
    } else {
        UserStatus::Active
    };
    Ok(User {
        id,
        email: row.get(2)?,
        status,
        rights: Rights {
            platform_admin: row.get(3)?,
            can_create_organisations: row.get(4)?,
        },
        organisations: Vec::new(),
        groups: Vec::new(),
    })
}

fn account(conn: &Connection, id: i64) -> Result<User> {
    conn.query_row(
        "SELECT id, id, email, platform_admin, can_create_organisations, disabled_at IS NOT NULL
         FROM account WHERE id = ?1",
        [id],
        read_user,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn load_memberships(conn: &Connection, user: &mut User) -> Result<()> {
    let Some(id) = user.id else { return Ok(()) };
    let mut statement = conn.prepare(
        "SELECT o.id, o.name, o.slug, m.role, r.permissions, r.name
         FROM membership m JOIN organization o ON o.id = m.org_id
         LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
         WHERE m.account_id = ?1 ORDER BY o.name COLLATE NOCASE, o.id",
    )?;
    user.organisations = statement
        .query_map([id], |row| {
            Ok(UserMembership {
                id: row.get(0)?,
                name: row.get(1)?,
                slug: row.get(2)?,
                role: read_role(row, 3, 4)?,
                role_name: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut statement = conn.prepare(
        "SELECT g.id, g.name FROM user_group_member m JOIN user_group g ON g.id = m.group_id
         WHERE m.account_id = ?1 ORDER BY g.name_key, g.id",
    )?;
    user.groups = statement
        .query_map([id], |row| {
            Ok(UserGroup {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(())
}

async fn invite(state: &AdminState, session: &SessionRequest, email: String) -> CommandResult<InvitationDelivery> {
    let session = session.clone();
    let now = state.now();
    let queue = state.smtp_configured.then(|| state.mail_queue.clone());
    state
        .store
        .write_with(move |tx| {
            permissions::current(tx, &session, now)?.require_admin()?;
            let email = identity::valid_email(&email).ok_or_else(|| invalid("email"))?;
            if exists(tx, "SELECT 1 FROM account WHERE email = ?1", [&email])? {
                return Err(ApiProblem::conflict("account_exists"));
            }
            if exists(
                tx,
                "SELECT 1 FROM platform_invitation WHERE email = ?1 AND expires_at > ?2 AND accepted_at IS NULL",
                params![email, now],
            )? {
                return Err(ApiProblem::conflict("invitation_pending"));
            }
            let code = random_secret("")?;
            let digest = credential_digest(code.expose());
            let expires_at = now.saturating_add(INVITATION_LIFETIME);
            let id = tx
                .query_row(
                    "INSERT INTO platform_invitation (email, code_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4) RETURNING id",
                    params![email, digest, now, expires_at],
                    |row| row.get(0),
                )
                .map_err(Error::from)?;
            let code = if let Some(queue) = queue {
                queue.enqueue(
                    tx,
                    AccountMail {
                        scope: None,
                        account_id: None,
                        kind: MailKind::Invitation,
                        recipient: &Secret::new(&email),
                        code: &code,
                        locale: session.identity.locale,
                        created_at: now,
                        expires_at,
                    },
                )?;
                None
            } else {
                Some(code)
            };
            audit(tx, session.identity.account_id, "invitation", id, "created", now)?;
            Ok(InvitationDelivery { email, code })
        })
        .await
}

pub(in super::super::super) fn accept_invitation(tx: &Transaction<'_>, claim: &InvitationClaim<'_>) -> Result<bool> {
    let id = tx
        .query_row(
            "UPDATE platform_invitation SET accepted_at = ?4
         WHERE email = ?2 AND code_hash = ?3 AND expires_at > ?4 AND accepted_at IS NULL
           AND EXISTS (SELECT 1 FROM account a WHERE a.id = ?1 AND a.email = ?2
                       AND a.email_verified_at IS NOT NULL AND a.disabled_at IS NULL)
         RETURNING id",
            params![
                claim.account_id,
                claim.verified_email.expose(),
                claim.code_digest,
                claim.now
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(false) };
    audit(tx, claim.account_id, "invitation", id, "accepted", claim.now)?;
    Ok(true)
}

async fn update_rights(state: &AdminState, session: &SessionRequest, id: i64, rights: Rights) -> CommandResult<User> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .write_with(move |tx| {
            // Platform administrators hold both permissions and are the only accounts that can grant them.
            permissions::current(tx, &session, now)?.require_admin()?;
            session.identity.require_recent_reauthentication(now)?;
            let mut user = account(tx, id)?;
            if user.rights.platform_admin && !rights.platform_admin {
                require_other_admin(tx, &user, id)?;
            }
            if user.rights != rights {
                tx.execute(
                    "UPDATE account SET platform_admin = ?2, can_create_organisations = ?3 WHERE id = ?1",
                    params![id, rights.platform_admin, rights.can_create_organisations],
                )
                .map_err(Error::from)?;
                if user.rights.platform_admin != rights.platform_admin {
                    let action = if rights.platform_admin {
                        "platform_admin_granted"
                    } else {
                        "platform_admin_revoked"
                    };
                    audit(tx, session.identity.account_id, "account", id, action, now)?;
                }
                if user.rights.can_create_organisations != rights.can_create_organisations {
                    let action = if rights.can_create_organisations {
                        "create_organisations_granted"
                    } else {
                        "create_organisations_revoked"
                    };
                    audit(tx, session.identity.account_id, "account", id, action, now)?;
                }
                user.rights = rights;
            }
            load_memberships(tx, &mut user)?;
            Ok(user)
        })
        .await
}

async fn set_enabled(state: &AdminState, session: &SessionRequest, id: i64, enabled: bool) -> CommandResult<User> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .write_with(move |tx| {
            permissions::current(tx, &session, now)?.require_admin()?;
            let actor_id = session.identity.account_id;
            if !enabled && actor_id == id {
                return Err(ApiProblem::conflict("cannot_disable_self"));
            }
            let mut user = account(tx, id)?;
            let currently_enabled = user.status == UserStatus::Active;
            if enabled != currently_enabled {
                if !enabled {
                    require_other_admin(tx, &user, id)?;
                }
                tx.execute(
                    "UPDATE account SET disabled_at = ?2 WHERE id = ?1",
                    params![id, (!enabled).then_some(now)],
                )
                .map_err(Error::from)?;
                if !enabled {
                    revoke_account_credentials(tx, id, now)?;
                }
                let (action, status) = if enabled {
                    ("reactivated", UserStatus::Active)
                } else {
                    ("disabled", UserStatus::Disabled)
                };
                audit(tx, actor_id, "account", id, action, now)?;
                user.status = status;
            }
            load_memberships(tx, &mut user)?;
            Ok(user)
        })
        .await
}

fn revoke_account_credentials(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    identity::revoke_account_sessions(tx, id, now)?;
    tx.execute(
        "UPDATE api_token SET revoked_at = ?2 WHERE issued_by = ?1 AND revoked_at IS NULL",
        params![id, now],
    )?;
    tx.execute(
        "UPDATE platform_agent_token SET revoked_at = ?2 WHERE issued_by = ?1 AND revoked_at IS NULL",
        params![id, now],
    )?;
    tx.execute(
        "UPDATE mail_job SET status = 'expired', payload = NULL, lease_until = NULL, completed_at = ?2
         WHERE account_id = ?1 AND status IN ('queued', 'sending')",
        params![id, now],
    )?;
    Ok(())
}

fn require_other_admin(conn: &Connection, user: &User, id: i64) -> CommandResult<()> {
    if user.rights.platform_admin
        && user.status == UserStatus::Active
        && !exists(
            conn,
            "SELECT 1 FROM account WHERE id <> ?1 AND platform_admin = 1 AND disabled_at IS NULL",
            [id],
        )?
    {
        return Err(ApiProblem::conflict("last_platform_admin"));
    }
    Ok(())
}

fn exists(conn: &Connection, sql: &str, values: impl rusqlite::Params) -> Result<bool> {
    Ok(conn.query_row(sql, values, |_| Ok(())).optional()?.is_some())
}

fn audit(tx: &Transaction<'_>, actor_id: i64, resource: &str, id: i64, action: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO platform_audit_event (actor_id, resource, resource_id, action, occurred_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_id, resource, id, action, now],
    )?;
    Ok(())
}
