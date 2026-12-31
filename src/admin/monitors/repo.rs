//! Scoped projections and commands that share the Phase 1 store transaction.

use super::{engine, monitors, ObservedCertificate, OrgScope, Store};
use crate::clock::DAY;
use crate::crypto::Key;
use crate::engine::stats::{Bucket, Stats};
use crate::engine::Status;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::http::admin::access::require_current;
use crate::http::admin::collectors::repo::{placement, placements, Placement};
use crate::http::admin::identity::session_in;
use crate::http::admin::monitors::cause::Cause;
use crate::http::admin::monitors::model::{
    clone_configuration, configuration, normalize_tags, target, CloneInput, Filters, Health, MonitorInput, Period,
    Point,
};
use crate::http::admin::{
    append_audit, Actor, ApiProblem, AuditAction, AuditResource, MutationResponse, PageSize, Permission,
};
use crate::monitor::{Kind, Monitor};
use crate::store::domain::{self, Observation};
use crate::store::quotas::Quota;
use axum::http::StatusCode;
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, Transaction};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const BATCH_LIMIT: usize = 100;
pub(crate) const RECENT_BEATS: u32 = 40;

pub(crate) async fn exists(store: &Store, scope: OrgScope, id: i64) -> Result<()> {
    store.read(move |conn| require_monitor(conn, scope, id)).await
}

fn require_monitor(conn: &Connection, scope: OrgScope, id: i64) -> Result<()> {
    require_row(conn, "SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2", scope, id)
}

