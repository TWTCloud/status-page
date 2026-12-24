//! The first steps suggested to the administrator who set the server up, in both interfaces.

use crate::http::admin::{Actor, AdminState, ApiProblem, BrowserForm, OpenApiOperation, OrgRequest, Permission};
use crate::platform_control::PlatformControl;
use crate::platform_settings::setup_organisation_in;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

const DISMISSED: &str = "getting_started_dismissed";
const API: &str = "/api/v1/getting-started";
const DISMISS_API: &str = "/api/v1/getting-started/dismiss";

pub(super) struct Item {
    pub(super) label: &'static str,
    pub(super) href: String,
    done: bool,
}

fn eligible(actor: &Actor) -> bool {
    actor.allows(Permission::ManageMonitors) && actor.session().is_some_and(|identity| identity.platform_admin)
}

pub(super) async fn items(state: &AdminState, actor: &Actor) -> Result<Option<Vec<Item>>, ApiProblem> {
    if !eligible(actor) {
        return Ok(None);
    }

    let org_id = actor.scope().org_id;
    let now = state.now();
    let progress = state
        .store
        .read(move |conn| {
            if setup_organisation_in(conn)? != Some(org_id) {
                return Ok(None);
            }
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM setting WHERE key = ?2),
                        EXISTS(SELECT 1 FROM status_page WHERE org_id = ?1 AND lifecycle = 'published'),
                        EXISTS(SELECT 1 FROM notification WHERE org_id = ?1 AND kind = 'telegram' AND enabled = 1),
                        EXISTS(SELECT 1 FROM location l
                               JOIN collector_contact c ON c.collector_id = l.id
                               JOIN api_token t ON t.agent_id = l.id AND t.org_id = l.org_id
                               WHERE l.org_id = ?1 AND l.kind = 'agent'
                                 AND t.scope = 'agent' AND t.monitor_id IS NULL AND t.revoked_at IS NULL
                                 AND (t.expires_at IS NULL OR t.expires_at > ?3)
                                 AND (t.created_at IS NULL OR c.last_contact_at >= t.created_at)),
                        EXISTS(SELECT 1 FROM monitor WHERE org_id = ?1)",
                (org_id, DISMISSED, now),
                |row| {
                    if row.get(0)? {
                        Ok(None)
                    } else {
                        Ok(Some((row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
                    }
                },
            )
            .map_err(Into::into)
        })
        .await?;
    let Some((has_page, has_telegram, has_collector, has_monitor)) = progress else {
        return Ok(None);
    };

    let root = format!("/app/o/{}", actor.organisation().slug);
    let items = [
        (true, Item {
            label: "monitors.getting_started.monitor",
            href: format!("{root}/monitors/new"),
            done: has_monitor,
        }),
        (actor.allows(Permission::ManageOrganisation) && actor.allows(Permission::IssueTokens), Item {
            label: "monitors.getting_started.collector",
            href: format!("{root}/collectors/new"),
            done: has_collector,
        }),
        (actor.allows(Permission::ManagePages), Item {
            label: "monitors.getting_started.page",
            href: format!("{root}/pages"),
            done: has_page,
        }),
        (true, Item {
            label: "monitors.getting_started.smtp",
            href: "/platform/settings#platform-smtp-heading".into(),
            done: state.smtp_configured,
        }),
        (actor.allows(Permission::ManageChannels), Item {
            label: "monitors.getting_started.telegram",
            href: format!("{root}/notifications#new-channel"),
            done: has_telegram,
        }),
        (true, Item {
            label: "monitors.getting_started.oidc",
            href: "/platform/settings#platform-oidc-heading".into(),
            done: state.oidc_configured,
        }),
    ]
    .into_iter()
    .filter_map(|(allowed, item)| allowed.then_some(item))
    .collect::<Vec<_>>();
    Ok(items.iter().any(|item| !item.done).then_some(items))
}

impl Item {
    pub(super) fn status(&self) -> &'static str {
        if self.done {
            "monitors.getting_started.done"
        } else {
            "monitors.getting_started.pending"
        }
    }

    pub(super) fn tone(&self) -> &'static str {
        if self.done {
            "up"
        } else {
            "paused"
        }
    }

    /// The last part of the label's key names the step in the API.
    fn key(&self) -> &'static str {
        self.label.rsplit('.').next().unwrap_or(self.label)
    }
}

