//! The platform settings screen as JSON, for the console.

use super::{
    change_confirmation, send_test, view, without_oidc, without_smtp, ConnectionForm, Editor, Feedback, OidcForm,
    RevisionForm, SmtpForm,
};
use crate::error::{invalid, Result};
use crate::http::admin::contract::Confirmation;
use crate::http::admin::{AdminState, ApiJson, ApiProblem, OpenApiOperation, SessionRequest};
use crate::platform_control::PlatformControl;
use crate::platform_settings::PlatformSettings;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const SETTINGS: &str = "/api/v1/platform/settings";
const CONNECTION: &str = "/api/v1/platform/settings/connection";
const SMTP: &str = "/api/v1/platform/settings/smtp";
const SMTP_TEST: &str = "/api/v1/platform/settings/smtp/test";
const OIDC: &str = "/api/v1/platform/settings/oidc";
const CONFIRMATION: &str = "/api/v1/platform/settings/confirmation";

type Reply = std::result::Result<Json<Value>, ApiProblem>;
type Control = Option<Extension<PlatformControl>>;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(SETTINGS, get(show))
        .route(CONNECTION, put(save_connection))
        .route(SMTP, put(save_smtp).delete(disable_smtp))
        .route(SMTP_TEST, post(test_smtp))
        .route(OIDC, put(save_oidc).delete(disable_oidc))
        .route(CONFIRMATION, put(save_confirmation))
}

fn document(editor: &Editor) -> Value {
    view::document(&editor.current, &editor.effective, editor.session.identity.confirmation)
}

/// The refusal the form would show, as a problem.
fn refusal(feedback: Feedback) -> ApiProblem {
    match feedback {
        Feedback::Invalid { field: "revision", .. } => ApiProblem::conflict("settings_changed"),
        Feedback::Invalid { field: "source", .. } => ApiProblem::new(StatusCode::FORBIDDEN, "setting_read_only"),
        Feedback::Invalid { field, .. } => invalid(field).into(),
        Feedback::MailFailed => ApiProblem::new(StatusCode::BAD_GATEWAY, "smtp_test_failed"),
        _ => ApiProblem::internal(),
    }
}

/// Applies a candidate and answers with the settings now in force.
/// `new_address` is set when the console moved with the public origin.
async fn apply(mut editor: Editor, candidate: Result<PlatformSettings>) -> Reply {
    let origin_changed = editor
        .commit(candidate)
        .await?
        .map_err(|error| refusal(Feedback::error(error)))?;
    let moved = origin_changed
        .then(|| editor.effective.settings.public_url.join("/console/").ok())
        .flatten();
    let mut settings = document(&editor);
    settings["new_address"] = json!(moved.map(|url| url.to_string()));
    Ok(Json(settings))
}

async fn show(session: SessionRequest, control: Control) -> Reply {
    let editor = Editor::load(session, control).await?;
    Ok(Json(document(&editor)))
}

async fn save_connection(session: SessionRequest, control: Control, ApiJson(form): ApiJson<ConnectionForm>) -> Reply {
    let editor = Editor::load(session, control).await?;
    let candidate = form.apply(&editor);
    apply(editor, candidate).await
}

async fn save_smtp(session: SessionRequest, control: Control, ApiJson(form): ApiJson<SmtpForm>) -> Reply {
    let editor = Editor::load(session, control).await?;
    let candidate = form.apply(&editor);
    apply(editor, candidate).await
}

async fn test_smtp(
    session: SessionRequest,
    control: Control,
    ApiJson(form): ApiJson<SmtpForm>,
) -> std::result::Result<StatusCode, ApiProblem> {
    let editor = Editor::load(session, control).await?;
    match send_test(&editor, &form).await {
        Feedback::MailSent => Ok(StatusCode::NO_CONTENT),
        feedback => Err(refusal(feedback)),
    }
}

async fn disable_smtp(session: SessionRequest, control: Control, ApiJson(form): ApiJson<RevisionForm>) -> Reply {
    let editor = Editor::load(session, control).await?;
    let candidate = without_smtp(&editor, form.revision);
    apply(editor, candidate).await
}

async fn save_oidc(session: SessionRequest, control: Control, ApiJson(form): ApiJson<OidcForm>) -> Reply {
    let editor = Editor::load(session, control).await?;
    let candidate = form.apply(&editor);
    apply(editor, candidate).await
}

