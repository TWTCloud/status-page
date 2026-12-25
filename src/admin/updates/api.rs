//! The update screen as JSON, for the console.

use super::{
    install, overview, request_collectors, service, set_checking, ApplyForm, CollectorsForm, Operation, Overview,
    SettingsForm,
};
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, SessionRequest};
use crate::store::collectors::UpdateRequest;
use crate::updates::{installed_version, CheckFailure, CheckState, UpdateService};
use axum::extract::State;
use axum::http::Method;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

const UPDATES: &str = "/api/v1/platform/updates";
const CHECK: &str = "/api/v1/platform/updates/check";
const SETTINGS: &str = "/api/v1/platform/updates/settings";
const APPLY: &str = "/api/v1/platform/updates/apply";
const COLLECTORS: &str = "/api/v1/platform/updates/collectors";

type Reply = Result<Json<Value>, ApiProblem>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(UPDATES, get(show))
        .route(CHECK, post(check))
        .route(SETTINGS, put(save_settings))
        .route(APPLY, post(apply))
        .route(COLLECTORS, post(update_collectors))
}

async fn show(State(state): State<AdminState>, session: SessionRequest) -> Reply {
    let updates = service(&state, &session)?;
    document(&state, updates).await
}

async fn check(State(state): State<AdminState>, session: SessionRequest) -> Reply {
    let updates = service(&state, &session)?;
    updates.check().await?;
    document(&state, updates).await
}

async fn save_settings(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(form): ApiJson<SettingsForm>,
) -> Reply {
    let updates = service(&state, &session)?;
    set_checking(updates, form.enabled).await?;
    document(&state, updates).await
}

async fn apply(State(state): State<AdminState>, session: SessionRequest, ApiJson(form): ApiJson<ApplyForm>) -> Reply {
    let updates = service(&state, &session)?;
    install(updates, &form).await?;
    document(&state, updates).await
}

async fn update_collectors(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(form): ApiJson<CollectorsForm>,
) -> Reply {
    let updates = service(&state, &session)?;
    if request_collectors(&state, &session, form.collector).await? == 0 {
        return Err(ApiProblem::conflict("no_collector_to_update"));
    }
    document(&state, updates).await
}

