use super::{collectors, quotas, OrgScope, Store};
use crate::collector_contract::{eligibility, Capabilities, Transport, UnavailableReason};
use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::engine::group::validate_groups;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::monitor::wire::WireKind;
use crate::monitor::{validate, Kind, Monitor, Timing};
use rusqlite::{named_params, params, Connection, OptionalExtension, Params, Row};
use serde::{Serialize, Serializer};
use std::collections::{BTreeSet, HashMap};
use zeroize::Zeroizing;

const SELECT: &str = "SELECT m.id, m.name, m.description, m.active, m.location_id, m.kind, m.spec,
                             m.interval, m.retry_interval, m.max_retries, m.timeout, m.resend_interval,
                             m.parent, m.upside_down, m.expiry_notification,
                             (SELECT json_group_array(notification_id ORDER BY notification_id)
                              FROM monitor_notification
                              WHERE org_id = m.org_id AND monitor_id = m.id)
                      FROM monitor AS m WHERE m.org_id = ?1";

pub async fn create(scope: &OrgScope, store: &Store, key: &Key, monitor: Monitor) -> Result<Monitor> {
    let (scope, key) = (*scope, key.clone());
    store.write(move |tx| create_in(&scope, tx, &key, monitor)).await
}

pub(crate) fn create_in(
    scope: &OrgScope,
    tx: &rusqlite::Transaction<'_>,
    key: &Key,
    monitor: Monitor,
) -> Result<Monitor> {
    save(scope, tx, key, monitor, false)
}

pub(crate) fn local_id(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT id FROM location WHERE org_id IS NULL AND kind = 'local'",
        [],
        |row| row.get(0),
    )?)
}

pub async fn update(scope: &OrgScope, store: &Store, key: &Key, monitor: Monitor) -> Result<Monitor> {
    let (scope, key) = (*scope, key.clone());
    store.write(move |tx| save(&scope, tx, &key, monitor, true)).await
}

pub async fn get(scope: &OrgScope, store: &Store, key: &Key, id: i64) -> Result<Monitor> {
    let (scope, key) = (*scope, key.clone());
    store.read(move |conn| get_in(&scope, conn, &key, id)).await
}

pub async fn list(scope: &OrgScope, store: &Store, key: &Key) -> Result<Vec<Monitor>> {
    let (scope, key) = (*scope, key.clone());
    store.read(move |conn| list_in(&scope, conn, &key)).await
}

pub async fn set_active(scope: &OrgScope, store: &Store, id: i64, active: bool) -> Result<()> {
    let scope = *scope;
    store
        .write(move |tx| {
            let changed = tx.execute(
                "UPDATE monitor SET active = ?3 WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, id, active],
            )?;
            if changed == 0 {
                Err(Error::NotFound)
            } else {
                Ok(())
            }
        })
        .await
}

pub async fn delete(scope: &OrgScope, store: &Store, id: i64) -> Result<()> {
    let scope = *scope;
    store
        .write(move |tx| {
            require_monitor(&scope, tx, id)?;
            tx.execute(
                "UPDATE monitor SET parent = NULL WHERE org_id = ?1 AND parent = ?2",
                params![scope.org_id, id],
            )?;
            tx.execute(
                "DELETE FROM monitor WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, id],
            )?;
            Ok(())
        })
        .await
}

pub(super) fn find_id(scope: &OrgScope, conn: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM monitor WHERE org_id = ?1 AND name = ?2",
            params![scope.org_id, name],
            |row| row.get::<_, i64>(0),
        )
        .optional()?)
}

pub(super) fn get_in(scope: &OrgScope, conn: &Connection, key: &Key, id: i64) -> Result<Monitor> {
    let row = conn
        .query_row(&format!("{SELECT} AND m.id = ?2"), params![scope.org_id, id], |row| {
            decode_row(scope, row)
        })
        .optional()?
        .ok_or(Error::NotFound)?;
    row.open(scope, key)
}

pub(super) fn list_in(scope: &OrgScope, conn: &Connection, key: &Key) -> Result<Vec<Monitor>> {
    let mut statement = conn.prepare(&format!("{SELECT} ORDER BY m.name"))?;
    let rows = statement.query_map([scope.org_id], |row| decode_row(scope, row))?;
    rows.map(|row| row?.open(scope, key)).collect()
}