fn require_row(conn: &Connection, sql: &str, scope: OrgScope, id: i64) -> Result<()> {
    if conn
        .query_row(sql, [scope.org_id, id], |_| Ok(()))
        .optional()?
        .is_some()
    {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

pub(crate) enum Command {
    Save { id: Option<i64>, input: Box<MonitorInput> },
    Clone { id: i64, input: CloneInput },
    SetActive { ids: Vec<i64>, active: bool },
    Delete { id: i64 },
}

#[derive(Default)]
pub(crate) struct References {
    monitors: BTreeSet<i64>,
    channels: Vec<i64>,
    location: Option<i64>,
}

impl Command {
    pub(crate) fn references(&self) -> References {
        let mut refs = References::default();
        match self {
            Self::Save { id, input } => {
                refs.monitors.extend(*id);
                refs.monitors.extend(input.parent);
                refs.monitors.extend(input.children.iter().flatten());
                refs.channels = input.notifications.clone().unwrap_or_default();
                refs.location = input.location_id;
            }
            Self::Clone { id, .. } | Self::Delete { id } => {
                refs.monitors.insert(*id);
            }
            Self::SetActive { ids, .. } => refs.monitors.extend(ids),
        }
        refs
    }
}

impl References {
    pub(crate) async fn check(&self, store: &Store, scope: OrgScope) -> Result<()> {
        let refs = Self {
            monitors: self.monitors.clone(),
            channels: self.channels.clone(),
            location: self.location,
        };
        store.read(move |conn| refs.check_in(conn, scope)).await
    }

    fn check_in(&self, conn: &Connection, scope: OrgScope) -> Result<()> {
        for &id in &self.monitors {
            require_monitor(conn, scope, id)?;
        }
        for &id in &self.channels {
            require_row(
                conn,
                "SELECT 1 FROM notification WHERE org_id = ?1 AND id = ?2",
                scope,
                id,
            )?;
        }
        if let Some(id) = self.location {
            require_row(
                conn,
                "SELECT 1 FROM location WHERE (org_id = ?1 OR org_id IS NULL) AND id = ?2",
                scope,
                id,
            )?;
        }
        Ok(())
    }
}

pub(crate) struct Applied {
    pub id: Option<i64>,
    pub affected: Vec<i64>,
    pub completed: usize,
    pub reply: MutationResponse,
}

pub(crate) fn apply(
    tx: &mut Transaction<'_>,
    actor: &Actor,
    key: &Key,
    command: Command,
    now: i64,
) -> std::result::Result<Applied, ApiProblem> {
    let scope = actor.scope();
    command.references().check_in(tx, scope)?;
    let mut affected = BTreeSet::new();
    let (id, completed, reply) = match command {
        Command::Save { id, input } => {
            let previous = id.map(|id| monitors::get_in(&scope, tx, key, id)).transpose()?;
            let children = input.children.clone();
            let tags = input.tags.clone().map(normalize_tags).transpose()?;
            let local = monitors::local_id(tx)?;
            let monitor = input.into_monitor(scope, previous.as_ref(), local)?;
            let was_remote = previous.as_ref().is_some_and(|row| row.location_id != local);
            check_placement(tx, actor, &monitor, was_remote, now)?;
            affected.extend(monitor.parent);
            affected.extend(previous.as_ref().and_then(|row| row.parent));
            if let Some(children) = &children {
                if !matches!(monitor.kind, Kind::Group) && !children.is_empty() {
                    return Err(invalid("children").into());
                }
                if let Some(id) = id {
                    let chosen: BTreeSet<_> = children.iter().copied().collect();
                    for child in child_ids(tx, scope, id)?
                        .into_iter()
                        .filter(|child| !chosen.contains(child))
                    {
                        monitors::set_parent(&scope, tx, child, None)?;
                        affected.insert(child);
                    }
                }
            }

            let saved = monitors::save(&scope, tx, key, monitor, id.is_some())?;
            if let Some(children) = children {
                for child in children.into_iter().collect::<BTreeSet<_>>() {
                    let old_parent = parent(tx, scope, child)?;
                    if old_parent != Some(saved.id) {
                        monitors::set_parent(&scope, tx, child, Some(saved.id))?;
                        affected.insert(child);
                        affected.extend(old_parent);
                    }
                }
            }
            if let Some(tags) = tags {
                save_tags(tx, scope, saved.id, &tags)?;
            }
            let (action, status) = if id.is_some() {
                (AuditAction::Updated, StatusCode::OK)
            } else {
                (AuditAction::Created, StatusCode::CREATED)
            };
            saved_reply(tx, actor, saved, action, status, now)?
        }
        Command::Clone { id, input } => {
            let source = monitors::get_in(&scope, tx, key, id)?;
            let mut clone = clone_configuration(source);
            clone.name = input.name;
            check_placement(tx, actor, &clone, false, now)?;
            affected.extend(clone.parent);
            let saved = monitors::save(&scope, tx, key, clone, false)?;
            save_tags(tx, scope, saved.id, &tags(tx, scope, id)?)?;
            saved_reply(tx, actor, saved, AuditAction::Created, StatusCode::CREATED, now)?
        }
        Command::SetActive { ids, active } => {
            let action = if active {
                AuditAction::Resumed
            } else {
                AuditAction::Paused
            };
            for &id in &ids {
                let kind = kind_at(tx, scope, id)?;
                affected.insert(id);
                affected.extend(parent(tx, scope, id)?);
                tx.execute(
                    "UPDATE monitor SET active = ?3 WHERE org_id = ?1 AND id = ?2",
                    params![scope.org_id, id, active],
                )
                .map_err(Error::from)?;
                append_audit(tx, actor, resource(&kind), Some(id), action, now)?;
            }
            let reply = MutationResponse::json(
                StatusCode::OK,
                json!({"ids": ids, "active": active, "completed": ids.len(), "total": ids.len()}),
            );
            (None, ids.len(), reply)
        }
        Command::Delete { id } => {
            let kind = kind_at(tx, scope, id)?;
            affected.extend(parent(tx, scope, id)?);
            for child in child_ids(tx, scope, id)? {
                monitors::set_parent(&scope, tx, child, None)?;
                affected.insert(child);
            }
            tx.execute("DELETE FROM monitor WHERE org_id = ?1 AND id = ?2", [scope.org_id, id])
                .map_err(Error::from)?;
            append_audit(tx, actor, resource(&kind), Some(id), AuditAction::Deleted, now)?;
            (Some(id), 1, MutationResponse::no_content())
        }
    };
    affected.extend(id);
    Ok(Applied {
        id,
        affected: affected.into_iter().collect(),
        completed,
        reply,
    })
}

fn check_placement(
    conn: &Connection,
    actor: &Actor,
    monitor: &Monitor,
    was_remote: bool,
    now: i64,
) -> std::result::Result<(), ApiProblem> {
    let choice = placement(conn, actor.scope(), monitor.location_id)?;
    if was_remote || !choice.is_local() {
        require_current(conn, actor, Permission::ManageMonitors, now)?;
        if let Some(digest) = actor.session_digest() {
            session_in(conn, digest, now)?
                .filter(|identity| Some(identity.account_id) == actor.session().map(|session| session.account_id))
                .ok_or_else(ApiProblem::unauthorized)?;
        }
    }
    if let Some(code) = choice.check(monitor.kind.name(), monitor.kind.transport())? {
        return Err(Error::Validation(vec![FieldError {
            field: "location_id",
            code,
        }])
        .into());
    }
    Ok(())
}

fn resource(kind: &str) -> AuditResource {
    if kind == "group" {
        AuditResource::Group
    } else {
        AuditResource::Monitor
    }
}

fn saved_reply(
    conn: &Transaction<'_>,
    actor: &Actor,
    saved: Monitor,
    action: AuditAction,
    status: StatusCode,
    now: i64,
) -> Result<(Option<i64>, usize, MutationResponse)> {
    let id = saved.id;
    let scope = actor.scope();
    append_audit(conn, actor, resource(saved.kind.name()), Some(id), action, now)?;
    let reason = placement(conn, scope, saved.location_id)?.check(saved.kind.name(), saved.kind.transport())?;
    let mut body = configuration(saved, tags(conn, scope, id)?, child_ids(conn, scope, id)?);
    body["unavailable_reason"] = json!(reason);
    Ok((Some(id), 1, MutationResponse::json(status, body)))
}

fn kind_at(conn: &Connection, scope: OrgScope, id: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT kind FROM monitor WHERE org_id = ?1 AND id = ?2",
        [scope.org_id, id],
        |row| row.get(0),
    )?)
}

