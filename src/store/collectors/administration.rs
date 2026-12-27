use super::{decode_location, CollectorStore};
use crate::collector_contract::{
    CollectorAdminActor, CollectorAdministration, CollectorChange, CollectorCommand, CollectorRequestKey,
    CollectorSummary, QueueTelemetry,
};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::access::{account_permissions, random_secret, require_current};
use crate::http::admin::identity::session_in;
use crate::http::admin::{
    append_audit, credential_digest, fingerprint, valid_timestamp, Actor, ApiProblem, AuditAction, AuditResource,
    Permission,
};
use crate::store::{quotas, OrgScope};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use uuid::Uuid;

#[derive(Clone)]
enum Admin {
    Organisation(Actor),
    Platform { id: i64, digest: [u8; 32] },
}

impl From<CollectorAdminActor<'_>> for Admin {
    fn from(actor: CollectorAdminActor<'_>) -> Self {
        match actor {
            CollectorAdminActor::Organisation(actor) => Self::Organisation(actor.clone()),
            CollectorAdminActor::Platform(session) => Self::Platform {
                id: session.identity.account_id,
                digest: session.credential_digest(),
            },
        }
    }
}

impl Admin {
    fn scope(&self) -> Option<OrgScope> {
        match self {
            Self::Organisation(actor) => Some(actor.scope()),
            Self::Platform { .. } => None,
        }
    }

    fn request_hash(&self, key: CollectorRequestKey) -> [u8; 32] {
        let endpoint = key.endpoint_key.as_slice();
        match self {
            Self::Platform { id, .. } => fingerprint(&[b"platform", &id.to_be_bytes(), endpoint]),
            Self::Organisation(actor) => {
                let (kind, id) = actor.id().parts();
                fingerprint(&[
                    b"organisation",
                    &actor.scope().org_id.to_be_bytes(),
                    kind.as_bytes(),
                    &id.to_be_bytes(),
                    actor.token_digest().map_or(&[], <[u8; 32]>::as_slice),
                    endpoint,
                ])
            }
        }
    }

    fn require(
        &self,
        conn: &Connection,
        now: i64,
        permission: Permission,
        reauthenticate: bool,
    ) -> std::result::Result<Option<i64>, ApiProblem> {
        match self {
            Self::Organisation(actor) => {
                require_current(conn, actor, permission, now)?;
                let session = match actor.session_digest() {
                    Some(digest) => {
                        let identity = session_in(conn, digest, now)?
                            .filter(|s| Some(s.account_id) == actor.session().map(|s| s.account_id))
                            .ok_or_else(ApiProblem::unauthorized)?;
                        Some(identity)
                    }
                    None => None,
                };
                if reauthenticate {
                    session
                        .as_ref()
                        .ok_or_else(ApiProblem::forbidden)?
                        .require_recent_reauthentication(now)?;
                }
                Ok(session.map(|s| s.account_id))
            }
            Self::Platform { id, digest } => {
                let identity = session_in(conn, *digest, now)?
                    .filter(|s| s.account_id == *id)
                    .ok_or_else(ApiProblem::unauthorized)?;
                if !identity.platform_admin {
                    return Err(ApiProblem::forbidden());
                }
                if reauthenticate {
                    identity.require_recent_reauthentication(now)?;
                }
                Ok(Some(*id))
            }
        }
    }
}

