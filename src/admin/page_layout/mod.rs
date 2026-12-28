mod view;

use super::status_admin::{paths, resource_problem, StatusActor, StatusForm};
use super::AdminState;
use crate::error::invalid;
use crate::http::admin::{embedded_asset, ApiProblem, OpenApiOperation};
use crate::store::pages::{
    ComponentFields, ComponentOverride, ComponentStatus, GroupFields, PageRepo, SupplierSelection, STALE_LAYOUT,
};
use axum::extract::{Path, RawQuery, State};
use axum::http::Method;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

const OVERRIDE_REASONS: &str = "/api/v1/pages/{page}/components/override-reasons";

pub fn openapi() -> Vec<OpenApiOperation> {
    vec![OpenApiOperation {
        method: Method::GET,
        path: OVERRIDE_REASONS,
        operation: json!({
            "operationId": "listOverrideReasons",
            "summary": "Read the private notes beside forced component statuses (browser session only)",
            "tags": ["Status pages"],
            "parameters": [
                {"$ref": "#/components/parameters/Organisation"},
                {"name": "page", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}
            ],
            "responses": {
                "200": {"description": "Reasons by component ID"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Not a browser session"},
                "404": {"description": "Page unavailable in the selected organisation"}
            }
        }),
    }]
}

/// The note beside each forced status. As on the HTML screen, signed-in members only.
async fn override_reasons(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(path): Path<LayoutPath>,
) -> Result<Json<BTreeMap<i64, String>>, ApiProblem> {
    let layout = repo(&state)?.admin_layout(&actor.scope(), path.page()?).await.map_err(resource_problem)?;
    Ok(Json(layout.override_reasons))
}

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(OVERRIDE_REASONS, get(override_reasons))
        .route(paths::PAGE_COMPONENTS, get(index).post(save_component))
        .route(&format!("{}/groups", paths::PAGE_COMPONENTS), post(save_group))
        .route(&format!("{}/groups/{{id}}", paths::PAGE_COMPONENTS), post(save_group))
        .route(&format!("{}/groups/{{id}}/delete", paths::PAGE_COMPONENTS), post(delete_group))
        .route(&format!("{}/groups/{{id}}/move", paths::PAGE_COMPONENTS), post(move_group))
        .route(&format!("{}/{{id}}", paths::PAGE_COMPONENTS), post(save_component))
        .route(&format!("{}/{{id}}/delete", paths::PAGE_COMPONENTS), post(delete_component))
        .route(&format!("{}/{{id}}/move", paths::PAGE_COMPONENTS), post(move_component))
        .route(&format!("{}/override", paths::PAGE_COMPONENTS), post(set_override))
        .route("/assets/admin/page_layout.css", get(async || {
            embedded_asset("text/css; charset=utf-8", include_bytes!("../../../assets/admin/page_layout.css"))
        }))
        .route("/assets/admin/page_layout.js", get(async || {
            embedded_asset("text/javascript; charset=utf-8", include_bytes!("../../../assets/admin/page_layout.js"))
        }))
}

type WebResult = Result<Response, ApiProblem>;

#[derive(Deserialize)]
struct LayoutPath {
    page: String,
    id: Option<String>,
}

impl LayoutPath {
    fn page(&self) -> Result<i64, ApiProblem> {
        scoped_id(&self.page)
    }

    fn item(&self) -> Result<Option<i64>, ApiProblem> {
        self.id.as_deref().map(scoped_id).transpose()
    }

    fn required_item(&self) -> Result<i64, ApiProblem> {
        self.item()?.ok_or_else(ApiProblem::not_found)
    }
}