/// Hide the checklist for good.
async fn hide(state: &AdminState, platform: bool, actor: &Actor) -> Result<(), ApiProblem> {
    if !platform || !eligible(actor) {
        return Err(ApiProblem::forbidden());
    }
    let org_id = actor.scope().org_id;
    let dismissed = state
        .store
        .write(move |tx| {
            if setup_organisation_in(tx)? != Some(org_id) {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO setting (key, value) VALUES (?1, '1') ON CONFLICT DO NOTHING",
                [DISMISSED],
            )?;
            Ok(true)
        })
        .await?;
    if !dismissed {
        return Err(ApiProblem::forbidden());
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct DismissForm {}

pub(super) async fn dismiss(
    State(state): State<AdminState>,
    platform: Option<Extension<PlatformControl>>,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, DismissForm>,
) -> Result<Response, ApiProblem> {
    hide(&state, platform.is_some(), guard.actor()).await?;
    let slug = &guard.actor().organisation().slug;
    Ok(Redirect::to(&format!("/app/o/{slug}/monitors")).into_response())
}

async fn api_items(
    State(state): State<AdminState>,
    platform: Option<Extension<PlatformControl>>,
    org: OrgRequest,
) -> Result<Json<Value>, ApiProblem> {
    let actor = org.actor();
    actor.require(Permission::Read)?;
    let steps = if platform.is_some() {
        items(&state, actor).await?
    } else {
        None
    };
    let steps = steps
        .unwrap_or_default()
        .iter()
        .map(|item| json!({"key": item.key(), "done": item.done}))
        .collect::<Vec<_>>();
    Ok(Json(json!({ "items": steps })))
}

async fn api_dismiss(
    State(state): State<AdminState>,
    platform: Option<Extension<PlatformControl>>,
    org: OrgRequest,
) -> Result<StatusCode, ApiProblem> {
    hide(&state, platform.is_some(), org.actor()).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(API, get(api_items))
        .route(DISMISS_API, post(api_dismiss))
}

pub(super) fn openapi() -> [OpenApiOperation; 2] {
    let organisation = json!({"$ref": "#/components/parameters/Organisation"});
    let step = json!({"type": "object", "required": ["key", "done"], "properties": {
        "key": {"type": "string", "enum": ["monitor", "collector", "page", "smtp", "telegram", "oidc"]},
        "done": {"type": "boolean"}
    }});
    [
        OpenApiOperation {
            method: Method::GET,
            path: API,
            operation: json!({
                "operationId": "gettingStarted",
                "summary": "First steps of the organisation created by setup, empty once done or hidden",
                "tags": ["Monitors"],
                "parameters": [organisation],
                "responses": {
                    "200": {"description": "Steps", "content": {"application/json": {"schema": {
                        "type": "object", "required": ["items"],
                        "properties": {"items": {"type": "array", "items": step}}
                    }}}},
                    "401": {"description": "Authentication required"},
                    "403": {"description": "Insufficient permission"}
                }
            }),
        },
        OpenApiOperation {
            method: Method::POST,
            path: DISMISS_API,
            operation: json!({
                "operationId": "dismissGettingStarted",
                "summary": "Hide the first steps for good, as a platform administrator",
                "tags": ["Monitors"],
                "parameters": [organisation, {"$ref": "#/components/parameters/CsrfToken"}],
                "responses": {
                    "204": {"description": "Hidden"},
                    "401": {"description": "Authentication required"},
                    "403": {"description": "Insufficient permission"}
                }
            }),
        },
    ]
}
