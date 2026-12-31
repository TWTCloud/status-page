use super::schedule::{Schedule, Timing, Window, MAX_NOW_DURATION};
use crate::error::{invalid, Error, Result as StoreResult};
use crate::http::admin::contract::{AdapterFuture, MaintenanceLookup};
use crate::http::admin::{append_audit, Actor, ApiProblem, AuditAction, AuditResource, PageSize, Zone};
use crate::store::{OrgScope, Store};
use crate::subscribers::maintenance as email;
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(super) const MAX_TARGETS: usize = 50;
pub(super) const MAX_NAME: usize = 120;
pub(super) const MAX_DESCRIPTION: usize = 4000;

const FIELDS: &str = "id, name, description, kind, schedule, enabled, started_at, ended_at, created_at";
const APPLICABLE: &str = "WITH RECURSIVE lineage(id, parent) AS (
        SELECT id, parent FROM monitor WHERE org_id = ?1 AND id = ?2
        UNION
        SELECT m.id, m.parent FROM monitor m JOIN lineage l ON m.id = l.parent
        WHERE m.org_id = ?1 AND m.kind = 'group'
     )
     SELECT mt.maintenance_id FROM lineage l
     JOIN maintenance_monitor mt ON mt.org_id = ?1 AND mt.monitor_id = l.id";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    pub monitor_ids: Vec<i64>,
    pub schedule: Schedule,
}

fn enabled() -> bool {
    true
}

impl Draft {
    fn validate(&mut self, zone: Zone) -> Result<(), ApiProblem> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() || self.name.chars().count() > MAX_NAME || self.name.chars().any(char::is_control) {
            return Err(validation("invalid_name"));
        }
        if let Some(description) = &mut self.description {
            *description = description.trim().to_owned();
            if description.chars().count() > MAX_DESCRIPTION
                || description
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            {
                return Err(validation("invalid_description"));
            }
            if description.is_empty() {
                self.description = None;
            }
        }
        self.monitor_ids.sort_unstable();
        self.monitor_ids.dedup();
        if self.monitor_ids.is_empty() {
            return Err(validation("invalid_targets"));
        }
        self.schedule.compile(zone, None, None).map_err(validation)?;
        Ok(())
    }
}

