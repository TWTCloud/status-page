use crate::collector_contract::{eligibility, Capabilities, Location, LocationKind, Transport, UnavailableReason};
use crate::engine::Status;
use crate::error::{Context, Error, Result};
use crate::http::admin::monitors::model::MonitorType;
use crate::store::{
    collectors::{decode_location, CollectorEvent},
    OrgScope, Store,
};
use rusqlite::{Connection, OptionalExtension, Row};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

pub(crate) struct Placement {
    pub location: Location,
    name: String,
    suspended: bool,
    capabilities: Option<String>,
}

/// Why a location cannot run a monitor, by monitor type. A type it can run is left out.
#[derive(Default, Serialize)]
pub(super) struct Unavailable {
    direct: BTreeMap<&'static str, &'static str>,
    proxy: BTreeMap<&'static str, &'static str>,
}

impl Placement {
    pub fn label(&self, locale: super::Locale) -> &str {
        match &self.location.kind {
            LocationKind::Local => locale.text("collectors.local"),
            LocationKind::Shared { region } => region,
            LocationKind::Private { .. } => &self.name,
        }
    }

    /// The name of a remote collector, or the region of a shared one.
    pub fn remote_name(&self) -> Option<&str> {
        match &self.location.kind {
            LocationKind::Local => None,
            LocationKind::Shared { region } => Some(region),
            LocationKind::Private { .. } => Some(&self.name),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.location.kind, LocationKind::Local)
    }

    pub fn check(&self, kind: &str, transport: Transport) -> Result<Option<&'static str>> {
        Ok(self.refusal(&self.known_capabilities()?, kind, transport))
    }

    fn unavailable(&self) -> Result<Unavailable> {
        let caps = self.known_capabilities()?;
        let refusals = |transport| {
            MonitorType::ALL
                .into_iter()
                .map(MonitorType::code)
                .filter_map(|kind| Some((kind, self.refusal(&caps, kind, transport)?)))
                .collect()
        };
        Ok(Unavailable {
            direct: refusals(Transport::Direct),
            proxy: refusals(Transport::Proxy),
        })
    }

    fn known_capabilities(&self) -> Result<Capabilities> {
        self.capabilities.as_ref().map_or_else(
            || {
                let mut caps = Capabilities::compiled();
                if !self.is_local() {
                    // Unknown agent builds can only be assumed to have the baseline probes.
                    caps.kinds.retain(|kind| {
                        !crate::collector_contract::phase5_configuration(kind.as_str(), Transport::Direct)
                    });
                    caps.options.clear();
                }
                Ok(caps)
            },
            |json| serde_json::from_str(json).or_code("invalid stored collector capabilities"),
        )
    }

    fn refusal(&self, caps: &Capabilities, kind: &str, transport: Transport) -> Option<&'static str> {
        match eligibility(&self.location.kind, caps, kind, transport) {
            Err(UnavailableReason::LocalOnly) => Some("location_local_only"),
            Err(UnavailableReason::LocationPolicy) => Some("location_policy"),
            Err(UnavailableReason::UnsupportedKind) => Some("location_unsupported_kind"),
            Err(UnavailableReason::UnsupportedTransport) => Some("location_unsupported_transport"),
            Err(UnavailableReason::InvalidConfiguration) => Some("location_invalid_configuration"),
            Ok(()) if self.suspended => Some("location_suspended"),
            Ok(()) => None,
        }
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            location: decode_location(row)?,
            name: row.get(4)?,
            suspended: row.get(5)?,
            capabilities: row.get(6)?,
        })
    }
}

const PLACEMENTS: &str =
    "SELECT l.id, l.kind, l.org_id, l.region, l.name, l.suspended_at IS NOT NULL, c.capabilities_json
     FROM location l LEFT JOIN collector_contact c ON c.collector_id = l.id
     WHERE (l.org_id IS NULL OR l.org_id = ?1) AND (?2 IS NULL OR l.id = ?2)
     ORDER BY CASE WHEN l.kind = 'local' THEN 0 WHEN l.org_id IS NULL THEN 1 ELSE 2 END,
              coalesce(l.region, l.name) COLLATE NOCASE, l.id";

