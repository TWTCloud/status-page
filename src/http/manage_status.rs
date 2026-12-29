use super::admin::{self, ActorId, AdminState, OpenApiOperation, OrgRequest, Permission};
use super::{manage_domains, manage_incidents, manage_pages, manage_subscribers};
use crate::page_domains::PageDomains;
use crate::store::{incidents, pages};
use crate::subscribers::Subscribers;
use crate::supplier_status::SupplierStatus;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::{Extension, Router};
use serde_json::{json, Value};
use std::sync::Arc;
use url::Url;

pub(crate) fn router(
    state: &AdminState,
    pages: pages::PageRepo,
    incidents: incidents::IncidentRepo,
    page_origin: Url,
    domains: Option<PageDomains>,
    subscribers: Subscribers,
    suppliers: Arc<SupplierStatus>,
) -> Router {
    manage_pages::router(pages)
        .layer(Extension(manage_pages::PageOrigin(page_origin)))
        .layer(Extension(manage_pages::SupplierAccess {
            suppliers,
            targets: state.targets.clone(),
        }))
        .merge(manage_domains::router(domains))
        .merge(manage_subscribers::router(subscribers))
        .merge(manage_incidents::router(incidents))
        .layer(Extension(state.targets.clone()))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .route_layer(middleware::from_fn(admin::admin_headers))
}

async fn authorize(
    State(state): State<AdminState>,
    user: OrgRequest,
    mut request: Request,
    next: Next,
) -> Result<Response, admin::ApiProblem> {
    let actor = user.actor();
    actor.require(Permission::Read)?;
    if request.uri().path() == "/api/v1/sms-gateway" {
        actor.require(Permission::ManageChannels)?;
    }
    let scope = actor.scope();
    let writer = match actor.id() {
        ActorId::Account(id) => pages::AuditActor::Account(id),
        ActorId::Token(id) => pages::AuditActor::Token(id),
    };
    let grant = if actor.allows(Permission::ManagePages) {
        manage_pages::PageActor::writer(scope, writer)
    } else {
        manage_pages::PageActor::reader(scope)
    };
    let can_edit = actor.allows(Permission::ManageIncidents);
    let authority = if actor.session().is_some() {
        // OrgRequest already verified the origin and CSRF proof for unsafe methods.
        incidents::Authority::Session {
            can_edit,
            csrf_verified: !request.method().is_safe(),
        }
    } else if can_edit {
        incidents::Authority::Bearer(incidents::Grant::Write)
    } else {
        incidents::Authority::Bearer(incidents::Grant::Read)
    };
    let (kind, id) = actor.id().parts();
    request.extensions_mut().insert(grant);
    request.extensions_mut().insert(manage_incidents::Identity {
        scope,
        now: state.now(),
        actor: incidents::Actor {
            id: format!("{kind}:{id}"),
            authority,
        },
    });
    Ok(next.run(request).await)
}

