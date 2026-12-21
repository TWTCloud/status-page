//! SQLite adapters for the collector protocol and organisation-scoped placements.

mod administration;
mod authorization;
mod configuration;
mod episodes;
mod ingestion;

use super::{OrgScope, Store};
use crate::collector_contract::{
    resolve_location, AssignmentGeneration, Location, LocationKind, ProtocolError, ScopedAssignment,
};
use crate::crypto::Key;
use crate::error::{Context, Error, Result};
use rusqlite::{Connection, OptionalExtension, Row};
use std::sync::Arc;

pub use episodes::{
    assignment_freshness_in, remote_observation_in, CollectorEvent, CollectorEventKind, RemoteObservation,
};

pub(crate) async fn version_mismatches(store: &Store, version: &'static str) -> Result<Vec<(i64, String, String)>> {
    store
        .read(move |conn| {
            let mut query = conn.prepare(
                "SELECT l.id, l.name, c.binary_version
             FROM location l JOIN collector_contact c ON c.collector_id = l.id
             WHERE l.kind = 'agent' AND c.binary_version <> ?1
             ORDER BY l.name COLLATE NOCASE, l.id",
            )?;
            let rows = query.query_map([version], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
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