fn summaries(conn: &Connection, scope: Option<OrgScope>, id: Option<i64>) -> Result<Vec<CollectorSummary>> {
    let mut statement = conn.prepare(
        "SELECT l.id, l.kind, l.org_id, l.region, l.name, l.suspended_at IS NOT NULL,
                CASE WHEN l.org_id IS ?1 THEN c.last_contact_at END,
                CASE WHEN l.org_id IS ?1 THEN c.binary_version END,
                CASE WHEN l.org_id IS ?1 THEN c.pending END,
                c.bytes, c.oldest_observed_at, c.dropped_total,
                (SELECT count(*) FROM monitor m WHERE m.location_id = l.id AND (?1 IS NULL OR m.org_id = ?1))
         FROM location l LEFT JOIN collector_contact c ON c.collector_id = l.id
         WHERE l.kind = 'agent' AND (l.org_id IS NULL OR l.org_id = ?1)
           AND (?2 IS NULL OR l.id = ?2)
         ORDER BY l.name COLLATE NOCASE, l.id",
    )?;
    let rows = statement.query_map(params![scope.map(|s| s.org_id), id], |r| {
        let queue = match r.get(8)? {
            Some(pending) => Some(QueueTelemetry {
                pending,
                bytes: r.get(9)?,
                oldest_observed_at: r.get(10)?,
                dropped_total: r.get(11)?,
            }),
            None => None,
        };
        Ok(CollectorSummary {
            location: decode_location(r)?,
            name: r.get(4)?,
            suspended: r.get(5)?,
            last_contact_at: r.get(6)?,
            binary_version: r.get(7)?,
            queue,
            assignment_count: r.get::<_, i64>(12)? as u64,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn summary(conn: &Connection, scope: Option<OrgScope>, id: i64) -> Result<CollectorSummary> {
    summaries(conn, scope, Some(id))?.pop().ok_or(Error::NotFound)
}

#[async_trait]
impl CollectorAdministration for CollectorStore {
    async fn list(
        &self,
        actor: CollectorAdminActor<'_>,
        now: i64,
    ) -> std::result::Result<Vec<CollectorSummary>, ApiProblem> {
        let actor = Admin::from(actor);
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                if let Err(problem) = actor.require(&tx, now, Permission::Read, false) {
                    return Ok(Err(problem));
                }
                Ok(Ok(summaries(&tx, actor.scope(), None)?))
            })
            .await?
    }

    async fn get(
        &self,
        actor: CollectorAdminActor<'_>,
        id: i64,
        now: i64,
    ) -> std::result::Result<CollectorSummary, ApiProblem> {
        let actor = Admin::from(actor);
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                if let Err(problem) = actor.require(&tx, now, Permission::Read, false) {
                    return Ok(Err(problem));
                }
                Ok(Ok(summary(&tx, actor.scope(), id)?))
            })
            .await?
    }

    async fn apply(
        &self,
        actor: CollectorAdminActor<'_>,
        command: CollectorCommand,
        now: i64,
    ) -> std::result::Result<CollectorChange, ApiProblem> {
        let actor = Admin::from(actor);
        self.store
            .write_with(move |tx| apply(tx, &actor, command, None, now))
            .await
    }

    async fn apply_once(
        &self,
        actor: CollectorAdminActor<'_>,
        command: CollectorCommand,
        request: CollectorRequestKey,
        now: i64,
    ) -> std::result::Result<CollectorChange, ApiProblem> {
        let actor = Admin::from(actor);
        self.store
            .write_with(move |tx| apply(tx, &actor, command, Some(request), now))
            .await
    }
}

fn label<'a>(value: &'a str, field: &'static str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 120 || value.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(value)
}

fn available_name(conn: &Connection, org: Option<i64>, name: &str, except: Option<i64>) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM location WHERE org_id IS ?1 AND name = ?2 AND id IS NOT ?3)",
        params![org, name, except],
        |r| r.get(0),
    )?;
    if exists {
        return Err(invalid("name"));
    }
    Ok(())
}

