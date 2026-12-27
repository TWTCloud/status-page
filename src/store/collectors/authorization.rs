use super::{decode_location, protocol_error, CollectorStore};
use crate::collector_contract::{
    AgentAuthorization, AgentGrant, AgentPrincipal, ConfigRevision, Location, ProtocolResult,
};
use crate::error::{Error, Result};
use crate::http::admin::access::account_permissions;
use crate::http::admin::Permission;
use async_trait::async_trait;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension};

pub(super) struct Authorized {
    pub grant: AgentGrant,
    pub location: Location,
    pub revision: ConfigRevision,
}

/// A collector stops for good once it is refused. That of a suspended organisation stays connected,
/// with nothing to check, so that it resumes with the organisation.
fn lookup(conn: &Connection, digest: [u8; 32], now: i64) -> Result<Authorized> {
    let row = conn
        .query_row(
            "SELECT l.id, l.kind, l.org_id, l.region, l.config_revision, t.hash, a.id
             FROM api_token t
             JOIN location l ON l.id = t.agent_id AND l.org_id = t.org_id
             JOIN account a ON a.id = t.issued_by AND a.disabled_at IS NULL
             WHERE t.hash = ?1 AND t.scope = 'agent' AND t.monitor_id IS NULL AND t.revoked_at IS NULL
               AND (t.expires_at IS NULL OR t.expires_at > ?2) AND l.kind = 'agent' AND l.suspended_at IS NULL
             UNION ALL
             SELECT l.id, l.kind, l.org_id, l.region, l.config_revision, t.hash, a.id
             FROM platform_agent_token t
             JOIN location l ON l.id = t.collector_id AND l.org_id IS NULL
             JOIN account a ON a.id = t.issued_by AND a.disabled_at IS NULL AND a.platform_admin = 1
             WHERE t.hash = ?1 AND t.revoked_at IS NULL AND (t.expires_at IS NULL OR t.expires_at > ?2)
               AND l.kind = 'agent' AND l.suspended_at IS NULL",
            params![digest.as_slice(), now],
            |r| {
                Ok((
                    decode_location(r)?,
                    r.get(4)?,
                    r.get::<_, Vec<u8>>(5)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()?;
    let (location, revision, stored, org, issuer) = row.ok_or(Error::NotFound)?;
    let authorised = match org {
        Some(org) => account_permissions(conn, org, issuer)?.is_some_and(|held| held.contains(Permission::IssueTokens)),
        None => true,
    };
    if !authorised || verify_slices_are_equal(&stored, &digest).is_err() {
        return Err(Error::NotFound);
    }
    let principal = match location.kind {
        crate::collector_contract::LocationKind::Private { owner } => AgentPrincipal::private(location.id, owner),
        _ => AgentPrincipal::shared(location.id),
    };
    Ok(Authorized {
        grant: AgentGrant::new(principal, digest),
        location,
        revision: ConfigRevision(revision),
    })
}

pub(super) fn recheck(conn: &Connection, grant: &AgentGrant, now: i64) -> Result<Authorized> {
    let bound = lookup(conn, grant.digest(), now)?;
    if bound.grant != *grant {
        return Err(Error::NotFound);
    }
    Ok(bound)
}

#[async_trait]
impl AgentAuthorization for CollectorStore {
    async fn authorize(&self, digest: [u8; 32], now: i64) -> ProtocolResult<AgentGrant> {
        self.store
            .read(move |conn| Ok(lookup(conn, digest, now)?.grant))
            .await
            .map_err(protocol_error)
    }
}
