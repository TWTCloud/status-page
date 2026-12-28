use super::{
    base, repo, ComponentForm, GroupForm, ItemKind, LayoutQuery, Notice, OverrideForm, Panel, WebResult, STATUSES,
};
use crate::http::admin::status_admin::{paths, resource_problem, StatusActor, StatusFeature, StatusNavigation, StatusSection};
use crate::error::Error;
use crate::http::admin::{AdminState, ApiProblem, AppShell, Locale, NavigationLink, Permission, Shell, REGISTERED_FEATURES};
use crate::store::pages::{AdminLayout, Component, ComponentStatus, LayoutSource, Lifecycle, PageGroup, OVERRIDE_REASON_MAX, STALE_LAYOUT};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use std::collections::{BTreeMap, HashMap};

pub(super) enum Draft {
    Group(Option<i64>, GroupForm),
    Component(Option<i64>, ComponentForm),
    Override(i64, OverrideForm),
    Order,
}

pub(super) struct Problem {
    status: StatusCode,
    key: &'static str,
    field: &'static str,
    draft: Draft,
}

pub(super) async fn reject(
    state: &AdminState, actor: &StatusActor, page: i64, error: Error, draft: Draft,
) -> WebResult {
    let (status, key, field) = match error {
        STALE_LAYOUT => (StatusCode::CONFLICT, "page_layout.error.stale", ""),
        Error::Validation(fields) => {
            let field = fields.first().map_or("", |field| field.field);
            let (key, target) = match field {
                "monitor_id" => ("page_layout.error.source", "component-monitor"),
                "component.name" => ("page_layout.error.name", "component-name"),
                "group.name" if matches!(draft, Draft::Group(..)) => (
                    "page_layout.error.name", "group-name",
                ),
                "group.name" => ("page_layout.error.group_name", "component-group"),
                "latency_threshold_ms" => ("page_layout.error.latency", "component-latency"),
                "status" => ("page_layout.error.status", "override-status"),
                "reason" => ("page_layout.error.reason", "override-reason"),
                _ => ("page_layout.error.invalid", ""),
            };
            (StatusCode::UNPROCESSABLE_ENTITY, key, target)
        }
        error => return Err(resource_problem(error)),
    };
    render(state, actor, page, LayoutQuery::default(), Some(Problem { status, key, field, draft })).await
}

pub(super) async fn confirm_publication(
    state: &AdminState, actor: &StatusActor, page: i64, id: Option<i64>, form: ComponentForm,
) -> WebResult {
    let key = if form.published.is_some() {
        "page_layout.confirm.publish"
    } else {
        "page_layout.confirm.hide"
    };
    let problem = Problem { status: StatusCode::OK, key, field: "", draft: Draft::Component(id, form) };
    render(state, actor, page, LayoutQuery::default(), Some(problem)).await
}

struct Choice {
    id: String,
    label: String,
}

struct MoveControls {
    action: String,
    label_up: String,
    label_down: String,
    up: bool,
    down: bool,
}

struct ComponentRow {
    id: i64,
    name: String,
    source: String,
    published: bool,
    status: &'static str,
    tone: &'static str,
    forced: bool,
    reason: String,
    order: MoveControls,
}

struct GroupRow {
    id: i64,
    name: String,
    description: String,
    components: Vec<ComponentRow>,
    order: Option<MoveControls>,
    edit: GroupForm,
    editing: bool,
}

struct ComponentEditor {
    id: Option<i64>,
    action: String,
    form: ComponentForm,
    confirm: bool,
}

struct OverrideEditor {
    id: String,
    name: String,
    current: &'static str,
    forced: bool,
    status: String,
    reason: String,
}

struct Confirmation {
    action: String,
    name: String,
}

struct StatusChoice {
    code: &'static str,
    label: &'static str,
}

struct Feedback {
    text: String,
    focus: String,
}

