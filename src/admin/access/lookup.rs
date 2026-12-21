use super::super::contract::{
    AccessLookup, AdapterFuture, Membership, Organisation, Role, RoleKey, TokenIdentity, TokenScope,
};
use crate::error::{Error, Result};
use crate::http::admin::{Actor, ActorId, ApiProblem, Permission, Permissions};
use crate::store::{OrgScope, Store};
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension, Row};

pub(super) const LAST_USE_INTERVAL: i64 = 60;

#[derive(Clone)]
pub struct Access {
    pub(super) store: Store,
}

impl Access {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

impl AccessLookup for Access {
    fn membership(&self, account_id: i64, slug: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        let slug = slug.to_owned();
        Box::pin(async move { self.store.read(move |conn| membership(conn, account_id, &slug)).await })
    }

    fn bearer(&self, digest: [u8; 32], now: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async move {
            let Some(token) = self
                .store
                .read(move |conn| live_token(conn, &digest, None, now))
                .await?
            else {
                return Ok(None);
            };
            let identity = token.identity;
            let threshold = now.saturating_sub(LAST_USE_INTERVAL);
            // Push use is recorded with its heartbeat, after checking the binding.
            if matches!(identity.scope, TokenScope::Read | TokenScope::Write | TokenScope::Admin)
                && token.last_used.is_none_or(|at| at <= threshold)
            {
                let (scope, id) = (identity.organisation.scope, identity.id);
                self.store
                    .write(move |tx| {
                        tx.execute(
                            "UPDATE api_token SET last_used_at = ?4
                         WHERE org_id = ?1 AND id = ?2 AND hash = ?3 AND revoked_at IS NULL
                           AND (expires_at IS NULL OR expires_at > ?4)
                           AND (last_used_at IS NULL OR last_used_at <= ?5)",
                            params![scope.org_id, id, digest.as_slice(), now, threshold],
                        )?;
                        Ok(())
                    })
                    .await?;
            }
            Ok(Some(identity))
        })
    }
}

pub(crate) fn read_role(row: &Row<'_>, key: usize, mask: usize) -> rusqlite::Result<Role> {
    let key = row
        .get_ref(key)?
        .as_str()?
        .parse::<RoleKey>()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    if let RoleKey::Custom(id) = key {
        let permissions = Permissions::from_mask(row.get(mask)?).ok_or(rusqlite::Error::InvalidQuery)?;
        Ok(Role::Custom { id, permissions })
    } else {
        key.builtin().ok_or(rusqlite::Error::InvalidQuery)
    }
}

pub(crate) fn read_optional_role(row: &Row<'_>, key: usize, mask: usize) -> rusqlite::Result<Option<Role>> {
    if matches!(row.get_ref(key)?, rusqlite::types::ValueRef::Null) {
        Ok(None)
    } else {
        read_role(row, key, mask).map(Some)
    }
}

