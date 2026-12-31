use super::repo::{self, Maintenance};
use super::schedule::{day_start, monday, resolve, Window};
use super::{ApiResult, Pagination};
use crate::error::{Error, Result};
use crate::http::admin::{parse_civil_date, AdminState, ApiProblem, PageSize, Zone, LAST_CIVIL_SECOND};
use crate::store::OrgScope;
use jiff::civil::Date;
use jiff::ToSpan;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const CALENDAR: &str = "maintenance_calendar";

#[derive(Default, Deserialize)]
pub(super) struct CalendarQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub week: Option<String>,
    pub rule_id: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Calendar {
    #[serde(serialize_with = "serialize_date")]
    pub week: Date,
    pub time_zone: &'static str,
    #[serde(skip)]
    pub zone: Zone,
    pub days: Vec<Day>,
    pub items: Vec<Entry>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Serialize)]
pub(super) struct Day {
    #[serde(serialize_with = "serialize_date")]
    pub date: Date,
    pub active: bool,
    pub scheduled: bool,
}

fn serialize_date<S: serde::Serializer>(date: &Date, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(date)
}

#[derive(Serialize)]
pub(super) struct Entry {
    pub maintenance: Maintenance,
    pub active: Option<Occurrence>,
    pub scheduled: Option<Occurrence>,
    pub days: Vec<Day>,
}

#[derive(Serialize)]
pub(super) struct Occurrence {
    pub key: String,
    #[serde(flatten)]
    pub window: Window,
}

impl From<Window> for Occurrence {
    fn from(window: Window) -> Self {
        Self {
            key: window.starts_at.to_string(),
            window,
        }
    }
}

pub(super) async fn load(state: &AdminState, scope: OrgScope, query: CalendarQuery) -> ApiResult<Calendar> {
    let now = state.now();
    let state = state.clone();
    state
        .store
        .clone()
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            Ok(in_snapshot(&state, &tx, scope, query, now))
        })
        .await?
}

fn in_snapshot(
    state: &AdminState,
    conn: &rusqlite::Connection,
    scope: OrgScope,
    query: CalendarQuery,
    now: i64,
) -> ApiResult<Calendar> {
    let zone = repo::zone(conn, scope)?;
    let selected = match query.week {
        Some(week) => parse_civil_date(&week)
            .filter(|date| date.to_string() == week)
            .ok_or_else(|| ApiProblem::bad_request("invalid_week"))?,
        None => zone.local_at(now).map_or(Date::MAX, |(today, _)| today.date()),
    };
    let week = monday(selected).ok_or_else(|| ApiProblem::bad_request("invalid_week"))?;
    if let Some(id) = query.rule_id {
        if query.cursor.is_some() {
            return Err(ApiProblem::bad_request("invalid_query"));
        }
        PageSize::new(query.limit)?;
        let rule = repo::get_in(conn, scope, super::rule_id(&id)?)?;
        return project(vec![rule], week, zone, now).map_err(Into::into);
    }
    let bytes = week.to_string();
    let (size, before) = Pagination {
        limit: query.limit,
        cursor: query.cursor,
    }
    .position(state, scope, CALENDAR, bytes.as_bytes())?;
    let (rules, next) = repo::list(conn, scope, before, size)?;
    let mut projection = project(rules, week, zone, now)?;
    projection.next_cursor = super::next_cursor(state, scope, CALENDAR, bytes.as_bytes(), next)?;
    Ok(projection)
}

