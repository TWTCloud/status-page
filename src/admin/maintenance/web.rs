use super::calendar::{self, Calendar, CalendarQuery, Entry};
use super::repo::{self, validation, Command, Draft, Immediate, Maintenance, Target};
use super::schedule::Schedule;
use super::{execute, parse_query, rule_id, ApiResult, IMMEDIATE_NAME};
use crate::http::admin::status_admin::{paths, StatusFeature, StatusNavigation};
use crate::http::admin::{
    AdminState, ApiProblem, AppShell, BrowserForm, CivilTime, Locale, NavigationLink, OrgRequest, Permission, Shell, Zone,
    REGISTERED_FEATURES,
};
use askama::Template;
use axum::extract::{OriginalUri, Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use jiff::civil::Date;
use serde::Deserialize;

const LIST: &str = "/app/o/{slug}/maintenances";
const EDIT: &str = "/app/o/{slug}/maintenances/{id}/edit";
type Post = BrowserForm<OrgRequest, Vec<(String, String)>>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(LIST, get(index).post(create))
        .route(EDIT, get(edit).post(update))
        .route("/app/o/{slug}/maintenances/now", post(immediate))
        .route("/app/o/{slug}/maintenances/{id}/start", post(start))
        .route("/app/o/{slug}/maintenances/{id}/end", post(end))
        .route("/app/o/{slug}/maintenances/{id}/delete", post(remove))
}

#[derive(Deserialize)]
struct RuleId {
    id: String,
}

struct Workspace<'a> {
    organisation: &'a str,
    slug: &'a str,
    status_navigation: StatusNavigation,
    announcements: bool,
    can_announce: bool,
    base: String,
    org_path: String,
    locale: Locale,
    zone: Zone,
    can_edit: bool,
}

impl<'a> Workspace<'a> {
    fn new(state: &AdminState, guard: &'a OrgRequest) -> ApiResult<Self> {
        let actor = guard.actor();
        let session = actor.session().ok_or_else(ApiProblem::unauthorized)?;
        let org_path = format!("/app/o/{}", actor.organisation().slug);
        Ok(Self {
            organisation: &actor.organisation().name,
            slug: &actor.organisation().slug,
            status_navigation: StatusNavigation::for_actor(state, actor, session.locale),
            announcements: actor.allows(Permission::Read) && StatusFeature::MaintenanceAnnouncements.is_available(state),
            can_announce: actor.allows(Permission::ManageIncidents),
            base: format!("{org_path}/maintenances"),
            org_path,
            locale: session.locale,
            zone: session.time_zone.parse().unwrap_or(Zone::UTC),
            can_edit: actor.allows(Permission::ManageMaintenance),
        })
    }

    fn text<'b>(&self, key: &'b str) -> &'b str {
        self.locale.text(key)
    }
}

#[derive(Template)]
#[template(path = "admin/maintenance/page.html")]
struct Page<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    week: Option<WeekView>,
    editor: Option<Editor>,
    quick: Option<Quick>,
    org_zone: &'a str,
    announcement_label: &'a str,
}

struct WeekView {
    title: String,
    previous: Option<String>,
    following: Option<String>,
    next_page: Option<String>,
    days: Vec<DayView>,
    rows: Vec<RuleView>,
}

struct DayView {
    weekday: &'static str,
    date: u32,
    active: bool,
    scheduled: bool,
}

struct RuleView {
    id: i64,
    name: String,
    targets: String,
    status: &'static str,
    style: &'static str,
    start: Option<String>,
    end: Option<String>,
    action: Option<(&'static str, &'static str)>,
    announcement: Option<String>,
}

struct Editor {
    form: Form,
    options: Vec<TargetOption>,
    action: String,
    id: Option<i64>,
    error: Option<String>,
}

struct Quick {
    options: Vec<TargetOption>,
    duration: String,
    error: Option<String>,
}