#[derive(Template)]
#[template(path = "admin/page_layout/index.html")]
struct Screen<'a> {
    shell: AppShell<'a>,
    base: String,
    page_title: String,
    settings: Option<String>,
    incidents: Option<String>,
    published: bool,
    can_manage: bool,
    revision: i64,
    groups: Vec<GroupRow>,
    ungrouped: GroupRow,
    source_choices: Vec<Choice>,
    group_choices: Vec<Choice>,
    component_choices: Vec<Choice>,
    statuses: Vec<StatusChoice>,
    component_editor: ComponentEditor,
    group_form: GroupForm,
    creating_group: bool,
    override_editor: Option<OverrideEditor>,
    override_reason_max: usize,
    delete_group: Option<Confirmation>,
    delete_component: Option<Confirmation>,
    feedback: Option<Feedback>,
    problem: Option<(&'static str, String, StatusCode)>,
}

pub(super) async fn render(
    state: &AdminState, actor: &StatusActor, page_id: i64, query: LayoutQuery, problem: Option<Problem>,
) -> WebResult {
    let layout = repo(state)?.admin_layout(&actor.scope(), page_id).await.map_err(resource_problem)?;
    let account = actor.actor().session().ok_or_else(ApiProblem::unauthorized)?;
    let locale = account.locale;
    let org = actor.actor().organisation();
    let navigation = StatusNavigation::new(state, actor.actor(), locale, Some(StatusSection::Pages));
    let base = base(actor, page_id);
    let title = locale.text("page_layout.title");
    let page_title = if layout.page.fields.title.trim().is_empty() {
        &layout.page.fields.slug
    } else {
        &layout.page.fields.title
    };
    let has_account = REGISTERED_FEATURES.contains(&"identity");
    let has_pages = StatusFeature::Pages.is_available(state);
    let pages = paths::pages(&org.slug);
    let settings = has_pages.then(|| paths::page_edit(&org.slug, page_id));
    let incidents = StatusFeature::Incidents.is_available(state)
        .then(|| format!("{}?page={page_id}", paths::incidents(&org.slug)));
    let organisation = NavigationLink {
        href: "/app/organisations",
        label: &org.name,
        current: false,
    };
    let mut breadcrumbs = Vec::new();
    if has_account {
        breadcrumbs.push(organisation);
    }
    if let Some(href) = &settings {
        breadcrumbs.push(NavigationLink { href: &pages, label: locale.text("nav.pages"), current: false });
        breadcrumbs.push(NavigationLink { href, label: page_title, current: false });
    }
    breadcrumbs.push(NavigationLink { href: &base, label: title, current: true });
    let shell = AppShell {
        page: Shell {
            locale,
            title,
            home_href: if has_pages { &pages } else { &base },
            csrf_token: Some(actor.csrf_token().expose()),
        },
        navigation: &navigation,
        breadcrumbs: &breadcrumbs,
        account: has_account.then(|| NavigationLink {
            href: "/app/account",
            label: locale.text("nav.account"),
            current: false,
        }),
        sign_out: has_account.then_some("/app/sign-out"),
    };
    let can_manage = actor.actor().allows(Permission::ManagePages);
    let selection = query.selection()?;
    // Resolve every selector for read-only accounts as well.
    validate_selection(&layout, selection)?;
    let mut screen = Screen::new(shell, base.clone(), &layout);
    screen.settings = settings.clone();
    screen.incidents = incidents;
    screen.can_manage = can_manage;
    screen.feedback = feedback(locale, &layout, selection, query.notice);
    if can_manage {
        screen.select(&layout, selection);
        if let Some(problem) = problem {
            screen.fill_problem(problem);
        }
    }
    let status = screen.problem.as_ref().map_or(StatusCode::OK, |(_, _, status)| *status);
    let body = screen.render().map_err(|_| ApiProblem::internal())?;
    Ok((status, Html(body)).into_response())
}