pub(crate) fn openapi() -> Vec<OpenApiOperation> {
    let path_ops = [
        (
            "/api/v1/pages",
            &[(Method::GET, "List pages", 200), (Method::POST, "Create a page", 201)][..],
        ),
        (
            "/api/v1/pages/{page}",
            &[
                (Method::GET, "Read a page", 200),
                (Method::PUT, "Replace page copy", 200),
                (Method::DELETE, "Delete a page", 204),
            ],
        ),
        ("/api/v1/pages/{page}/publish", &[(Method::POST, "Publish a page", 200)]),
        (
            "/api/v1/pages/{page}/unpublish",
            &[(Method::POST, "Unpublish a page", 200)],
        ),
        (
            "/api/v1/pages/{page}/automation",
            &[
                (Method::GET, "Read the automatic incident messages of a page", 200),
                (Method::PUT, "Replace the automatic incident messages of a page", 200),
            ],
        ),
        (
            "/api/v1/pages/{page}/subscriptions",
            &[
                (Method::GET, "Read how visitors may subscribe to a page", 200),
                (Method::PUT, "Choose how visitors may subscribe to a page", 200),
            ],
        ),
        (
            "/api/v1/pages/{page}/subscribers",
            &[
                (Method::GET, "List the email or SMS subscribers of a page", 200),
                (Method::POST, "Invite a number to confirm SMS delivery", 202),
            ],
        ),
        (
            "/api/v1/sms-gateway",
            &[
                (Method::GET, "Read the organisation's SMS gateway and quota state", 200),
                (Method::PUT, "Configure the organisation's HTTPS SMS gateway", 204),
            ],
        ),
        (
            "/api/v1/pages/{page}/subscribers/{subscriber}",
            &[(Method::DELETE, "Delete a subscriber", 204)],
        ),
        (
            "/api/v1/pages/{page}/groups",
            &[
                (Method::GET, "List component groups", 200),
                (Method::POST, "Create a component group", 201),
            ],
        ),
        (
            "/api/v1/pages/{page}/groups/reorder",
            &[(Method::PUT, "Reorder component groups", 204)],
        ),
        (
            "/api/v1/pages/{page}/groups/{group}",
            &[
                (Method::GET, "Read a component group", 200),
                (Method::PUT, "Replace a component group", 200),
                (Method::DELETE, "Delete a component group", 204),
            ],
        ),
        (
            "/api/v1/pages/{page}/components",
            &[
                (Method::GET, "List components", 200),
                (Method::POST, "Create a component", 201),
            ],
        ),
        (
            "/api/v1/pages/{page}/supplier-preview",
            &[(Method::POST, "Read a supplier's status page", 200)],
        ),
        (
            "/api/v1/pages/{page}/components/reorder",
            &[(Method::PUT, "Reorder components", 204)],
        ),
        (
            "/api/v1/pages/{page}/components/overrides",
            &[(Method::PUT, "Set component overrides", 204)],
        ),
        (
            "/api/v1/pages/{page}/components/{component}",
            &[
                (Method::GET, "Read a component", 200),
                (Method::PUT, "Replace a component", 200),
                (Method::DELETE, "Delete a component", 204),
            ],
        ),
        (
            "/api/v1/pages/{page}/domains",
            &[
                (Method::GET, "List custom domains", 200),
                (Method::POST, "Add a custom domain", 201),
            ],
        ),
        (
            "/api/v1/pages/{page}/domains/{domain}",
            &[(Method::DELETE, "Remove a custom domain", 204)],
        ),
        (
            "/api/v1/pages/{page}/domains/{domain}/check",
            &[(Method::POST, "Check the DNS records of a custom domain", 200)],
        ),
        (
            "/api/v1/incidents",
            &[
                (
                    Method::GET,
                    "List incidents across the organisation or on a selected page",
                    200,
                ),
                (Method::POST, "Create a private incident draft", 201),
            ],
        ),
        (
            "/api/v1/incidents/{id}",
            &[
                (Method::GET, "Read an incident", 200),
                (Method::PATCH, "Edit an incident", 200),
            ],
        ),
        (
            "/api/v1/incidents/{id}/updates",
            &[
                (Method::GET, "List incident updates", 200),
                (Method::POST, "Append an incident update", 201),
            ],
        ),
        (
            "/api/v1/incidents/{id}/publish",
            &[(Method::POST, "Publish an incident", 200)],
        ),
        (
            "/api/v1/incidents/{id}/resolve",
            &[(Method::POST, "Resolve an incident", 200)],
        ),
        (
            "/api/v1/incidents/{id}/take-over",
            &[(Method::POST, "Stop the automation of an incident", 200)],
        ),
        (
            "/api/v1/incidents/{id}/report",
            &[
                (Method::GET, "Read an incident report", 200),
                (Method::PUT, "Save an incident report", 200),
            ],
        ),
        (
            "/api/v1/incidents/{id}/report/publish",
            &[(Method::POST, "Publish an incident report", 200)],
        ),
        (
            "/api/v1/incidents/{id}/report/withdraw",
            &[(Method::POST, "Return an incident report to draft", 200)],
        ),
        (
            "/api/v1/incident-templates",
            &[
                (Method::GET, "List incident templates", 200),
                (Method::POST, "Create an incident template", 201),
            ],
        ),
        (
            "/api/v1/incident-templates/{id}",
            &[(Method::PUT, "Replace an incident template", 200)],
        ),
        (
            "/api/v1/maintenances/{id}/announcements",
            &[(Method::POST, "Publish a maintenance announcement", 200)],
        ),
        (
            "/api/v1/maintenances/{rule}/announcements/{id}",
            &[
                (Method::GET, "Read a maintenance announcement", 200),
                (Method::DELETE, "Withdraw a maintenance announcement", 200),
            ],
        ),
    ];
    path_ops
        .into_iter()
        .flat_map(|(path, ops)| {
            ops.iter()
                .map(move |(method, summary, status)| operation(path, method.clone(), summary, *status))
        })
        .collect()
}