fn apply(
    tx: &Transaction<'_>,
    actor: &Admin,
    command: CollectorCommand,
    request: Option<CollectorRequestKey>,
    now: i64,
) -> std::result::Result<CollectorChange, ApiProblem> {
    let scope = actor.scope();
    let org = scope.map(|s| s.org_id);
    let id = match &command {
        CollectorCommand::Create { .. } | CollectorCommand::CreateAndPair { .. } => None,
        CollectorCommand::Rename { id, .. }
        | CollectorCommand::SetSuspended { id, .. }
        | CollectorCommand::Pair { id, .. }
        | CollectorCommand::IssuePairingCode { id }
        | CollectorCommand::IssueCredential { id, .. }
        | CollectorCommand::RevokeCredential { id }
        | CollectorCommand::Remove { id } => Some(*id),
    };
    if let Some(id) = id {
        let found = tx
            .query_row(
                "SELECT id FROM location WHERE id = ?1 AND org_id IS ?2 AND kind = 'agent'",
                (id, org),
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(Error::from)?;
        if found.is_none() {
            return Err(ApiProblem::not_found());
        }
    }
    if matches!(command, CollectorCommand::CreateAndPair { .. }) {
        actor.require(tx, now, Permission::ManageOrganisation, false)?;
    }
    let (permission, reauthenticate) = match command {
        CollectorCommand::CreateAndPair { .. }
        | CollectorCommand::IssuePairingCode { .. }
        | CollectorCommand::Pair { .. }
        | CollectorCommand::IssueCredential { .. } => (Permission::IssueTokens, true),
        CollectorCommand::RevokeCredential { .. } => (Permission::RevokeTokens, true),
        CollectorCommand::Remove { .. } => (Permission::ManageOrganisation, true),
        _ => (Permission::ManageOrganisation, false),
    };
    let account = actor.require(tx, now, permission, reauthenticate)?;
    if let Some(request) = request {
        reserve_request(tx, actor, request)?;
    }
    let (id, action, change) = match command {
        CollectorCommand::Create { name, region } => {
            (create(tx, org, &name, region.as_deref())?, AuditAction::Created, None)
        }
        CollectorCommand::CreateAndPair { name, region } => {
            let id = create(tx, org, &name, region.as_deref())?;
            let account = account.ok_or_else(ApiProblem::forbidden)?;
            let (installation, secret) = issue_pairing_code(tx, id, account, now)?;
            (
                id,
                AuditAction::Created,
                Some(CollectorChange::PairingCodeIssued {
                    collector_id: id,
                    installation,
                    secret,
                }),
            )
        }
        CollectorCommand::IssuePairingCode { id } => {
            let account = account.ok_or_else(ApiProblem::forbidden)?;
            let (installation, secret) = issue_pairing_code(tx, id, account, now)?;
            (
                id,
                AuditAction::Updated,
                Some(CollectorChange::PairingCodeIssued {
                    collector_id: id,
                    installation,
                    secret,
                }),
            )
        }
        CollectorCommand::Rename { id, name } => {
            let name = label(&name, "name")?;
            available_name(tx, org, name, Some(id))?;
            tx.execute(
                "UPDATE location SET name = ?3 WHERE id = ?1 AND org_id IS ?2",
                params![id, org, name],
            )
            .map_err(Error::from)?;
            (id, AuditAction::Updated, None)
        }
        CollectorCommand::SetSuspended { id, suspended } => {
            tx.execute(
                "UPDATE location SET suspended_at = ?3
                 WHERE id = ?1 AND org_id IS ?2 AND (suspended_at IS NOT NULL) <> ?4",
                params![id, org, suspended.then_some(now), suspended],
            )
            .map_err(Error::from)?;
            (
                id,
                if suspended {
                    AuditAction::Paused
                } else {
                    AuditAction::Resumed
                },
                None,
            )
        }
        CollectorCommand::Pair { id, expires_at } => {
            if credential_exists(tx, org, id)? {
                return Err(ApiProblem::conflict("collector_already_paired"));
            }
            let account = account.ok_or_else(ApiProblem::forbidden)?;
            clear_pairing_code(tx, id)?;
            let (id_token, secret) = issue(tx, org, id, account, expires_at, now)?;
            (
                id,
                AuditAction::Updated,
                Some(CollectorChange::Credential { id: id_token, secret }),
            )
        }
        CollectorCommand::IssueCredential { id, expires_at } => {
            let account = account.ok_or_else(ApiProblem::forbidden)?;
            clear_pairing_code(tx, id)?;
            revoke(tx, org, id, now)?;
            let (id_token, secret) = issue(tx, org, id, account, expires_at, now)?;
            (
                id,
                AuditAction::Updated,
                Some(CollectorChange::Credential { id: id_token, secret }),
            )
        }
        CollectorCommand::RevokeCredential { id } => {
            clear_pairing_code(tx, id)?;
            revoke(tx, org, id, now)?;
            (id, AuditAction::Revoked, None)
        }
        CollectorCommand::Remove { id } => {
            let assigned: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM monitor WHERE location_id = ?1)",
                    [id],
                    |r| r.get(0),
                )
                .map_err(Error::from)?;
            if assigned {
                return Err(ApiProblem::conflict("collector_assigned"));
            }
            tx.execute("DELETE FROM location WHERE id = ?1 AND org_id IS ?2", params![id, org])
                .map_err(Error::from)?;
            (id, AuditAction::Deleted, Some(CollectorChange::Removed))
        }
    };
    match actor {
        Admin::Organisation(actor) => append_audit(tx, actor, AuditResource::Collector, Some(id), action, now)?,
        Admin::Platform { id: account, .. } => {
            tx.execute(
                "INSERT INTO platform_collector_audit (account_id, collector_id, action, occurred_at) VALUES (?1, ?2, ?3, ?4)",
                params![account, id, action.code(), now],
            ).map_err(Error::from)?;
        }
    }
    match change {
        Some(change) => Ok(change),
        None => Ok(CollectorChange::Saved(summary(tx, scope, id)?)),
    }
}