fn validate_selection(layout: &AdminLayout, selection: Option<(Panel, i64)>) -> Result<(), ApiProblem> {
    let Some((panel, id)) = selection else { return Ok(()) };
    let present = match panel {
        Panel::DeleteGroup | Panel::MovedGroup => layout.groups.iter().any(|row| row.id == id),
        _ => layout.components.iter().any(|row| row.id == id),
    };
    if present { Ok(()) } else { Err(ApiProblem::not_found()) }
}

impl<'a> Screen<'a> {
    fn new(shell: AppShell<'a>, base: String, layout: &AdminLayout) -> Self {
        let locale = shell.page.locale;
        let sources: HashMap<_, _> = layout.sources.iter()
            .map(|source| (source.id, source_label(locale, source))).collect();
        let mut sections: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for row in &layout.components {
            sections.entry(row.fields.group_id).or_default().push(row);
        }
        let mut components = |group| {
            let rows = sections.remove(&group).unwrap_or_default();
            let count = rows.len();
            rows.into_iter().enumerate().map(|(index, row)| {
                let (status, tone) = status_display(locale, row.operator_override);
                let name = component_name(locale, row, &sources);
                let order = order(locale, &base, ItemKind::Component, row.id, &name, index, count);
                ComponentRow {
                    id: row.id,
                    name,
                    source: row.fields.supplier.as_ref().map(|supplier| supplier.url.clone())
                        .or_else(|| row.fields.monitor_id.and_then(|id| sources.get(&id).cloned()))
                        .unwrap_or_default(),
                    published: row.fields.published,
                    status,
                    tone,
                    forced: row.operator_override.is_some(),
                    reason: layout.override_reasons.get(&row.id).cloned().unwrap_or_default(),
                    order,
                }
            }).collect()
        };
        let groups: Vec<_> = layout.groups.iter().enumerate().map(|(index, row)| {
            let name = group_name(locale, row).to_owned();
            let order = order(locale, &base, ItemKind::Group, row.id, &name, index, layout.groups.len());
            GroupRow {
                id: row.id,
                name,
                description: row.fields.description.clone(),
                components: components(Some(row.id)),
                order: Some(order),
                edit: GroupForm { name: row.fields.name.clone(), description: row.fields.description.clone() },
                editing: false,
            }
        }).collect();
        let ungrouped = GroupRow {
            id: 0,
            name: locale.text("page_layout.ungrouped").to_owned(),
            description: String::new(),
            components: components(None),
            order: None,
            edit: GroupForm::default(),
            editing: false,
        };
        let default_editor = ComponentEditor::new(&base, None, ComponentForm::default(), false);
        Self {
            shell,
            base,
            page_title: if layout.page.fields.title.trim().is_empty() {
                layout.page.fields.slug.clone()
            } else {
                layout.page.fields.title.clone()
            },
            settings: None,
            incidents: None,
            published: layout.page.lifecycle == Lifecycle::Published,
            can_manage: false,
            revision: layout.page.revision,
            groups,
            ungrouped,
            source_choices: layout.sources.iter().filter_map(|row| {
                sources.get(&row.id).map(|label| Choice { id: row.id.to_string(), label: label.clone() })
            }).collect(),
            group_choices: layout.groups.iter().map(|row| Choice {
                id: row.id.to_string(),
                label: group_name(locale, row).to_owned(),
            }).collect(),
            component_choices: layout.components.iter().map(|row| Choice {
                id: row.id.to_string(),
                label: component_name(locale, row, &sources),
            }).collect(),
            statuses: STATUSES.into_iter().map(|status| StatusChoice {
                code: status.as_str(),
                label: status_display(locale, Some(status)).0,
            }).collect(),
            component_editor: default_editor,
            group_form: GroupForm::default(),
            creating_group: false,
            override_editor: None,
            override_reason_max: OVERRIDE_REASON_MAX,
            delete_group: None,
            delete_component: None,
            feedback: None,
            problem: None,
        }
    }