fn scoped_id(text: &str) -> Result<i64, ApiProblem> {
    text.parse().map_err(|_| ApiProblem::not_found())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Panel {
    EditComponent,
    Force,
    DeleteGroup,
    DeleteComponent,
    MovedGroup,
    MovedComponent,
}

#[derive(Default, Deserialize)]
struct LayoutQuery {
    panel: Option<Panel>,
    // Selectors work with a plain GET form. A submitted invalid ID uses the same
    // response as a missing or wrong-parent record.
    item: Option<String>,
    notice: Option<Notice>,
}

impl LayoutQuery {
    fn selection(&self) -> Result<Option<(Panel, i64)>, ApiProblem> {
        match (self.panel, self.item.as_deref()) {
            (Some(panel), Some(id)) => Ok(Some((panel, scoped_id(id)?))),
            (None, None) => Ok(None),
            _ => Err(ApiProblem::not_found()),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    GroupSaved,
    GroupDeleted,
    ComponentSaved,
    ComponentDeleted,
    OverrideSaved,
    OverrideCleared,
}

impl Notice {
    fn code(self) -> &'static str {
        match self {
            Self::GroupSaved => "group_saved",
            Self::GroupDeleted => "group_deleted",
            Self::ComponentSaved => "component_saved",
            Self::ComponentDeleted => "component_deleted",
            Self::OverrideSaved => "override_saved",
            Self::OverrideCleared => "override_cleared",
        }
    }

    fn key(self) -> String {
        format!("page_layout.notice.{}", self.code())
    }
}

#[derive(Default, Deserialize)]
struct GroupForm {
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Default, Deserialize)]
struct ComponentForm {
    #[serde(default)]
    monitor_id: String,
    #[serde(skip)]
    supplier_url: String,
    #[serde(default)]
    group_id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    latency_threshold_ms: String,
    published: Option<String>,
    confirm_publication: Option<String>,
}

#[derive(Deserialize)]
struct OverrideForm {
    component_id: String,
    status: String,
    #[serde(default)]
    reason: String,
    clear: Option<String>,
}

#[derive(Deserialize)]
struct EmptyForm {}

#[derive(Deserialize)]
struct MoveForm {
    revision: i64,
    direction: Direction,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Up,
    Down,
}

impl Direction {
    fn adjacent(self, index: usize) -> Option<usize> {
        match self {
            Self::Up => index.checked_sub(1),
            Self::Down => index.checked_add(1),
        }
    }
}

#[derive(Clone, Copy)]
enum ItemKind {
    Group,
    Component,
}

impl ItemKind {
    fn code(self) -> &'static str {
        match self {
            Self::Group => "group",
            Self::Component => "component",
        }
    }
}

const STATUSES: [ComponentStatus; 6] = [
    ComponentStatus::Operational,
    ComponentStatus::DegradedPerformance,
    ComponentStatus::PartialOutage,
    ComponentStatus::MajorOutage,
    ComponentStatus::UnderMaintenance,
    ComponentStatus::Unknown,
];

fn repo(state: &AdminState) -> Result<&PageRepo, ApiProblem> {
    Ok(&state.status_admin()?.pages)
}

fn base(actor: &StatusActor, page: i64) -> String {
    paths::page_components(&actor.actor().organisation().slug, page)
}

fn saved(actor: &StatusActor, page: i64, notice: Notice) -> Response {
    Redirect::to(&format!("{}?notice={}#layout-feedback", base(actor, page), notice.code())).into_response()
}

async fn index(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, actor: StatusActor, RawQuery(query): RawQuery,
) -> WebResult {
    let query = serde_urlencoded::from_str(query.as_deref().unwrap_or_default())
        .map_err(|_| ApiProblem::not_found())?;
    view::render(&state, &actor, path.page()?, query, None).await
}

async fn save_group(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, form }: StatusForm<GroupForm>,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, path.item()?, actor.scope(), repo(&state)?);
    let current = repo.get(&scope, page).await.map_err(resource_problem)?;
    let position = if let Some(id) = id {
        repo.get_group(&scope, page, id).await.map_err(resource_problem)?.fields.position
    } else {
        0
    };
    let audit = actor.page_audit_actor()?;
    let result = if form.name.trim().is_empty() {
        Err(invalid("group.name"))
    } else {
        let fields = GroupFields { name: form.name.clone(), description: form.description.clone(), position };
        match id {
            Some(id) => repo.update_group_at_revision(&scope, audit, page, id, fields, Some(current.revision)).await,
            None => {
                let position = repo.list_groups(&scope, page).await.map_err(resource_problem)?
                    .last().map_or(0, |row| row.fields.position.saturating_add(1));
                repo.create_group(&scope, audit, page, GroupFields { position, ..fields }).await
            }
        }
    };
    match result {
        Ok(_) => Ok(saved(&actor, page, Notice::GroupSaved)),
        Err(error) => view::reject(&state, &actor, page, error, view::Draft::Group(id, form)).await,
    }
}

