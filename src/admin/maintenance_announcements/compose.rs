use super::{resource_id, ApiProblem, Result, StatusActor};
use crate::error::Error;
use crate::http::admin::access::random_secret;
use crate::http::admin::maintenance::{
    announcement_calendar, page_occurrence, AnnouncementCalendar, PageTarget, Window,
};
use crate::http::admin::AdminState;
use crate::store::incidents::{preview_text, AnnounceMaintenance, Announcement, Command};
use crate::store::pages::{Component, Lifecycle, Page};
use aws_lc_rs::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Default, Deserialize)]
pub(super) struct Selection {
    pub page_id: Option<String>,
    pub occurrence: Option<String>,
    pub after: Option<i64>,
    #[serde(default)]
    pub published: bool,
}

#[derive(Default)]
pub(super) struct Form {
    pub page_id: Option<i64>,
    pub occurrence: String,
    pub title: String,
    pub markdown: String,
    pub components: Vec<i64>,
    pub notify_subscribers: Option<bool>,
    pub reminder_hours: Option<u32>,
}

impl Form {
    pub fn parse(fields: &[(String, String)]) -> Result<Self> {
        Ok(Self {
            page_id: Some(resource_id(field(fields, "page_id")?.unwrap_or_default())?),
            occurrence: field(fields, "occurrence")?.unwrap_or_default().into(),
            title: field(fields, "title")?.unwrap_or_default().into(),
            markdown: field(fields, "body_markdown")?.unwrap_or_default().into(),
            components: fields
                .iter()
                .filter(|(key, _)| key == "component")
                .map(|(_, value)| resource_id(value))
                .collect::<Result<_>>()?,
            ..Self::default()
        })
    }
}

pub(super) fn field<'a>(fields: &'a [(String, String)], name: &str) -> Result<Option<&'a str>> {
    let mut values = fields.iter().filter(|(key, _)| key == name);
    let value = values.next().map(|(_, value)| value.as_str());
    if values.next().is_some() {
        return Err(ApiProblem::bad_request("invalid_form"));
    }
    Ok(value)
}

pub(super) struct Composer {
    pub rule: i64,
    pub notice: Option<i64>,
    pub calendar: AnnouncementCalendar,
    pub pages: Vec<Page>,
    pub page: Option<Page>,
    pub components: Vec<Component>,
    pub form: Form,
    pub window: Option<Window>,
    pub after: Option<i64>,
    pub published: bool,
    pub email_subscriptions: bool,
}

impl Composer {
    pub async fn open(
        state: &AdminState,
        actor: &StatusActor,
        rule: i64,
        notice: Option<Announcement>,
        selection: Selection,
    ) -> Result<Self> {
        let form = Form {
            page_id: selection.page_id.as_deref().map(resource_id).transpose()?,
            occurrence: selection.occurrence.unwrap_or_default(),
            ..Form::default()
        };
        let published = selection.published && notice.is_some();
        let mut composer = Self::load(state, actor, rule, notice, form, selection.after, false).await?;
        composer.published = published;
        Ok(composer)
    }

    pub async fn submitted(
        state: &AdminState,
        actor: &StatusActor,
        rule: i64,
        notice: Option<Announcement>,
        form: Form,
    ) -> Result<Self> {
        Self::load(state, actor, rule, notice, form, None, true).await
    }

