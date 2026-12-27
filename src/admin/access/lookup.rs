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

/// Each role an account holds in an organisation, directly first and then through its groups,
/// with the name of a custom role. Callers check suspension and disabled accounts.
pub(crate) fn account_roles(conn: &Connection, org_id: i64, account_id: i64) -> Result<Vec<(Role, Option<String>)>> {
    let mut query = conn.prepare(
        "SELECT x.role, r.permissions, r.name FROM account_access x
         LEFT JOIN organization_role r ON r.org_id = x.org_id AND r.id = x.custom_role_id
         WHERE x.org_id = ?1 AND x.account_id = ?2 ORDER BY x.group_id",
    )?;
    let rows = query.query_map(params![org_id, account_id], |row| {
        Ok((read_role(row, 0, 1)?, row.get(2)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The union of those roles, or `None` for an account without any in the organisation.
pub(crate) fn combined(roles: &[(Role, Option<String>)]) -> Option<Permissions> {
    roles
        .iter()
        .map(|(role, _)| role.permissions())
        .reduce(Permissions::union)
}

pub(crate) fn account_permissions(conn: &Connection, org_id: i64, account_id: i64) -> Result<Option<Permissions>> {
    Ok(combined(&account_roles(conn, org_id, account_id)?))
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
    let organisation = conn
        .query_row(
            "SELECT o.id, o.slug, o.name FROM organization o
         JOIN account a ON a.id = ?1 AND a.disabled_at IS NULL
         WHERE o.slug = ?2 AND o.suspended_at IS NULL",
            params![account_id, slug],
            read_organisation,
        )
        .optional()?;
    let Some(organisation) = organisation else {
        return Ok(None);
    };
    Ok(
        account_permissions(conn, organisation.scope.org_id, account_id)?.map(|permissions| Membership {
            organisation,
            permissions,
        }),
    )
}

struct Token {
    identity: TokenIdentity,
    last_used: Option<i64>,
}

fn live_token(conn: &Connection, digest: &[u8; 32], scope: Option<OrgScope>, now: i64) -> Result<Option<Token>> {
    let candidate = conn
        .query_row(
            "SELECT o.id, o.slug, o.name, t.id, t.scope, t.issued_by, t.last_used_at, t.hash
         FROM api_token t JOIN organization o ON o.id = t.org_id
         LEFT JOIN account a ON a.id = t.issued_by
         LEFT JOIN monitor p ON p.org_id = t.org_id AND p.id = t.monitor_id AND p.kind = 'push'
         WHERE t.hash = ?1 AND (t.expires_at IS NULL OR t.expires_at > ?2) AND t.revoked_at IS NULL
           AND (?3 IS NULL OR t.org_id = ?3) AND o.suspended_at IS NULL
           AND t.scope IN ('read', 'write', 'admin', 'push', 'pages', 'agent')
           AND (t.scope <> 'push' OR (p.id IS NOT NULL AND p.active = 1))
           AND ((t.issued_by IS NULL AND t.scope = 'push')
                OR (a.id IS NOT NULL AND a.disabled_at IS NULL))",
            params![digest.as_slice(), now, scope.map(|scope| scope.org_id)],
            |row| {
                let identity = TokenIdentity {
                    organisation: read_organisation(row)?,
                    id: row.get(3)?,
                    scope: read_token_scope(row, 4)?,
                    issuer_permissions: None,
                };
                Ok((
                    Token {
                        identity,
                        last_used: row.get(6)?,
                    },
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Vec<u8>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((mut token, issuer, stored)) = candidate else {
        return Ok(None);
    };
    if let Some(issuer) = issuer {
        let org_id = token.identity.organisation.scope.org_id;
        // A token stops working with its issuer's last role in the organisation.
        let Some(permissions) = account_permissions(conn, org_id, issuer)? else {
            return Ok(None);
        };
        token.identity.issuer_permissions = Some(permissions);
    }
    let identity = &token.identity;
    let issuer_allows = !matches!(identity.scope, TokenScope::Push)
        || identity
            .issuer_permissions
            .is_none_or(|permissions| permissions.contains(Permission::IssueTokens));
    Ok((issuer_allows && verify_slices_are_equal(&stored, digest).is_ok()).then_some(token))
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
                .permissions
        }
        ActorId::Token(id) => {
            let digest = actor.token_digest().ok_or_else(ApiProblem::internal)?;
            let token = live_token(conn, digest, Some(organisation.scope), now)?
                .filter(|token| token.identity.id == id && token.identity.organisation.slug == organisation.slug)
                .ok_or_else(ApiProblem::unauthorized)?;
            token.identity.scope.permissions(token.identity.issuer_permissions)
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