pub(super) fn validation(code: &'static str) -> ApiProblem {
    ApiProblem::new(StatusCode::UNPROCESSABLE_ENTITY, code)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Immediate {
    pub monitor_id: i64,
    pub duration_minutes: u32,
}

#[derive(Serialize)]
pub(super) struct Maintenance {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub created_at: i64,
    pub schedule: Schedule,
    pub monitor_ids: Vec<i64>,
}

impl Maintenance {
    pub fn timing(&self, zone: Zone) -> StoreResult<Timing> {
        self.schedule
            .compile(zone, self.started_at, self.ended_at)
            .map_err(|_| Error::Code("invalid stored maintenance schedule"))
    }
}

pub(super) struct Target {
    pub id: i64,
    pub name: String,
    pub group: bool,
}

pub(super) async fn targets(store: &Store, scope: OrgScope) -> StoreResult<Vec<Target>> {
    store
        .read(move |conn| {
            let mut statement =
                conn.prepare("SELECT id, name, kind = 'group' FROM monitor WHERE org_id = ?1 ORDER BY name, id")?;
            let rows = statement.query_map([scope.org_id], |r| {
                Ok(Target {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    group: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
}

pub(super) fn zone(conn: &Connection, scope: OrgScope) -> StoreResult<Zone> {
    let name = conn
        .query_row(
            "SELECT time_zone FROM organization_preference WHERE org_id = ?1",
            [scope.org_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    match name {
        Some(name) => name.parse().map_err(|_| Error::Code("invalid organisation time zone")),
        None => Ok(Zone::UTC),
    }
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<(Maintenance, String, String)> {
    Ok((
        Maintenance {
            id: row.get(0)?,
            name: row.get(1)?,
            description: row.get(2)?,
            enabled: row.get(5)?,
            started_at: row.get(6)?,
            ended_at: row.get(7)?,
            created_at: row.get(8)?,
            schedule: Schedule::Manual,
            monitor_ids: Vec::new(),
        },
        row.get(3)?,
        row.get(4)?,
    ))
}

fn decode((mut rule, kind, body): (Maintenance, String, String)) -> StoreResult<Maintenance> {
    // Migrations allow an empty schedule object for the default manual rule.
    rule.schedule = if kind == "manual" && body == "{}" {
        Schedule::Manual
    } else {
        serde_json::from_str(&body).map_err(|_| Error::Code("invalid stored maintenance schedule"))?
    };
    if rule.schedule.kind() != kind {
        return Err(Error::Code("invalid stored maintenance kind"));
    }
    Ok(rule)
}

fn load_targets(conn: &Connection, scope: OrgScope, rule: &mut Maintenance) -> StoreResult<()> {
    let mut statement = conn.prepare(
        "SELECT monitor_id FROM maintenance_monitor WHERE org_id = ?1 AND maintenance_id = ?2 ORDER BY monitor_id",
    )?;
    let rows = statement.query_map(params![scope.org_id, rule.id], |r| r.get(0))?;
    rule.monitor_ids = rows.collect::<rusqlite::Result<_>>()?;
    Ok(())
}

pub(super) fn get_in(conn: &Connection, scope: OrgScope, id: i64) -> StoreResult<Maintenance> {
    let row = conn
        .query_row(
            &format!("SELECT {FIELDS} FROM maintenance WHERE org_id = ?1 AND id = ?2"),
            params![scope.org_id, id],
            read_row,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let mut rule = decode(row)?;
    load_targets(conn, scope, &mut rule)?;
    Ok(rule)
}

pub(super) async fn get(store: &Store, scope: OrgScope, id: i64) -> StoreResult<Maintenance> {
    store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            get_in(&tx, scope, id)
        })
        .await
}

pub(super) fn announcement_rule_in(conn: &Connection, scope: OrgScope, id: i64) -> StoreResult<(Maintenance, Zone)> {
    Ok((get_in(conn, scope, id)?, zone(conn, scope)?))
}

pub(crate) async fn announcement_rule(store: &Store, scope: OrgScope, id: i64) -> StoreResult<(String, Zone)> {
    store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let (rule, zone) = announcement_rule_in(&tx, scope, id)?;
            Ok((rule.name, zone))
        })
        .await
}

/// Published pages with at least one published component covered by the rule.
pub(super) fn announcement_coverage(
    conn: &Connection,
    scope: OrgScope,
    rule: i64,
) -> StoreResult<HashMap<i64, HashSet<i64>>> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT c.page_id, c.monitor_id FROM page_component c
         JOIN status_page p ON p.org_id = c.org_id AND p.id = c.page_id
         WHERE c.org_id = ?1 AND c.published = 1 AND c.monitor_id IS NOT NULL AND p.lifecycle = 'published'",
    )?;
    let candidates = statement.query_map([scope.org_id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)))?;
    let mut applicable = conn.prepare(&format!("SELECT 1 WHERE ?3 IN ({APPLICABLE})"))?;
    let mut by_monitor = HashMap::new();
    let mut by_page: HashMap<i64, HashSet<i64>> = HashMap::new();
    for candidate in candidates {
        let (page, monitor) = candidate?;
        let covered = match by_monitor.entry(monitor) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                *entry.insert(applicable.exists(params![scope.org_id, monitor, rule])?)
            }
        };
        if covered {
            by_page.entry(page).or_default().insert(monitor);
        }
    }
    Ok(by_page)
}

pub(super) fn list(
    conn: &Connection,
    scope: OrgScope,
    before: Option<i64>,
    size: PageSize,
) -> StoreResult<(Vec<Maintenance>, Option<i64>)> {
    let mut statement = conn.prepare(&format!(
        "SELECT {FIELDS} FROM maintenance
         WHERE org_id = ?1 AND (?2 IS NULL OR id < ?2)
         ORDER BY id DESC LIMIT ?3"
    ))?;
    let rows = statement.query_map(params![scope.org_id, before, size.get() + 1], read_row)?;
    let mut rules = rows.map(|row| decode(row?)).collect::<StoreResult<Vec<_>>>()?;
    let next = if rules.len() > size.get() as usize {
        rules.pop();
        rules.last().map(|rule| rule.id)
    } else {
        None
    };
    for rule in &mut rules {
        load_targets(conn, scope, rule)?;
    }
    Ok((rules, next))
}

pub(super) enum Command {
    Create(Draft),
    Replace(i64, Draft),
    Delete(i64),
    Start(i64),
    End(i64),
    Now(Immediate),
}

impl Command {
    fn rule_id(&self) -> Option<i64> {
        match self {
            Self::Create(_) | Self::Now(_) => None,
            Self::Replace(id, _) | Self::Delete(id) | Self::Start(id) | Self::End(id) => Some(*id),
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            Self::Create(_) | Self::Now(_) => StatusCode::CREATED,
            Self::Delete(_) => StatusCode::NO_CONTENT,
            _ => StatusCode::OK,
        }
    }

    pub fn check_references(&self, conn: &Connection, scope: OrgScope) -> StoreResult<()> {
        if let Some(id) = self.rule_id() {
            require_id(
                conn,
                scope,
                "SELECT 1 FROM maintenance WHERE org_id = ?1 AND id = ?2",
                id,
            )?;
        }
        let targets = match self {
            Self::Create(draft) | Self::Replace(_, draft) => &draft.monitor_ids,
            Self::Now(immediate) => std::slice::from_ref(&immediate.monitor_id),
            _ => &[],
        };
        if targets.len() > MAX_TARGETS {
            return Err(invalid("monitor_ids"));
        }
        for &id in targets {
            require_id(conn, scope, "SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2", id)?;
        }
        Ok(())
    }

    pub fn apply(self, tx: &Transaction<'_>, actor: &Actor, now: i64) -> Result<Option<Maintenance>, ApiProblem> {
        use AuditAction::*;
        let scope = actor.scope();
        self.check_references(tx, scope)?;
        let (id, action) = match self {
            Self::Create(mut draft) => {
                draft.validate(zone(tx, scope)?)?;
                (insert(tx, scope, &draft, now, None)?, Some(Created))
            }
            Self::Replace(id, mut draft) => {
                let zone = zone(tx, scope)?;
                draft.validate(zone)?;
                let previous = get_in(tx, scope, id)?;
                let (started_at, ended_at) =
                    if previous.schedule == Schedule::Manual && draft.schedule == Schedule::Manual {
                        let end = if draft.enabled {
                            previous.ended_at
                        } else {
                            previous
                                .ended_at
                                .or_else(|| previous.started_at.map(|started| now.max(started)))
                        };
                        (previous.started_at, end)
                    } else {
                        // Editing the length or name of a running immediate window
                        // keeps its actual anchor, including the later hour of a fold.
                        (
                            previous
                                .started_at
                                .filter(|_| previous.schedule.same_single_start(&draft.schedule)),
                            None,
                        )
                    };
                tx.execute(
                    "UPDATE maintenance SET name = ?3, description = ?4, kind = ?5, schedule = ?6,
                     enabled = ?7, started_at = ?8, ended_at = ?9 WHERE org_id = ?1 AND id = ?2",
                    params![
                        scope.org_id,
                        id,
                        draft.name,
                        draft.description,
                        draft.schedule.kind(),
                        encode(&draft.schedule)?,
                        draft.enabled,
                        started_at,
                        ended_at
                    ],
                )
                .map_err(Error::from)?;
                replace_targets(tx, scope, id, &draft.monitor_ids)?;
                let current = get_in(tx, scope, id)?;
                reconcile_notices(tx, scope, &previous, zone, Some((&current, zone)), now)?;
                (id, Some(Updated))
            }
            Self::Delete(id) => {
                let previous = get_in(tx, scope, id)?;
                reconcile_notices(tx, scope, &previous, zone(tx, scope)?, None, now)?;
                tx.execute(
                    "DELETE FROM maintenance WHERE org_id = ?1 AND id = ?2",
                    params![scope.org_id, id],
                )
                .map_err(Error::from)?;
                (id, Some(Deleted))
            }
            Self::Start(id) => (id, change_manual(tx, scope, id, now, true)?),
            Self::End(id) => (id, change_manual(tx, scope, id, now, false)?),
            Self::Now(immediate) => {
                if !(1..=MAX_NOW_DURATION).contains(&immediate.duration_minutes) {
                    return Err(validation("invalid_now_duration"));
                }
                let org_zone = zone(tx, scope)?;
                let (local, _) = org_zone.local_at(now).ok_or_else(ApiProblem::internal)?;
                let starts = local.strftime("%Y-%m-%dT%H:%M:%S").to_string();
                let draft = Draft {
                    name: super::IMMEDIATE_NAME.into(),
                    description: None,
                    enabled: true,
                    monitor_ids: vec![immediate.monitor_id],
                    schedule: Schedule::Single {
                        starts,
                        duration_minutes: immediate.duration_minutes,
                    },
                };
                (insert(tx, scope, &draft, now, Some(now))?, Some(Created))
            }
        };
        if let Some(action) = action {
            append_audit(tx, actor, AuditResource::Maintenance, Some(id), action, now)?;
        }
        if action == Some(Deleted) {
            Ok(None)
        } else {
            Ok(Some(get_in(tx, scope, id)?))
        }
    }
}

fn reconcile_notices(
    tx: &Transaction<'_>,
    scope: OrgScope,
    previous: &Maintenance,
    previous_zone: Zone,
    current: Option<(&Maintenance, Zone)>,
    now: i64,
) -> StoreResult<()> {
    let mut statement = tx.prepare(
        "SELECT id, page_id, occurrence, reminder_hours FROM maintenance_announcement
         WHERE org_id = ?1 AND maintenance_id = ?2 AND withdrawn = 0 AND email_started_at IS NOT NULL",
    )?;
    let notices = statement
        .query_map(params![scope.org_id, previous.id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<u32>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if notices.is_empty() {
        return Ok(());
    }
    let old = previous.timing(previous_zone)?;
    let new = current
        .filter(|(rule, _)| rule.enabled && rule.schedule != Schedule::Manual)
        .map(|(rule, zone)| rule.timing(zone))
        .transpose()?;
    for (id, page, occurrence, hours) in notices {
        let start = occurrence
            .parse()
            .map_err(|_| Error::Code("invalid emailed maintenance occurrence"))?;
        if old
            .occurrence(start)
            .and_then(|window| window.ends_at)
            .is_some_and(|end| end <= now)
        {
            continue;
        }
        let Some(next) = new.as_ref().and_then(|timing| timing.moved_start(&old, start)) else {
            email::cancel(tx, id, now)?;
            continue;
        };
        let next_key = next.to_string();
        let mut components = tx.prepare(
            "SELECT c.monitor_id FROM maintenance_announcement_component AS x JOIN page_component AS c
               ON (c.org_id, c.page_id, c.id) = (x.org_id, x.page_id, x.component_id)
             WHERE x.announcement_id = ?1 AND c.published = 1 AND c.monitor_id IS NOT NULL",
        )?;
        let monitors = components
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        match page_occurrence(
            scope,
            tx,
            PageTarget {
                maintenance_id: previous.id,
                occurrence: &next_key,
                published_monitor_ids: &monitors,
            },
        ) {
            Ok(_) if next == start => continue,
            Ok(_) => {}
            Err(Error::NotFound) => {
                email::cancel(tx, id, now)?;
                continue;
            }
            Err(error) => return Err(error),
        }
        let moved = tx.execute(
            "UPDATE OR IGNORE maintenance_announcement SET occurrence = ?4
             WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
            params![scope.org_id, page, id, next_key],
        )?;
        if moved == 0 {
            email::cancel(tx, id, now)?;
        } else {
            email::reschedule(tx, id, hours, next, now)?;
        }
    }
    Ok(())
}

pub(crate) fn reschedule_in_zone(
    tx: &Transaction<'_>,
    scope: OrgScope,
    previous: Zone,
    current: Zone,
    now: i64,
) -> StoreResult<()> {
    let mut statement = tx.prepare(
        "SELECT DISTINCT m.id FROM maintenance AS m JOIN maintenance_announcement AS a
           ON (m.org_id, m.id) = (a.org_id, a.maintenance_id)
         WHERE m.org_id = ?1 AND a.withdrawn = 0 AND a.email_started_at IS NOT NULL",
    )?;
    let ids = statement
        .query_map([scope.org_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let rule = get_in(tx, scope, id)?;
        reconcile_notices(tx, scope, &rule, previous, Some((&rule, current)), now)?;
    }
    Ok(())
}

fn require_id(conn: &Connection, scope: OrgScope, sql: &str, id: i64) -> StoreResult<()> {
    conn.prepare(sql)?
        .exists(params![scope.org_id, id])?
        .then_some(())
        .ok_or(Error::NotFound)
}

fn encode(schedule: &Schedule) -> StoreResult<String> {
    serde_json::to_string(schedule).map_err(|_| Error::Code("cannot encode maintenance schedule"))
}

fn insert(
    tx: &Transaction<'_>,
    scope: OrgScope,
    draft: &Draft,
    now: i64,
    fixed_start: Option<i64>,
) -> StoreResult<i64> {
    let id = tx.query_row(
        "INSERT INTO maintenance (org_id, name, description, kind, schedule, enabled, started_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
        params![
            scope.org_id,
            draft.name,
            draft.description,
            draft.schedule.kind(),
            encode(&draft.schedule)?,
            draft.enabled,
            fixed_start,
            now
        ],
        |r| r.get(0),
    )?;
    replace_targets(tx, scope, id, &draft.monitor_ids)?;
    Ok(id)
}

fn replace_targets(tx: &Transaction<'_>, scope: OrgScope, id: i64, targets: &[i64]) -> StoreResult<()> {
    tx.execute(
        "DELETE FROM maintenance_monitor WHERE org_id = ?1 AND maintenance_id = ?2",
        params![scope.org_id, id],
    )?;
    let mut statement =
        tx.prepare("INSERT INTO maintenance_monitor (org_id, maintenance_id, monitor_id) VALUES (?1, ?2, ?3)")?;
    for target in targets {
        statement.execute(params![scope.org_id, id, target])?;
    }
    Ok(())
}

fn change_manual(
    tx: &Transaction<'_>,
    scope: OrgScope,
    id: i64,
    now: i64,
    start: bool,
) -> Result<Option<AuditAction>, ApiProblem> {
    let rule = get_in(tx, scope, id)?;
    if rule.schedule != Schedule::Manual {
        return Err(ApiProblem::conflict("manual_only"));
    }
    let running = rule.started_at.is_some() && rule.ended_at.is_none();
    if start {
        if !rule.enabled {
            return Err(ApiProblem::conflict("maintenance_disabled"));
        }
        if !running {
            tx.execute(
                "UPDATE maintenance SET started_at = ?3, ended_at = NULL WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, id, now],
            )
            .map_err(Error::from)?;
            return Ok(Some(AuditAction::Started));
        }
    } else if let Some(started_at) = rule.started_at.filter(|_| running) {
        tx.execute(
            "UPDATE maintenance SET ended_at = ?3 WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, now.max(started_at)],
        )
        .map_err(Error::from)?;
        return Ok(Some(AuditAction::Ended));
    }
    Ok(None)
}

/// Store-backed coverage. The scoped targets, ancestry and timezone are read
/// from one committed SQLite snapshot on every lookup, including after restart.
#[derive(Clone)]
pub struct Resolver {
    store: Store,
}

impl Resolver {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

impl MaintenanceLookup for Resolver {
    fn in_maintenance(&self, scope: OrgScope, monitor_id: i64, at: i64) -> AdapterFuture<'_, bool> {
        Box::pin(self.store.read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            active_in(&tx, scope, monitor_id, at)
        }))
    }
}

fn effective_in(conn: &Connection, scope: OrgScope, monitor_id: i64) -> StoreResult<Vec<Maintenance>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {FIELDS} FROM maintenance WHERE org_id = ?1 AND enabled = 1
         AND id IN ({APPLICABLE}) ORDER BY id"
    ))?;
    let rows = statement.query_map(params![scope.org_id, monitor_id], read_row)?;
    rows.map(|row| decode(row?)).collect()
}

