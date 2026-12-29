use super::compose::{Composer, Invalid};
use super::{paths, AdminState, ApiProblem, Result, StatusActor};
use crate::http::admin::access::random_secret;
use crate::http::admin::maintenance::announcement_rule;
use crate::http::admin::status_admin::{DisplayDate, StatusNavigation, StatusSection};
use crate::http::admin::{minute_offset, Zone, AppShell, Locale, NavigationLink, PageSize, Permission, Shell, REGISTERED_FEATURES};
use crate::store::incidents::{
    preview_text, AdminPagination, AnnouncementFilter, AnnouncementSummary, Window as AnnouncedWindow,
};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use std::collections::HashMap;

pub(super) enum Feedback {
    None,
    Invalid(Invalid),
    Review(String, String),
}

struct Workspace<'a> {
    state: &'a AdminState,
    actor: &'a StatusActor,
    locale: Locale,
    calendar: String,
    base: String,
    nav: StatusNavigation,
}

impl<'a> Workspace<'a> {
    fn new(state: &'a AdminState, actor: &'a StatusActor, rule: i64) -> Self {
        let organisation = actor.actor().organisation();
        let locale = actor
            .actor()
            .session()
            .map_or_else(Locale::default, |session| session.locale);
        Self {
            state,
            actor,
            locale,
            calendar: format!("/app/o/{}/maintenances", organisation.slug),
            base: paths::maintenance_announcements(&organisation.slug, rule),
            nav: StatusNavigation::new(state, actor.actor(), locale, Some(StatusSection::Maintenance)),
        }
    }

    fn render(&self, title: &'static str, action: impl FnOnce(AppShell<'_>) -> Result<Response>) -> Result<Response> {
        let organisation = self.actor.actor().organisation();
        let org_link = REGISTERED_FEATURES.contains(&"access").then_some(NavigationLink {
            href: "/app/organisations",
            label: &organisation.name,
            current: false,
        });
        let identity = REGISTERED_FEATURES.contains(&"identity");
        let title = self.locale.text(title);
        let breadcrumbs = [
            org_link.unwrap_or(NavigationLink {
                href: &self.calendar,
                label: &organisation.name,
                current: false,
            }),
            NavigationLink {
                href: &self.calendar,
                label: self.locale.text("nav.maintenance"),
                current: false,
            },
            NavigationLink {
                href: &self.base,
                label: title,
                current: true,
            },
        ];
        action(AppShell {
            page: Shell {
                locale: self.locale,
                title,
                home_href: &self.calendar,
                csrf_token: Some(self.actor.csrf_token().expose()),
            },
            navigation: &self.nav,
            breadcrumbs: &breadcrumbs,
            account: identity.then_some(NavigationLink {
                href: "/app/account",
                label: self.locale.text("nav.account"),
                current: false,
            }),
            sign_out: identity.then_some("/app/sign-out"),
        })
    }

    fn can_edit(&self) -> bool {
        self.actor.actor().allows(Permission::ManageIncidents)
    }
}

#[derive(Template)]
#[template(path = "admin/maintenance_announcements/editor.html")]
struct Editor<'a> {
    shell: AppShell<'a>,
    calendar_href: &'a str,
    history_href: String,
    select_href: &'a str,
    form_href: String,
    next_occurrences: Option<String>,
    first_occurrences: Option<String>,
    composer: Composer,
    occurrences: Vec<Occurrence>,
    window: Option<WindowDates>,
    page_url: Option<String>,
    editable: bool,
    show_selection: bool,
    empty: Option<&'static str>,
    message: Option<Invalid>,
    review: Option<String>,
    preview: Option<String>,
    withdraw_key: Option<String>,
}

struct Occurrence {
    key: String,
    label: String,
}

struct WindowDates {
    start: DisplayDate,
    end: Option<DisplayDate>,
}

impl WindowDates {
    fn new(locale: Locale, zone: Zone, start: i64, end: Option<i64>) -> Option<Self> {
        let start_date = DisplayDate::new(locale, zone, start)?;
        let end_date = if let Some(end) = end {
            let (start_local, _) = zone.local_at(start)?;
            let (end_local, offset) = zone.local_at(end)?;
            let mut date = DisplayDate::new(locale, zone, end)?;
            if start_local.date() == end_local.date() {
                date.label = format!("{} {}", end_local.strftime("%H:%M"), minute_offset(offset));
            }
            Some(date)
        } else {
            None
        };
        Some(Self { start: start_date, end: end_date })
    }

