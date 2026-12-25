use super::forms::{impact_key, status_key};
use super::{page_title, paths, query_url, selected_id, Screen};
use crate::http::admin::status_admin::{resource_problem, DisplayDate, StatusActor, StatusFeature};
use crate::http::admin::{AdminState, ApiProblem, AppShell, PageSize, Permission, Zone};
use crate::store::incidents::{AdminPagination, AnnouncementFilter, AnnouncementSummary, IncidentPhase, Window};
use crate::store::pages::Page;
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Active,
    Scheduled,
    Resolved,
    Drafts,
}

impl View {
    const ALL: [Self; 4] = [Self::Active, Self::Scheduled, Self::Resolved, Self::Drafts];

    fn labels(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Active => ("active", "incidents.tab.active", "incidents.list.active", "incidents.empty.active"),
            Self::Scheduled => ("scheduled", "incidents.tab.scheduled", "incidents.list.scheduled", "incidents.empty.scheduled"),
            Self::Resolved => ("resolved", "incidents.tab.resolved", "incidents.list.resolved", "incidents.empty.resolved"),
            Self::Drafts => ("drafts", "incidents.tab.drafts", "incidents.list.drafts", "incidents.empty.drafts"),
        }
    }

    fn phase(self) -> Option<IncidentPhase> {
        match self {
            Self::Active => Some(IncidentPhase::Active),
            Self::Resolved => Some(IncidentPhase::Resolved),
            Self::Drafts => Some(IncidentPhase::Drafts),
            Self::Scheduled => None,
        }
    }

    fn href(self, base: &str, page: Option<i64>, cursor: Option<String>) -> String {
        let mut query = vec![("view", self.labels().0.to_owned())];
        if let Some(page) = page { query.push(("page", page.to_string())); }
        if let Some(cursor) = cursor { query.push(("cursor", cursor)); }
        query_url(base, query)
    }
}

#[derive(Deserialize)]
pub(super) struct Filters {
    #[serde(default)]
    view: View,
    page: Option<String>,
    cursor: Option<String>,
}

struct Tab {
    label: &'static str,
    href: String,
    selected: bool,
}

struct Row<'a> {
    name: String,
    page: &'a str,
    href: Option<String>,
    impact: Option<&'static str>,
    start: DisplayDate,
    end: Option<DisplayDate>,
    state: &'static str,
    tone: &'static str,
    automatic: bool,
}

#[derive(Template)]
#[template(path = "admin/incidents/list.html")]
struct List<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    templates: &'a str,
    new: String,
    add: bool,
    new_page: Option<String>,
    view: &'static str,
    heading: &'static str,
    empty: &'static str,
    tabs: Vec<Tab>,
    pages: &'a [Page],
    selected: i64,
    rows: Vec<Row<'a>>,
    next: Option<String>,
    first: Option<String>,
}

/// The announcements whose window has not started, one cursor page at a time.
pub(super) struct Scheduled {
    pub items: Vec<(AnnouncementSummary, Window)>,
    pub next_cursor: Option<String>,
    /// The zone the maintenance scheduler reads its times in.
    pub zone: Zone,
}

pub(super) async fn scheduled(
    state: &AdminState,
    actor: &StatusActor,
    page: Option<i64>,
    pagination: AdminPagination<'_>,
) -> Result<Scheduled, ApiProblem> {
    let now = state.now();
    let scope = actor.scope();
    let authority = actor.incident_actor().authority;
    let filter = page.map_or(AnnouncementFilter::All, AnnouncementFilter::Page);
    let result = state.status_admin()?.incidents
        .admin_announcements(&scope, &authority, filter, pagination, now).await?;
    let zone = state.store.read(move |conn| super::super::maintenance::schedule_zone(conn, scope))
        .await.map_err(resource_problem)?;
    let items = result.items.into_iter().filter_map(|item| {
        let window = item.window.filter(|window| window.starts_at > now)?;
        Some((item, window))
    }).collect();
    Ok(Scheduled { items, next_cursor: result.next_cursor, zone })
}

pub(super) async fn show(
    State(state): State<AdminState>, actor: StatusActor, RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let filters: Filters = super::parse_query(query.as_deref())?;
    let screen = Screen::new(&state, &actor)?;
    let admin = state.status_admin()?;
    let scope = actor.scope();
    let authority = actor.incident_actor().authority;
    let page = selected_id(filters.page.as_deref())?;
    let pages = admin.pages.list(&scope).await.map_err(resource_problem)?;
    let titles: HashMap<_, _> = pages.iter().map(|page| (page.id, page_title(page))).collect();
    if page.is_some_and(|id| !titles.contains_key(&id)) { return Err(ApiProblem::not_found()); }
    let codec = state.cursor_codec()?;
    let pagination = AdminPagination { codec: &codec, size: PageSize::new(Some(25))?, cursor: filters.cursor.as_deref() };
    let view = filters.view;
    let (rows, next) = if let Some(phase) = view.phase() {
        let result = admin.incidents.admin_incidents(&scope, &authority, phase, page, pagination).await?;
        let rows = result.items.into_iter().map(|item| {
            let (state, tone) = match view {
                View::Drafts => ("incidents.state.draft", "paused"),
                View::Resolved => (status_key(item.status), "up"),
                _ => (status_key(item.status), "pending"),
            };
            Row {
                name: item.name, page: titles.get(&item.page_id).copied().unwrap_or_default(),
                href: Some(paths::incident(screen.slug, item.id)), impact: Some(impact_key(item.impact)),
                start: screen.time(item.resolved_at.unwrap_or(item.created_at), screen.zone), end: None,
                state, tone, automatic: view == View::Drafts && item.automatic,
            }
        }).collect();
        (rows, result.next_cursor)
    } else {
        let upcoming = scheduled(&state, &actor, page, pagination).await?;
        let linked = StatusFeature::MaintenanceAnnouncements.is_available(&state);
        let zone = upcoming.zone;
        let rows = upcoming.items.into_iter().map(|(item, window)| Row {
            name: item.name, page: titles.get(&item.page_id).copied().unwrap_or_default(),
            href: linked.then(|| paths::maintenance_announcements(screen.slug, item.maintenance_id)), impact: None,
            start: screen.time(window.starts_at, zone), end: Some(screen.time(window.ends_at, zone)),
            state: "incidents.state.scheduled", tone: "maintenance", automatic: false,
        }).collect();
        (rows, upcoming.next_cursor)
    };
    let (code, _, heading, empty) = view.labels();
    let new = format!("{}/new", screen.list);
    screen.render(screen.text("incidents.title"), true, StatusCode::OK, |shell| List {
        shell, base: &screen.list, templates: &screen.templates,
        new: query_url(&new, page.map(|id| ("page", id.to_string()))), add: screen.editable() && !pages.is_empty(),
        new_page: actor.actor().allows(Permission::ManagePages).then(|| format!("{}/new", paths::pages(screen.slug))),
        view: code, heading, empty, tabs: View::ALL.into_iter().map(|tab| Tab {
            label: tab.labels().1, href: tab.href(&screen.list, page, None), selected: tab == view,
        }).collect(), pages: &pages, selected: page.unwrap_or_default(), rows,
        next: next.map(|cursor| view.href(&screen.list, page, Some(cursor))),
        first: filters.cursor.map(|_| view.href(&screen.list, page, None)),
    }.render())
}