pub(crate) fn placements(conn: &Connection, scope: OrgScope) -> Result<Vec<Placement>> {
    let mut statement = conn.prepare(PLACEMENTS)?;
    let choices = statement
        .query_map((scope.org_id, None::<i64>), Placement::from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(choices)
}

pub(crate) fn placement(conn: &Connection, scope: OrgScope, id: i64) -> Result<Placement> {
    conn.prepare(PLACEMENTS)?
        .query_row((scope.org_id, id), Placement::from_row)
        .optional()?
        .ok_or(Error::NotFound)
}

/// For every location the organisation may use.
pub(super) async fn unavailable(store: &Store, scope: OrgScope) -> Result<HashMap<i64, Unavailable>> {
    let choices = store.read(move |conn| placements(conn, scope)).await?;
    choices
        .iter()
        .map(|choice| Ok((choice.location.id, choice.unavailable()?)))
        .collect()
}

pub(super) async fn local(store: &Store, scope: OrgScope) -> Result<(i64, u64)> {
    store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT l.id, (SELECT count(*) FROM monitor WHERE org_id = ?1 AND location_id = l.id)
             FROM location l WHERE l.org_id IS NULL AND l.kind = 'local'",
                [scope.org_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )?)
        })
        .await
}

#[derive(Serialize)]
pub(super) struct AssignedProbe {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub active: bool,
    pub last_beat_at: Option<i64>,
    pub last_status: Option<Status>,
}

pub(super) struct Details {
    pub paired: bool,
    pub pairing_pending: bool,
    pub assignments: Vec<AssignedProbe>,
}

pub(super) async fn details(store: &Store, scope: Option<OrgScope>, id: i64) -> Result<Details> {
    let org = scope.map(|scope| scope.org_id);
    store.read(move |conn| {
        let tx = conn.unchecked_transaction()?;
        let paired = tx.query_row(
            "SELECT CASE WHEN l.org_id IS NULL THEN EXISTS(
                SELECT 1 FROM platform_agent_token WHERE collector_id = l.id AND revoked_at IS NULL
             ) ELSE EXISTS(
                SELECT 1 FROM api_token WHERE org_id = l.org_id AND agent_id = l.id AND scope = 'agent'
                AND revoked_at IS NULL
             ) END FROM location l WHERE l.id = ?1 AND l.org_id IS ?2 AND l.kind = 'agent'",
            (id, org),
            |r| r.get(0),
        ).optional()?.ok_or(Error::NotFound)?;
        let pairing_pending = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM collector_pairing_code WHERE collector_id = ?1 AND key_hash IS NULL)",
            [id],
            |r| r.get(0),
        )?;
        let mut query = tx.prepare(
            "SELECT m.id, m.name, m.kind, m.active, h.time, h.status
             FROM monitor m
             JOIN location l ON l.id = m.location_id AND l.org_id IS ?2 AND l.kind = 'agent'
             LEFT JOIN heartbeat h ON h.rowid = (
                 SELECT b.rowid FROM heartbeat b WHERE b.org_id = m.org_id AND b.monitor_id = m.id AND b.assignment_generation = m.assignment_generation
                 ORDER BY b.time DESC, b.rowid DESC LIMIT 1
             )
             WHERE m.location_id = ?1 AND (?2 IS NULL OR m.org_id = ?2)
             ORDER BY m.name COLLATE NOCASE, m.id",
        )?;
        let assignments = query.query_map((id, org), |r| {
            Ok(AssignedProbe {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                active: r.get(3)?,
                last_beat_at: r.get(4)?,
                last_status: r.get::<_, Option<u8>>(5)?.and_then(|code| Status::try_from(code).ok()),
            })
        })?.collect::<rusqlite::Result<_>>()?;
        Ok(Details { paired, pairing_pending, assignments })
    }).await
}

pub(super) async fn pairing_contacted(store: &Store, id: i64, installation: Uuid, now: i64) -> Result<Option<bool>> {
    store
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT connected FROM collector_pairing_code WHERE collector_id = ?1 AND installation = ?2
                     AND (key_hash IS NOT NULL OR expires_at > ?3)",
                    (id, installation.to_string(), now),
                    |row| row.get::<_, bool>(0),
                )
                .optional()?)
        })
        .await
}

pub(super) async fn recent_events(store: &Store, scope: Option<OrgScope>) -> Result<Vec<CollectorEvent>> {
    store
        .read(move |conn| {
            let mut query =
                conn.prepare("SELECT payload FROM collector_event WHERE org_id IS ?1 ORDER BY id DESC LIMIT 20")?;
            let rows = query.query_map([scope.map(|scope| scope.org_id)], |row| row.get::<_, String>(0))?;
            rows.map(|row| serde_json::from_str(&row?).or_code("invalid stored collector event"))
                .collect()
        })
        .await
}
