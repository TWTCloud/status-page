use super::super::contract::TokenScope;
use super::super::{append_audit, AuditAction, AuditResource, PageSize};
use super::lookup::{read_token_scope, require_current, scoped};
use super::organisations::label;
use super::{random_secret, CommandResult};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::identity::session_in;
use crate::http::admin::{credential_digest, Actor, ApiProblem, Permission};
use crate::store::{OrgScope, Store};
use rusqlite::{params, Connection, Row, Transaction};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IssueToken {
    pub name: String,
    pub scope: TokenScope,
    pub monitor_id: Option<i64>,
    pub expires_at: Option<i64>,
}

#[derive(Serialize)]
pub(super) struct TokenMetadata {
    pub id: i64,
    pub name: String,
    pub scope: TokenScope,
    pub monitor_id: Option<i64>,
    pub created_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
    #[serde(skip)]
    pub monitor_name: Option<String>,
}

fn read_token(row: &Row<'_>) -> rusqlite::Result<TokenMetadata> {
    Ok(TokenMetadata {
        id: row.get(0)?,
        name: row.get(1)?,
        scope: read_token_scope(row, 2)?,
        monitor_id: row.get(3)?,
        created_at: row.get(4)?,
        expires_at: row.get(5)?,
        last_used_at: row.get(6)?,
        revoked_at: row.get(7)?,
        monitor_name: row.get(8)?,
    })
}

const SELECT: &str = "SELECT t.id, t.name, t.scope, t.monitor_id, t.created_at, t.expires_at,
                             t.last_used_at, t.revoked_at, m.name
                      FROM api_token t LEFT JOIN monitor m ON m.org_id = t.org_id AND m.id = t.monitor_id
                      WHERE t.org_id = ?1 AND t.scope IN ('read', 'write', 'admin', 'push', 'pages', 'agent')";

pub(super) fn metadata(conn: &Connection, scope: OrgScope, id: i64) -> Result<TokenMetadata> {
    let sql = format!("{SELECT} AND t.id = ?2");
    scoped(conn.query_row(&sql, params![scope.org_id, id], read_token))
}

pub(super) fn list_tokens(
    conn: &Connection,
    scope: OrgScope,
    now: i64,
    after: i64,
    size: PageSize,
) -> Result<Vec<TokenMetadata>> {
    let sql = format!(
        "{SELECT} AND t.id > ?2 AND t.revoked_at IS NULL
                       AND (t.expires_at IS NULL OR t.expires_at > ?3) ORDER BY t.id LIMIT ?4"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params![scope.org_id, after, now, size.get() + 1], read_token)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) async fn push_monitors(store: &Store, scope: OrgScope) -> Result<Vec<(i64, String)>> {
    store
        .read(move |conn| {
            let mut query =
                conn.prepare("SELECT id, name FROM monitor WHERE org_id = ?1 AND kind = 'push' ORDER BY name, id")?;
            let rows = query.query_map([scope.org_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
}

pub(super) fn monitor_kind(conn: &Connection, scope: OrgScope, id: i64) -> Result<String> {
    scoped(conn.query_row(
        "SELECT kind FROM monitor WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id],
        |row| row.get(0),
    ))
}

pub(super) fn issue(
    tx: &Transaction<'_>,
    actor: &Actor,
    input: IssueToken,
    now: i64,
) -> CommandResult<(TokenMetadata, Secret)> {
    let scope = actor.scope();
    let kind = input.monitor_id.map(|id| monitor_kind(tx, scope, id)).transpose()?;
    require_current(tx, actor, Permission::IssueTokens, now)?;
    let account_id = actor.session().ok_or_else(ApiProblem::forbidden)?.account_id;
    let session_digest = actor.session_digest().ok_or_else(ApiProblem::forbidden)?;
    session_in(tx, session_digest, now)?
        .filter(|session| session.account_id == account_id)
        .ok_or_else(ApiProblem::unauthorized)?
        .require_recent_reauthentication(now)?;
    let name = label(input.name, "name")?;
    if input
        .expires_at
        .is_some_and(|at| at <= now || !crate::http::admin::valid_timestamp(at))
    {
        return Err(invalid("expires_at").into());
    }
    match (input.scope, kind.as_deref()) {
        (TokenScope::Read | TokenScope::Write | TokenScope::Admin, None) => {}
        (TokenScope::Push, Some("push")) => {
            let replaced = tx
                .execute(
                    "DELETE FROM api_token WHERE org_id = ?1 AND monitor_id = ?2 AND scope = 'push'
                 AND (revoked_at IS NOT NULL OR expires_at <= ?3)",
                    params![scope.org_id, input.monitor_id, now],
                )
                .map_err(Error::from)?;
            let active = replaced == 0 && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM api_token WHERE org_id = ?1 AND monitor_id = ?2 AND scope = 'push')",
                params![scope.org_id, input.monitor_id], |row| row.get::<_, bool>(0),
            ).map_err(Error::from)?;
            if active {
                return Err(ApiProblem::conflict("push_token_exists"));
            }
        }
        (TokenScope::Pages | TokenScope::Agent, _) => return Err(invalid("scope").into()),
        _ => return Err(invalid("monitor_id").into()),
    }
    let secret = random_secret("sp_")?;
    let digest = credential_digest(secret.expose());
    let id = tx
        .query_row(
            "INSERT INTO api_token (org_id, hash, name, scope, monitor_id, expires_at, issued_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
            params![
                scope.org_id,
                digest.as_slice(),
                name,
                input.scope.as_str(),
                input.monitor_id,
                input.expires_at,
                account_id,
                now
            ],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    append_audit(tx, actor, AuditResource::Token, Some(id), AuditAction::Created, now)?;
    Ok((metadata(tx, scope, id)?, secret))
}

pub(super) fn revoke(tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64) -> CommandResult<()> {
    let scope = actor.scope();
    let token = metadata(tx, scope, id)?;
    require_current(tx, actor, Permission::RevokeTokens, now)?;
    if token.revoked_at.is_none() {
        tx.execute(
            "UPDATE api_token SET revoked_at = ?3 WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, now],
        )
        .map_err(Error::from)?;
        append_audit(tx, actor, AuditResource::Token, Some(id), AuditAction::Revoked, now)?;
    }
    Ok(())
}