pub(crate) fn list_active_local_in(scope: &OrgScope, conn: &Connection, key: &Key) -> Result<Vec<Monitor>> {
    let mut statement = conn.prepare(&format!(
        "{SELECT} AND m.active = 1 AND m.kind <> 'domain'
         AND m.location_id IN (SELECT id FROM location WHERE org_id IS NULL AND kind = 'local')
         ORDER BY m.id"
    ))?;
    let rows = statement.query_map([scope.org_id], |row| decode_row(scope, row))?;
    open_local_assignments(scope, key, rows)
}

pub(crate) async fn active_local_for_reconciliation(
    scope: OrgScope,
    store: &Store,
    key: &Key,
    ids: &BTreeSet<i64>,
) -> Result<Vec<Monitor>> {
    let ids = serde_json::to_string(ids).or_code("cannot encode monitor identifiers")?;
    let key = key.clone();
    store
        .read(move |conn| {
            let mut query = conn.prepare(&format!(
                "{SELECT} AND m.active = 1 AND m.kind <> 'domain'
                 AND m.id IN (SELECT value FROM json_each(?2))
                 AND m.location_id IN (SELECT id FROM location WHERE org_id IS NULL AND kind = 'local')
                 AND EXISTS (SELECT 1 FROM organization WHERE id = m.org_id AND suspended_at IS NULL)
                 ORDER BY m.id"
            ))?;
            let rows = query.query_map(params![scope.org_id, ids], |row| decode_row(&scope, row))?;
            open_local_assignments(&scope, &key, rows)
        })
        .await
}

fn exists(conn: &Connection, sql: &str, params: impl Params) -> Result<bool> {
    Ok(conn.query_row(sql, params, |row| row.get(0))?)
}

fn require_monitor(scope: &OrgScope, conn: &Connection, id: i64) -> Result<()> {
    if exists(
        conn,
        "SELECT EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2)",
        params![scope.org_id, id],
    )? {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

fn parent_is_group(scope: &OrgScope, conn: &Connection, id: i64, parent: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2 AND kind = 'group' AND id <> ?3)",
        params![scope.org_id, parent, id],
    )
}

fn validate_group_parent(scope: &OrgScope, conn: &Connection, id: i64, parent: i64) -> Result<()> {
    let mut statement = conn.prepare("SELECT id, parent FROM monitor WHERE org_id = ?1 AND kind = 'group'")?;
    let mut groups = statement
        .query_map([scope.org_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    groups.insert(id, Some(parent));
    validate_groups(&groups)
}

pub(super) fn set_parent(scope: &OrgScope, tx: &rusqlite::Transaction<'_>, id: i64, parent: Option<i64>) -> Result<()> {
    require_monitor(scope, tx, id)?;
    if let Some(parent) = parent {
        if !parent_is_group(scope, tx, id, parent)?
            || exists(
                tx,
                "SELECT EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2 AND kind = 'domain')",
                params![scope.org_id, id],
            )?
        {
            return Err(invalid("parent"));
        }
        if exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2 AND kind = 'group')",
            params![scope.org_id, id],
        )? {
            validate_group_parent(scope, tx, id, parent)?;
        }
    }
    tx.execute(
        "UPDATE monitor SET parent = ?3 WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id, parent],
    )?;
    Ok(())
}