async fn document(state: &AdminState, updates: &UpdateService) -> Reply {
    let Overview {
        checking_enabled,
        check,
        platform,
        can_apply,
        collectors,
    } = overview(state, updates).await?;
    let (check_state, at, failure, release) = match (checking_enabled, check) {
        (false, _) => ("disabled", None, None, None),
        (true, CheckState::Pending) => ("pending", None, None, None),
        (true, CheckState::Failed { at, reason }) => {
            let failure = match reason {
                CheckFailure::Unavailable => "unavailable",
                CheckFailure::Invalid => "invalid",
                CheckFailure::Source => "source",
                CheckFailure::Held => "held",
            };
            ("failed", Some(at), Some(failure), None)
        }
        (true, CheckState::Checked { at, release }) => {
            let check_state = if release.is_newer() { "available" } else { "current" };
            (check_state, Some(at), None, Some(release))
        }
    };
    let latest = release.map(|release| {
        json!({
            "version": release.version,
            "digest": release.digest,
            "notes": release.notes,
            "update_available": release.is_newer()
        })
    });
    let operation = platform.operation.map(|operation| {
        let in_progress = operation.in_progress();
        match operation {
            Operation::Container(progress) => {
                json!({"stage": progress.stage, "reason": progress.reason, "in_progress": in_progress})
            }
            Operation::Package(report) => {
                json!({"stage": report.stage, "reason": report.problem, "in_progress": in_progress})
            }
        }
    });
    let collectors: Vec<Value> = collectors
        .into_iter()
        .map(|(collector, command)| {
            let (request, failure) = match collector.request {
                UpdateRequest::None => ("none", None),
                UpdateRequest::Pending => ("pending", None),
                UpdateRequest::Failed(reason) => ("failed", reason),
            };
            json!({
                "id": collector.id,
                "name": collector.name,
                "version": collector.version,
                "updatable": collector.updatable,
                "ahead": collector.ahead,
                "request": request,
                "failure": failure,
                "command": command
            })
        })
        .collect();
    Ok(Json(json!({
        "installed_version": installed_version(),
        "channel": updates.channel().name(),
        "checking_enabled": checking_enabled,
        "checking_locked": updates.checking_locked(),
        "check": {"state": check_state, "at": at, "failure": failure},
        "latest": latest,
        "can_apply": can_apply,
        "packaged": updates.apt().is_some(),
        "docker_reason": if platform.recovery_needed { Some("recovery_needed") } else { platform.blocker },
        "manual_command": platform.manual_command,
        "operation": operation,
        "collectors": collectors
    })))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let text = json!({"type": "string"});
    let boolean = json!({"type": "boolean"});
    let cause = json!({"enum": ["stop", "backup", "create", "start", "exited", "timeout", "health_check", null]});
    let operation_cause = json!({"enum": [
        "stop", "backup", "create", "start", "exited", "timeout", "health_check",
        "source", "refresh", "held", "changed", "install", "health", "interrupted", null
    ]});
    let collector = json!({
        "type": "object",
        "required": ["id", "name", "version", "updatable", "ahead", "request", "failure", "command"],
        "properties": {
            "id": {"type": "integer"},
            "name": text,
            "version": text,
            "updatable": boolean,
            "ahead": {"type": "boolean", "description": "Runs later code than this server: nothing to install."},
            "request": {"enum": ["none", "pending", "failed"]},
            "failure": cause,
            "command": {"type": "string", "description": "Empty for a collector that can be asked from here, or is ahead."}
        }
    });
    let latest = json!({
        "type": ["object", "null"],
        "properties": {"version": text, "digest": text, "notes": text, "update_available": boolean}
    });
    let operation_schema = json!({
        "type": ["object", "null"],
        "properties": {
            "stage": {"enum": [
                "pulling", "preparing", "stopping", "backing_up", "recreating", "checking_health",
                "rolling_back", "succeeded", "rolled_back", "failed", "rollback_failed", "installing"
            ]},
            "reason": operation_cause,
            "in_progress": boolean
        }
    });
    let updates = json!({
        "type": "object",
        "required": [
            "installed_version", "channel", "checking_enabled", "checking_locked", "check", "latest", "can_apply",
            "packaged", "docker_reason", "manual_command", "operation", "collectors"
        ],
        "properties": {
            "installed_version": text,
            "channel": {"enum": ["test", "stable"]},
            "checking_enabled": boolean,
            "checking_locked": boolean,
            "check": {"type": "object", "properties": {
                "state": {"enum": ["disabled", "pending", "failed", "available", "current"]},
                "at": {"type": ["integer", "null"]},
                "failure": {"enum": ["unavailable", "invalid", "source", "held", null]}
            }},
            "latest": latest,
            "can_apply": boolean,
            "packaged": {"type": "boolean", "description": "Installed from a Debian package rather than run from the image."},
            "docker_reason": {"type": ["string", "null"], "description": "Why the server cannot be replaced from here."},
            "manual_command": text,
            "operation": operation_schema,
            "collectors": {"type": "array", "items": collector}
        }
    });
    [
        (Method::GET, UPDATES, "Read the update status", None),
        (Method::POST, CHECK, "Check for a new release now", None),
        (
            Method::PUT,
            SETTINGS,
            "Turn automatic checking on or off",
            Some(json!({"type": "object", "required": ["enabled"], "properties": {"enabled": boolean}})),
        ),
        (
            Method::POST,
            APPLY,
            "Install the confirmed release",
            Some(json!({
                "type": "object", "required": ["confirm", "digest"],
                "properties": {"confirm": boolean, "digest": text}
            })),
        ),
        (
            Method::POST,
            COLLECTORS,
            "Ask one collector, or all that can be asked, to update, with recent reauthentication",
            Some(json!({"type": "object", "properties": {"collector": {"type": ["integer", "null"]}}})),
        ),
    ]
    .into_iter()
    .map(|(method, path, summary, request)| operation(method, path, summary, request, &updates))
    .collect()
}

fn operation(
    method: Method,
    path: &'static str,
    summary: &str,
    request: Option<Value>,
    response: &Value,
) -> OpenApiOperation {
    let mut operation = json!({
        "summary": summary,
        "description": "Requires a platform administrator.",
        "tags": ["Platform"],
        "security": [{"sessionAuth": []}],
        "responses": {
            "200": {"description": "The update status", "content": {"application/json": {"schema": response}}},
            "400": {"description": "Malformed or unconfirmed request"},
            "401": {"description": "Missing or expired account session"},
            "403": {"description": "Refused rights, origin or token, locked setting, or reauthentication required"},
            "404": {"description": "Updates are not available"},
            "409": {"description": "The release changed, Docker cannot install it, or no collector can be asked"},
            "422": {"description": "Invalid input"}
        }
    });
    if method != Method::GET {
        operation["parameters"] =
            json!([{"in": "header", "name": "X-CSRF-Token", "required": true, "schema": {"type": "string"}}]);
    }
    if let Some(schema) = request {
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
    }
    OpenApiOperation {
        method,
        path,
        operation,
    }
}
