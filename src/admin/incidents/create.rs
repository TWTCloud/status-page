use super::forms::{self, ComponentChoice, ComponentFields, DraftFields, Feedback, Mutation, OptionLabel};
use super::{page_title, paths, selected_id, Screen};
use crate::http::admin::status_admin::{resource_problem, StatusActor, StatusForm};
use crate::http::admin::{AdminState, ApiProblem, AppShell, Permission};
use crate::store::incidents::{AffectedComponent, Command, CreateIncident, Cursor, Impact, Template as IncidentTemplate};
use crate::store::pages::{Component, Page};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Selection {
    page: Option<String>,
    template: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct DraftForm {
    page: i64,
    template: String,
    key: String,
    title: String,
    impact: Impact,
    body_markdown: String,
    #[serde(flatten)]
    components: ComponentFields,
}

#[derive(Template)]
#[template(path = "admin/incidents/create.html")]
struct Create<'a> {
    shell: AppShell<'a>,
    action: String,
    list: &'a str,
    templates_url: &'a str,
    pages: &'a [Page],
    page_id: i64,
    destination: &'a str,
    templates: Vec<IncidentTemplate>,
    selected_template: i64,
    template_field: String,
    fields: DraftFields,
    impacts: Vec<OptionLabel>,
    components: Vec<ComponentChoice<'a>>,
    feedback: Feedback,
}

struct Context {
    pages: Vec<Page>,
    page_id: i64,
    template: Option<IncidentTemplate>,
    components: Vec<Component>,
}

impl Context {
    async fn load(screen: &Screen<'_>, page: Option<i64>, template: Option<i64>) -> Result<Self, ApiProblem> {
        let admin = screen.state.status_admin()?;
        let scope = screen.actor.scope();
        let pages = admin.pages.list(&scope).await.map_err(resource_problem)?;
        let page_id = match page {
            Some(id) if pages.iter().any(|page| page.id == id) => id,
            Some(_) => return Err(ApiProblem::not_found()),
            None => pages.first().ok_or_else(ApiProblem::not_found)?.id,
        };
        let authority = screen.actor.incident_actor().authority;
        let template = match template {
            Some(id) => Some(admin.incidents.admin_template(&scope, &authority, id).await?),
            None => None,
        };
        let components = admin.pages.list_components(&scope, page_id).await.map_err(resource_problem)?;
        Ok(Self { pages, page_id, template, components })
    }

    async fn render(
        self, screen: &Screen<'_>, fields: DraftFields, affected: &[AffectedComponent], feedback: Feedback,
    ) -> Result<Response, ApiProblem> {
        let repo = &screen.state.status_admin()?.incidents;
        let mut templates = repo.templates(&screen.actor.scope(), &screen.actor.incident_actor().authority,
            Cursor { before: None, limit: Some(100) }).await.map_err(resource_problem)?.items;
        let selected_template = self.template.as_ref().map_or(0, |template| template.id);
        if let Some(template) = self.template.filter(|template| !templates.iter().any(|item| item.id == template.id)) {
            templates.push(template);
        }
        let title = screen.text("incidents.create.title");
        let destination = self.pages.iter().find(|page| page.id == self.page_id).map(page_title)
            .ok_or_else(ApiProblem::not_found)?;
        screen.render(title, false, feedback.status(), |shell| Create {
            shell, action: format!("{}/new", screen.list), list: &screen.list, templates_url: &screen.templates,
            pages: &self.pages, page_id: self.page_id, destination, templates, selected_template,
            template_field: if selected_template == 0 { String::new() } else { selected_template.to_string() },
            impacts: forms::impact_choices(fields.impact), fields,
            components: ComponentChoice::list(&self.components, affected), feedback,
        }.render())
    }
}

pub(super) async fn show(
    State(state): State<AdminState>, actor: StatusActor, RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let selection: Selection = super::parse_query(query.as_deref())?;
    let screen = Screen::new(&state, &actor)?;
    let context = Context::load(&screen, selected_id(selection.page.as_deref())?, selected_id(selection.template.as_deref())?).await?;
    actor.actor().require(Permission::ManageIncidents)?;
    let mut fields = DraftFields::default();
    if let Some(template) = &context.template {
        fields.title.clone_from(&template.fields.title);
        fields.impact = template.fields.impact;
        fields.body_markdown.clone_from(&template.fields.body_markdown);
    }
    context.render(&screen, fields, &[], Feedback::default()).await
}

pub(super) async fn save(
    State(state): State<AdminState>, StatusForm { actor, form }: StatusForm<DraftForm>,
) -> Result<Response, ApiProblem> {
    submit(&state, &actor, form, false).await
}

pub(super) async fn preview(
    State(state): State<AdminState>, StatusForm { actor, form }: StatusForm<DraftForm>,
) -> Result<Response, ApiProblem> {
    submit(&state, &actor, form, true).await
}

async fn submit(state: &AdminState, actor: &StatusActor, form: DraftForm, preview: bool) -> Result<Response, ApiProblem> {
    let screen = Screen::new(state, actor)?;
    let template_id = selected_id(Some(&form.template))?;
    let context = Context::load(&screen, Some(form.page), template_id).await?;
    let affected = forms::affected(&form.components, &context.components)?;
    actor.actor().require(Permission::ManageIncidents)?;
    let feedback = if preview {
        Feedback::preview(&form.body_markdown)?
    } else {
        let command = Command::Create(CreateIncident { page_id: form.page, template_id, name: Some(form.title.clone()),
            impact: Some(form.impact), body_markdown: Some(form.body_markdown.clone()), components: affected.clone() });
        match forms::execute(&screen, command, &form.key).await? {
            Mutation::Committed(value) => return Ok(Redirect::to(&format!("{}?notice=created", paths::incident(screen.slug, Mutation::id(&value)?))).into_response()),
            Mutation::Rejected(feedback) => feedback,
        }
    };
    let fields = DraftFields { title: form.title, impact: form.impact, body_markdown: form.body_markdown, key: form.key };
    context.render(&screen, fields, &affected, feedback).await
}