    fn option_label(&self, locale: Locale) -> String {
        match &self.end {
            Some(end) => format!("{} {} {}", self.start.label, locale.text("common.range_to"), end.label),
            None => self.start.label.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_offsets_round_historical_seconds_to_the_nearest_minute() {
        let zone = "America/Chicago".parse().unwrap();
        let start = -2_838_888_000; // 1880-01-15 12:00 UTC, Chicago local mean time.
        let window = WindowDates::new(Locale::En, zone, start, Some(start + 50 * 60)).unwrap();
        assert_eq!(
            window.option_label(Locale::En),
            "Jan 15, 1880, 06:09 -05:51 to 06:59 -05:51"
        );
        assert_eq!(window.start.iso, "1880-01-15T12:00:00+00:00");
        assert_eq!(window.end.unwrap().iso, "1880-01-15T12:50:00+00:00");
    }
}

fn html(status: StatusCode, template: impl Template) -> Result<Response> {
    let html = template.render().map_err(|_| ApiProblem::internal())?;
    Ok((status, Html(html)).into_response())
}

pub(super) fn editor(
    state: &AdminState,
    actor: &StatusActor,
    mut composer: Composer,
    feedback: Feedback,
) -> Result<Response> {
    let ws = Workspace::new(state, actor, composer.rule);
    let zone = composer.calendar.zone;
    let upcoming = &composer.calendar.upcoming;
    let now = state.now();
    if matches!(feedback, Feedback::Invalid(Invalid::Occurrence))
        && composer.notice.is_none()
        && composer.window.is_none_or(|window| window.starts_at <= now)
    {
        composer.window = upcoming.first().copied();
        if let Some(window) = composer.window {
            composer.form.occurrence = window.starts_at.to_string();
        }
    }
    let window = composer
        .window
        .and_then(|window| WindowDates::new(ws.locale, zone, window.starts_at, window.ends_at));
    let show_selection =
        ws.can_edit() && composer.notice.is_none() && !upcoming.is_empty() && !composer.pages.is_empty();
    let editable = ws.can_edit() && composer.future(now) && !composer.components.is_empty();
    let empty = composer.blocker(now);
    let occurrences = composer
        .windows(now)
        .into_iter()
        .map(|window| Occurrence {
            key: window.starts_at.to_string(),
            label: WindowDates::new(ws.locale, zone, window.starts_at, window.ends_at)
                .map_or_else(
                    || ws.locale.text("maintenance_announcements.unavailable").into(),
                    |dates| dates.option_label(ws.locale),
                ),
        })
        .collect();
    let history_href = format!("{}/history", ws.base);
    let form_href = composer
        .notice
        .map_or_else(|| ws.base.clone(), |id| format!("{}/{id}", ws.base));
    let page_query = composer
        .form
        .page_id
        .map_or_else(String::new, |id| format!("page_id={id}"));
    let first_occurrences = (ws.can_edit() && composer.after.is_some()).then(|| format!("{}?{page_query}", ws.base));
    let next_occurrences = upcoming
        .last()
        .filter(|_| show_selection && composer.calendar.more)
        .map(|window| format!("{}?after={}&{page_query}", ws.base, window.starts_at));
    let page_url = composer
        .page
        .as_ref()
        .and_then(|page| ws.state.status_admin().ok()?.published_page_url(page))
        .map(|url| url.to_string());
    let withdraw_key = (ws.can_edit() && composer.notice.is_some())
        .then(|| random_secret("").map(|key| key.expose().to_owned()))
        .transpose()?;
    let saved_preview = || composer.notice.and_then(|_| preview_text(&composer.form.markdown).ok());
    let (status, message, preview, review) = match feedback {
        Feedback::None => (StatusCode::OK, None, saved_preview(), None),
        Feedback::Invalid(error) => (StatusCode::UNPROCESSABLE_ENTITY, Some(error), None, None),
        Feedback::Review(text, token) => (StatusCode::OK, None, Some(text), Some(token)),
    };
    let title = match composer.notice {
        Some(_) if editable => "maintenance_announcements.edit",
        Some(_) => "maintenance_announcements.detail",
        None => "maintenance_announcements.title",
    };
    ws.render(title, |shell| {
        html(
            status,
            Editor {
                shell,
                calendar_href: &ws.calendar,
                history_href,
                select_href: &ws.base,
                form_href,
                next_occurrences,
                first_occurrences,
                composer,
                occurrences,
                window,
                page_url,
                editable,
                show_selection,
                empty,
                message,
                review,
                preview,
                withdraw_key,
            },
        )
    })
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    cursor: Option<String>,
    #[serde(default)]
    withdrawn: bool,
}

#[derive(Template)]
#[template(path = "admin/maintenance_announcements/history.html")]
struct History<'a> {
    shell: AppShell<'a>,
    name: String,
    calendar_href: &'a str,
    create_href: Option<&'a str>,
    rows: Vec<HistoryRow>,
    next_href: Option<String>,
    withdrawn: bool,
}

struct HistoryRow {
    title: String,
    page: String,
    window: Option<WindowDates>,
    status: &'static str,
    detail_href: String,
}

/// The announcements of one rule, one cursor page at a time.
pub(super) struct Records {
    pub name: String,
    pub zone: Zone,
    pub items: Vec<AnnouncementSummary>,
    pub next_cursor: Option<String>,
    /// Page titles by identifier.
    pub pages: HashMap<i64, String>,
}

pub(super) async fn records(
    state: &AdminState,
    actor: &StatusActor,
    rule: i64,
    cursor: Option<&str>,
    size: PageSize,
) -> Result<Records> {
    let scope = actor.scope();
    let repos = state.status_admin()?;
    let (name, zone) = announcement_rule(&state.store, scope, rule).await?;
    let announcements = repos
        .incidents
        .admin_announcements(
            &scope,
            &actor.incident_actor().authority,
            AnnouncementFilter::Maintenance(rule),
            AdminPagination {
                codec: &state.cursor_codec()?,
                size,
                cursor,
            },
            state.now(),
        )
        .await?;
    let pages = repos
        .pages
        .list(&scope)
        .await?
        .into_iter()
        .map(|page| (page.id, page.fields.title))
        .collect::<HashMap<_, _>>();
    Ok(Records {
        name,
        zone,
        items: announcements.items,
        next_cursor: announcements.next_cursor,
        pages,
    })
}

/// The message key of where an announced window stands.
pub(super) fn standing(window: Option<AnnouncedWindow>, now: i64) -> &'static str {
    match window {
        None => "maintenance_announcements.unavailable",
        Some(window) if window.starts_at > now => "maintenance_announcements.scheduled",
        Some(window) if window.ends_at <= now => "maintenance_announcements.completed",
        Some(_) => "maintenance_announcements.in_progress",
    }
}

pub(super) async fn history(
    state: &AdminState,
    actor: &StatusActor,
    rule: i64,
    query: HistoryQuery,
) -> Result<Response> {
    let ws = Workspace::new(state, actor, rule);
    let Records {
        name,
        zone,
        items,
        next_cursor,
        pages,
    } = records(state, actor, rule, query.cursor.as_deref(), PageSize::default()).await?;
    let now = state.now();
    let rows = items
        .into_iter()
        .map(|record| HistoryRow {
            title: record.name,
            page: pages.get(&record.page_id).cloned().unwrap_or_default(),
            window: record
                .window
                .and_then(|window| WindowDates::new(ws.locale, zone, window.starts_at, Some(window.ends_at))),
            status: standing(record.window, now),
            detail_href: format!("{}/{}", ws.base, record.id),
        })
        .collect();
    let next_href = next_cursor.map(|cursor| format!("{}/history?cursor={cursor}", ws.base));
    ws.render("maintenance_announcements.history", |shell| {
        html(
            StatusCode::OK,
            History {
                shell,
                name,
                calendar_href: &ws.calendar,
                create_href: ws.can_edit().then_some(ws.base.as_str()),
                rows,
                next_href,
                withdrawn: query.withdrawn,
            },
        )
    })
}