    async fn load(
        state: &AdminState,
        actor: &StatusActor,
        rule: i64,
        notice: Option<Announcement>,
        mut form: Form,
        after: Option<i64>,
        submitted: bool,
    ) -> Result<Self> {
        let scope = actor.scope();
        let repo = &state.status_admin()?.pages;
        let starts = occurrence_start(&form.occurrence);
        let original_start = notice.as_ref().and_then(|record| occurrence_start(&record.occurrence));
        let calendar = announcement_calendar(state, scope, rule, starts.or(original_start), after).await?;
        let pages = repo
            .list(&scope)
            .await?
            .into_iter()
            .filter(|page| calendar.coverage.contains_key(&page.id) && page.lifecycle == Lifecycle::Published)
            .collect::<Vec<_>>();
        let original_page = notice.as_ref().map(|record| record.page_id);
        let page_id = form
            .page_id
            .or(original_page)
            .or_else(|| pages.first().map(|page| page.id));
        let page = match page_id {
            Some(id) => Some(repo.get(&scope, id).await?),
            None => None,
        };
        let mut components = if let Some(page) = &page {
            repo.list_components(&scope, page.id).await?
        } else {
            Vec::new()
        };
        let eligible = |component: &Component| {
            let Some(monitor) = component.fields.monitor_id else {
                return false;
            };
            component.fields.published
                && page.as_ref().is_some_and(|page| {
                    page.lifecycle == Lifecycle::Published
                        && calendar
                            .coverage
                            .get(&page.id)
                            .is_some_and(|covered| covered.contains(&monitor))
                })
        };
        components.retain(eligible);
        if submitted {
            if page.as_ref().is_none_or(|page| page.lifecycle != Lifecycle::Published)
                || form
                    .components
                    .iter()
                    .any(|id| !components.iter().any(|component| component.id == *id))
                || notice
                    .as_ref()
                    .is_some_and(|record| Some(record.page_id) != form.page_id || record.occurrence != form.occurrence)
            {
                return Err(ApiProblem::not_found());
            }
        } else if let Some(record) = &notice {
            if form.page_id.is_some_and(|id| id != record.page_id)
                || starts.is_some_and(|start| Some(start) != original_start)
            {
                return Err(ApiProblem::not_found());
            }
            form.occurrence.clone_from(&record.occurrence);
            form.title.clone_from(&record.name);
            form.markdown.clone_from(&record.body_markdown);
            form.components.clone_from(&record.component_ids);
            form.notify_subscribers = Some(record.notify_subscribers);
            form.reminder_hours = record.reminder_hours;
        } else {
            if page.as_ref().is_some_and(|page| page.lifecycle != Lifecycle::Published) {
                return Err(ApiProblem::not_found());
            }
            form.title.clone_from(&calendar.name);
        }
        form.page_id = page_id;
        let email_subscriptions = match page_id {
            Some(id) => {
                state
                    .store
                    .read(move |conn| crate::store::pages::email_enabled_in(&scope, conn, id))
                    .await?
            }
            None => false,
        };
        let window = if form.occurrence.is_empty() && !submitted && notice.is_none() {
            calendar.upcoming.first().copied()
        } else {
            calendar.selected
        };
        if let Some(window) = window {
            form.occurrence = window.starts_at.to_string();
        }
        Ok(Self {
            rule,
            notice: notice.map(|record| record.id),
            calendar,
            pages,
            page,
            components,
            form,
            window,
            after,
            published: false,
            email_subscriptions,
        })
    }

    /// The upcoming windows, led by the selected one when it lies beyond them.
    pub fn windows(&self, now: i64) -> Vec<Window> {
        let mut windows = self.calendar.upcoming.clone();
        if let Some(window) = self.window.filter(|window| window.starts_at > now) {
            if !windows.contains(&window) {
                windows.insert(0, window);
            }
        }
        windows
    }

    pub fn future(&self, now: i64) -> bool {
        self.window.is_some_and(|window| window.starts_at > now)
    }