fn reserve_request(
    tx: &Transaction<'_>,
    actor: &Admin,
    request: CollectorRequestKey,
) -> std::result::Result<(), ApiProblem> {
    let hash = actor.request_hash(request);
    let params = params![hash.as_slice(), request.command_digest.as_slice()];
    let inserted = tx
        .execute(
            "INSERT INTO collector_admin_request (request_hash, command_digest) VALUES (?1, ?2)
             ON CONFLICT(request_hash) DO NOTHING",
            params,
        )
        .map_err(Error::from)?;
    if inserted != 0 {
        return Ok(());
    }
    let previous: Vec<u8> = tx
        .query_row(
            "SELECT command_digest FROM collector_admin_request WHERE request_hash = ?1",
            [hash.as_slice()],
            |row| row.get(0),
        )
        .map_err(Error::from)?;
    Err(ApiProblem::conflict(if previous == request.command_digest {
        "already_issued"
    } else {
        "idempotency_conflict"
    }))
}

fn create(tx: &Transaction<'_>, org: Option<i64>, name: &str, region: Option<&str>) -> Result<i64> {
    let name = label(name, "name")?;
    let region = match (org, region) {
        (Some(_), None) => None,
        (None, Some(region)) => Some(label(region, "region")?),
        _ => return Err(invalid("region")),
    };
    available_name(tx, org, name, None)?;
    if let Some(org_id) = org {
        quotas::check_new_collector(tx, OrgScope { org_id })?;
    }
    Ok(tx.query_row(
        "INSERT INTO location (org_id, name, kind, region) VALUES (?1, ?2, 'agent', ?3) RETURNING id",
        params![org, name, region],
        |r| r.get(0),
    )?)
}

fn credential_exists(tx: &Transaction<'_>, org: Option<i64>, id: i64) -> Result<bool> {
    match org {
        Some(org) => Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM api_token
             WHERE org_id = ?1 AND agent_id = ?2 AND scope = 'agent' AND revoked_at IS NULL)",
            (org, id),
            |r| r.get(0),
        )?),
        None => Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM platform_agent_token WHERE collector_id = ?1 AND revoked_at IS NULL)",
            [id],
            |r| r.get(0),
        )?),
    }
}

fn issue(
    tx: &Transaction<'_>,
    org: Option<i64>,
    id: i64,
    account: i64,
    expires_at: Option<i64>,
    now: i64,
) -> Result<(i64, Secret)> {
    if expires_at.is_some_and(|at| at <= now || !valid_timestamp(at)) {
        return Err(invalid("expires_at"));
    }
    let secret = random_secret("sp_")?;
    let token_id = insert_credential(
        tx,
        org,
        id,
        account,
        expires_at,
        now,
        credential_digest(secret.expose()),
    )?;
    Ok((token_id, secret))
}

