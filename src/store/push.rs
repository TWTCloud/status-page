use super::{OrgScope, Store};
use crate::clock;
use crate::engine::push::{PushError, PushGrant};
use crate::error::Result;
use crate::http::admin::access::account_permissions;
use crate::http::admin::Permission;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension};

impl Store {
    pub(crate) async fn authorize_push(
        &self,
        fingerprint: [u8; 32],
        monitor_id: i64,
        requested_slug: Option<String>,
    ) -> Result<std::result::Result<PushGrant, PushError>> {
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            authorize_scoped(&snapshot, fingerprint, monitor_id, requested_slug.as_deref())
        })
        .await
    }
}

pub(super) fn authorize(
    conn: &Connection,
    fingerprint: [u8; 32],
    monitor_id: i64,
) -> Result<std::result::Result<PushGrant, PushError>> {
    authorize_scoped(conn, fingerprint, monitor_id, None)
}

fn authorize_scoped(
    conn: &Connection,
    fingerprint: [u8; 32],
    monitor_id: i64,
    requested_slug: Option<&str>,
) -> Result<std::result::Result<PushGrant, PushError>> {
    let owner = conn
        .query_row(
            "SELECT t.org_id, t.monitor_id, t.hash, t.issued_by FROM api_token t
             LEFT JOIN account a ON a.id = t.issued_by
             WHERE t.hash = ?1 AND t.scope = 'push' AND t.revoked_at IS NULL
               AND (t.expires_at IS NULL OR t.expires_at > ?2)
               AND (t.issued_by IS NULL OR (a.id IS NOT NULL AND a.disabled_at IS NULL))",
            params![fingerprint.as_slice(), clock::now()],
            |r| {
                Ok((
                    OrgScope { org_id: r.get(0)? },
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((scope, bound_id, stored, issuer)) = owner else {
        return Ok(Err(PushError::Unauthorized));
    };
    if let Some(issuer) = issuer {
        let may_issue =
            account_permissions(conn, scope.org_id, issuer)?.is_some_and(|held| held.contains(Permission::IssueTokens));
        if !may_issue {
            return Ok(Err(PushError::Unauthorized));
        }
    }
    if verify_slices_are_equal(&stored, &fingerprint).is_err() {
        return Ok(Err(PushError::Unauthorized));
    }
    if !active_push(&scope, conn, monitor_id, requested_slug)? {
        return Ok(Err(PushError::NotFound));
    }
    if monitor_id != bound_id {
        return Ok(Err(PushError::Unauthorized));
    }
    Ok(Ok(PushGrant {
        org_id: scope.org_id,
        monitor_id,
        fingerprint,
    }))
}

fn active_push(scope: &OrgScope, conn: &Connection, monitor_id: i64, requested_slug: Option<&str>) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM monitor JOIN organization ON organization.id = monitor.org_id
                       WHERE monitor.org_id = ?1 AND monitor.id = ?2 AND monitor.kind = 'push'
                       AND monitor.active = 1 AND organization.suspended_at IS NULL
                       AND (?3 IS NULL OR organization.slug = ?3))",
        params![scope.org_id, monitor_id, requested_slug],
        |r| r.get(0),
    )?)
}
