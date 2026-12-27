use super::{authorization::recheck, episodes::record_contact_in, protocol_error, CollectorStore};
use crate::collector_contract::{
    AgentConfiguration, AgentGrant, AssignmentGeneration, Capabilities, ConfigRead, ConfigRevision,
    ExecutionAssignment, ExecutionSettings, ExecutionSnapshot, KindName, LocationKind, ProjectionError, ProtocolResult,
    ScopedAssignment, UnavailableAssignment, UnavailableReason, UpdateFailure, TARGET_POLICY_OPTION,
};
use crate::error::{Context, Error, Result};
use crate::http::admin::maintenance::execution_rules_in;
use crate::monitor::Timing;
use crate::store::{monitors, OrgScope};
use crate::target_policy::{TargetPolicy, TargetRules};
use async_trait::async_trait;
use aws_lc_rs::digest::{digest, SHA256};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, OptionalExtension};
use std::time::Duration;

#[async_trait]
impl AgentConfiguration for CollectorStore {
    async fn read(&self, grant: &AgentGrant, capabilities: &Capabilities, now: i64) -> ProtocolResult<ConfigRead> {
        let grant = grant.clone();
        let caps = capabilities.clone();
        let key = self.key.clone();
        self.store
            .read(move |conn| {
                let snapshot = conn.unchecked_transaction()?;
                let auth = recheck(&snapshot, &grant, now)?;
                let collector_id = auth.location.id;
                // An earlier version would check private addresses for every organisation.
                let ignores_policy = matches!(auth.location.kind, LocationKind::Shared { .. })
                    && !caps.options.iter().any(|option| option == TARGET_POLICY_OPTION)
                    && TargetPolicy::load(&snapshot)?.enabled;
                let mut query = snapshot.prepare(
                    "SELECT m.org_id, m.id, m.assignment_generation, m.kind, m.interval, m.retry_interval,
                        m.max_retries, m.timeout, m.resend_interval, m.upside_down, m.spec
                 FROM monitor m JOIN organization o ON o.id = m.org_id AND o.suspended_at IS NULL
                 JOIN location l ON l.id = m.location_id AND (l.org_id IS NULL OR l.org_id = m.org_id)
                 WHERE l.id = ?1 AND m.active = 1 ORDER BY m.id",
                )?;
                let rows = query.query_map([collector_id], |r| {
                    Ok((
                        OrgScope { org_id: r.get(0)? },
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        Timing {
                            interval: r.get(4)?,
                            retry_interval: r.get(5)?,
                            max_retries: r.get(6)?,
                            timeout: r.get(7)?,
                            resend_interval: r.get(8)?,
                        },
                        r.get::<_, bool>(9)?,
                        monitors::transport_from_sealed(
                            r.get_ref(10)?.as_blob().map_err(|_| rusqlite::Error::InvalidQuery)?,
                        ),
                    ))
                })?;
                let mut assignments = Vec::new();
                let mut unavailable = Vec::new();
                for row in rows {
                    let (scope, monitor_id, generation, kind, timing, upside_down, transport) = row?;
                    let generation = AssignmentGeneration::try_from(generation).or_code("invalid stored generation")?;
                    let assignment = ScopedAssignment {
                        scope,
                        monitor_id,
                        location_id: collector_id,
                        generation,
                    };
                    let mut settings = ExecutionSettings::new(assignment, timing);
                    settings.upside_down = upside_down;
                    settings.transport = transport;
                    let projection = if ignores_policy {
                        Err(ProjectionError::Unavailable(UnavailableReason::LocationPolicy))
                    } else {
                        ExecutionAssignment::project(
                            grant.principal,
                            assignment,
                            &auth.location,
                            &caps,
                            settings,
                            &kind,
                            || Ok(monitors::get_in(&scope, &snapshot, &key, monitor_id)?.kind),
                        )
                    };
                    let failure = match projection {
                        Ok(mut execution) => {
                            execution.settings.maintenance = execution_rules_in(&snapshot, scope, monitor_id)?;
                            assignments.push(execution);
                            continue;
                        }
                        Err(ProjectionError::Unavailable(reason)) => reason,
                        Err(ProjectionError::Configuration(_)) => UnavailableReason::InvalidConfiguration,
                        Err(ProjectionError::Unauthorized) => return Err(Error::NotFound),
                    };
                    unavailable.push(UnavailableAssignment {
                        monitor_id,
                        generation,
                        kind: KindName::try_from(kind).or_code("invalid stored monitor kind")?,
                        reason: failure,
                    });
                }
                // The stored revision tracks snapshot inputs; the validator also
                // covers negotiated capabilities and the exact credential binding.
                let kinds: std::collections::BTreeSet<_> = caps.kinds.iter().map(KindName::as_str).collect();
                let options: std::collections::BTreeSet<_> = caps.options.iter().collect();
                let etag_input = serde_json::to_vec(&(
                    env!("CARGO_PKG_VERSION"),
                    grant.digest(),
                    collector_id,
                    auth.revision,
                    kinds,
                    options,
                ))
                .or_code("cannot encode configuration validator")?;
                Ok(ConfigRead {
                    etag: format!("\"{}\"", URL_SAFE_NO_PAD.encode(digest(&SHA256, &etag_input))),
                    snapshot: ExecutionSnapshot {
                        collector_id,
                        revision: auth.revision,
                        assignments,
                        unavailable,
                    },
                })
            })
            .await
            .map_err(protocol_error)
    }