struct TargetOption {
    id: i64,
    name: String,
    group: bool,
    selected: bool,
}

const STRATEGIES: [(&str, &str); 6] = [
    ("manual", "maintenance.manual"),
    ("single", "maintenance.single"),
    ("interval", "maintenance.interval"),
    ("weekdays", "maintenance.weekdays"),
    ("monthdays", "maintenance.monthdays"),
    ("cron", "maintenance.cron"),
];
const WEEKDAYS: [&str; 7] = [
    "maintenance.monday",
    "maintenance.tuesday",
    "maintenance.wednesday",
    "maintenance.thursday",
    "maintenance.friday",
    "maintenance.saturday",
    "maintenance.sunday",
];
const SHORT_DAYS: [&str; 7] = [
    "maintenance.mon",
    "maintenance.tue",
    "maintenance.wed",
    "maintenance.thu",
    "maintenance.fri",
    "maintenance.sat",
    "maintenance.sun",
];
const MONTHS: [&str; 12] = [
    "maintenance.jan",
    "maintenance.feb",
    "maintenance.mar",
    "maintenance.apr",
    "maintenance.may",
    "maintenance.jun",
    "maintenance.jul",
    "maintenance.aug",
    "maintenance.sep",
    "maintenance.oct",
    "maintenance.nov",
    "maintenance.dec",
];

impl Page<'_> {
    fn strategies(&self) -> &[(&'static str, &'static str)] {
        &STRATEGIES
    }

    fn weekdays(&self) -> impl Iterator<Item = (u8, &'static str)> {
        (1..=7).zip(WEEKDAYS)
    }
}

struct Form {
    name: String,
    description: String,
    kind: String,
    targets: Vec<i64>,
    enabled: bool,
    starts: String,
    interval: String,
    days: Vec<u8>,
    monthdays: String,
    time: String,
    cron: String,
    duration: String,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            kind: "manual".into(),
            targets: Vec::new(),
            enabled: true,
            starts: String::new(),
            interval: "7".into(),
            days: Vec::new(),
            monthdays: String::new(),
            time: "23:00".into(),
            cron: String::new(),
            duration: "30".into(),
        }
    }
}

fn value<'a>(fields: &'a [(String, String)], name: &str) -> &'a str {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map_or("", |(_, value)| value)
}

impl Form {
    fn submitted(fields: &[(String, String)]) -> Self {
        Self {
            name: value(fields, "name").into(),
            description: value(fields, "description").into(),
            kind: value(fields, "kind").into(),
            targets: fields
                .iter()
                .filter(|(key, _)| key == "monitor_id")
                .map(|(_, value)| value.parse().unwrap_or(0))
                .collect(),
            enabled: value(fields, "enabled") != "false",
            starts: value(fields, "starts").into(),
            interval: value(fields, "every_days").into(),
            days: fields
                .iter()
                .filter(|(key, _)| key == "day")
                .map(|(_, value)| value.parse().unwrap_or(0))
                .collect(),
            monthdays: value(fields, "monthdays").into(),
            time: value(fields, "time").into(),
            cron: value(fields, "expression").into(),
            duration: value(fields, "duration_minutes").into(),
        }
    }

    fn from_rule(rule: Maintenance) -> Self {
        let mut form = Self {
            name: rule.name,
            description: rule.description.unwrap_or_default(),
            enabled: rule.enabled,
            targets: rule.monitor_ids,
            kind: rule.schedule.kind().into(),
            ..Self::default()
        };
        let duration = match rule.schedule {
            Schedule::Manual => return form,
            Schedule::Single {
                starts,
                duration_minutes,
            } => {
                form.starts = starts;
                duration_minutes
            }
            Schedule::Interval {
                starts,
                every_days,
                duration_minutes,
            } => {
                form.starts = starts;
                form.interval = every_days.to_string();
                duration_minutes
            }
            Schedule::Weekdays {
                days,
                time,
                duration_minutes,
            } => {
                form.days = days;
                form.time = time;
                duration_minutes
            }
            Schedule::Monthdays {
                days,
                time,
                duration_minutes,
            } => {
                form.monthdays = days.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
                form.time = time;
                duration_minutes
            }
            Schedule::Cron {
                expression,
                duration_minutes,
            } => {
                form.cron = expression;
                duration_minutes
            }
        };
        form.duration = duration.to_string();
        form
    }

