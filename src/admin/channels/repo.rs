use crate::crypto::Key;
use crate::error::{invalid, Context, Error, Result};
use crate::http::admin::contract::ChannelDelivery;
use crate::http::admin::{append_audit, Actor, ApiProblem, AuditAction, AuditResource, PageSize};
use crate::import::SecretInput;
use crate::notify::channel::{Credentials, Field, Kind};
use crate::notify::{known_delivery_outcome, test_event};
use crate::store::{OrgScope, Store};
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const TEST_INTERVAL: i64 = 60;
const TESTS_PER_ORG: i64 = 10;

const SELECT: &str = "SELECT n.id, n.name, n.kind, n.config, n.enabled, n.is_default,
    n.last_delivery_at, n.last_delivery_outcome,
    (SELECT count(*) FROM monitor_notification AS link
     WHERE link.org_id = n.org_id AND link.notification_id = n.id)
    FROM notification AS n WHERE n.org_id = ?1";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Changes {
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<Kind>,
    #[serde(rename = "default")]
    pub is_default: Option<bool>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub secrets: BTreeMap<Field, Option<SecretInput>>,
    pub monitor_ids: Option<Vec<i64>>,
}

#[derive(Serialize)]
pub(super) struct Channel {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(rename = "default")]
    pub is_default: bool,
    pub enabled: bool,
    pub last_delivery_at: Option<i64>,
    pub last_delivery_outcome: Option<String>,
    pub monitor_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_ids: Option<Vec<i64>>,
    pub secrets: BTreeMap<Field, SecretFlag>,
}

#[derive(Serialize)]
pub(super) struct SecretFlag {
    pub set: bool,
}

struct StoredChannel {
    id: i64,
    name: String,
    kind: String,
    config: Vec<u8>,
    enabled: bool,
    is_default: bool,
    last_delivery_at: Option<i64>,
    last_delivery_outcome: Option<String>,
    monitor_count: u64,
}

impl StoredChannel {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            kind: row.get(2)?,
            config: row.get(3)?,
            enabled: row.get(4)?,
            is_default: row.get(5)?,
            last_delivery_at: row.get(6)?,
            last_delivery_outcome: row.get(7)?,
            monitor_count: row.get::<_, i64>(8)? as u64,
        })
    }

    fn view(self, scope: OrgScope, key: &Key, monitor_ids: Option<Vec<i64>>) -> Result<Channel> {
        let kind = Kind::from_code(&self.kind)?;
        let credentials = Credentials::open(kind, scope, key, &self.config)?;
        Ok(Channel {
            id: self.id,
            name: self.name,
            kind,
            is_default: self.is_default,
            enabled: self.enabled,
            last_delivery_at: self.last_delivery_at,
            last_delivery_outcome: self.last_delivery_outcome.filter(|code| known_delivery_outcome(code)),
            monitor_count: self.monitor_count,
            monitor_ids,
            secrets: kind.fields().iter().map(|&field| {
                (field, SecretFlag { set: credentials.get(field).is_some() })
            }).collect(),
        })
    }
}

fn stored(conn: &Connection, scope: OrgScope, id: i64) -> Result<StoredChannel> {
    conn.query_row(&format!("{SELECT} AND n.id = ?2"), params![scope.org_id, id], StoredChannel::from_row)
        .optional()?
        .ok_or(Error::NotFound)
}

