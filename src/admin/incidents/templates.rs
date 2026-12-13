use super::forms::{self, DraftFields, Feedback, Mutation, OptionLabel};
use super::{query_url, selected_id, Screen};
use crate::http::admin::status_admin::{resource_problem, StatusActor, StatusForm};
use crate::http::admin::{AdminState, ApiProblem, AppShell, Permission};
use crate::store::incidents::{Command, Cursor, Impact, Template as IncidentTemplate, TemplateFields};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

const SCREEN: &str = "status_admin.incident_templates.v1";

#[derive(Default, Deserialize)]
pub(super) struct Selection {
    template: Option<String>,
    cursor: Option<String>,
    saved: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct TemplateForm {
    template: String,
    key: String,
    name: String,
    title: String,
    impact: Impact,
    body_markdown: String,
}

#[derive(Default)]
struct Fields {
    name: String,
    draft: DraftFields,
}

struct Row {
    name: String,
    impact: &'static str,
    href: String,
    current: bool,
}

#[derive(Template)]
#[template(path = "admin/incidents/templates.html")]
struct Templates<'a> {
    shell: AppShell<'a>,
    href: &'a str,
    rows: Vec<Row>,
    next: Option<String>,
    first: bool,
    editing: bool,
    template_field: String,
    editable: bool,
    use_href: Option<String>,
    fields: Fields,
    impacts: Vec<OptionLabel>,
    feedback: Feedback,
    saved: bool,
}

async fn load(screen: &Screen<'_>, template: Option<&str>) -> Result<Option<IncidentTemplate>, ApiProblem> {
    let repo = &screen.state.status_admin()?.incidents;
    let id = selected_id(template)?;
    match id {
        Some(id) => repo.admin_template(&screen.actor.scope(), &screen.actor.incident_actor().authority, id).await.map(Some),
        None => Ok(None),
    }
}

async fn render(
    screen: &Screen<'_>, selection: Selection, selected: Option<i64>, fields: Fields, feedback: Feedback,
) -> Result<Response, ApiProblem> {
    let admin = screen.state.status_admin()?;
    let scope = screen.actor.scope();
    let authority = screen.actor.incident_actor().authority;
    let codec = screen.state.cursor_codec()?;
    let before = selection.cursor.as_deref().map(|cursor| codec.decode(scope, SCREEN, &[], cursor)).transpose()?;
    let result = admin.incidents.templates(&scope, &authority, Cursor { before, limit: Some(25) }).await.map_err(resource_problem)?;
    let next = result.next_cursor.map(|id| codec.encode(scope, SCREEN, &[], &id).map(|cursor| query_url(&screen.templates, [("cursor", cursor)]))).transpose()?;
    let rows = result.items.into_iter().map(|template| {
        let mut pairs = vec![("template", template.id.to_string())];
        if let Some(cursor) = &selection.cursor { pairs.push(("cursor", cursor.clone())); }
        Row { name: template.fields.name, impact: forms::impact_key(template.fields.impact),
            href: format!("{}#template-editor", query_url(&screen.templates, pairs)), current: selected == Some(template.id) }
    }).collect();
    let use_href = if screen.editable() && !admin.pages.list(&scope).await.map_err(resource_problem)?.is_empty() {
        selected.map(|id| query_url(&format!("{}/new", screen.list), [("template", id.to_string())]))
    } else { None };
    screen.render(screen.text("incidents.templates.title"), false, feedback.status(), |shell| Templates {
        shell, href: &screen.templates, rows, next, first: before.is_none(), editing: selected.is_some(),
        template_field: selected.map(|id| id.to_string()).unwrap_or_default(), editable: screen.editable(), use_href,
        impacts: forms::impact_choices(fields.draft.impact), fields, feedback, saved: selection.saved.unwrap_or(false),
    }.render())
}

pub(super) async fn show(
    State(state): State<AdminState>, actor: StatusActor, RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let selection: Selection = super::parse_query(query.as_deref())?;
    let screen = Screen::new(&state, &actor)?;
    let template = load(&screen, selection.template.as_deref()).await?;
    let (selected, fields) = template.map_or_else(|| (None, Fields::default()), |template| (Some(template.id),
        Fields { name: template.fields.name, draft: DraftFields { title: template.fields.title, impact: template.fields.impact,
            body_markdown: template.fields.body_markdown, ..DraftFields::default() } }));
    render(&screen, selection, selected, fields, Feedback::default()).await
}

pub(super) async fn save(
    State(state): State<AdminState>, StatusForm { actor, form }: StatusForm<TemplateForm>,
) -> Result<Response, ApiProblem> {
    submit(&state, &actor, form, false).await
}

pub(super) async fn preview(
    State(state): State<AdminState>, StatusForm { actor, form }: StatusForm<TemplateForm>,
) -> Result<Response, ApiProblem> {
    submit(&state, &actor, form, true).await
}

async fn submit(state: &AdminState, actor: &StatusActor, form: TemplateForm, preview: bool) -> Result<Response, ApiProblem> {
    let screen = Screen::new(state, actor)?;
    let template = load(&screen, Some(&form.template)).await?;
    let selected = template.map(|template| template.id);
    actor.actor().require(Permission::ManageIncidents)?;
    let feedback = if preview {
        Feedback::preview(&form.body_markdown)?
    } else {
        let fields = TemplateFields { name: form.name.clone(), title: form.title.clone(), impact: form.impact, body_markdown: form.body_markdown.clone() };
        let command = match selected { Some(id) => Command::EditTemplate(id, fields), None => Command::CreateTemplate(fields) };
        match forms::execute(&screen, command, &form.key).await? {
            Mutation::Committed(value) => return Ok(Redirect::to(&query_url(&screen.templates, [("template", Mutation::id(&value)?.to_string()), ("saved", "true".to_owned())])).into_response()),
            Mutation::Rejected(feedback) => feedback,
        }
    };
    let fields = Fields { name: form.name, draft: DraftFields { title: form.title, impact: form.impact, body_markdown: form.body_markdown, key: form.key } };
    render(&screen, Selection::default(), selected, fields, feedback).await
}