    fn draft(&self) -> ApiResult<Draft> {
        let duration_minutes = self.duration.parse().unwrap_or(0);
        let schedule = match self.kind.as_str() {
            "manual" => Schedule::Manual,
            "single" => Schedule::Single {
                starts: self.starts.clone(),
                duration_minutes,
            },
            "interval" => Schedule::Interval {
                starts: self.starts.clone(),
                every_days: self.interval.parse().unwrap_or(0),
                duration_minutes,
            },
            "weekdays" => Schedule::Weekdays {
                days: self.days.clone(),
                time: self.time.clone(),
                duration_minutes,
            },
            "monthdays" => Schedule::Monthdays {
                days: self
                    .monthdays
                    .split(',')
                    .map(|day| day.trim().parse().unwrap_or(0))
                    .collect(),
                time: self.time.clone(),
                duration_minutes,
            },
            "cron" => Schedule::Cron {
                expression: self.cron.clone(),
                duration_minutes,
            },
            _ => return Err(validation("invalid_kind")),
        };
        Ok(Draft {
            name: self.name.clone(),
            description: Some(self.description.clone()),
            enabled: self.enabled,
            monitor_ids: self.targets.clone(),
            schedule,
        })
    }
}

fn choices(targets: &[Target], selected: &[i64]) -> Vec<TargetOption> {
    targets
        .iter()
        .map(|target| TargetOption {
            id: target.id,
            name: target.name.clone(),
            group: target.group,
            selected: selected.contains(&target.id),
        })
        .collect()
}

fn label_date(locale: Locale, first: Date, last: CivilTime) -> String {
    let month = |date: Date| locale.text(MONTHS[(date.month() - 1) as usize]);
    let last_date = last.datetime.date();
    if i32::from(first.year()) == last.year && first.month() == last_date.month() {
        return match locale {
            Locale::Fr => format!("{}–{} {} {}", first.day(), last_date.day(), month(first), first.year()),
            Locale::En => format!("{} {}–{}, {}", month(first), first.day(), last_date.day(), first.year()),
        };
    }
    let full = |date: Date, year| match locale {
        Locale::Fr => format!("{} {} {year}", date.day(), month(date)),
        Locale::En => format!("{} {}, {year}", month(date), date.day()),
    };
    format!("{} – {}", full(first, i32::from(first.year())), full(last_date, last.year))
}