pub(super) fn read_token_scope(row: &Row<'_>, index: usize) -> rusqlite::Result<TokenScope> {
    match row.get_ref(index)?.as_str()? {
        "read" => Ok(TokenScope::Read),
        "write" => Ok(TokenScope::Write),
        "admin" => Ok(TokenScope::Admin),
        "pages" => Ok(TokenScope::Pages),
        "agent" => Ok(TokenScope::Agent),
        "push" => Ok(TokenScope::Push),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(super) fn read_organisation(row: &Row<'_>) -> rusqlite::Result<Organisation> {
    Ok(Organisation {
        scope: OrgScope { org_id: row.get(0)? },
        slug: row.get(1)?,
        name: row.get(2)?,
    })
}

pub(super) fn membership(conn: &Connection, account_id: i64, slug: &str) -> Result<Option<Membership>> {
    Ok(conn
        .query_row(
            "SELECT o.id, o.slug, o.name, m.role, r.permissions FROM organization o
         JOIN membership m ON m.org_id = o.id AND m.account_id = ?1
         JOIN account a ON a.id = m.account_id AND a.disabled_at IS NULL
         LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
         WHERE o.slug = ?2 AND o.suspended_at IS NULL",
            params![account_id, slug],
            |row| {
                Ok(Membership {
                    organisation: read_organisation(row)?,
                    role: read_role(row, 3, 4)?,
                })
            },
        )
        .optional()?)
}

struct Token {
    identity: TokenIdentity,
    last_used: Option<i64>,
}

fn live_token(conn: &Connection, digest: &[u8; 32], scope: Option<OrgScope>, now: i64) -> Result<Option<Token>> {
    let candidate = conn
        .query_row(
            "SELECT o.id, o.slug, o.name, t.id, t.scope, m.role, t.last_used_at, t.hash, r.permissions
         FROM api_token t JOIN organization o ON o.id = t.org_id
         LEFT JOIN membership m ON m.org_id = t.org_id AND m.account_id = t.issued_by
         LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
         LEFT JOIN account a ON a.id = t.issued_by
         LEFT JOIN monitor p ON p.org_id = t.org_id AND p.id = t.monitor_id AND p.kind = 'push'
         WHERE t.hash = ?1 AND (t.expires_at IS NULL OR t.expires_at > ?2) AND t.revoked_at IS NULL
           AND (?3 IS NULL OR t.org_id = ?3) AND o.suspended_at IS NULL
           AND t.scope IN ('read', 'write', 'admin', 'push', 'pages', 'agent')
           AND (t.scope <> 'push' OR (p.id IS NOT NULL AND p.active = 1))
           AND ((t.issued_by IS NULL AND t.scope = 'push')
                OR (a.id IS NOT NULL AND a.disabled_at IS NULL AND m.role IS NOT NULL))",
            params![digest.as_slice(), now, scope.map(|scope| scope.org_id)],
            |row| {
                let identity = TokenIdentity {
                    organisation: read_organisation(row)?,
                    id: row.get(3)?,
                    scope: read_token_scope(row, 4)?,
                    issuer_role: read_optional_role(row, 5, 8)?,
                };
                Ok((
                    Token {
                        identity,
                        last_used: row.get(6)?,
                    },
                    row.get::<_, Vec<u8>>(7)?,
                ))
            },
        )
        .optional()?;
    Ok(candidate.and_then(|(token, stored)| {
        let identity = &token.identity;
        let issuer_allows = !matches!(identity.scope, TokenScope::Push)
            || identity.issuer_role.is_none_or(|role| role.allows(Permission::IssueTokens));
        (issuer_allows && verify_slices_are_equal(&stored, digest).is_ok()).then_some(token)
    }))
}

/// Intersect the live authority with the request's authority before writing.
pub(super) fn current_permissions(
    conn: &Connection,
    actor: &Actor,
    now: i64,
) -> std::result::Result<Permissions, ApiProblem> {
    let organisation = actor.organisation();
    let permissions = match actor.id() {
        ActorId::Account(id) => {
            membership(conn, id, &organisation.slug)?
                .filter(|m| m.organisation.scope == organisation.scope)
                .ok_or_else(ApiProblem::not_found)?
                .role
                .permissions()
        }
        ActorId::Token(id) => {
            let digest = actor.token_digest().ok_or_else(ApiProblem::internal)?;
            let token = live_token(conn, digest, Some(organisation.scope), now)?
                .filter(|token| token.identity.id == id && token.identity.organisation.slug == organisation.slug)
                .ok_or_else(ApiProblem::unauthorized)?;
            token.identity.scope.permissions(token.identity.issuer_role)
        }
    };
    Ok(permissions.intersect(actor.permissions()))
}

/// Recheck authorisation in the writer after looking up any requested resource.
pub(crate) fn require_current(
    conn: &Connection,
    actor: &Actor,
    permission: Permission,
    now: i64,
) -> std::result::Result<(), ApiProblem> {
    current_permissions(conn, actor, now)?
        .contains(permission)
        .then_some(())
        .ok_or_else(ApiProblem::forbidden)
}

pub(super) fn scoped<T>(row: rusqlite::Result<T>) -> Result<T> {
    row.optional()?.ok_or(Error::NotFound)
}
