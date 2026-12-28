use super::forms::{self, ComponentChoice, ComponentFields, Feedback, KeyForm, MessageForm, Mutation, OptionLabel};
use super::{form_key, page_title, paths, query_url, Screen};
use crate::http::admin::status_admin::{resource_problem, DisplayDate, StatusActor, StatusFeature, StatusForm};
use crate::http::admin::{AdminState, ApiProblem, AppShell, Permission};
use crate::store::incidents::{preview_text, AddUpdate, AffectedComponent, Command, Cursor, EditIncident, Impact, Incident, IncidentStatus};
use crate::store::pages::{Component, Lifecycle, Page};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

const TIMELINE: &str = "status_admin.incidents.timeline.v1";

#[derive(Default, Deserialize)]
pub(super) struct DetailQuery {
    cursor: Option<String>,
    notice: Option<Notice>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice { Created, Edited, Updated, Published, Resolved }

impl Notice {
    fn name(self) -> &'static str {
        match self { Self::Created => "created", Self::Edited => "edited", Self::Updated => "updated", Self::Published => "published", Self::Resolved => "resolved" }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Created => "incidents.notice.created", Self::Edited => "incidents.notice.edited",
            Self::Updated => "incidents.notice.updated", Self::Published => "incidents.notice.published",
            Self::Resolved => "incidents.notice.resolved",
        }
    }
}

#[derive(Deserialize)]
pub(super) struct EditForm {
    key: String,
    title: String,
    impact: Impact,
    #[serde(flatten)]
    components: ComponentFields,
}

#[derive(Deserialize)]
pub(super) struct UpdateForm {
    key: String,
    status: IncidentStatus,
    body_markdown: String,
}

struct EditValues { title: String, impact: Impact, affected: Vec<AffectedComponent>, key: String }

#[derive(Default)]
enum Input {
    #[default]
    Initial,
    Edit(EditValues),
    Update(UpdateForm),
    Publish(KeyForm),
    Resolve(MessageForm),
}

struct Context {
    incident: Incident,
    page: Page,
    components: Vec<Component>,
    href: String,
}

struct TimelineEntry { state: &'static str, text: String, time: DisplayDate }

#[derive(Template)]
#[template(path = "admin/incidents/detail.html")]
struct Detail<'a> {
    shell: AppShell<'a>,
    href: &'a str,
    incident: &'a Incident,
    page: &'a str,
    page_href: Option<String>,
    public_url: Option<String>,
    destination: String,
    impact: &'static str,
    state: &'static str,
    tone: &'static str,
    zone: String,
    timeline: Vec<TimelineEntry>,
    older: Option<String>,
    latest: bool,
    components: Vec<ComponentChoice<'a>>,
    has_affected: bool,
    published_at: Option<DisplayDate>,
    resolved: bool,
    can_edit: bool,
    can_publish: bool,
    publish_key: String,
    can_update: bool,
    update: UpdateForm,
    update_states: Vec<OptionLabel>,
    resolution: MessageForm,
    resolution_open: bool,
    edit: EditValues,
    edit_open: bool,
    edit_impacts: Vec<OptionLabel>,
    edit_components: Vec<ComponentChoice<'a>>,
    feedback: Feedback,
    notice: Option<&'static str>,
}

impl Context {
    async fn load(screen: &Screen<'_>, id: i64) -> Result<Self, ApiProblem> {
        let admin = screen.state.status_admin()?;
        let scope = screen.actor.scope();
        let authority = screen.actor.incident_actor().authority;
        let incident = admin.incidents.get(&scope, &authority, id, screen.state.now()).await.map_err(resource_problem)?;
        let page = admin.pages.get(&scope, incident.page_id).await.map_err(resource_problem)?;
        let components = admin.pages.list_components(&scope, page.id).await.map_err(resource_problem)?;
        Ok(Self { incident, page, components, href: paths::incident(screen.slug, id) })
    }