async fn disable_oidc(session: SessionRequest, control: Control, ApiJson(form): ApiJson<RevisionForm>) -> Reply {
    let editor = Editor::load(session, control).await?;
    let candidate = without_oidc(&editor, form.revision);
    apply(editor, candidate).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmationInput {
    mode: String,
}

async fn save_confirmation(
    State(state): State<AdminState>,
    session: SessionRequest,
    control: Control,
    ApiJson(input): ApiJson<ConfirmationInput>,
) -> Reply {
    let mut editor = Editor::load(session, control).await?;
    let mode = Confirmation::from_key(&input.mode).ok_or_else(|| ApiProblem::from(invalid("confirmation")))?;
    change_confirmation(&state, &editor.session, mode).await?;
    editor.session.identity.confirmation = mode;
    Ok(Json(document(&editor)))
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    let text = json!({"type": "string"});
    let revision = json!({"type": "integer", "description": "The revision read with the settings."});
    let source = json!({"enum": ["default", "database", "file", "environment"]});
    let setting = json!({
        "type": "object",
        "required": ["value", "source"],
        "properties": {"value": text, "source": source}
    });
    let settings = json!({
        "type": "object",
        "required": ["revision", "public_url", "trusted_proxies", "telegram_api", "smtp", "oidc", "confirmation"],
        "properties": {
            "revision": revision,
            "public_url": setting,
            "trusted_proxies": setting,
            "telegram_api": setting,
            "smtp": {"type": "object", "properties": {
                "source": source,
                "configured": {"type": "boolean"},
                "host": text,
                "port": text,
                "tls": {"enum": ["starttls", "implicit"]},
                "from": text,
                "username": text,
                "password_set": {"type": "boolean", "description": "The password itself is never returned."}
            }},
            "oidc": {"type": "object", "properties": {
                "source": source,
                "configured": {"type": "boolean"},
                "callback": {"type": "string", "description": "`{name}` stands for the provider name."},
                "provider": {"type": ["object", "null"], "description": "The saved provider, when it can be edited."},
                "providers": {"type": "array", "items": {"type": "object"}, "description": "Read-only providers."}
            }},
            "confirmation": {"enum": Confirmation::ALL.map(Confirmation::key)},
            "new_address": {"type": ["string", "null"], "description": "After a save that moved the public origin."}
        }
    });
    let relay = object(
        &["revision", "host", "from"],
        json!({
            "revision": revision,
            "host": text,
            "port": text,
            "tls": {"enum": ["starttls", "implicit"]},
            "from": text,
            "username": text,
            "password": {"type": "string", "writeOnly": true, "description": "Empty keeps the saved one."},
            "recipient": {"type": "string", "description": "Used by the test only."}
        }),
    );
    let removal = object(&["revision"], json!({"revision": revision}));
    vec![
        operation(
            Method::GET,
            SETTINGS,
            "Read the platform settings",
            None,
            Some(&settings),
        ),
        operation(
            Method::PUT,
            CONNECTION,
            "Save the public address, the trusted proxies and the Telegram API address",
            Some(object(
                &["revision"],
                json!({"revision": revision, "public_url": text, "trusted_proxies": text, "telegram_api": text}),
            )),
            Some(&settings),
        ),
        operation(
            Method::PUT,
            SMTP,
            "Save the SMTP relay",
            Some(relay.clone()),
            Some(&settings),
        ),
        operation(
            Method::DELETE,
            SMTP,
            "Remove the SMTP relay",
            Some(removal.clone()),
            Some(&settings),
        ),
        operation(Method::POST, SMTP_TEST, "Send a test e-mail", Some(relay), None),
        operation(
            Method::PUT,
            OIDC,
            "Save the OpenID Connect provider",
            Some(object(
                &["revision", "name", "issuer", "client_id", "label", "client_secret"],
                json!({
                    "revision": revision,
                    "name": text,
                    "issuer": text,
                    "client_id": text,
                    "label": text,
                    "client_secret": {"type": "string", "writeOnly": true, "description": "Empty keeps the saved one."}
                }),
            )),
            Some(&settings),
        ),
        operation(
            Method::DELETE,
            OIDC,
            "Remove the OpenID Connect provider",
            Some(removal),
            Some(&settings),
        ),
        operation(
            Method::PUT,
            CONFIRMATION,
            "Choose what sensitive actions ask for, with recent reauthentication",
            Some(object(
                &["mode"],
                json!({"mode": {"enum": Confirmation::ALL.map(Confirmation::key)}}),
            )),
            Some(&settings),
        ),
    ]
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({"type": "object", "required": required, "properties": properties})
}

fn operation(
    method: Method,
    path: &'static str,
    summary: &str,
    request: Option<Value>,
    response: Option<&Value>,
) -> OpenApiOperation {
    let mut operation = json!({
        "summary": summary,
        "description": "Requires a platform administrator.",
        "tags": ["Platform"],
        "security": [{"sessionAuth": []}],
        "responses": {
            "400": {"description": "Malformed request"},
            "401": {"description": "Missing or expired account session"},
            "403": {"description": "Refused rights, origin or token, read-only setting, or reauthentication required"},
            "404": {"description": "Platform settings are not available"},
            "409": {"description": "The settings changed since they were read"},
            "422": {"description": "Invalid input"},
            "502": {"description": "The relay did not take the test e-mail"}
        }
    });
    match response {
        Some(schema) => {
            operation["responses"]["200"] =
                json!({"description": "Completed", "content": {"application/json": {"schema": schema}}})
        }
        None => operation["responses"]["204"] = json!({"description": "Completed"}),
    }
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
