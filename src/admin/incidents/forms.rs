use super::{form_key, Screen};
use crate::error::{Error, FieldError};
use crate::http::admin::status_admin::resource_problem;
use crate::http::admin::{ApiProblem, Permission};
use crate::store::incidents::{AffectedComponent, Command, ComponentState, Impact, IncidentStatus};
use crate::store::pages::Component;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize)]
pub(super) struct KeyForm {
    pub key: String,
}

#[derive(Deserialize)]
pub(super) struct MessageForm {
    pub key: String,
    pub body_markdown: String,
}

pub(super) async fn execute(screen: &Screen<'_>, command: Command, key: &str) -> Result<Mutation, ApiProblem> {
    screen.actor.actor().require(Permission::ManageIncidents)?;
    let actor = screen.actor.incident_actor();
    let repo = &screen.state.status_admin()?.incidents;
    match repo.execute(&screen.actor.scope(), &actor, command, Some(key), screen.state.now()).await {
        Ok(value) => Ok(Mutation::Committed(value)),
        Err(Error::Validation(fields)) => Ok(Mutation::Rejected(Feedback::validation(&fields))),
        Err(error) => Err(resource_problem(error)),
    }
}

pub(super) enum Mutation {
    Committed(Value),
    Rejected(Feedback),
}

impl Mutation {
    pub fn id(value: &Value) -> Result<i64, ApiProblem> {
        value.get("id").and_then(Value::as_i64).ok_or_else(ApiProblem::internal)
    }
}

#[derive(Default)]
pub(super) struct Feedback {
    pub errors: Vec<&'static str>,
    pub preview: Option<String>,
}

impl Feedback {
    fn validation(fields: &[FieldError]) -> Self {
        let errors = fields.iter().map(|error| match error.field {
            "name" | "title" => "incidents.error.name",
            "body_markdown" => "incidents.error.message",
            "status" | "published_at" => "incidents.error.state",
            "components" => "incidents.error.components",
            "impact" => "incidents.error.impact",
            _ => "incidents.error.form",
        }).collect();
        Self { errors, preview: None }
    }

    pub fn preview(markdown: &str) -> Result<Self, ApiProblem> {
        match crate::store::incidents::preview_text(markdown) {
            Ok(text) => Ok(Self { errors: vec![], preview: Some(text) }),
            Err(Error::Validation(fields)) => Ok(Self::validation(&fields)),
            Err(error) => Err(resource_problem(error)),
        }
    }

    pub fn status(&self) -> StatusCode {
        if self.errors.is_empty() { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY }
    }
}

pub(super) struct OptionLabel {
    pub value: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

const IMPACTS: [(Impact, &str, &str); 4] = [
    (Impact::None, "none", "incidents.impact.none"),
    (Impact::Minor, "minor", "incidents.impact.minor"),
    (Impact::Major, "major", "incidents.impact.major"),
    (Impact::Critical, "critical", "incidents.impact.critical"),
];

pub(super) fn impact_key(impact: Impact) -> &'static str {
    IMPACTS.iter().find(|(value, _, _)| *value == impact).expect("known impact").2
}

pub(super) fn impact_choices(selected: Impact) -> Vec<OptionLabel> {
    IMPACTS.into_iter().map(|(impact, value, label)| OptionLabel { value, label, selected: impact == selected }).collect()
}

const STATUSES: [(IncidentStatus, &str, &str); 4] = [
    (IncidentStatus::Investigating, "investigating", "incidents.state.investigating"),
    (IncidentStatus::Identified, "identified", "incidents.state.identified"),
    (IncidentStatus::Monitoring, "monitoring", "incidents.state.monitoring"),
    (IncidentStatus::Resolved, "resolved", "incidents.state.resolved"),
];

pub(super) fn status_key(status: IncidentStatus) -> &'static str {
    STATUSES.iter().find(|(value, _, _)| *value == status).expect("known incident status").2
}

pub(super) fn update_choices(current: IncidentStatus, selected: IncidentStatus) -> Vec<OptionLabel> {
    STATUSES.into_iter().skip_while(|(status, _, _)| *status != current)
        .filter(|(status, _, _)| *status != IncidentStatus::Resolved)
        .map(|(status, value, label)| OptionLabel { value, label, selected: status == selected }).collect()
}

const OVERRIDES: [(ComponentState, &str, &str); 6] = [
    (ComponentState::Operational, "operational", "incidents.component.operational"),
    (ComponentState::DegradedPerformance, "degraded_performance", "incidents.component.degraded"),
    (ComponentState::PartialOutage, "partial_outage", "incidents.component.partial"),
    (ComponentState::MajorOutage, "major_outage", "incidents.component.major"),
    (ComponentState::UnderMaintenance, "under_maintenance", "incidents.component.maintenance"),
    (ComponentState::Unknown, "unknown", "incidents.component.unknown"),
];

pub(super) struct ComponentChoice<'a> {
    pub id: i64,
    pub name: &'a str,
    pub published: bool,
    pub checked: bool,
    pub states: Vec<OptionLabel>,
    pub override_label: Option<&'static str>,
}

impl<'a> ComponentChoice<'a> {
    pub fn list(components: &'a [Component], affected: &[AffectedComponent]) -> Vec<Self> {
        let selected: HashMap<_, _> = affected.iter().map(|item| (item.id, item.override_state)).collect();
        components.iter().map(|component| {
            let state = selected.get(&component.id).copied().flatten();
            let states: Vec<_> = OVERRIDES.into_iter()
                .map(|(value, code, label)| OptionLabel { value: code, label, selected: state == Some(value) }).collect();
            let override_label = states.iter().find(|choice| choice.selected).map(|choice| choice.label);
            Self { id: component.id, name: &component.fields.name, published: component.fields.published,
                checked: selected.contains_key(&component.id), states, override_label }
        }).collect()
    }
}

pub(super) type ComponentFields = BTreeMap<String, String>;

/// The HTML form sends one checkbox and one optional override per row. Check
/// the parent of every submitted ID, even overrides for unchecked rows.
pub(super) fn affected(fields: &ComponentFields, components: &[Component]) -> Result<Vec<AffectedComponent>, ApiProblem> {
    let valid: HashMap<_, _> = components.iter().map(|component| (component.id, component)).collect();
    let mut selected = BTreeMap::new();
    let mut overrides = BTreeMap::new();
    for (field, value) in fields {
        let (kind, id) = field.split_once('_').ok_or_else(|| ApiProblem::bad_request("invalid_form"))?;
        let id = id.parse::<i64>().map_err(|_| ApiProblem::not_found())?;
        if !valid.contains_key(&id) { return Err(ApiProblem::not_found()); }
        match kind {
            "component" => { selected.insert(id, AffectedComponent { id, override_state: None }); }
            "override" => { overrides.insert(id, value); }
            _ => return Err(ApiProblem::bad_request("invalid_form")),
        }
    }
    for (id, component) in &mut selected {
        if let Some(value) = overrides.get(id).filter(|value| !value.is_empty()) {
            component.override_state = Some(OVERRIDES.iter().find(|(_, code, _)| code == *value)
                .ok_or_else(|| ApiProblem::bad_request("invalid_form"))?.0);
        }
    }
    Ok(selected.into_values().collect())
}

pub(super) struct DraftFields {
    pub title: String,
    pub impact: Impact,
    pub body_markdown: String,
    pub key: String,
}

impl Default for DraftFields {
    fn default() -> Self {
        Self { title: String::new(), impact: Impact::None, body_markdown: String::new(), key: form_key() }
    }
}