    async fn render(&self, screen: &Screen<'_>, query: DetailQuery, input: Input, feedback: Feedback) -> Result<Response, ApiProblem> {
        let admin = screen.state.status_admin()?;
        let scope = screen.actor.scope();
        let authority = screen.actor.incident_actor().authority;
        let codec = screen.state.cursor_codec()?;
        let filters = self.incident.id.to_be_bytes();
        let before = query.cursor.as_deref().map(|cursor| codec.decode(scope, TIMELINE, &filters, cursor)).transpose()?;
        let updates = admin.incidents.updates(&scope, &authority, self.incident.id, Cursor { before, limit: Some(50) })
            .await.map_err(resource_problem)?;
        let older = updates.next_cursor.map(|id| codec.encode(scope, TIMELINE, &filters, &id)
            .map(|cursor| query_url(&self.href, [("cursor", cursor)]))).transpose()?;
        let timeline = updates.items.into_iter().map(|update| Ok(TimelineEntry {
            state: forms::status_key(update.status), text: preview_text(&update.body_markdown).map_err(resource_problem)?,
            time: screen.time(update.display_at, screen.zone),
        })).collect::<Result<Vec<_>, ApiProblem>>()?;
        let published_at = self.incident.published_at.map(|time| screen.time(time, screen.zone));
        let resolved = self.incident.status == IncidentStatus::Resolved;
        let can_edit = screen.editable() && !resolved;
        let can_update = can_edit && published_at.is_some();
        let components = ComponentChoice::list(&self.components, &self.incident.components);
        let can_publish = self.page.lifecycle == Lifecycle::Published && components.iter().all(|row| !row.checked || row.published);
        let public_url = published_at.as_ref().and_then(|_| admin.published_page_url(&self.page)).map(|mut url| {
            let mut segments = url.path_segments_mut().expect("verified status path origin");
            segments.pop_if_empty().push("incidents").push(&self.incident.public_id);
            drop(segments);
            url.to_string()
        });
        let (state, tone) = if published_at.is_none() { ("incidents.state.draft", "paused") }
            else { (forms::status_key(self.incident.status), if resolved { "up" } else { "pending" }) };
        let mut edit = EditValues { title: self.incident.name.clone(), impact: self.incident.impact,
            affected: self.incident.components.clone(), key: form_key() };
        let mut update = UpdateForm { key: form_key(), status: self.incident.status, body_markdown: String::new() };
        let mut resolution = MessageForm { key: form_key(), body_markdown: String::new() };
        let mut publish_key = form_key();
        let edit_open = matches!(input, Input::Edit(_));
        let resolution_open = matches!(input, Input::Resolve(_));
        match input {
            Input::Initial => {}, Input::Edit(values) => edit = values, Input::Update(values) => update = values,
            Input::Publish(values) => publish_key = values.key, Input::Resolve(values) => resolution = values,
        }
        screen.render(&self.incident.name, false, feedback.status(), |shell| Detail {
            shell, href: &self.href, incident: &self.incident, page: page_title(&self.page),
            page_href: StatusFeature::Pages.is_available(screen.state).then(|| paths::page_edit(screen.slug, self.page.id)),
            public_url, destination: admin.page_path_url(&self.page).to_string(), impact: forms::impact_key(self.incident.impact),
            state, tone, zone: screen.zone.to_string(), timeline, older, latest: before.is_none(),
            has_affected: !self.incident.components.is_empty(), components, published_at, resolved,
            can_edit, can_publish, publish_key, can_update,
            update_states: forms::update_choices(self.incident.status, update.status), update, resolution, resolution_open,
            edit_impacts: forms::impact_choices(edit.impact), edit_components: ComponentChoice::list(&self.components, &edit.affected),
            edit, edit_open, feedback, notice: query.notice.map(Notice::label),
        }.render())
    }

    async fn mutate(&self, screen: &Screen<'_>, command: Command, key: &str) -> Result<Option<Feedback>, ApiProblem> {
        match forms::execute(screen, command, key).await? {
            Mutation::Committed(_) => Ok(None),
            Mutation::Rejected(feedback) => Ok(Some(feedback)),
        }
    }

    async fn finish(&self, screen: &Screen<'_>, result: Option<Feedback>, input: Input, notice: Notice) -> Result<Response, ApiProblem> {
        match result {
            Some(feedback) => {
                let current = Self::load(screen, self.incident.id).await?;
                current.render(screen, DetailQuery::default(), input, feedback).await
            }
            None => Ok(Redirect::to(&query_url(&self.href, [("notice", notice.name().to_owned())])).into_response()),
        }
    }
}

pub(super) async fn show(
    State(state): State<AdminState>, actor: StatusActor, Path((_, id)): Path<(String, i64)>, RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let query: DetailQuery = super::parse_query(query.as_deref())?;
    let screen = Screen::new(&state, &actor)?;
    Context::load(&screen, id).await?.render(&screen, query, Input::Initial, Feedback::default()).await
}

pub(super) async fn edit(
    State(state): State<AdminState>, Path((_, id)): Path<(String, i64)>, StatusForm { actor, form }: StatusForm<EditForm>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, id).await?;
    let affected = forms::affected(&form.components, &context.components)?;
    let command = Command::Edit(id, EditIncident { name: Some(form.title.clone()), impact: Some(form.impact), components: Some(affected.clone()) });
    let result = context.mutate(&screen, command, &form.key).await?;
    let input = Input::Edit(EditValues { title: form.title, impact: form.impact, affected, key: form.key });
    context.finish(&screen, result, input, Notice::Edited).await
}

pub(super) async fn publish(
    State(state): State<AdminState>, Path((_, id)): Path<(String, i64)>, StatusForm { actor, form }: StatusForm<KeyForm>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, id).await?;
    let result = context.mutate(&screen, Command::Publish(id), &form.key).await?;
    context.finish(&screen, result, Input::Publish(form), Notice::Published).await
}

pub(super) async fn resolve(
    State(state): State<AdminState>, Path((_, id)): Path<(String, i64)>, StatusForm { actor, form }: StatusForm<MessageForm>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, id).await?;
    let command = Command::Resolve(id, form.body_markdown.clone());
    let result = context.mutate(&screen, command, &form.key).await?;
    context.finish(&screen, result, Input::Resolve(form), Notice::Resolved).await
}

pub(super) async fn update(
    State(state): State<AdminState>, Path((_, id)): Path<(String, i64)>, StatusForm { actor, form }: StatusForm<UpdateForm>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, id).await?;
    let command = Command::PostUpdate(id, AddUpdate { status: form.status, body_markdown: form.body_markdown.clone() });
    let result = context.mutate(&screen, command, &form.key).await?;
    context.finish(&screen, result, Input::Update(form), Notice::Updated).await
}

pub(super) async fn preview(
    State(state): State<AdminState>, Path((_, id)): Path<(String, i64)>, StatusForm { actor, form }: StatusForm<UpdateForm>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, id).await?;
    actor.actor().require(Permission::ManageIncidents)?;
    let feedback = Feedback::preview(&form.body_markdown)?;
    context.render(&screen, DetailQuery::default(), Input::Update(form), feedback).await
}