async fn save_component(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, mut form }: StatusForm<ComponentForm>,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, path.item()?, actor.scope(), repo(&state)?);
    let current = repo.get(&scope, page).await.map_err(resource_problem)?;
    let previous = match id {
        Some(id) => Some(repo.get_component(&scope, page, id).await.map_err(resource_problem)?.fields),
        None => None,
    };
    let supplier = previous.as_ref().and_then(|fields| fields.supplier.clone());
    if let Some(supplier) = &supplier {
        form.supplier_url.clone_from(&supplier.url);
    }
    let monitor_id = optional_id(&form.monitor_id)?;
    let group_id = optional_id(&form.group_id)?;
    if let Some(id) = monitor_id {
        repo.require_layout_source(&scope, id).await.map_err(resource_problem)?;
    }
    if let Some(id) = group_id {
        repo.get_group(&scope, page, id).await.map_err(resource_problem)?;
    }
    let audit = actor.page_audit_actor()?;
    let published = form.published.is_some();
    let changed_publication = published != previous.as_ref().is_some_and(|fields| fields.published);
    let fields = component_fields(&form, monitor_id, group_id, supplier);
    let result = match fields {
        Err(error) => Err(error),
        Ok(_) if changed_publication && form.confirm_publication.as_deref() != Some("1") => {
            return view::confirm_publication(&state, &actor, page, id, form).await;
        }
        Ok(mut fields) => match (id, previous) {
            (Some(id), Some(previous)) => {
                fields.position = previous.position;
                repo.update_component_at_revision(&scope, audit, page, id, fields, Some(current.revision)).await
            }
            _ => {
                fields.position = repo.list_components(&scope, page).await.map_err(resource_problem)?
                    .last().map_or(0, |row| row.fields.position.saturating_add(1));
                repo.create_component(&scope, audit, page, fields).await
            }
        },
    };
    match result {
        Ok(_) => Ok(saved(&actor, page, Notice::ComponentSaved)),
        Err(error) => view::reject(&state, &actor, page, error, view::Draft::Component(id, form)).await,
    }
}

fn optional_id(raw: &str) -> Result<Option<i64>, ApiProblem> {
    (!raw.is_empty()).then(|| scoped_id(raw)).transpose()
}

fn component_fields(
    form: &ComponentForm, monitor_id: Option<i64>, group_id: Option<i64>, supplier: Option<SupplierSelection>,
) -> crate::error::Result<ComponentFields> {
    if monitor_id.is_none() && supplier.is_none() {
        return Err(invalid("monitor_id"));
    }
    if form.name.trim().is_empty() {
        return Err(invalid("component.name"));
    }
    let latency = form.latency_threshold_ms.trim();
    let latency_threshold_ms = (!latency.is_empty()).then(|| {
        latency.parse::<u32>().ok().filter(|ms| *ms > 0).ok_or_else(|| invalid("latency_threshold_ms"))
    }).transpose()?;
    Ok(ComponentFields {
        monitor_id,
        supplier,
        group_id,
        name: form.name.clone(),
        description: form.description.clone(),
        position: 0,
        published: form.published.is_some(),
        latency_threshold_ms,
        public_response_times: None,
    })
}

async fn delete_group(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, .. }: StatusForm<EmptyForm>,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, path.required_item()?, actor.scope(), repo(&state)?);
    repo.get_group(&scope, page, id).await.map_err(resource_problem)?;
    let audit = actor.page_audit_actor()?;
    repo.delete_group(&scope, audit, page, id).await.map_err(resource_problem)?;
    Ok(saved(&actor, page, Notice::GroupDeleted))
}

async fn delete_component(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, .. }: StatusForm<EmptyForm>,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, path.required_item()?, actor.scope(), repo(&state)?);
    repo.get_component(&scope, page, id).await.map_err(resource_problem)?;
    let audit = actor.page_audit_actor()?;
    repo.delete_component(&scope, audit, page, id).await.map_err(resource_problem)?;
    Ok(saved(&actor, page, Notice::ComponentDeleted))
}