pub(super) fn save(
    scope: &OrgScope,
    tx: &rusqlite::Transaction<'_>,
    key: &Key,
    mut monitor: Monitor,
    update_existing: bool,
) -> Result<Monitor> {
    if scope.org_id != monitor.org_id {
        return Err(Error::NotFound);
    }
    if let Kind::Domain(spec) = &mut monitor.kind {
        spec.normalize()?;
        monitor.timing = Timing::DOMAIN;
    }
    if update_existing {
        let was_domain = tx
            .query_row(
                "SELECT kind = 'domain' FROM monitor WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, monitor.id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        if was_domain != matches!(monitor.kind, Kind::Domain(_)) {
            return Err(invalid("kind"));
        }
        if let Kind::Domain(spec) = &monitor.kind {
            let Kind::Domain(previous) = get_in(scope, tx, key, monitor.id)?.kind else {
                return Err(invalid("kind"));
            };
            if previous.host != spec.host || previous.manual_expiry != spec.manual_expiry {
                super::domain::configuration_changed(scope, tx, monitor.id, previous.host != spec.host)?;
            }
        }
    } else {
        monitor.id = 0;
    }
    validate(&monitor).map_err(Error::Validation)?;
    validate_references(scope, tx, &monitor)?;
    quotas::check_monitor(tx, *scope, &monitor, !update_existing)?;

    if find_id(scope, tx, &monitor.name)?.is_some_and(|id| id != monitor.id) {
        return Err(invalid("name"));
    }
    if update_existing
        && !matches!(monitor.kind, Kind::Group)
        && exists(
            tx,
            "SELECT EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1 AND parent = ?2)",
            params![scope.org_id, monitor.id],
        )?
    {
        return Err(invalid("kind"));
    }

    let ciphertext = seal_kind(scope, key, monitor.kind.clone())?;
    let bindings = named_params! {
        ":org": scope.org_id, ":id": monitor.id, ":name": monitor.name,
        ":description": monitor.description, ":active": monitor.active, ":location": monitor.location_id,
        ":kind": monitor.kind.name(), ":spec": ciphertext, ":interval": monitor.timing.interval,
        ":retry": monitor.timing.retry_interval, ":retries": monitor.timing.max_retries,
        ":timeout": monitor.timing.timeout, ":resend": monitor.timing.resend_interval, ":parent": monitor.parent,
        ":inverted": monitor.upside_down, ":expiry": monitor.expiry_notification,
    };
    if update_existing {
        tx.execute(
            "UPDATE monitor SET name = :name, description = :description, active = :active, location_id = :location,
                                kind = :kind, spec = :spec, interval = :interval, retry_interval = :retry,
                                max_retries = :retries, timeout = :timeout, resend_interval = :resend,
                                parent = :parent, upside_down = :inverted, expiry_notification = :expiry
             WHERE org_id = :org AND id = :id",
            bindings,
        )?;
        tx.execute(
            "DELETE FROM monitor_notification WHERE org_id = ?1 AND monitor_id = ?2",
            params![scope.org_id, monitor.id],
        )?;
        if !matches!(monitor.kind, Kind::Push) {
            tx.execute(
                "DELETE FROM api_token WHERE org_id = ?1 AND monitor_id = ?2 AND scope = 'push'",
                params![scope.org_id, monitor.id],
            )?;
        }
    } else {
        tx.execute(
            "INSERT INTO monitor (id, org_id, name, description, active, location_id, kind, spec, interval,
                                 retry_interval, max_retries, timeout, resend_interval, parent, upside_down, expiry_notification)
             VALUES (nullif(:id, 0), :org, :name, :description, :active, :location, :kind, :spec, :interval,
                     :retry, :retries, :timeout, :resend, :parent, :inverted, :expiry)",
            bindings,
        )?;
        monitor.id = tx.last_insert_rowid();
        let mut defaults = tx.prepare("SELECT id FROM notification WHERE org_id = ?1 AND is_default = 1")?;
        let ids = defaults.query_map([scope.org_id], |row| row.get::<_, i64>(0))?;
        for id in ids {
            monitor.notifications.push(id?);
        }
    }
    monitor.notifications.sort_unstable();
    monitor.notifications.dedup();
    for notification in &monitor.notifications {
        tx.execute(
            "INSERT INTO monitor_notification (org_id, monitor_id, notification_id) VALUES (?1, ?2, ?3)",
            params![scope.org_id, monitor.id, notification],
        )?;
    }
    Ok(monitor)
}