    /// The message key saying why nothing can be announced or changed.
    pub fn blocker(&self, now: i64) -> Option<&'static str> {
        if !self.future(now) && (self.calendar.upcoming.is_empty() || self.notice.is_some()) {
            Some(if self.notice.is_some() {
                "maintenance_announcements.edit_unavailable"
            } else {
                "maintenance_announcements.no_occurrences"
            })
        } else if self.pages.is_empty() {
            Some("maintenance_announcements.no_pages")
        } else if self.components.is_empty() {
            Some("maintenance_announcements.no_components")
        } else {
            None
        }
    }

    pub async fn review(
        &self,
        state: &AdminState,
        actor: &StatusActor,
    ) -> Result<std::result::Result<Review, Invalid>> {
        let Some(window) = self.window.filter(|window| window.starts_at > state.now()) else {
            return Ok(Err(Invalid::Occurrence));
        };
        let form = &self.form;
        let unique: HashSet<_> = form.components.iter().copied().collect();
        if unique.is_empty() || unique.len() != form.components.len() {
            return Ok(Err(Invalid::Components));
        }
        let page_id = form.page_id.ok_or_else(ApiProblem::not_found)?;
        let scope = actor.scope();
        let maintenance_id = self.rule;
        let occurrence = form.occurrence.clone();
        let monitor_ids = self
            .components
            .iter()
            .filter(|component| unique.contains(&component.id))
            .filter_map(|component| component.fields.monitor_id)
            .collect::<Vec<_>>();
        let current = state
            .store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                page_occurrence(
                    scope,
                    &tx,
                    PageTarget {
                        maintenance_id,
                        occurrence: &occurrence,
                        published_monitor_ids: &monitor_ids,
                    },
                )
            })
            .await;
        match current {
            Ok(current) if current == window => {}
            Ok(_) | Err(Error::NotFound) => return Ok(Err(Invalid::Occurrence)),
            Err(error) => return Err(error.into()),
        }
        if form.title.trim().is_empty() || form.title.len() > 200 || form.title.chars().any(char::is_control) {
            return Ok(Err(Invalid::Title));
        }
        if form.reminder_hours == Some(0) || form.reminder_hours.is_some() && form.notify_subscribers != Some(true) {
            return Ok(Err(Invalid::Reminder));
        }
        let Ok(text) = preview_text(&form.markdown) else {
            return Ok(Err(Invalid::Markdown));
        };
        let mut component_ids = form.components.clone();
        component_ids.sort_unstable();
        let command = Command::Announce(
            self.rule,
            AnnounceMaintenance {
                page_id,
                occurrence: form.occurrence.clone(),
                name: form.title.clone(),
                body_markdown: form.markdown.clone(),
                component_ids,
                notify_subscribers: form.notify_subscribers,
                reminder_hours: form.reminder_hours,
            },
        );
        let encoded = serde_json::to_vec(&command).map_err(|_| ApiProblem::internal())?;
        let fingerprint = digest(&SHA256, &encoded)
            .as_ref()
            .try_into()
            .map_err(|_| ApiProblem::internal())?;
        Ok(Ok(Review {
            text,
            command,
            window,
            fingerprint,
            announcement: self.notice,
        }))
    }
}

fn occurrence_start(value: &str) -> Option<i64> {
    value.parse::<i64>().ok().filter(|&start| start.to_string() == value)
}

#[derive(Clone, Copy)]
pub(super) enum Invalid {
    Occurrence,
    Components,
    Title,
    Markdown,
    Reminder,
    ReviewChanged,
    Command,
}

impl Invalid {
    pub fn message(self) -> &'static str {
        match self {
            Self::Occurrence => "maintenance_announcements.error_occurrence",
            Self::Components => "maintenance_announcements.error_components",
            Self::Title => "maintenance_announcements.error_title",
            Self::Markdown => "maintenance_announcements.error_markdown",
            Self::Reminder => "maintenance_announcements.error_reminder",
            Self::ReviewChanged => "maintenance_announcements.error_review_changed",
            Self::Command => "maintenance_announcements.error_command",
        }
    }
}

const REVIEW: &str = "status_admin.maintenance_announcement_review.v1";

pub(super) struct Review {
    pub text: String,
    pub command: Command,
    pub window: Window,
    pub announcement: Option<i64>,
    fingerprint: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct Confirmation {
    fingerprint: [u8; 32],
    end: Option<i64>,
    announcement: Option<i64>,
    key: String,
}

impl Review {
    pub fn seal(&self, state: &AdminState, actor: &StatusActor) -> Result<String> {
        let key = random_secret("")?;
        state.cursor_codec()?.encode(
            actor.scope(),
            REVIEW,
            actor.incident_actor().id.as_bytes(),
            &Confirmation {
                fingerprint: self.fingerprint,
                end: self.window.ends_at,
                announcement: self.announcement,
                key: key.expose().to_owned(),
            },
        )
    }

    pub fn confirmed_key(
        &self,
        state: &AdminState,
        actor: &StatusActor,
        token: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(token) = token else { return Ok(None) };
        let codec = state.cursor_codec()?;
        let confirmation =
            codec.decode::<Confirmation>(actor.scope(), REVIEW, actor.incident_actor().id.as_bytes(), token);
        Ok(confirmation
            .ok()
            .filter(|review| {
                review.fingerprint == self.fingerprint
                    && review.end == self.window.ends_at
                    && review.announcement == self.announcement
            })
            .map(|review| review.key))
    }
}