async fn set_override(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>,
    StatusForm { actor, form }: StatusForm<OverrideForm>,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, scoped_id(&form.component_id)?, actor.scope(), repo(&state)?);
    repo.get_component(&scope, page, id).await.map_err(resource_problem)?;
    let audit = actor.page_audit_actor()?;
    let status = if form.clear.is_some() || form.status.is_empty() {
        None
    } else if let Some(status) = STATUSES.into_iter().find(|status| status.as_str() == form.status) {
        Some(status)
    } else {
        return view::reject(&state, &actor, page, invalid("status"), view::Draft::Override(id, form)).await;
    };
    let change = ComponentOverride { component_id: id, status, reason: Some(form.reason.clone()) };
    match repo.override_components(&scope, audit, page, vec![change]).await {
        Ok(()) => Ok(saved(&actor, page, if status.is_some() { Notice::OverrideSaved } else { Notice::OverrideCleared })),
        Err(error) => view::reject(&state, &actor, page, error, view::Draft::Override(id, form)).await,
    }
}

async fn move_group(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, form }: StatusForm<MoveForm>,
) -> WebResult {
    reorder(&state, &actor, path, form, ItemKind::Group).await
}

async fn move_component(
    State(state): State<AdminState>, Path(path): Path<LayoutPath>, StatusForm { actor, form }: StatusForm<MoveForm>,
) -> WebResult {
    reorder(&state, &actor, path, form, ItemKind::Component).await
}

async fn reorder(
    state: &AdminState, actor: &StatusActor, path: LayoutPath, form: MoveForm, kind: ItemKind,
) -> WebResult {
    let (page, id, scope, repo) = (path.page()?, path.required_item()?, actor.scope(), repo(state)?);
    let current = repo.get(&scope, page).await.map_err(resource_problem)?;
    let group_id = match kind {
        ItemKind::Group => {
            repo.get_group(&scope, page, id).await.map_err(resource_problem)?;
            None
        }
        ItemKind::Component => repo.get_component(&scope, page, id).await.map_err(resource_problem)?.fields.group_id,
    };
    let audit = actor.page_audit_actor()?;
    let result = if form.revision != current.revision {
        Err(STALE_LAYOUT)
    } else {
        let rows = match kind {
            ItemKind::Group => repo.list_groups(&scope, page).await.map_err(resource_problem)?
                .into_iter().map(|row| (row.id, None)).collect(),
            ItemKind::Component => repo.list_components(&scope, page).await.map_err(resource_problem)?
                .into_iter().map(|row| (row.id, row.fields.group_id)).collect(),
        };
        match swap_neighbours(rows, id, group_id, form.direction) {
            Some(ids) => match kind {
                ItemKind::Group => repo.reorder_groups_at_revision(&scope, audit, page, ids, Some(form.revision)).await,
                ItemKind::Component => repo.reorder_components_at_revision(&scope, audit, page, ids, Some(form.revision)).await,
            },
            None => Err(STALE_LAYOUT),
        }
    };
    match result {
        Ok(()) => {
            let item = kind.code();
            Ok(Redirect::to(&format!("{}?panel=moved_{item}&item={id}#{item}-{id}", base(actor, page))).into_response())
        }
        Err(error) => view::reject(state, actor, page, error, view::Draft::Order).await,
    }
}

fn swap_neighbours(
    mut rows: Vec<(i64, Option<i64>)>, id: i64, group_id: Option<i64>, direction: Direction,
) -> Option<Vec<i64>> {
    // Swap only the two occupied slots in the complete page permutation.
    let siblings: Vec<_> = rows.iter().enumerate()
        .filter_map(|(index, &(id, group))| (group == group_id).then_some((index, id)))
        .collect();
    let index = siblings.iter().position(|&(_, item)| item == id)?;
    let neighbour = siblings.get(direction.adjacent(index)?)?.0;
    rows.swap(siblings[index].0, neighbour);
    Some(rows.into_iter().map(|(id, _)| id).collect())
}