    async fn wait_for_change(&self, grant: &AgentGrant, after: ConfigRevision) -> ProtocolResult<()> {
        // Poll briefly with no open read transaction between checks. This sees
        // changes from any SQLite connection, including revocation and expiry.
        loop {
            let grant = grant.clone();
            let now = (self.now)();
            let revision = self
                .store
                .read(move |conn| Ok(recheck(conn, &grant, now)?.revision))
                .await
                .map_err(protocol_error)?;
            if revision != after {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn record_contact(&self, grant: &AgentGrant, revision: ConfigRevision, now: i64) -> ProtocolResult<bool> {
        record_config_contact(self, grant, revision, now, None).await
    }

    async fn record_contact_with_capabilities(
        &self,
        grant: &AgentGrant,
        revision: ConfigRevision,
        now: i64,
        caps: &Capabilities,
    ) -> ProtocolResult<bool> {
        record_config_contact(self, grant, revision, now, Some(caps.clone())).await
    }

    async fn update_failed(&self, grant: &AgentGrant, failure: &UpdateFailure, now: i64) -> ProtocolResult<()> {
        let grant = grant.clone();
        let version = failure.version.clone();
        let reason = failure.reason_code();
        let clock = self.now.clone();
        self.store
            .write(move |tx| -> Result<()> {
                let auth = recheck(tx, &grant, now.max(clock()))?;
                // The order may be gone: a replacement reaches the server before its health
                // check ends, and can still be rolled back after that.
                tx.execute(
                    "INSERT INTO collector_update (collector_id, version, requested_at, failed_at, reason)
                     VALUES (?1, ?2, ?3, ?3, ?4)
                     ON CONFLICT (collector_id) DO UPDATE SET failed_at = ?3, reason = ?4
                     WHERE version = ?2 AND failed_at IS NULL",
                    params![auth.location.id, version, now, reason],
                )?;
                Ok(())
            })
            .await
            .map_err(protocol_error)
    }

    async fn requested_update(&self, grant: &AgentGrant) -> ProtocolResult<Option<String>> {
        let collector = grant.principal.collector_id;
        self.store
            .read(move |db| {
                Ok(db
                    .query_row(
                        "SELECT version FROM collector_update WHERE collector_id = ?1 AND failed_at IS NULL",
                        [collector],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await
            .map_err(protocol_error)
    }

    async fn target_rules(&self, _grant: &AgentGrant) -> ProtocolResult<Option<TargetRules>> {
        self.store.read(TargetRules::load).await.map_err(protocol_error)
    }
}

async fn record_config_contact(
    repo: &CollectorStore,
    grant: &AgentGrant,
    revision: ConfigRevision,
    now: i64,
    caps: Option<Capabilities>,
) -> ProtocolResult<bool> {
    let grant = grant.clone();
    let key = repo.key.clone();
    let clock = repo.now.clone();
    repo.store
        .write(move |tx| -> Result<bool> {
            let auth = recheck(tx, &grant, now.max(clock()))?;
            if auth.revision != revision {
                return Ok(false);
            }
            record_contact_in(tx, &key, &auth.location, grant.digest(), now)?;
            if let Some(caps) = caps {
                let encoded = serde_json::to_string(&caps).or_code("cannot encode collector capabilities")?;
                tx.execute(
                    "UPDATE collector_contact SET binary_version = ?2, capabilities_json = ?4
                     WHERE collector_id = ?1 AND last_contact_at = ?3",
                    params![auth.location.id, caps.binary_version, now, encoded],
                )?;
                tx.execute(
                    "DELETE FROM collector_update WHERE collector_id = ?1 AND version = ?2",
                    params![auth.location.id, caps.binary_version],
                )?;
            }
            Ok(true)
        })
        .await
        .map_err(protocol_error)
}
