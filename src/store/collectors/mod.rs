//! SQLite adapters for the collector protocol and organisation-scoped placements.

mod administration;
mod authorization;
mod configuration;
mod episodes;
mod ingestion;

use super::{OrgScope, Store};
use crate::collector_contract::{
    resolve_location, AssignmentGeneration, Capabilities, Location, LocationKind, ProtocolError, ScopedAssignment,
    SELF_UPDATE_OPTION,
};
use crate::crypto::Key;
use crate::error::{Context, Error, Result};
use crate::update_docker::FailureReason;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use std::sync::Arc;

pub use episodes::{
    assignment_freshness_in, remote_observation_in, CollectorEvent, CollectorEventKind, RemoteObservation,
};

pub(crate) struct OutdatedCollector {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) version: String,
    /// Whether it can be asked from here to install the server's release.
    pub(crate) updatable: bool,
    /// It runs later code than this server, whose release would take it back.
    pub(crate) ahead: bool,
    pub(crate) request: UpdateRequest,
}

/// What became of the last request for the server's release.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpdateRequest {
    None,
    Pending,
    Failed(Option<FailureReason>),
}

/// The collectors that do not run `version`, the release of this server, made from `build`.
pub(crate) fn outdated_collectors_in(conn: &Connection, version: &str, build: &str) -> Result<Vec<OutdatedCollector>> {
    let mut query = conn.prepare(
        "SELECT l.id, l.name, c.binary_version, c.capabilities_json, u.version, u.failed_at, u.reason
         FROM location l JOIN collector_contact c ON c.collector_id = l.id
         LEFT JOIN collector_update u ON u.collector_id = l.id
         WHERE l.kind = 'agent' AND c.binary_version <> ?1
         ORDER BY l.name COLLATE NOCASE, l.id",
    )?;
    let release = crate::updates::is_release_version(version);
    let rows = query.query_map([version], |row| {
        let running: String = row.get(2)?;
        let capabilities: Option<String> = row.get(3)?;
        let capabilities = capabilities.and_then(|json| serde_json::from_str::<Capabilities>(&json).ok());
        let ahead = crate::updates::built_after(&running, build);
        let updatable = release
            && !ahead
            && crate::updates::newer_version(version, &running)
            && capabilities.is_some_and(|offer| offer.options.iter().any(|option| option == SELF_UPDATE_OPTION));
        let requested: Option<String> = row.get(4)?;
        let request = if !updatable || requested.as_deref() != Some(version) {
            UpdateRequest::None
        } else if row.get::<_, Option<i64>>(5)?.is_none() {
            UpdateRequest::Pending
        } else {
            let reason: Option<String> = row.get(6)?;
            let reason = reason.and_then(|code| serde_json::from_value(code.into()).ok());
            UpdateRequest::Failed(reason)
        };
        Ok(OutdatedCollector {
            id: row.get(0)?,
            name: row.get(1)?,
            version: running,
            updatable,
            ahead,
            request,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Ask one collector, or every one that can be asked, to install `version`. Returns how many were.
pub(crate) fn request_collector_updates_in(
    tx: &Transaction<'_>,
    only: Option<i64>,
    version: &str,
    build: &str,
    actor: i64,
    now: i64,
) -> Result<usize> {
    let collectors = outdated_collectors_in(tx, version, build)?;
    let asked = collectors
        .iter()
        .filter(|collector| collector.updatable && only.is_none_or(|id| id == collector.id));
    let mut count = 0;
    for collector in asked {
        tx.execute(
            "INSERT OR REPLACE INTO collector_update (collector_id, version, requested_at) VALUES (?1, ?2, ?3)",
            params![collector.id, version, now],
        )?;
        tx.execute(
            "INSERT INTO platform_audit_event (actor_id, resource, resource_id, action, occurred_at)
             VALUES (?1, 'collector', ?2, 'update_requested', ?3)",
            params![actor, collector.id, now],
        )?;
        count += 1;
    }
    Ok(count)
}

#[derive(Clone)]
pub struct CollectorStore {
    store: Store,
    key: Key,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl CollectorStore {
    pub fn new(store: Store, key: Key) -> Self {
        Self::with_clock(store, key, crate::clock::now)
    }

    /// The clock is used for grant expiry while a configuration poll is held.
    pub fn with_clock(store: Store, key: Key, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            store,
            key,
            now: Arc::new(now),
        }
    }

    pub async fn location(&self, scope: OrgScope, id: i64) -> Result<Location> {
        self.store.read(move |conn| location_in(conn, scope, id)).await
    }

    /// Resolve a monitor's persisted placement and generation in its organisation.
    pub async fn assignment(&self, scope: OrgScope, monitor_id: i64) -> Result<ScopedAssignment> {
        self.store
            .read(move |conn| assignment_in(conn, scope, monitor_id))
            .await
    }
}

pub(super) fn location_in(conn: &Connection, scope: OrgScope, id: i64) -> Result<Location> {
    let found = conn
        .query_row(
            "SELECT id, kind, org_id, region FROM location WHERE id = ?1 AND (org_id IS NULL OR org_id = ?2)",
            (id, scope.org_id),
            decode_location,
        )
        .optional()?;
    Ok(resolve_location(scope, id, found.as_ref())?.clone())
}

pub fn assignment_in(conn: &Connection, scope: OrgScope, monitor_id: i64) -> Result<ScopedAssignment> {
    let (location_id, generation) = conn
        .query_row(
            "SELECT location_id, assignment_generation FROM monitor WHERE org_id = ?1 AND id = ?2",
            (scope.org_id, monitor_id),
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    Ok(ScopedAssignment {
        scope,
        monitor_id,
        location_id,
        generation: AssignmentGeneration::try_from(generation).or_code("invalid stored generation")?,
    })
}

pub(crate) fn decode_location(row: &Row<'_>) -> rusqlite::Result<Location> {
    let id = row.get(0)?;
    let owner = row.get(2)?;
    let kind = match (row.get_ref(1)?.as_str()?, owner) {
        ("local", None) => LocationKind::Local,
        ("agent", Some(org_id)) => LocationKind::Private {
            owner: OrgScope { org_id },
        },
        ("agent", None) => LocationKind::Shared { region: row.get(3)? },
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(Location { id, kind })
}

fn protocol_error(error: Error) -> ProtocolError {
    match error {
        Error::NotFound => ProtocolError::Unauthorized,
        _ => ProtocolError::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stable_server_does_not_take_a_later_test_collector_back() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                let versions = ["1.3.0", "1.4.0-test.300", "1.4.0-test.368", "1.4.0-test.400"];
                for (id, version) in (10..).zip(versions) {
                    tx.execute(
                        "INSERT INTO location (id, org_id, name, kind) VALUES (?1, 1, ?2, 'agent')",
                        params![id, version],
                    )?;
                    tx.execute(
                        "INSERT INTO collector_contact (collector_id, last_contact_at, binary_version, capabilities_json)
                         VALUES (?1, 0, ?2, ?3)",
                        params![
                            id,
                            version,
                            format!(r#"{{"binary_version":"{version}","kinds":[],"options":["self-update"]}}"#)
                        ],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        // Stable 1.4.0, promoted from 1.4.0-test.368.
        let found = store
            .read(|db| outdated_collectors_in(db, "1.4.0", "1.4.0-test.368"))
            .await
            .unwrap();
        let found: Vec<_> = found
            .iter()
            .map(|collector| (collector.version.as_str(), collector.updatable, collector.ahead))
            .collect();
        assert_eq!(
            found,
            [
                ("1.3.0", true, false),
                ("1.4.0-test.300", true, false),
                ("1.4.0-test.368", true, false),
                ("1.4.0-test.400", false, true),
            ]
        );
    }
}