fn validate_references(scope: &OrgScope, conn: &Connection, monitor: &Monitor) -> Result<()> {
    let mut errors = Vec::new();
    if let Some(parent) = monitor.parent {
        if !parent_is_group(scope, conn, monitor.id, parent)? {
            errors.push(FieldError::invalid("parent"));
        } else if matches!(monitor.kind, Kind::Group) {
            validate_group_parent(scope, conn, monitor.id, parent)?;
        }
    }
    for notification in &monitor.notifications {
        if !exists(
            conn,
            "SELECT EXISTS(SELECT 1 FROM notification WHERE org_id = ?1 AND id = ?2)",
            params![scope.org_id, notification],
        )? {
            errors.push(FieldError::invalid("notifications"));
            break;
        }
    }
    if !exists(
        conn,
        "SELECT EXISTS(SELECT 1 FROM location WHERE org_id IS NULL AND kind = 'local' AND id = ?1)",
        [monitor.location_id],
    )? {
        let location = collectors::location_in(conn, *scope, monitor.location_id)?;
        if matches!(
            eligibility(
                &location.kind,
                &Capabilities::compiled(),
                monitor.kind.name(),
                monitor.kind.transport()
            ),
            Err(UnavailableReason::LocalOnly | UnavailableReason::LocationPolicy)
        ) {
            errors.push(FieldError::invalid("location_id"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::Validation(errors))
    }
}

struct SealedMonitor {
    monitor: Monitor,
    kind: String,
    spec: Vec<u8>,
    notifications: String,
}

fn decode_row(scope: &OrgScope, row: &Row<'_>) -> rusqlite::Result<SealedMonitor> {
    Ok(SealedMonitor {
        monitor: Monitor {
            id: row.get(0)?,
            org_id: scope.org_id,
            name: row.get(1)?,
            description: row.get(2)?,
            active: row.get(3)?,
            location_id: row.get(4)?,
            kind: Kind::Group,
            timing: Timing {
                interval: row.get(7)?,
                retry_interval: row.get(8)?,
                max_retries: row.get(9)?,
                timeout: row.get(10)?,
                resend_interval: row.get(11)?,
            },
            parent: row.get(12)?,
            upside_down: row.get(13)?,
            expiry_notification: row.get(14)?,
            notifications: Vec::new(),
        },
        kind: row.get(5)?,
        spec: row.get(6)?,
        notifications: row.get(15)?,
    })
}

impl SealedMonitor {
    fn open(mut self, scope: &OrgScope, key: &Key) -> Result<Monitor> {
        let transport = transport_from_sealed(&self.spec);
        let (ciphertext, aad) = if transport == Transport::Proxy {
            (&self.spec[PROXY_PREFIX.len()..], scope.aad(b'p'))
        } else {
            (self.spec.as_slice(), scope.aad(b'm'))
        };
        let secret = open_with_aad(key, ciphertext, &aad)?;
        let kind: WireKind<Secret> =
            serde_json::from_str(secret.expose()).or_code("invalid stored monitor configuration")?;
        self.monitor.kind = kind.into();
        if self.kind != self.monitor.kind.name() || transport != self.monitor.kind.transport() {
            return Err(Error::Code("invalid stored monitor kind"));
        }
        self.monitor.notifications =
            serde_json::from_str(&self.notifications).or_code("invalid stored notification references")?;
        Ok(self.monitor)
    }
}

// Plaintext serialization is only available as input to encryption here.
struct Plain(Secret);

impl Serialize for Plain {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.expose())
    }
}

fn seal_kind(scope: &OrgScope, key: &Key, kind: Kind) -> Result<Vec<u8>> {
    let transport = kind.transport();
    let kind = WireKind::from(kind).map_secrets(
        |http| http.map_secrets(|_, value| Ok(Plain(value))),
        |_, value| Ok(Plain(value)),
    )?;
    let encoded = Zeroizing::new(serde_json::to_string(&kind).or_code("cannot encode monitor configuration")?);
    if transport == Transport::Proxy {
        let sealed = seal_with_aad(key, &encoded, &scope.aad(b'p'))?;
        let mut envelope = Vec::with_capacity(PROXY_PREFIX.len() + sealed.len());
        envelope.extend_from_slice(PROXY_PREFIX);
        envelope.extend_from_slice(&sealed);
        Ok(envelope)
    } else {
        seal_with_aad(key, &encoded, &scope.aad(b'm'))
    }
}

// A versioned envelope identifies the transport before opening assigned secrets.
// A different AEAD domain binds the header to the encrypted proxy configuration.
const PROXY_PREFIX: &[u8] = b"\0status-page-proxy-v1\0";

pub(super) fn transport_from_sealed(spec: &[u8]) -> Transport {
    if spec.starts_with(PROXY_PREFIX) {
        Transport::Proxy
    } else {
        Transport::Direct
    }
}

pub(crate) const LOCAL_UNAVAILABLE: &str = "probe unavailable at built-in location";

fn open_local_assignments(
    scope: &OrgScope,
    key: &Key,
    rows: impl Iterator<Item = rusqlite::Result<SealedMonitor>>,
) -> Result<Vec<Monitor>> {
    let caps = Capabilities::compiled();
    let mut monitors = Vec::new();
    for row in rows {
        let row = row?;
        if eligibility(
            &crate::collector_contract::LocationKind::Local,
            &caps,
            &row.kind,
            transport_from_sealed(&row.spec),
        )
        .is_ok()
        {
            monitors.push(row.open(scope, key)?);
        }
    }
    Ok(monitors)
}

pub(crate) fn local_probe_eligibility(conn: &Connection, scope: OrgScope, id: i64) -> Result<()> {
    let (kind, spec): (String, Vec<u8>) = conn
        .query_row(
            "SELECT m.kind, m.spec FROM monitor m JOIN location l ON l.id = m.location_id AND l.kind = 'local'
         WHERE m.org_id = ?1 AND m.id = ?2",
            (scope.org_id, id),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    eligibility(
        &crate::collector_contract::LocationKind::Local,
        &Capabilities::compiled(),
        &kind,
        transport_from_sealed(&spec),
    )
    .map_err(|_| Error::Code(LOCAL_UNAVAILABLE))
}
