//! The announcement screen as JSON, through the composer of the HTML pages.
//! The browser publishes a reviewed draft. Direct writes remain in the management API.

use super::compose::{Composer, Form, Invalid, Review, Selection};
use super::{existing, query, resource_id, resource_problem, view, Ids, Result};
use crate::error::{Error, FieldError};
use crate::http::admin::status_admin::{StatusActor, StatusSession};
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, PageSize, Permission};
use crate::store::incidents::{preview_text, ReviewedAnnouncement, Window};
use axum::extract::{DefaultBodyLimit, OriginalUri, Path, State};
use axum::http::Method;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

const COMPOSER: &str = "/api/v1/maintenances/{id}/announcements/composer";
const HISTORY: &str = "/api/v1/maintenances/{id}/announcements/history";
const PREVIEW: &str = "/api/v1/maintenances/{id}/announcements/preview";
const PUBLISH: &str = "/api/v1/maintenances/{id}/announcements/publish";
const MESSAGE_KEY: &str = "maintenance_announcements.";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(COMPOSER, get(composer))
        .route(HISTORY, get(history))
        .route(PREVIEW, post(preview).layer(DefaultBodyLimit::max(64 * 1024)))
        .route(PUBLISH, post(publish).layer(DefaultBodyLimit::max(64 * 1024)))
}

