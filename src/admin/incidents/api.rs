//! What the incident screens read that the management API does not answer.

use super::{list, parse_query};
use crate::http::admin::status_admin::StatusActor;
use crate::http::admin::{AdminState, ApiProblem, OpenApiOperation, PageSize};
use crate::store::incidents::AdminPagination;
use axum::extract::{RawQuery, State};
use axum::http::Method;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

const SCHEDULED: &str = "/api/v1/incidents/scheduled";

pub(super) fn routes() -> Router<AdminState> {
    Router::new().route(SCHEDULED, get(scheduled))
}

pub fn openapi() -> Vec<OpenApiOperation> {
    vec![OpenApiOperation {
        method: Method::GET,
        path: SCHEDULED,
        operation: json!({
            "operationId": "listScheduledAnnouncements",
            "summary": "List the maintenance announcements whose window has not started (browser session only)",
            "tags": ["Public incidents and maintenance"],
            "parameters": [
                {"$ref": "#/components/parameters/Organisation"},
                {"name": "page_id", "in": "query", "schema": {"type": "integer", "minimum": 1}},
                {"name": "cursor", "in": "query", "schema": {"type": "string"}},
                {"name": "limit", "in": "query", "schema": {"type": "integer", "minimum": 1, "maximum": 100}}
            ],
            "responses": {
                "200": {"description": "One cursor page, and the time zone of the windows"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Not a browser session"},
                "404": {"description": "Page unavailable in the selected organisation"}
            }
        }),
    }]
}

#[derive(Deserialize)]
struct Filters {
    page_id: Option<i64>,
    cursor: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Entry {
    id: i64,
    page_id: i64,
    maintenance_id: i64,
    name: String,
    starts_at: i64,
    ends_at: i64,
}

#[derive(Serialize)]
struct Answer {
    items: Vec<Entry>,
    next_cursor: Option<String>,
    time_zone: &'static str,
}

async fn scheduled(
    State(state): State<AdminState>,
    actor: StatusActor,
    RawQuery(query): RawQuery,
) -> Result<Json<Answer>, ApiProblem> {
    let filters: Filters = parse_query(query.as_deref())?;
    let codec = state.cursor_codec()?;
    let pagination = AdminPagination {
        codec: &codec,
        size: PageSize::new(Some(filters.limit.unwrap_or(25)))?,
        cursor: filters.cursor.as_deref(),
    };
    let upcoming = list::scheduled(&state, &actor, filters.page_id, pagination).await?;
    let items = upcoming
        .items
        .into_iter()
        .map(|(item, window)| Entry {
            id: item.id,
            page_id: item.page_id,
            maintenance_id: item.maintenance_id,
            name: item.name,
            starts_at: window.starts_at,
            ends_at: window.ends_at,
        })
        .collect();
    Ok(Json(Answer {
        items,
        next_cursor: upcoming.next_cursor,
        time_zone: upcoming.zone.name(),
    }))
}