fn operation(path: &'static str, method: Method, summary: &str, status: u16) -> OpenApiOperation {
    let mut parameters = vec![json!({"$ref":"#/components/parameters/Organisation"})];
    for segment in path.split('/') {
        if let Some(name) = segment.strip_prefix('{').and_then(|param| param.strip_suffix('}')) {
            parameters.push(parameter(name, "path", true));
        }
    }
    let page_operation = path.starts_with("/api/v1/pages") || path == "/api/v1/sms-gateway";
    if !method.is_safe() {
        parameters.push(json!({"$ref":"#/components/parameters/CsrfToken"}));
        if !page_operation {
            parameters.push(json!({"$ref":"#/components/parameters/IdempotencyKey"}));
        }
    }
    let incident_list = method == Method::GET && path == "/api/v1/incidents";
    if incident_list || (method == Method::GET && path.ends_with("/updates")) {
        if incident_list {
            let mut page = parameter("page_id", "query", false);
            page["description"] = json!("Restricts the list to a page in the selected organisation.");
            parameters.push(page);
            parameters.push(json!({
                "name": "phase", "in": "query",
                "schema": {"type": "string", "enum": ["active", "drafts", "resolved"]}
            }));
        }
        parameters.push(parameter("cursor", "query", false));
        parameters.push(parameter("limit", "query", false));
    }
    let mut operation = json!({
        "summary": summary,
        "tags": [if page_operation {"Status pages"} else {"Public incidents and maintenance"}],
        "parameters": parameters,
        "responses": {
            (status.to_string()): {"description": StatusCode::from_u16(status).unwrap().canonical_reason().unwrap()},
            "401": {"description": "Authentication required"},
            "403": {"description": "Insufficient permission or invalid session CSRF proof"},
            "404": {"description": "Resource unavailable in the selected organisation"},
            "422": {"description": "Validation failed"}
        }
    });
    if incident_list {
        operation["responses"]["400"] = json!({
            "description": "Invalid page, phase, cursor or limit",
            "content": {"application/problem+json": {"example": {
                "type": "about:blank", "status": 400, "title": "Invalid page query",
                "code": "invalid_page_query", "errors": []
            }}}
        });
    }
    if matches!(method, Method::PUT | Method::PATCH | Method::POST)
        && !path.ends_with("/publish")
        && !path.ends_with("/unpublish")
        && !path.ends_with("/withdraw")
        && !path.ends_with("/check")
        && !path.ends_with("/take-over")
    {
        operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"type":"object"}}}});
    }
    if path.ends_with("/subscriptions") {
        let properties = json!({
            "email": {"type": "boolean"},
            "browser": {"type": "boolean", "description": "Allow browser notifications. Off for new pages."},
            "sms": {"type": "boolean", "description": "Enable organisation-managed SMS invitations and messages. Off by default."}
        });
        if method == Method::PUT {
            operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": {
                "type": "object", "additionalProperties": false, "properties": properties,
                "description": "An omitted channel keeps its current setting."
            }}}});
        }
        let mut view = properties;
        for field in [
            "email_available",
            "email_limit_reached",
            "confirmation_limit_reached",
            "email_delayed",
            "sms_available",
        ] {
            view[field] = json!({"type": "boolean"});
        }
        for field in ["email_subscribers", "browser_subscribers", "sms_subscribers"] {
            view[field] = json!({"type": "integer", "minimum": 0});
        }
        operation["responses"]["200"]["content"]["application/json"]["schema"] =
            json!({"type": "object", "properties": view});
    }
    if path.ends_with("/subscribers") {
        if method == Method::GET {
            operation["parameters"].as_array_mut().unwrap().extend([
                json!({"name":"kind","in":"query","schema":{"enum":["email","sms"],"default":"email"}}),
                parameter("cursor", "query", false),
                parameter("limit", "query", false),
            ]);
            operation["responses"]["200"]["content"]["application/json"]["schema"] = json!({
                "type":"object", "properties":{
                    "items":{"type":"array","items":{"type":"object","properties":{
                        "id":{"type":"integer"}, "email":{"type":"string"}, "phone_suffix":{"type":"string"},
                        "sms_purpose":{"enum":["incidents","team"]}, "confirmed":{"type":"boolean"},
                        "every_update":{"type":"boolean"}, "created_at":{"type":"integer"},
                        "component_ids":{"type":["array","null"],"items":{"type":"integer"}}
                    }}},
                    "next_cursor":{"type":["string","null"]}
                }
            });
        } else {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                "type":"object","additionalProperties":false,"required":["number","purpose"],"properties":{
                    "number":{"type":"string","pattern":"^\\+[1-9][0-9]{3,14}$"},
                    "purpose":{"enum":["incidents","team","test"]}
                }
            }}}});
            operation["responses"]["429"] = json!({"description":"Invitation or daily SMS limit reached"});
        }
    }
    if path == "/api/v1/sms-gateway" {
        let settings = json!({
            "type":"object","additionalProperties":false,
            "required":["url","country_prefixes","daily_limit","recipient_field","message_field","idempotency_header"],
            "properties":{
                "url":{"type":"string","format":"uri","description":"HTTPS POST endpoint without credentials or a query."},
                "country_prefixes":{"type":"array","minItems":1,"items":{"type":"string","pattern":"^\\+[1-9][0-9]{0,2}$"}},
                "daily_limit":{"type":"integer","minimum":1,"maximum":u32::MAX},
                "recipient_field":{"type":"string"},"message_field":{"type":"string"},
                "extra_fields":{"type":"object","description":"Fixed JSON fields without confidential values."},
                "idempotency_header":{"type":"string"}
            }
        });
        if method == Method::PUT {
            operation["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{
                "type":"object","additionalProperties":false,"required":["settings"],"properties":{
                    "settings":settings,"key":{"type":"string","writeOnly":true,"description":"Bearer key. Required for a new URL."}
                }
            }}}});
        } else {
            operation["responses"]["200"]["content"]["application/json"]["schema"] = json!({
                "type":["object","null"],"properties":{"settings":settings,"limit_reached":{"type":"boolean"}}
            });
        }
    }
    if path.ends_with("/report/publish") {
        operation["requestBody"] = json!({"required": false, "content": {"application/json": {"schema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {"notify_subscribers": {
                "type": "boolean", "default": false,
                "description": "Also send the report by email to the subscribers the incident concerned."
            }}
        }}}});
    }
    if path == "/api/v1/maintenances/{id}/announcements" && method == Method::POST {
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["page_id", "occurrence", "name", "body_markdown"],
            "properties": {
                "page_id": {"type": "integer", "minimum": 1},
                "occurrence": {"type": "string"},
                "name": {"type": "string"},
                "body_markdown": {"type": "string"},
                "component_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}},
                "notify_subscribers": {"type": "boolean", "default": false,
                    "description": "Queue the announcement once for matching email subscribers. On edits, leave this field absent to preserve the existing email settings."},
                "reminder_hours": {"type": ["integer", "null"], "minimum": 1, "maximum": u32::MAX,
                    "description": "With notify_subscribers set to true, send one reminder this many elapsed hours before the start. The console suggests 24. Omit or set to null to disable the reminder."}
            }
        }}}});
    }
    OpenApiOperation {
        method,
        path,
        operation,
    }
}

fn parameter(name: &str, location: &str, required: bool) -> Value {
    json!({"name":name, "in":location, "required":required, "schema":{"type":"integer","minimum":1}})
}
