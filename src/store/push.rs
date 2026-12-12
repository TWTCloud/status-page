use super::{OrgScope, Store};
use crate::clock;
use crate::engine::push::{PushError, PushGrant};
use crate::error::Result;
use rusqlite::{params, Connection, OptionalExtension};

impl Store {
    pub(crate) async fn authorize_push(
        &self,
        fingerprint: [u8; 32],
        monitor_id: i64,
    ) -> Result<std::result::Result<PushGrant, PushError>> {
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            authorize(&snapshot, fingerprint, monitor_id)
        })
        .await
    }
}

pub(super) fn authorize(
    conn: &Connection,
    fingerprint: [u8; 32],
    monitor_id: i64,
) -> Result<std::result::Result<PushGrant, PushError>> {
    let owner = conn
        .query_row(
            "SELECT org_id, monitor_id FROM api_token
         WHERE hash = ?1 AND scope = 'push' AND (expires_at IS NULL OR expires_at > ?2)",
            params![fingerprint.as_slice(), clock::now()],
            |r| Ok((OrgScope { org_id: r.get(0)? }, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((scope, bound_id)) = owner else {
        return Ok(Err(PushError::Unauthorized));
    };
    if !active_push(&scope, conn, monitor_id)? {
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

fn active_push(scope: &OrgScope, conn: &Connection, monitor_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM monitor JOIN organization ON organization.id = monitor.org_id
                       WHERE monitor.org_id = ?1 AND monitor.id = ?2 AND monitor.kind = 'push'
                       AND monitor.active = 1 AND organization.suspended_at IS NULL)",
        params![scope.org_id, monitor_id],
        |r| r.get(0),
    )?)
}