fn project(rules: Vec<Maintenance>, week: Date, zone: Zone, now: i64) -> Result<Calendar> {
    let dates: Vec<_> = week.series(1.days()).take(8).collect();
    let time_zone = zone.bundled();
    let mut times = dates
        .iter()
        .map(|&date| day_start(&time_zone, date))
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::Code("unsupported maintenance calendar week"))?;
    if dates.len() < 8 {
        // The last civil day has no following midnight in Jiff.
        let end = resolve(&time_zone, Date::MAX.at(23, 59, 59, 0)).map_or(LAST_CIVIL_SECOND, |end| end.min(LAST_CIVIL_SECOND));
        times.push(end + 1);
    }
    let unmarked_days: Vec<_> = dates
        .into_iter()
        .take(7)
        .map(|date| Day {
            date,
            active: false,
            scheduled: false,
        })
        .collect();
    let mut days = unmarked_days.clone();
    let future = now.saturating_add(1);
    let mut items = Vec::with_capacity(rules.len());
    for maintenance in rules {
        let (mut active, mut scheduled) = (None, None);
        let mut rule_days = unmarked_days.clone();
        if maintenance.enabled {
            let timing = maintenance.timing(zone)?;
            let from = times[0];
            let to = times[days.len()];
            active = timing
                .intersect(from.max(now), to, i64::MIN, future)
                .map(Occurrence::from);
            scheduled = timing.intersect(from, to, future, i64::MAX).map(Occurrence::from);
            for ((day, rule_day), limits) in days.iter_mut().zip(&mut rule_days).zip(times.windows(2)) {
                let from = limits[0];
                let to = limits[1];
                rule_day.active = timing.intersect(from.max(now), to, i64::MIN, future).is_some();
                rule_day.scheduled = timing.intersect(from, to, future, i64::MAX).is_some();
                day.active |= rule_day.active;
                day.scheduled |= rule_day.scheduled;
            }
        }
        items.push(Entry {
            maintenance,
            active,
            scheduled,
            days: rule_days,
        });
    }
    Ok(Calendar {
        week,
        time_zone: zone.name(),
        zone,
        days,
        items,
        next_cursor: None,
    })
}

pub(super) fn adjacent(week: Date) -> (Option<Date>, Option<Date>) {
    let supported = |date: &Date| date.year() > 0;
    (
        week.checked_sub(7.days()).ok().filter(supported),
        week.checked_add(7.days()).ok().filter(supported),
    )
}

pub(crate) struct AnnouncementCalendar {
    pub name: String,
    pub zone: Zone,
    pub selected: Option<Window>,
    pub upcoming: Vec<Window>,
    pub more: bool,
    pub coverage: HashMap<i64, HashSet<i64>>,
}

/// Use the calendar's UTC keys and civil-time scheduler for both selection and
/// review. Bound expansion even for schedules that cannot match a civil day.
pub(crate) async fn announcement_calendar(
    state: &AdminState,
    scope: OrgScope,
    id: i64,
    selected: Option<i64>,
    after: Option<i64>,
) -> Result<AnnouncementCalendar> {
    const LIMIT: usize = 12;
    const SEARCH_SECONDS: i64 = 8 * 366 * 86_400;
    let now = state.now();
    state
        .store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let (rule, zone) = repo::announcement_rule_in(&tx, scope, id)?;
            let mut upcoming = Vec::new();
            let mut window = None;
            if rule.enabled && rule.schedule.kind() != "manual" {
                let timing = rule.timing(zone)?;
                window = selected.and_then(|start| timing.occurrence(start));
                let mut from = after.unwrap_or(now).max(now).saturating_add(1);
                let until = match rule.schedule {
                    // A fixed anchor can be reached directly by the scheduler.
                    super::schedule::Schedule::Single { .. } | super::schedule::Schedule::Interval { .. } => i64::MAX,
                    _ => from.saturating_add(SEARCH_SECONDS),
                };
                while upcoming.len() <= LIMIT {
                    let Some(occurrence) = timing.intersect(from, until, from, until) else {
                        break;
                    };
                    upcoming.push(occurrence);
                    from = occurrence.starts_at.saturating_add(1);
                }
            }
            let more = upcoming.len() > LIMIT;
            upcoming.truncate(LIMIT);
            Ok(AnnouncementCalendar {
                name: rule.name,
                zone,
                selected: window,
                upcoming,
                more,
                coverage: repo::announcement_coverage(&tx, scope, id)?,
            })
        })
        .await
}