pub fn openapi() -> Vec<OpenApiOperation> {
    [
        (Method::GET, COMPOSER, "composeMaintenanceAnnouncement", "Read what an announcement can be made of"),
        (Method::GET, HISTORY, "listMaintenanceAnnouncements", "List the announcements of a maintenance rule"),
        (Method::POST, PREVIEW, "previewMaintenanceAnnouncement", "Check an announcement and read its public text"),
        (Method::POST, PUBLISH, "publishReviewedMaintenanceAnnouncement", "Publish a reviewed announcement"),
    ]
    .into_iter()
    .map(|(method, path, operation_id, summary)| {
        let mut parameters = vec![
            json!({"$ref": "#/components/parameters/Organisation"}),
            json!({"name": "id", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}),
        ];
        let names: &[&str] = match path {
            COMPOSER => &["announcement", "page_id", "occurrence", "after"],
            HISTORY => &["cursor", "limit"],
            _ => &[],
        };
        parameters.extend(names.iter().map(|name| json!({"name": name, "in": "query", "schema": {"type": "string"}})));
        if method != Method::GET {
            parameters.push(json!({"$ref": "#/components/parameters/CsrfToken"}));
        }
        let mut operation = json!({
            "operationId": operation_id, "summary": format!("{summary} (browser session only)"),
            "tags": ["Public incidents and maintenance"], "parameters": parameters,
            "responses": {
                "200": {"description": "Success"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Not a browser session, or insufficient permission"},
                "404": {"description": "Resource unavailable in the selected organisation"},
                "422": {"description": "Validation failed"}
            }
        });
        if method == Method::POST {
            operation["requestBody"] =
                json!({"required": true, "content": {"application/json": {"schema": {"type": "object"}}}});
        }
        OpenApiOperation { method, path, operation }
    })
    .collect()
}

#[derive(Deserialize)]
struct Choice {
    announcement: Option<String>,
}

#[derive(Serialize)]
struct PageChoice {
    id: i64,
    title: String,
    slug: String,
}

#[derive(Serialize)]
struct ComponentChoice {
    id: i64,
    name: String,
}

#[derive(Serialize)]
struct Occurrence {
    key: String,
    starts_at: i64,
    ends_at: Option<i64>,
}

#[derive(Serialize)]
struct Composition {
    name: String,
    time_zone: &'static str,
    announcement: Option<i64>,
    pages: Vec<PageChoice>,
    page_id: Option<i64>,
    components: Vec<ComponentChoice>,
    occurrences: Vec<Occurrence>,
    occurrence: String,
    /// Later occurrences exist: ask again with `after` set to the last start.
    more: bool,
    title: String,
    body_markdown: String,
    component_ids: Vec<i64>,
    email_subscriptions: bool,
    notify_subscribers: bool,
    reminder_hours: Option<u32>,
    preview: Option<String>,
    blocker: Option<&'static str>,
    editable: bool,
}

async fn composer(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(mut ids): Path<Ids>,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<Composition>> {
    let rule = resource_id(&ids.id)?;
    ids.announcement = query::<Choice>(&uri)?.announcement;
    let notice = existing(&state, &actor, &ids, rule).await?;
    let composer = Composer::open(&state, &actor, rule, notice, query::<Selection>(&uri)?).await?;
    let now = state.now();
    let occurrences = composer
        .windows(now)
        .into_iter()
        .map(|window| Occurrence {
            key: window.starts_at.to_string(),
            starts_at: window.starts_at,
            ends_at: window.ends_at,
        })
        .collect();
    let blocker = composer
        .blocker(now)
        .map(|key| key.trim_start_matches(MESSAGE_KEY));
    let editable = actor.actor().allows(Permission::ManageIncidents)
        && composer.future(now)
        && !composer.components.is_empty();
    let preview = composer
        .notice
        .and_then(|_| preview_text(&composer.form.markdown).ok());
    Ok(Json(Composition {
        name: composer.calendar.name,
        time_zone: composer.calendar.zone.name(),
        announcement: composer.notice,
        pages: composer
            .pages
            .into_iter()
            .map(|page| PageChoice {
                id: page.id,
                title: page.fields.title,
                slug: page.fields.slug,
            })
            .collect(),
        page_id: composer.form.page_id,
        components: composer
            .components
            .into_iter()
            .map(|component| ComponentChoice {
                id: component.id,
                name: component.fields.name,
            })
            .collect(),
        occurrences,
        occurrence: composer.form.occurrence,
        more: composer.calendar.more,
        title: composer.form.title,
        body_markdown: composer.form.markdown,
        component_ids: composer.form.components,
        email_subscriptions: composer.email_subscriptions,
        notify_subscribers: composer.form.notify_subscribers.unwrap_or(false),
        reminder_hours: composer.form.reminder_hours,
        preview,
        blocker,
        editable,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    announcement: Option<i64>,
    page_id: i64,
    occurrence: String,
    name: String,
    body_markdown: String,
    #[serde(default)]
    component_ids: Vec<i64>,
    notify_subscribers: Option<bool>,
    reminder_hours: Option<u32>,
}

#[derive(Serialize)]
struct Reviewed {
    preview: String,
    review: String,
    starts_at: i64,
    ends_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    draft: Draft,
    review: String,
}

/// A preview pairs the public text with the validated draft and occurrence.
async fn preview(
    State(state): State<AdminState>,
    StatusSession(actor): StatusSession,
    Path(ids): Path<Ids>,
    ApiJson(draft): ApiJson<Draft>,
) -> Result<Json<Reviewed>> {
    let review = review_submission(&state, &actor, ids, draft).await?;
    let token = review.seal(&state, &actor)?;
    Ok(Json(Reviewed {
        preview: review.text,
        review: token,
        starts_at: review.window.starts_at,
        ends_at: review.window.ends_at,
    }))
}

async fn publish(
    State(state): State<AdminState>,
    StatusSession(actor): StatusSession,
    Path(ids): Path<Ids>,
    ApiJson(publication): ApiJson<Publication>,
) -> Result<Json<serde_json::Value>> {
    let review = review_submission(&state, &actor, ids, publication.draft).await?;
    let key = review
        .confirmed_key(&state, &actor, Some(&publication.review))?
        .ok_or_else(|| refused(Invalid::ReviewChanged))?;
    let window = Window {
        starts_at: review.window.starts_at,
        ends_at: review.window.ends_at.ok_or_else(|| refused(Invalid::Occurrence))?,
    };
    let reviewed = ReviewedAnnouncement { window, announcement: review.announcement };
    let clock = state.clone();
    let result = state
        .status_admin()?
        .incidents
        .execute_reviewed_announcement(&actor.scope(), &actor.incident_actor(), review.command, &key, reviewed, move || clock.now())
        .await
        .map_err(resource_problem)?;
    Ok(Json(result))
}

async fn review_submission(state: &AdminState, actor: &StatusActor, mut ids: Ids, draft: Draft) -> Result<Review> {
    let rule = resource_id(&ids.id)?;
    ids.announcement = draft.announcement.map(|id| id.to_string());
    let notice = existing(state, actor, &ids, rule).await?;
    let form = Form {
        page_id: Some(draft.page_id),
        occurrence: draft.occurrence,
        title: draft.name,
        markdown: draft.body_markdown,
        components: draft.component_ids,
        notify_subscribers: draft.notify_subscribers,
        reminder_hours: draft.reminder_hours,
    };
    let composer = Composer::submitted(state, actor, rule, notice, form).await?;
    actor.actor().require(Permission::ManageIncidents)?;
    composer.review(state, actor).await?.map_err(refused)
}

fn refused(invalid: Invalid) -> ApiProblem {
    let (field, code) = match invalid {
        Invalid::Occurrence => ("occurrence", "unavailable"),
        Invalid::Components => ("component_ids", "required"),
        Invalid::Title => ("name", "invalid"),
        Invalid::Markdown => ("body_markdown", "invalid"),
        Invalid::Reminder => ("reminder_hours", "invalid"),
        Invalid::ReviewChanged | Invalid::Command => ("review", "invalid"),
    };
    ApiProblem::from(Error::Validation(vec![FieldError { field, code }]))
}

#[derive(Deserialize)]
struct Paging {
    cursor: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Announced {
    id: i64,
    page_id: i64,
    page_title: String,
    title: String,
    starts_at: Option<i64>,
    ends_at: Option<i64>,
    status: &'static str,
}

#[derive(Serialize)]
struct History {
    name: String,
    time_zone: &'static str,
    items: Vec<Announced>,
    next_cursor: Option<String>,
}

async fn history(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(ids): Path<Ids>,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<History>> {
    let paging = query::<Paging>(&uri)?;
    let rule = resource_id(&ids.id)?;
    let size = PageSize::new(paging.limit)?;
    let records = view::records(&state, &actor, rule, paging.cursor.as_deref(), size).await?;
    let now = state.now();
    let pages = records.pages;
    let items = records
        .items
        .into_iter()
        .map(|record| Announced {
            id: record.id,
            page_id: record.page_id,
            page_title: pages.get(&record.page_id).cloned().unwrap_or_default(),
            title: record.name,
            starts_at: record.window.map(|window| window.starts_at),
            ends_at: record.window.map(|window| window.ends_at),
            status: view::standing(record.window, now).trim_start_matches(MESSAGE_KEY),
        })
        .collect();
    Ok(Json(History {
        name: records.name,
        time_zone: records.zone.name(),
        items,
        next_cursor: records.next_cursor,
    }))
}