fn insert_credential(
    tx: &Transaction<'_>,
    org: Option<i64>,
    id: i64,
    account: i64,
    expires_at: Option<i64>,
    now: i64,
    digest: [u8; 32],
) -> Result<i64> {
    let token_id = if let Some(org) = org {
        tx.query_row(
            "INSERT INTO api_token (org_id, hash, name, scope, agent_id, expires_at, issued_by, created_at)
             SELECT org_id, ?3, name, 'agent', id, ?4, ?5, ?6 FROM location WHERE id = ?1 AND org_id = ?2
             RETURNING id",
            params![id, org, digest.as_slice(), expires_at, account, now],
            |r| r.get(0),
        )
    } else {
        tx.query_row(
            "INSERT INTO platform_agent_token (collector_id, hash, expires_at, issued_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            params![id, digest.as_slice(), expires_at, account, now],
            |r| r.get(0),
        )
    }?;
    Ok(token_id)
}

fn issue_pairing_code(tx: &Transaction<'_>, id: i64, account: i64, now: i64) -> Result<(Uuid, Secret)> {
    let installation = Uuid::new_v4();
    let code = random_secret("sp_pair_")?;
    let hash = credential_digest(code.expose());
    tx.execute(
        "INSERT INTO collector_pairing_code (collector_id, installation, hash, issued_by, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(collector_id) DO UPDATE SET installation = excluded.installation, hash = excluded.hash,
            issued_by = excluded.issued_by, expires_at = excluded.expires_at, key_hash = NULL, connected = 0",
        params![
            id,
            installation.to_string(),
            hash.as_slice(),
            account,
            now.saturating_add(3600)
        ],
    )?;
    Ok((installation, code))
}

fn clear_pairing_code(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM collector_pairing_code WHERE collector_id = ?1", [id])?;
    Ok(())
}

fn pairing_binding(conn: &Connection, hash: [u8; 32], now: i64) -> Result<(i64, Option<i64>, i64)> {
    conn.query_row(
        "SELECT l.id, l.org_id, c.issued_by
         FROM collector_pairing_code c
         JOIN location l ON l.id = c.collector_id AND l.kind = 'agent' AND l.suspended_at IS NULL
         JOIN account a ON a.id = c.issued_by AND a.disabled_at IS NULL
         LEFT JOIN organization o ON o.id = l.org_id AND o.suspended_at IS NULL
         WHERE c.hash = ?1 AND c.key_hash IS NULL AND c.expires_at > ?2 AND (
            (l.org_id IS NULL AND a.platform_admin = 1)
            OR EXISTS (SELECT 1 FROM account_access x WHERE x.org_id = o.id AND x.account_id = a.id)
         )",
        params![hash.as_slice(), now],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    )
    .optional()?
    .ok_or(Error::NotFound)
    .and_then(|(id, org, issuer)| {
        if let Some(org) = org {
            account_permissions(conn, org, issuer)?
                .filter(|held| held.contains(Permission::IssueTokens))
                .ok_or(Error::NotFound)?;
        }
        Ok((id, org, issuer))
    })
}

impl CollectorStore {
    pub(crate) async fn exchange_pairing_code(&self, code: [u8; 32], digest: [u8; 32]) -> Result<()> {
        // Unknown codes never queue a writer transaction. The writer rechecks
        // the code's lifetime and scope just before consuming it.
        let now = (self.now)();
        self.store.read(move |conn| pairing_binding(conn, code, now)).await?;
        let clock = self.now.clone();
        self.store
            .write(move |tx| {
                let now = clock();
                let (id, org, account) = pairing_binding(tx, code, now)?;
                revoke(tx, org, id, now)?;
                insert_credential(tx, org, id, account, None, now, digest)?;
                tx.execute(
                    "UPDATE collector_pairing_code SET hash = NULL, key_hash = ?2 WHERE collector_id = ?1",
                    (id, digest.as_slice()),
                )?;
                Ok(())
            })
            .await
    }
}

fn revoke(tx: &Transaction<'_>, org: Option<i64>, id: i64, now: i64) -> Result<()> {
    if let Some(org) = org {
        tx.execute(
            "UPDATE api_token SET revoked_at = ?3
             WHERE org_id = ?2 AND agent_id = ?1 AND scope = 'agent' AND revoked_at IS NULL",
            params![id, org, now],
        )?;
    } else {
        tx.execute(
            "UPDATE platform_agent_token SET revoked_at = ?2 WHERE collector_id = ?1 AND revoked_at IS NULL",
            (id, now),
        )?;
    }
    Ok(())
}