fn exists(conn: &Connection, scope: OrgScope, id: i64) -> Result<()> {
    conn.query_row("SELECT 1 FROM notification WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id], |_| Ok(()))
        .optional()?
        .ok_or(Error::NotFound)
}

pub(super) async fn require(store: &Store, scope: OrgScope, id: i64) -> Result<()> {
    store.read(move |conn| exists(conn, scope, id)).await
}

pub(super) async fn list(
    store: &Store, scope: OrgScope, key: Key, after: Option<i64>, size: PageSize,
) -> Result<Vec<Channel>> {
    store.read(move |conn| {
        let mut query = conn.prepare(&format!(
            "{SELECT} AND (?2 IS NULL OR n.id > ?2) ORDER BY n.id LIMIT ?3"
        ))?;
        let rows = query.query_map(params![scope.org_id, after, size.get() + 1], StoredChannel::from_row)?;
        rows.map(|row| row?.view(scope, &key, None)).collect()
    }).await
}

fn view(conn: &Connection, scope: OrgScope, key: &Key, id: i64) -> Result<Channel> {
    let channel = stored(conn, scope, id)?;
    let mut query = conn.prepare("SELECT monitor_id FROM monitor_notification
         WHERE org_id = ?1 AND notification_id = ?2 ORDER BY monitor_id")?;
    let ids = query.query_map(params![scope.org_id, id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    channel.view(scope, key, Some(ids))
}

pub(super) async fn get(store: &Store, scope: OrgScope, key: Key, id: i64) -> Result<Channel> {
    store.read(move |conn| view(conn, scope, &key, id)).await
}

pub(super) struct MonitorChoice {
    pub id: i64,
    pub name: String,
}

pub(super) async fn monitors(store: &Store, scope: OrgScope) -> Result<Vec<MonitorChoice>> {
    store.read(move |conn| {
        let mut statement = conn.prepare("SELECT id, name FROM monitor WHERE org_id = ?1 ORDER BY name")?;
        let rows = statement.query_map([scope.org_id], |row| Ok(MonitorChoice { id: row.get(0)?, name: row.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }).await
}

fn check_monitors(conn: &Connection, scope: OrgScope, ids: &[i64]) -> Result<()> {
    let mut exists = conn.prepare("SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2")?;
    for id in ids {
        if !exists.exists(params![scope.org_id, id])? {
            return Err(Error::NotFound);
        }
    }
    Ok(())
}

pub(super) async fn require_monitors(store: &Store, scope: OrgScope, changes: &Changes) -> Result<()> {
    if let Some(ids) = changes.monitor_ids.clone() {
        store.read(move |conn| check_monitors(conn, scope, &ids)).await?;
    }
    Ok(())
}

fn assign(tx: &Transaction<'_>, scope: OrgScope, id: i64, monitors: Vec<i64>) -> Result<()> {
    check_monitors(tx, scope, &monitors)?;
    tx.execute("DELETE FROM monitor_notification WHERE org_id = ?1 AND notification_id = ?2",
        params![scope.org_id, id])?;
    let mut insert = tx.prepare(
        "INSERT INTO monitor_notification (org_id, notification_id, monitor_id) VALUES (?1, ?2, ?3)"
    )?;
    for monitor in monitors.into_iter().collect::<BTreeSet<_>>() {
        insert.execute(params![scope.org_id, id, monitor])?;
    }
    Ok(())
}

pub(super) fn save(
    tx: &Transaction<'_>, actor: &Actor, key: &Key, id: Option<i64>, changes: Changes, now: i64,
) -> std::result::Result<Channel, ApiProblem> {
    let scope = actor.scope();
    let previous = id.map(|id| stored(tx, scope, id)).transpose()?;
    let old_kind = previous.as_ref().map(|old| Kind::from_code(&old.kind)).transpose()?;
    let kind = changes.kind.or(old_kind).ok_or_else(|| invalid("type"))?;
    let name = match changes.name {
        Some(name) => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 100 || name.contains(char::is_control) {
                return Err(invalid("name").into());
            }
            name.to_owned()
        }
        None => previous.as_ref().map(|old| old.name.clone()).ok_or_else(|| invalid("name"))?,
    };
    if tx.query_row("SELECT 1 FROM notification WHERE org_id = ?1 AND name = ?2 AND (?3 IS NULL OR id <> ?3)",
        params![scope.org_id, name, id], |_| Ok(())).optional().map_err(Error::from)?.is_some() {
        return Err(ApiProblem::conflict("channel_name_exists"));
    }
    let old_credentials = match previous.as_ref().filter(|_| old_kind == Some(kind)) {
        Some(old) => Credentials::open(kind, scope, key, &old.config)?,
        None => Credentials::default(),
    };
    let mut credentials = Credentials(old_credentials.0.clone());
    let mut entered = BTreeSet::new();
    for (field, edit) in changes.secrets {
        if !kind.fields().contains(&field) {
            return Err(invalid(field.code()).into());
        }
        match edit {
            Some(edit) => {
                let replacing = !edit.retains_existing();
                let value = edit.resolve(credentials.get(field), field.code())?;
                if replacing {
                    if !field.valid(&value) {
                        return Err(invalid(field.code()).into());
                    }
                    entered.insert(field);
                }
                credentials.0.insert(field, value);
            }
            None => {
                credentials.0.remove(&field);
            }
        }
    }
    // A value is entered for one server: another one needs it again.
    if !credentials.same_server(&old_credentials) {
        let carried = kind.fields().iter()
            .find(|field| **field != Field::Server && credentials.get(**field).is_some() && !entered.contains(*field));
        if let Some(field) = carried {
            return Err(invalid(field.code()).into());
        }
    }
    let changed = old_kind != Some(kind) || old_credentials != credentials;
    let missing = kind.fields().iter().find(|field| field.required() && credentials.get(**field).is_none());
    if let Some(field) = missing {
        if changes.enabled == Some(true) || (previous.is_none() && changes.enabled.is_none()) {
            return Err(invalid(field.code()).into());
        }
    }
    let enabled = missing.is_none() && changes.enabled.unwrap_or_else(|| previous.as_ref().is_none_or(|old| old.enabled));
    if kind == Kind::Sms && enabled && (changed || changes.enabled == Some(true)) {
        let contact = credentials.get(Field::SmsContact).and_then(|id| id.expose().parse::<i64>().ok());
        let confirmed = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM page_subscriber
             WHERE org_id = ?1 AND id = ?2 AND kind = 'sms' AND sms_purpose = 'team' AND sms_code IS NULL)",
            params![scope.org_id, contact], |row| row.get::<_, bool>(0),
        ).map_err(Error::from)?;
        if !confirmed {
            return Err(invalid("sms_contact").into());
        }
    }
    let is_default = changes.is_default.unwrap_or_else(|| previous.as_ref().is_some_and(|old| old.is_default));
    let config = match previous {
        Some(old) if !changed => old.config,
        _ => credentials.seal(kind, scope, key)?,
    };

    let (id, action) = if let Some(id) = id {
        tx.execute(
            "UPDATE notification SET name = ?3, kind = ?4, config = ?5, enabled = ?6, is_default = ?7,
                last_delivery_at = CASE WHEN ?8 THEN NULL ELSE last_delivery_at END,
                last_delivery_outcome = CASE WHEN ?8 THEN NULL ELSE last_delivery_outcome END
             WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, name, kind.code(), config, enabled, is_default, changed],
        ).map_err(Error::from)?;
        if changed || !enabled {
            tx.execute("DELETE FROM notification_outbox WHERE org_id = ?1 AND notification_id = ?2",
                params![scope.org_id, id]).map_err(Error::from)?;
        }
        (id, AuditAction::Updated)
    } else {
        tx.execute(
            "INSERT INTO notification (org_id, name, kind, config, enabled, is_default) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![scope.org_id, name, kind.code(), config, enabled, is_default],
        ).map_err(Error::from)?;
        (tx.last_insert_rowid(), AuditAction::Created)
    };
    if let Some(ids) = changes.monitor_ids {
        assign(tx, scope, id, ids)?;
    }
    append_audit(tx, actor, AuditResource::Channel, Some(id), action, now)?;
    Ok(view(tx, scope, key, id)?)
}

pub(super) fn delete(tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64) -> Result<()> {
    let changed = tx.execute("DELETE FROM notification WHERE org_id = ?1 AND id = ?2",
        params![actor.scope().org_id, id])?;
    if changed == 0 {
        return Err(Error::NotFound);
    }
    append_audit(tx, actor, AuditResource::Channel, Some(id), AuditAction::Deleted, now)
}

pub(super) fn queue_test(
    tx: &Transaction<'_>, actor: &Actor, id: i64, now: i64, delivery: &dyn ChannelDelivery,
) -> std::result::Result<i64, ApiProblem> {
    let scope = actor.scope();
    let (enabled, kind): (bool, String) = tx.query_row("SELECT enabled, kind FROM notification WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(Error::from)?.ok_or(Error::NotFound)?;
    if kind == Kind::Sms.code() {
        return Err(ApiProblem::conflict("sms_test_requires_confirmation"));
    }
    if !enabled {
        return Err(ApiProblem::conflict("channel_disabled"));
    }
    let (count, same_channel): (i64, bool) = tx.query_row(
        "SELECT count(*), coalesce(max(resource_id = ?3), 0)
         FROM audit_event WHERE org_id = ?1 AND occurred_at > ?2 AND resource = 'channel' AND action = 'tested'",
        params![scope.org_id, now.saturating_sub(TEST_INTERVAL), id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(Error::from)?;
    if same_channel || count >= TESTS_PER_ORG {
        return Err(ApiProblem::new(StatusCode::TOO_MANY_REQUESTS, "channel_test_rate_limited"));
    }
    let job = delivery.enqueue_test(tx, scope, id, now)?;
    append_audit(tx, actor, AuditResource::Channel, Some(id), AuditAction::Tested, now)?;
    Ok(job)
}

/// The production administration adapter for the existing notification outbox.
pub struct OutboxDelivery;

impl ChannelDelivery for OutboxDelivery {
    fn enqueue_test(&self, tx: &Transaction<'_>, scope: OrgScope, channel_id: i64, now: i64) -> Result<i64> {
        let payload = serde_json::to_string(&test_event(scope, now)).or_code("cannot encode notification test")?;
        let changed = tx.execute(
            "INSERT INTO notification_outbox (org_id, notification_id, monitor_id, payload, created_at, next_attempt_at)
             SELECT org_id, id, NULL, ?3, ?4, ?4 FROM notification
             WHERE org_id = ?1 AND id = ?2 AND enabled = 1",
            params![scope.org_id, channel_id, payload, now],
        )?;
        if changed == 0 {
            return Err(Error::NotFound);
        }
        Ok(tx.last_insert_rowid())
    }
}