    fn select(&mut self, layout: &AdminLayout, selection: Option<(Panel, i64)>) {
        let Some((panel, id)) = selection else { return };
        match panel {
            Panel::EditComponent => {
                if let Some(row) = layout.components.iter().find(|row| row.id == id) {
                    self.component_editor = ComponentEditor::new(&self.base, Some(id), (&row.fields).into(), false);
                }
            }
            Panel::Force => {
                if let Some(row) = layout.components.iter().find(|row| row.id == id) {
                    self.set_override_editor(row, layout.override_reasons.get(&id));
                }
            }
            Panel::DeleteGroup => self.delete_group = confirmation(&self.base, ItemKind::Group, id, &self.group_choices),
            Panel::DeleteComponent => {
                self.delete_component = confirmation(&self.base, ItemKind::Component, id, &self.component_choices);
            }
            Panel::MovedGroup | Panel::MovedComponent => {}
        }
    }

    fn set_override_editor(&mut self, row: &Component, reason: Option<&String>) {
        self.override_editor = Some(OverrideEditor {
            id: row.id.to_string(),
            name: self.component_choices.iter().find(|choice| choice.id == row.id.to_string())
                .map(|choice| choice.label.clone()).unwrap_or_default(),
            current: status_display(self.shell.page.locale, row.operator_override).0,
            forced: row.operator_override.is_some(),
            status: row.operator_override.map_or("", ComponentStatus::as_str).to_owned(),
            reason: reason.cloned().unwrap_or_default(),
        });
    }

    fn fill_problem(&mut self, problem: Problem) {
        let mut field = problem.field.to_owned();
        match problem.draft {
            Draft::Group(Some(id), form) => {
                if let Some(group) = self.groups.iter_mut().find(|row| row.id == id) {
                    group.edit = form;
                    group.editing = true;
                    if !field.is_empty() {
                        field = format!("{field}-{id}");
                    }
                }
            }
            Draft::Group(None, form) => {
                self.group_form = form;
                self.creating_group = true;
                if !field.is_empty() {
                    field = format!("{field}-new");
                }
            }
            Draft::Component(id, form) => {
                self.component_editor = ComponentEditor::new(&self.base, id, form, problem.status == StatusCode::OK);
            }
            Draft::Override(id, form) => {
                if let Some(row) = self.groups.iter().chain(std::iter::once(&self.ungrouped))
                    .flat_map(|group| &group.components).find(|row| row.id == id)
                {
                    self.override_editor = Some(OverrideEditor {
                        id: id.to_string(), name: row.name.clone(), current: row.status, forced: row.forced, status: form.status, reason: form.reason,
                    });
                }
            }
            Draft::Order => {}
        }
        self.problem = Some((problem.key, field, problem.status));
    }

    fn invalid(&self, field: &str) -> bool {
        self.problem.as_ref().is_some_and(|(_, invalid, _)| invalid == field)
    }
}

impl ComponentEditor {
    fn new(base: &str, id: Option<i64>, form: ComponentForm, confirm: bool) -> Self {
        let action = id.map_or_else(|| base.to_owned(), |id| format!("{base}/{id}"));
        Self { id, action, form, confirm }
    }
}

impl From<&crate::store::pages::ComponentFields> for ComponentForm {
    fn from(fields: &crate::store::pages::ComponentFields) -> Self {
        Self {
            monitor_id: fields.monitor_id.map(|id| id.to_string()).unwrap_or_default(),
            supplier_url: fields.supplier.as_ref().map(|supplier| supplier.url.clone()).unwrap_or_default(),
            group_id: fields.group_id.map(|id| id.to_string()).unwrap_or_default(),
            name: fields.name.clone(),
            description: fields.description.clone(),
            latency_threshold_ms: fields.latency_threshold_ms.map(|ms| ms.to_string()).unwrap_or_default(),
            published: fields.published.then(String::new),
            confirm_publication: None,
        }
    }
}