fn parent(conn: &Connection, scope: OrgScope, id: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT parent FROM monitor WHERE org_id = ?1 AND id = ?2",
        [scope.org_id, id],
        |row| row.get(0),
    )?)
}

fn child_ids(conn: &Connection, scope: OrgScope, id: i64) -> Result<Vec<i64>> {
    let mut statement = conn.prepare("SELECT id FROM monitor WHERE org_id = ?1 AND parent = ?2 ORDER BY id")?;
    let children = statement
        .query_map([scope.org_id, id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(children)
}

fn tags(conn: &Connection, scope: OrgScope, id: i64) -> Result<Vec<String>> {
    let mut statement =
        conn.prepare("SELECT tag FROM monitor_tag WHERE org_id = ?1 AND monitor_id = ?2 ORDER BY tag")?;
    let tags = statement
        .query_map([scope.org_id, id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(tags)
}

fn save_tags(tx: &Transaction<'_>, scope: OrgScope, id: i64, tags: &[String]) -> Result<()> {
    tx.execute(
        "DELETE FROM monitor_tag WHERE org_id = ?1 AND monitor_id = ?2",
        [scope.org_id, id],
    )?;
    let mut insert = tx.prepare("INSERT INTO monitor_tag (org_id, monitor_id, tag) VALUES (?1, ?2, ?3)")?;
    for tag in tags {
        insert.execute(params![scope.org_id, id, tag])?;
    }
    Ok(())
}

pub(crate) fn test_is_local(conn: &Connection, scope: OrgScope, id: i64) -> Result<bool> {
    conn.query_row(
        "SELECT l.kind = 'local' FROM monitor m JOIN location l ON l.id = m.location_id
         WHERE m.org_id = ?1 AND m.id = ?2 AND (l.org_id IS NULL OR l.org_id = m.org_id)",
        (scope.org_id, id),
        |row| row.get(0),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

pub(crate) fn test_candidate(tx: &Transaction<'_>, scope: OrgScope, key: &Key, id: i64) -> Result<Monitor> {
    monitors::local_probe_eligibility(tx, scope, id)?;
    monitors::get_in(&scope, tx, key, id)
}

pub(crate) fn test_allowed(tx: &Transaction<'_>, scope: OrgScope, id: i64, now: i64) -> Result<bool> {
    let mut query = tx.prepare(
        "SELECT resource_id, occurred_at FROM audit_event
         WHERE org_id = ?1 AND occurred_at > ?2 AND resource = 'monitor' AND action = 'tested'
         ORDER BY occurred_at DESC, id DESC LIMIT 10",
    )?;
    let recent = query
        .query_map([scope.org_id, now.saturating_sub(60)], |row| {
            Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(recent.len() < 10
        && !recent
            .iter()
            .any(|&(monitor, at)| monitor == Some(id) && at > now.saturating_sub(30)))
}

pub(crate) struct Choice {
    pub id: i64,
    pub label: String,
    pub parent: Option<i64>,
    pub group: bool,
}

pub(crate) struct FormOptions {
    pub local: i64,
    pub placements: Vec<Placement>,
    pub monitors: Vec<Choice>,
    pub channels: Vec<Choice>,
    pub min_interval: Option<u32>,
}

pub(crate) async fn form_options(store: &Store, scope: OrgScope) -> Result<FormOptions> {
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            let mut monitors = db.prepare(
                "SELECT id, name, parent, kind = 'group' FROM monitor
                 WHERE org_id = ?1 AND kind <> 'domain' ORDER BY name, id",
            )?;
            let mut channels =
                db.prepare("SELECT id, name, NULL, 0 FROM notification WHERE org_id = ?1 ORDER BY name, id")?;
            let read = |row: &Row<'_>| {
                Ok(Choice {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    parent: row.get(2)?,
                    group: row.get(3)?,
                })
            };
            let options = FormOptions {
                local: monitors::local_id(&db)?,
                placements: placements(&db, scope)?,
                monitors: monitors
                    .query_map([scope.org_id], read)?
                    .collect::<rusqlite::Result<_>>()?,
                channels: channels
                    .query_map([scope.org_id], read)?
                    .collect::<rusqlite::Result<_>>()?,
                min_interval: Quota::load(&db, scope)?.min_interval_s,
            };
            Ok(options)
        })
        .await
}

#[derive(Serialize)]
pub(crate) struct Card {
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// The remote collector's name, or the region of a shared one. Absent for the built-in one.
    #[serde(rename = "collector")]
    pub remote_collector: Option<String>,
    pub status: Health,
    pub parent: Option<i64>,
    pub tags: Vec<String>,
    pub uptime_24h: Option<f64>,
    pub recent: Vec<Health>,
    /// When the state last changed.
    pub changed_at: Option<i64>,
}

pub(crate) struct Listing {
    pub items: Vec<Card>,
    pub total: usize,
    pub matching: usize,
    pub counts: Vec<(Health, u64)>,
    pub tags: Vec<String>,
    pub next: Option<i64>,
}

const OVERVIEW: &str = "WITH overview AS (
    SELECT m.id, m.name, m.kind, m.parent, m.location_id, CASE WHEN NOT m.active THEN 'paused' ELSE
        coalesce((SELECT CASE h.status WHEN 0 THEN 'down' WHEN 1 THEN 'up' WHEN 2 THEN 'pending'
                  WHEN 3 THEN 'maintenance' END
                  FROM heartbeat h WHERE h.org_id = m.org_id AND h.monitor_id = m.id
                  ORDER BY h.rowid DESC LIMIT 1), 'unknown') END AS status
    FROM monitor m WHERE m.org_id = :org
)";
const MATCHING: &str = "WHERE (:search = '' OR instr(lower(o.name), lower(:search)) > 0)
     AND (:status = '' OR o.status = :status) AND (:kind = '' OR o.kind = :kind)
     AND (:tag = '' OR EXISTS(SELECT 1 FROM monitor_tag t
         WHERE t.org_id = :org AND t.monitor_id = o.id AND t.tag = :tag))";

pub(crate) async fn listing(
    store: &Store,
    scope: OrgScope,
    filters: Filters,
    after: Option<i64>,
    size: PageSize,
    now: i64,
) -> Result<Listing> {
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            let mut statement = db.prepare(&format!(
                "{OVERVIEW} SELECT o.id, o.name, o.kind, o.parent, o.status,
                    CASE WHEN l.kind = 'agent' AND l.org_id IS NULL THEN l.region WHEN l.kind = 'agent' THEN l.name END
                 FROM overview o JOIN location l ON l.id = o.location_id {MATCHING} AND o.id > :after ORDER BY o.id LIMIT :limit"
            ))?;
            let rows = statement
                .query_map(
                    named_params! {
                        ":org": scope.org_id, ":search": filters.search, ":status": filters.status,
                        ":kind": filters.kind, ":tag": filters.tag, ":after": after.unwrap_or(0), ":limit": size.get() + 1,
                    },
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get::<_, String>(4)?, row.get(5)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_more = rows.len() > size.get() as usize;
            let mut items = Vec::with_capacity(rows.len().min(size.get() as usize));
            for (id, name, kind, parent, status, remote_collector) in rows.into_iter().take(size.get() as usize) {
                let status = Health::parse(&status).ok_or(Error::Code("invalid monitor state"))?;
                let recent = beats(&db, scope, id, None, 12, false)?.into_iter().rev().map(|beat| beat.status).collect();
                let changed_at = beats(&db, scope, id, None, 1, true)?.first().map(|beat| beat.time);
                items.push(Card {
                    id, name, kind, status, parent, remote_collector, tags: tags(&db, scope, id)?, recent,
                    uptime_24h: summary(&db, scope, id, Period::Day, now, None)?.uptime, changed_at,
                });
            }

            let matching = db.query_row(
                &format!("{OVERVIEW} SELECT count(*) FROM overview o {MATCHING}"),
                named_params! {
                    ":org": scope.org_id, ":search": filters.search, ":status": filters.status,
                    ":kind": filters.kind, ":tag": filters.tag,
                },
                |row| Ok(row.get::<_, i64>(0)? as usize),
            )?;
            let raw_counts = db.prepare(&format!("{OVERVIEW} SELECT status, count(*) FROM overview GROUP BY status"))?
                .query_map(named_params! { ":org": scope.org_id }, |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64)))?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
            let total = raw_counts.values().sum::<u64>() as usize;
            let counts = Health::ALL.into_iter()
                .map(|status| (status, raw_counts.get(status.code()).copied().unwrap_or(0))).collect();
            let tags = db.prepare("SELECT DISTINCT tag FROM monitor_tag WHERE org_id = ?1 ORDER BY tag")?
                .query_map([scope.org_id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
            let next = if has_more { items.last().map(|item| item.id) } else { None };
            Ok(Listing { items, total, matching, counts, tags, next })
        })
        .await
}

/// The watched address of each monitor. Decrypts the configurations, so only the API asks for it.
pub(crate) async fn targets(store: &Store, scope: OrgScope, key: &Key, ids: Vec<i64>) -> Result<BTreeMap<i64, String>> {
    let key = key.clone();
    store
        .read(move |conn| {
            ids.into_iter()
                .map(|id| Ok((id, target(monitors::get_in(&scope, conn, &key, id)?.kind)?)))
                .collect()
        })
        .await
}

#[derive(Serialize)]
pub(crate) struct BeatView {
    #[serde(skip)]
    pub order: i64,
    pub time: i64,
    pub status: Health,
    pub ping_ms: Option<u32>,
    pub important: bool,
    /// Set for a failed check.
    pub cause: Option<Cause>,
}

fn beats(
    conn: &Connection,
    scope: OrgScope,
    id: i64,
    before: Option<i64>,
    size: u32,
    important: bool,
) -> Result<Vec<BeatView>> {
    let push = kind_at(conn, scope, id)? == "push";
    let mut query = conn.prepare(
        "SELECT rowid, time, status, ping_ms, important, msg FROM heartbeat
         WHERE org_id = ?1 AND monitor_id = ?2 AND (?3 IS NULL OR rowid < ?3) AND (NOT ?4 OR important)
         ORDER BY rowid DESC LIMIT ?5",
    )?;
    let rows = query
        .query_map(params![scope.org_id, id, before, important, size], |row| {
            let status = match row.get::<_, u8>(2)? {
                0 => Health::Down,
                1 => Health::Up,
                2 => Health::Pending,
                3 => Health::Maintenance,
                _ => Health::Unknown,
            };
            Ok(BeatView {
                order: row.get(0)?,
                time: row.get(1)?,
                status,
                ping_ms: row.get(3)?,
                important: row.get(4)?,
                cause: match status {
                    Health::Down | Health::Pending => Some(Cause::read(row.get(5)?, push)),
                    _ => None,
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub(crate) async fn heartbeat_page(
    store: &Store,
    scope: OrgScope,
    id: i64,
    before: Option<i64>,
    size: PageSize,
    important: bool,
) -> Result<Vec<BeatView>> {
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            require_monitor(&db, scope, id)?;
            beats(&db, scope, id, before, size.get() + 1, important)
        })
        .await
}

pub(crate) struct Detail {
    pub monitor: Monitor,
    pub placement: Placement,
    pub tags: Vec<String>,
    pub children: Vec<i64>,
    pub recent: Vec<BeatView>,
    pub events: Vec<BeatView>,
    pub certificate: Option<ObservedCertificate>,
    pub domain: Option<Observation>,
}

pub(crate) async fn detail(store: &Store, scope: OrgScope, key: &Key, id: i64) -> Result<Detail> {
    let key = key.clone();
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            let monitor = monitors::get_in(&scope, &db, &key, id)?;
            let domain = if matches!(monitor.kind, Kind::Domain(_)) {
                domain::observation_in(&scope, &db, id)?
            } else {
                None
            };
            Ok(Detail {
                placement: placement(&db, scope, monitor.location_id)?,
                monitor,
                tags: tags(&db, scope, id)?,
                children: child_ids(&db, scope, id)?,
                recent: beats(&db, scope, id, None, RECENT_BEATS, false)?,
                events: beats(&db, scope, id, None, 10, true)?,
                certificate: engine::latest_certificate_in(&scope, &db, id)?,
                domain,
            })
        })
        .await
}

fn period_window(period: Period, now: i64) -> (&'static str, i64, i64, usize) {
    let (table, width) = match period.bucket() {
        Bucket::Minute => ("stat_minutely", 60),
        Bucket::Hour => ("stat_hourly", 3600),
        Bucket::Day => ("stat_daily", DAY),
    };
    let last = period.bucket().start(now);
    let first = last - period.seconds() + width;
    (table, first, last, width as usize)
}

#[derive(Serialize)]
pub(crate) struct PeriodSummary {
    pub period: &'static str,
    pub uptime: Option<f64>,
    pub average: Option<f64>,
    pub peak: Option<u32>,
}

fn summary(
    conn: &Connection,
    scope: OrgScope,
    id: i64,
    period: Period,
    now: i64,
    since: Option<i64>,
) -> Result<PeriodSummary> {
    let (table, first, last, _) = period_window(period, now);
    let first = since.map_or(first, |since| period.bucket().start(since));
    Ok(conn.query_row(
        &format!(
            "SELECT coalesce(sum(up), 0), coalesce(sum(down), 0),
                    sum(ping_avg * up) / nullif(sum(up), 0), max(ping_max)
             FROM {table} WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp BETWEEN ?3 AND ?4"
        ),
        params![scope.org_id, id, first, last],
        |row| {
            let stats = Stats {
                up: row.get(0)?,
                down: row.get(1)?,
                ..Stats::default()
            };
            Ok(PeriodSummary {
                period: period.code(),
                uptime: stats.uptime(),
                average: row.get(2)?,
                peak: row.get(3)?,
            })
        },
    )?)
}

#[derive(Serialize)]
pub(crate) struct Report {
    pub period: &'static str,
    pub uptime: BTreeMap<&'static str, Option<f64>>,
    pub summaries: Vec<PeriodSummary>,
    pub buckets: Vec<Point>,
}

pub(crate) async fn report(store: &Store, scope: OrgScope, id: i64, selected: Period, now: i64) -> Result<Report> {
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            require_monitor(&db, scope, id)?;
            report_in(&db, scope, id, selected, now, None)
        })
        .await
}

fn report_in(
    conn: &Connection,
    scope: OrgScope,
    id: i64,
    selected: Period,
    now: i64,
    since: Option<i64>,
) -> Result<Report> {
    let summaries = Period::ALL
        .into_iter()
        .map(|period| summary(conn, scope, id, period, now, since))
        .collect::<Result<Vec<_>>>()?;
    let uptime = summaries
        .iter()
        .filter(|entry| Period::UPTIME.iter().any(|p| p.code() == entry.period))
        .map(|entry| (entry.period, entry.uptime))
        .collect();
    let (table, first, last, width) = period_window(selected, now);
    let first_sample = since.map_or(first, |since| selected.bucket().start(since));
    let mut statement = conn.prepare(&format!(
        "SELECT timestamp, up, down, maintenance, ping_avg, ping_min, ping_max FROM {table}
             WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp BETWEEN ?3 AND ?4"
    ))?;
    let mut data = statement
        .query_map(params![scope.org_id, id, first_sample, last], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                Stats {
                    up: row.get(1)?,
                    down: row.get(2)?,
                    maintenance: row.get(3)?,
                    ping_avg: row.get(4)?,
                    ping_min: row.get(5)?,
                    ping_max: row.get(6)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    // Keep at least two timestamps for the chart to draw a time axis.
    let first_bucket = first_sample.min(last - width as i64);
    let buckets = (first_bucket..=last)
        .step_by(width)
        .map(|time| Point::from_stats(time, data.remove(&time).unwrap_or_default()))
        .collect();
    Ok(Report {
        period: selected.code(),
        uptime,
        summaries,
        buckets,
    })
}

#[derive(Serialize)]
pub(crate) struct ShortHistory {
    pub since_creation: bool,
    pub checks: u64,
}

pub(crate) struct ChartReport {
    pub report: Report,
    pub selected: Period,
    pub periods: Vec<Period>,
    pub short_history: Option<ShortHistory>,
}

pub(crate) async fn chart_report(
    store: &Store,
    scope: OrgScope,
    id: i64,
    requested: Period,
    now: i64,
    compact: bool,
) -> Result<ChartReport> {
    store
        .read(move |conn| {
            let db = conn.unchecked_transaction()?;
            if compact {
                require_monitor(&db, scope, id)?;
                let report = report_in(&db, scope, id, requested, now, None)?;
                return Ok(ChartReport {
                    report,
                    selected: requested,
                    periods: Vec::new(),
                    short_history: None,
                });
            }

            let (created_at, present_since): (Option<i64>, Option<i64>) = db
                .query_row(
                    "SELECT created_at, coalesce(created_at, (
                    SELECT min(observed_at) FROM (
                        SELECT min(time) AS observed_at FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2
                            AND status <> ?4
                        UNION ALL
                        SELECT min(timestamp) + ?3 - 1 FROM stat_daily WHERE org_id = ?1 AND monitor_id = ?2
                            AND (up > 0 OR down > 0)
                    )
                )) FROM monitor WHERE org_id = ?1 AND id = ?2",
                    params![scope.org_id, id, DAY, Status::Maintenance as u8],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or(Error::NotFound)?;
            let periods: Vec<_> = Period::ALL
                .into_iter()
                .filter(|period| present_since.is_some_and(|since| since <= now - period.seconds()))
                .collect();
            let selected = if periods.contains(&requested) {
                requested
            } else {
                Period::Day
            };
            let short_history = if periods.is_empty() {
                let checks: i64 = db.query_row(
                    "SELECT coalesce(sum(up + down), 0) FROM stat_daily
                     WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp <= ?3
                     AND (?4 IS NULL OR timestamp >= ?4)",
                    params![
                        scope.org_id,
                        id,
                        crate::clock::day_start(now),
                        created_at.map(crate::clock::day_start)
                    ],
                    |row| row.get(0),
                )?;
                Some(ShortHistory {
                    since_creation: created_at.is_some(),
                    checks: checks.max(0) as u64,
                })
            } else {
                None
            };
            let since = created_at.filter(|_| short_history.is_some());
            let report = report_in(&db, scope, id, selected, now, since)?;
            Ok(ChartReport {
                report,
                selected,
                periods,
                short_history,
            })
        })
        .await
}

pub(crate) fn certificate_json(observed: &ObservedCertificate) -> Value {
    json!({
        "subject": observed.info.subject,
        "issuer": observed.info.issuer,
        "not_after": observed.info.not_after,
        "fingerprint_sha256": observed.info.fingerprint_sha256,
        "observed_at": observed.observed_at,
    })
}

pub(crate) async fn revision(store: &Store, scope: OrgScope) -> Result<(i64, i64)> {
    store
        .read(move |conn| {
            conn.query_row(
                "SELECT coalesce(max((
                            SELECT h.rowid FROM heartbeat h WHERE h.org_id = m.org_id AND h.monitor_id = m.id
                            ORDER BY h.rowid DESC LIMIT 1
                        )), 0),
                        (SELECT coalesce(max(id), 0) FROM audit_event WHERE org_id = ?1)
                 FROM monitor m WHERE m.org_id = ?1",
                [scope.org_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .or_code("cannot read monitor revision")
        })
        .await
}
