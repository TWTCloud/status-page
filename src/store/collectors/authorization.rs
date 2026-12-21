use super::{decode_location, protocol_error, CollectorStore};
use crate::collector_contract::{
    AgentAuthorization, AgentGrant, AgentPrincipal, ConfigRevision, Location, ProtocolResult,
};
use crate::error::{Error, Result};
use crate::http::admin::access::read_optional_role;
use crate::http::admin::Permission;
use async_trait::async_trait;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension};

pub(super) struct Authorized {
    pub grant: AgentGrant,
    pub location: Location,
    pub revision: ConfigRevision,
}

fn lookup(conn: &Connection, digest: [u8; 32], now: i64) -> Result<Authorized> {
    let row = conn
        .query_row(
            "SELECT l.id, l.kind, l.org_id, l.region, l.config_revision, t.hash, m.role, r.permissions
             FROM api_token t
             JOIN location l ON l.id = t.agent_id AND l.org_id = t.org_id
             JOIN organization o ON o.id = t.org_id AND o.suspended_at IS NULL
             JOIN account a ON a.id = t.issued_by AND a.disabled_at IS NULL
             JOIN membership m ON m.account_id = a.id AND m.org_id = t.org_id
             LEFT JOIN organization_role r ON r.org_id = m.org_id AND r.id = m.custom_role_id
             WHERE t.hash = ?1 AND t.scope = 'agent' AND t.monitor_id IS NULL AND t.revoked_at IS NULL
               AND (t.expires_at IS NULL OR t.expires_at > ?2) AND l.kind = 'agent' AND l.suspended_at IS NULL
             UNION ALL
             SELECT l.id, l.kind, l.org_id, l.region, l.config_revision, t.hash, NULL, NULL
             FROM platform_agent_token t
             JOIN location l ON l.id = t.collector_id AND l.org_id IS NULL
             JOIN account a ON a.id = t.issued_by AND a.disabled_at IS NULL AND a.platform_admin = 1
             WHERE t.hash = ?1 AND t.revoked_at IS NULL AND (t.expires_at IS NULL OR t.expires_at > ?2)
               AND l.kind = 'agent' AND l.suspended_at IS NULL",
            params![digest.as_slice(), now],
            |r| {
                let authorised = r.get::<_, Option<i64>>(2)?.is_none()
                    || read_optional_role(r, 6, 7)?.is_some_and(|role| role.allows(Permission::IssueTokens));
                Ok((decode_location(r)?, r.get(4)?, r.get::<_, Vec<u8>>(5)?, authorised))
            },
        )
        .optional()?;
    let (location, revision, _, _) = row
        .filter(|(_, _, stored, authorised)| *authorised && verify_slices_are_equal(stored, &digest).is_ok())
        .ok_or(Error::NotFound)?;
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