fn action_prefix(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Group => "/groups",
        ItemKind::Component => "",
    }
}

fn order(locale: Locale, base: &str, kind: ItemKind, id: i64, name: &str, index: usize, count: usize) -> MoveControls {
    MoveControls {
        action: format!("{base}{}/{id}/move", action_prefix(kind)),
        label_up: locale.text("page_layout.move_up").replace("{name}", name),
        label_down: locale.text("page_layout.move_down").replace("{name}", name),
        up: index > 0,
        down: index + 1 < count,
    }
}

fn confirmation(base: &str, kind: ItemKind, id: i64, choices: &[Choice]) -> Option<Confirmation> {
    let name = choices.iter().find(|row| row.id == id.to_string())?.label.clone();
    Some(Confirmation { action: format!("{base}{}/{id}/delete", action_prefix(kind)), name })
}

fn source_label(locale: Locale, source: &LayoutSource) -> String {
    let key = format!("monitors.type.{}", source.kind);
    let kind = if source.kind == "group" {
        locale.text("page_layout.source_group")
    } else {
        locale.text(&key)
    };
    format!("{} · {kind}", source.name)
}

fn component_name(locale: Locale, row: &Component, sources: &HashMap<i64, String>) -> String {
    if row.fields.name.trim().is_empty() {
        row.fields.monitor_id.and_then(|id| sources.get(&id).cloned())
            .unwrap_or_else(|| locale.text("page_layout.unnamed_component").to_owned())
    } else {
        row.fields.name.clone()
    }
}

fn group_name(locale: Locale, row: &PageGroup) -> &str {
    if row.fields.name.trim().is_empty() { locale.text("page_layout.unnamed_group") } else { &row.fields.name }
}

fn status_display(locale: Locale, status: Option<ComponentStatus>) -> (&'static str, &'static str) {
    let (key, tone) = match status {
        Some(ComponentStatus::Operational) => ("page_layout.status.operational", "up"),
        Some(ComponentStatus::DegradedPerformance) => ("page_layout.status.degraded_performance", "pending"),
        Some(ComponentStatus::PartialOutage) => ("page_layout.status.partial_outage", "pending"),
        Some(ComponentStatus::MajorOutage) => ("page_layout.status.major_outage", "down"),
        Some(ComponentStatus::UnderMaintenance) => ("page_layout.status.under_maintenance", "paused"),
        Some(ComponentStatus::Unknown) => ("page_layout.status.unknown", "paused"),
        None => ("page_layout.automatic", "paused"),
    };
    (locale.text(key), tone)
}

fn feedback(locale: Locale, layout: &AdminLayout, selection: Option<(Panel, i64)>, notice: Option<Notice>) -> Option<Feedback> {
    let position = |name: &str, index: usize, count: usize| {
        locale.text("page_layout.position").replace("{position}", &(index + 1).to_string())
            .replace("{count}", &count.to_string()).replace("{name}", name)
    };
    match selection {
        Some((Panel::MovedGroup, id)) => {
            let index = layout.groups.iter().position(|row| row.id == id)?;
            Some(Feedback {
                text: position(group_name(locale, &layout.groups[index]), index, layout.groups.len()),
                focus: format!("group-{id}"),
            })
        }
        Some((Panel::MovedComponent, id)) => {
            let row = layout.components.iter().find(|row| row.id == id)?;
            let sources = layout.sources.iter().map(|source| (source.id, source.name.clone())).collect();
            let name = component_name(locale, row, &sources);
            let group = row.fields.group_id;
            let index = layout.components.iter().filter(|row| row.fields.group_id == group).position(|row| row.id == id)?;
            let count = layout.components.iter().filter(|row| row.fields.group_id == group).count();
            Some(Feedback { text: position(&name, index, count), focus: format!("component-{id}") })
        }
        _ => notice.map(|notice| Feedback { text: locale.text(&notice.key()).to_owned(), focus: String::new() }),
    }
}