pub(crate) fn active_in(conn: &Connection, scope: OrgScope, monitor_id: i64, at: i64) -> StoreResult<bool> {
    let zone = zone(conn, scope)?;
    for rule in effective_in(conn, scope, monitor_id)? {
        if rule.timing(zone)?.active(at).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn execution_rules_in(
    conn: &Connection,
    scope: OrgScope,
    monitor_id: i64,
) -> StoreResult<Vec<crate::collector_contract::MaintenanceRule>> {
    use crate::collector_contract::MaintenanceRule;
    let zone = zone(conn, scope)?.to_string();
    effective_in(conn, scope, monitor_id)?
        .into_iter()
        .map(|rule| {
            // The execution contract intentionally uses the persisted schedule schema.
            let schedule = serde_json::to_value(rule.schedule)
                .and_then(serde_json::from_value)
                .map_err(|_| Error::Code("invalid execution maintenance schedule"))?;
            Ok(MaintenanceRule {
                time_zone: zone.clone(),
                schedule,
                started_at: rule.started_at,
                ended_at: rule.ended_at,
            })
        })
        .collect()
}

/// Phase 3 supplies monitor IDs after resolving the published page and its
/// components in the same scope and database snapshot.
pub struct PageTarget<'a> {
    pub maintenance_id: i64,
    pub occurrence: &'a str,
    pub published_monitor_ids: &'a [i64],
}

/// Resolve an occurrence key from the calendar for the page's selected
/// components. Each component must be covered directly or through an ancestor.
pub fn page_occurrence(scope: OrgScope, conn: &Connection, target: PageTarget<'_>) -> StoreResult<Window> {
    let rule = get_in(conn, scope, target.maintenance_id)?;
    if !rule.enabled || target.published_monitor_ids.is_empty() {
        return Err(Error::NotFound);
    }
    let mut applicable = conn.prepare(&format!("SELECT 1 WHERE ?3 IN ({APPLICABLE})"))?;
    for id in target.published_monitor_ids {
        if !applicable.exists(params![scope.org_id, id, target.maintenance_id])? {
            return Err(Error::NotFound);
        }
    }
    let start = target.occurrence.parse::<i64>().map_err(|_| Error::NotFound)?;
    if start.to_string() != target.occurrence {
        return Err(Error::NotFound);
    }
    rule.timing(zone(conn, scope)?)?
        .occurrence(start)
        .ok_or(Error::NotFound)
}