impl RuleView {
    fn new(ws: &Workspace<'_>, entry: Entry, targets: &[Target]) -> Self {
        let rule = entry.maintenance;
        let manual = rule.schedule == Schedule::Manual;
        let running = rule.started_at.is_some() && rule.ended_at.is_none();
        let (status, style) = if !rule.enabled {
            ("maintenance.disabled", "paused")
        } else if entry.active.is_some() || (manual && running) {
            ("maintenance.active", "maintenance")
        } else if entry.scheduled.is_some() {
            ("maintenance.scheduled", "pending")
        } else if manual {
            ("maintenance.ready", "paused")
        } else {
            ("maintenance.outside_week", "paused")
        };
        let occurrence = entry.active.or(entry.scheduled);
        let manual_start = rule.started_at.filter(|_| manual && running);
        let start = occurrence.as_ref().map(|value| value.window.starts_at).or(manual_start);
        let end = occurrence.and_then(|value| value.window.ends_at);
        let format = |time| ws.locale.format_datetime(time, ws.zone);
        let action = if ws.can_edit && rule.enabled && manual {
            Some(if running {
                ("end", "maintenance.end")
            } else {
                ("start", "maintenance.start")
            })
        } else {
            None
        };
        let name = if rule.schedule.kind() == "single" && rule.started_at.is_some() && rule.name == IMMEDIATE_NAME {
            ws.text("maintenance.now").to_owned()
        } else {
            rule.name
        };
        Self {
            id: rule.id,
            name,
            targets: targets
                .iter()
                .filter(|target| rule.monitor_ids.contains(&target.id))
                .map(|target| target.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            status,
            style,
            start: start.and_then(format),
            end: end.and_then(format),
            action,
            announcement: ws.announcements.then(|| paths::maintenance_announcements(ws.slug, rule.id)),
        }
    }
}

fn week_view(ws: &Workspace<'_>, calendar: Calendar, targets: &[Target], limit: Option<u32>) -> WeekView {
    let (previous, following) = calendar::adjacent(calendar.week);
    let link = |date: Date, cursor: Option<&str>| {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("week", &date.to_string());
        if let Some(cursor) = cursor {
            query.append_pair("cursor", cursor);
        }
        if let Some(limit) = limit {
            query.append_pair("limit", &limit.to_string());
        }
        format!("{}?{}", ws.base, query.finish())
    };
    let title = label_date(ws.locale, calendar.week, calendar.days[6].date);
    let mut rows: Vec<_> = calendar
        .items
        .into_iter()
        .map(|entry| RuleView::new(ws, entry, targets))
        .collect();
    rows.sort_by_key(|row| match row.status {
        "maintenance.active" => 0,
        "maintenance.scheduled" => 1,
        "maintenance.ready" => 2,
        _ => 3,
    });
    WeekView {
        title,
        previous: previous.map(|date| link(date, None)),
        following: following.map(|date| link(date, None)),
        next_page: calendar
            .next_cursor
            .as_deref()
            .map(|cursor| link(calendar.week, Some(cursor))),
        days: calendar
            .days
            .into_iter()
            .zip(SHORT_DAYS)
            .map(|(day, weekday)| DayView {
                weekday,
                date: day.date.datetime.day() as u32,
                active: day.active,
                scheduled: day.scheduled,
            })
            .collect(),
        rows,
    }
}

fn render(
    guard: &OrgRequest,
    ws: &Workspace<'_>,
    org_zone: &str,
    week: Option<WeekView>,
    editor: Option<Editor>,
    quick: Option<Quick>,
    status: StatusCode,
) -> ApiResult<Response> {
    let title = ws.text(if week.is_some() {
        "nav.maintenance"
    } else {
        "maintenance.edit_title"
    });
    let csrf = guard.csrf_token();
    let orgs = REGISTERED_FEATURES.contains(&"access");
    let identity = REGISTERED_FEATURES.contains(&"identity");
    let mut nav = Vec::new();
    let monitors = format!("{}/monitors", ws.org_path);
    let channels = format!("{}/notifications", ws.org_path);
    for (feature, href, key) in [
        ("monitors", monitors.as_str(), "nav.monitors"),
        ("channels", channels.as_str(), "nav.notifications"),
        ("maintenance", ws.base.as_str(), "nav.maintenance"),
    ] {
        if REGISTERED_FEATURES.contains(&feature) {
            nav.push(NavigationLink {
                href,
                label: ws.text(key),
                current: feature == "maintenance",
            });
        }
    }
    let position = usize::from(REGISTERED_FEATURES.contains(&"monitors"));
    nav.splice(position..position, ws.status_navigation.links());
    let mut crumbs = vec![NavigationLink {
        href: if orgs { "/app/organisations" } else { &ws.base },
        label: ws.organisation,
        current: false,
    }];
    if week.is_none() {
        crumbs.push(NavigationLink {
            href: &ws.base,
            label: ws.text("nav.maintenance"),
            current: false,
        });
    }
    crumbs.push(NavigationLink {
        href: &ws.base,
        label: title,
        current: true,
    });
    let shell = AppShell {
        page: Shell {
            locale: ws.locale,
            title,
            home_href: &ws.base,
            csrf_token: csrf.as_ref().map(|token| token.expose()),
        },
        organisation: orgs.then_some(NavigationLink {
            href: "/app/organisations",
            label: ws.organisation,
            current: false,
        }),
        navigation: &nav,
        breadcrumbs: &crumbs,
        account: identity.then_some(NavigationLink {
            href: "/app/account",
            label: ws.text("nav.account"),
            current: false,
        }),
        sign_out: identity.then_some("/app/sign-out"),
    };
    let html = Page {
        shell,
        base: &ws.base,
        week,
        editor,
        quick,
        org_zone,
        announcement_label: ws.text(if ws.can_announce {
            "maintenance.announce"
        } else {
            "nav.maintenance_announcements"
        }),
    }
    .render()
    .map_err(|_| ApiProblem::internal())?;
    Ok((status, Html(html)).into_response())
}

enum Feedback {
    None,
    Schedule(Box<Form>, ApiProblem),
    Immediate(i64, String, ApiProblem),
}

fn message(ws: &Workspace<'_>, error: &ApiProblem) -> String {
    let key = format!("maintenance.error.{}", error.code());
    if let Some(text) = ws.locale.messages().get(&key) {
        text.clone()
    } else {
        ws.text("maintenance.error.invalid_form").into()
    }
}

async fn listing(
    state: &AdminState,
    guard: &OrgRequest,
    query: CalendarQuery,
    feedback: Feedback,
) -> ApiResult<Response> {
    let ws = Workspace::new(state, guard)?;
    guard.actor().require(Permission::Read)?;
    let scope = guard.actor().scope();
    let limit = query.limit;
    let calendar = calendar::load(state, scope, query).await?;
    let targets = repo::targets(&state.store, scope).await?;
    let org_zone = calendar.time_zone;
    let week = week_view(&ws, calendar, &targets, limit);
    let mut status = StatusCode::OK;
    let (editor, quick) = if ws.can_edit {
        let (mut form, mut error) = (Form::default(), None);
        let (mut quick_id, mut duration, mut quick_error) = (None, "15".into(), None);
        match feedback {
            Feedback::Schedule(submitted, problem) => {
                status = problem.status();
                error = Some(message(&ws, &problem));
                form = *submitted;
            }
            Feedback::Immediate(id, submitted, problem) => {
                status = problem.status();
                quick_error = Some(message(&ws, &problem));
                quick_id = Some(id);
                duration = submitted;
            }
            Feedback::None => {}
        }
        let editor = Editor {
            options: choices(&targets, &form.targets),
            action: ws.base.clone(),
            form,
            id: None,
            error,
        };
        let quick = Quick {
            options: choices(&targets, &quick_id.into_iter().collect::<Vec<_>>()),
            duration,
            error: quick_error,
        };
        (Some(editor), Some(quick))
    } else {
        (None, None)
    };
    render(guard, &ws, org_zone, Some(week), editor, quick, status)
}

async fn editing(
    state: &AdminState,
    guard: &OrgRequest,
    id: i64,
    submitted: Option<(Form, ApiProblem)>,
) -> ApiResult<Response> {
    let ws = Workspace::new(state, guard)?;
    let scope = guard.actor().scope();
    let rule = repo::get(&state.store, scope, id).await?;
    guard.actor().require(Permission::ManageMaintenance)?;
    let targets = repo::targets(&state.store, scope).await?;
    let zone = state.store.read(move |conn| repo::zone(conn, scope)).await?;
    let (form, error, status) = match submitted {
        None => (Form::from_rule(rule), None, StatusCode::OK),
        Some((form, error)) => (form, Some(message(&ws, &error)), error.status()),
    };
    let editor = Editor {
        options: choices(&targets, &form.targets),
        action: format!("{}/{id}/edit", ws.base),
        form,
        id: Some(id),
        error,
    };
    render(guard, &ws, zone.name(), None, Some(editor), None, status)
}

async fn index(
    State(state): State<AdminState>,
    guard: OrgRequest,
    OriginalUri(uri): OriginalUri,
) -> ApiResult<Response> {
    listing(&state, &guard, parse_query(&uri)?, Feedback::None).await
}

async fn edit(State(state): State<AdminState>, guard: OrgRequest, Path(path): Path<RuleId>) -> ApiResult<Response> {
    editing(&state, &guard, rule_id(&path.id)?, None).await
}

async fn create(State(state): State<AdminState>, Post { guard, form }: Post) -> ApiResult<Response> {
    save_form(&state, &guard, None, Form::submitted(&form)).await
}

async fn update(
    State(state): State<AdminState>,
    Path(path): Path<RuleId>,
    Post { guard, form }: Post,
) -> ApiResult<Response> {
    save_form(&state, &guard, Some(rule_id(&path.id)?), Form::submitted(&form)).await
}

async fn save_form(state: &AdminState, guard: &OrgRequest, id: Option<i64>, form: Form) -> ApiResult<Response> {
    let ws = Workspace::new(state, guard)?;
    let result = match form.draft() {
        Ok(draft) => {
            let command = match id {
                Some(id) => Command::Replace(id, draft),
                None => Command::Create(draft),
            };
            execute(state, guard.actor(), command, None).await
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(_) => Ok(Redirect::to(&ws.base).into_response()),
        Err(error) if error.status() == StatusCode::UNPROCESSABLE_ENTITY => match id {
            Some(id) => editing(state, guard, id, Some((form, error))).await,
            None => {
                guard.actor().require(Permission::ManageMaintenance)?;
                listing(
                    state,
                    guard,
                    CalendarQuery::default(),
                    Feedback::Schedule(Box::new(form), error),
                )
                .await
            }
        },
        Err(error) => Err(error),
    }
}

async fn immediate(State(state): State<AdminState>, Post { guard, form }: Post) -> ApiResult<Response> {
    let ws = Workspace::new(&state, &guard)?;
    let id = value(&form, "monitor_id")
        .parse()
        .map_err(|_| ApiProblem::not_found())?;
    let duration = value(&form, "duration_minutes");
    let command = Command::Now(Immediate {
        monitor_id: id,
        duration_minutes: duration.parse().unwrap_or(0),
    });
    match execute(&state, guard.actor(), command, None).await {
        Ok(_) => Ok(Redirect::to(&ws.base).into_response()),
        Err(error) if error.status() == StatusCode::UNPROCESSABLE_ENTITY => {
            listing(
                &state,
                &guard,
                CalendarQuery::default(),
                Feedback::Immediate(id, duration.into(), error),
            )
            .await
        }
        Err(error) => Err(error),
    }
}

async fn action(state: &AdminState, guard: &OrgRequest, command: Command) -> ApiResult<Response> {
    let ws = Workspace::new(state, guard)?;
    execute(state, guard.actor(), command, None).await?;
    Ok(Redirect::to(&ws.base).into_response())
}

async fn start(
    State(state): State<AdminState>,
    Path(path): Path<RuleId>,
    Post { guard, .. }: Post,
) -> ApiResult<Response> {
    action(&state, &guard, Command::Start(rule_id(&path.id)?)).await
}

async fn end(
    State(state): State<AdminState>,
    Path(path): Path<RuleId>,
    Post { guard, .. }: Post,
) -> ApiResult<Response> {
    action(&state, &guard, Command::End(rule_id(&path.id)?)).await
}

async fn remove(
    State(state): State<AdminState>,
    Path(path): Path<RuleId>,
    Post { guard, .. }: Post,
) -> ApiResult<Response> {
    action(&state, &guard, Command::Delete(rule_id(&path.id)?)).await
}
