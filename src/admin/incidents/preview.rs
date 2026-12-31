use crate::http::admin::status_admin::{resource_problem, StatusSession};
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, Permission};
use crate::store::incidents::preview_text;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

const PREVIEW: &str = "/api/v1/incidents/preview";

pub(super) fn routes() -> Router<AdminState> {
    Router::new().route(PREVIEW, post(preview).layer(DefaultBodyLimit::max(64 * 1024)))
}

pub(super) fn openapi() -> OpenApiOperation {
    OpenApiOperation {
        method: Method::POST,
        path: PREVIEW,
        operation: json!({
            "operationId": "previewIncidentMessage",
            "summary": "Read an incident message as public plain text (browser session only)",
            "tags": ["Public incidents and maintenance"],
            "parameters": [
                {"$ref": "#/components/parameters/Organisation"},
                {"$ref": "#/components/parameters/CsrfToken"}
            ],
            "requestBody": {"required": true, "content": {"application/json": {"schema": {
                "type": "object", "required": ["body_markdown"],
                "properties": {"body_markdown": {"type": "string"}}
            }}}},
            "responses": {
                "200": {"description": "Plain text in the preview field"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Invalid CSRF token or insufficient permission"},
                "422": {"description": "Invalid incident message"}
            }
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewInput {
    body_markdown: String,
}

#[derive(Serialize)]
struct Preview {
    preview: String,
}

async fn preview(
    StatusSession(actor): StatusSession,
    ApiJson(input): ApiJson<PreviewInput>,
) -> Result<Json<Preview>, ApiProblem> {
    actor.actor().require(Permission::ManageIncidents)?;
    Ok(Json(Preview {
        preview: preview_text(&input.body_markdown).map_err(resource_problem)?,
    }))
}
