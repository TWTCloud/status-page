use super::api::{AUDIT, INVITATION, INVITATIONS, MEMBER, MEMBERS, ORGANISATION, ORGANISATIONS, RESEND, TOKEN, TOKENS};
use crate::http::admin::OpenApiOperation;
use axum::http::Method;
use serde_json::json;

const PUSH: &str = "/api/v1/monitors/{id}/heartbeats";

pub fn openapi() -> Vec<OpenApiOperation> {
    let member_roles = json!({"type": "string", "enum": ["owner", "admin", "editor", "viewer"]});
    let role = json!({"type": "object", "required": ["role"], "properties": {"role": member_roles}});
    let invite = json!({"type": "object", "required": ["email", "role"], "properties": {
        "email": {"type": "string", "format": "email"}, "role": member_roles
    }});
    let prefs = json!({"type": "object", "properties": {
        "name": {"type": "string", "maxLength": 128},
        "slug": {"type": "string", "maxLength": 64, "pattern": "^[a-z0-9]+(?:-+[a-z0-9]+)*$"},
        "time_zone": {"type": "string", "default": "UTC"},
        "audit_retention_days": {"type": "integer", "minimum": 1, "default": 365},
        "default_channel_id": {"type": ["integer", "null"]}
    }});
    let confirm = json!({"type": "object", "required": ["confirm"], "properties": {
        "confirm": {"type": "string", "description": "The organisation name"}
    }});
    let token = json!({"type": "object", "required": ["name", "scope"], "properties": {
        "name": {"type": "string", "maxLength": 128},
        "scope": {"type": "string", "enum": ["read", "write", "admin", "push"]},
        "monitor_id": {"type": ["integer", "null"], "description": "Required for push scope"},
        "expires_at": {"type": ["integer", "null"], "description": "UTC Unix seconds"}
    }});
    [
        (
            Method::POST,
            ORGANISATIONS,
            "Create an organisation with the signed-in account as owner",
            201,
            false,
            Some(json!({
                "type": "object",
                "required": ["name", "slug", "time_zone"],
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 128},
                    "slug": {"type": "string", "maxLength": 64, "pattern": "^[a-z0-9]+(?:-+[a-z0-9]+)*$"},
                    "time_zone": {"type": "string", "example": "Europe/Paris"}
                },
                "additionalProperties": false
            })),
        ),
        (
            Method::GET,
            ORGANISATION,
            "Read organisation settings",
            200,
            false,
            None,
        ),
        (
            Method::PATCH,
            ORGANISATION,
            "Update organisation settings",
            200,
            false,
            Some(prefs),
        ),
        (
            Method::DELETE,
            ORGANISATION,
            "Delete the organisation and its data",
            204,
            false,
            Some(confirm),
        ),
        (Method::GET, MEMBERS, "List members", 200, true, None),
        (Method::GET, MEMBER, "Read a membership", 200, false, None),
        (
            Method::PATCH,
            MEMBER,
            "Change a member's role",
            200,
            false,
            Some(role.clone()),
        ),
        (Method::DELETE, MEMBER, "Remove a member", 204, false, None),
        (Method::GET, INVITATIONS, "List invitations", 200, true, None),
        (
            Method::POST,
            INVITATIONS,
            "Send a seven-day invitation by email",
            201,
            false,
            Some(invite),
        ),
        (Method::GET, INVITATION, "Read invitation metadata", 200, false, None),
        (
            Method::PATCH,
            INVITATION,
            "Change the role offered by an invitation",
            200,
            false,
            Some(role),
        ),
        (Method::DELETE, INVITATION, "Revoke an invitation", 204, false, None),
        (
            Method::POST,
            RESEND,
            "Replace the invitation code and send it by email",
            200,
            false,
            None,
        ),
        (Method::GET, TOKENS, "List active token metadata", 200, true, None),
        (
            Method::POST,
            TOKENS,
            "Issue a token and return the secret once",
            201,
            false,
            Some(token),
        ),
        (Method::GET, TOKEN, "Read token metadata", 200, false, None),
        (Method::DELETE, TOKEN, "Revoke a token", 204, false, None),
        (Method::GET, AUDIT, "List recent audit events", 200, true, None),
        (
            Method::POST,
            PUSH,
            "Submit a heartbeat for a push monitor",
            204,
            false,
            Some(json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["up", "down"], "default": "up"},
                    "msg": {"type": ["string", "null"], "maxLength": 200},
                    "ping_ms": {"type": ["integer", "null"], "minimum": 0}
                },
                "additionalProperties": false
            })),
        ),
    ]
    .into_iter()
    .map(|(method, path, summary, status, paginated, body)| {
        let reauthentication =
            (path == ORGANISATION && method == Method::DELETE) || (path == TOKENS && method == Method::POST);
        let creating_organisation = path == ORGANISATIONS;
        let mut parameters = Vec::new();
        if !creating_organisation {
            parameters.push(json!({"$ref": "#/components/parameters/Organisation"}));
        }
        if method != Method::GET && path != PUSH {
            parameters.push(json!({"$ref": "#/components/parameters/CsrfToken"}));
            if !(creating_organisation || path == ORGANISATION && method == Method::DELETE) {
                parameters.push(json!({"$ref": "#/components/parameters/IdempotencyKey"}));
            }
        }
        if path.contains("{id}") {
            parameters.push(json!({"in": "path", "name": "id", "required": true, "schema": {"type": "integer"}}));
        }
        if paginated {
            parameters.push(json!({"in": "query", "name": "limit", "schema": {
                "type": "integer", "minimum": 1, "maximum": 100
            }}));
            parameters.push(json!({"in": "query", "name": "cursor", "schema": {"type": "string"}}));
        }
        let problem = |description| {
            json!({"description": description, "content": {
                "application/problem+json": {"schema": {"type": "object"}}
            }})
        };
        let mut operation = json!({
            "summary": summary,
            "parameters": parameters,
            "responses": {
                status.to_string(): {"description": summary},
                "400": problem("Invalid request"),
                "401": problem("Authentication required"),
                "403": problem("Permission or reauthentication required"),
                "404": problem("Resource unavailable in scope"),
                "409": problem("Conflict"),
                "422": problem("Invalid field"),
                "429": problem("Bearer rate limit exceeded")
            }
        });
        if let Some(schema) = body {
            operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
        }
        if reauthentication {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!("Requires verified recent reauthentication.");
        }
        if creating_organisation {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!("Requires platform administration or permission to create organisations.");
        }
        if path == PUSH {
            operation["security"] = json!([{"bearerAuth": []}]);
            operation["description"] = json!("Requires a Push credential bound to the addressed monitor.");
        }
        let payload = if creating_organisation {
            Some(json!({"type": "object", "required": [
                "id", "slug", "name", "time_zone", "audit_retention_days", "default_channel_id"
            ], "properties": {
                "id": {"type": "integer"},
                "slug": {"type": "string"},
                "name": {"type": "string"},
                "time_zone": {"type": "string"},
                "audit_retention_days": {"type": "integer", "default": 365},
                "default_channel_id": {"type": ["integer", "null"]}
            }}))
        } else if paginated {
            Some(
                json!({"type": "object", "required": ["items", "next_cursor"], "properties": {
                    "items": {"type": "array", "items": {"type": "object"}},
                    "next_cursor": {"type": ["string", "null"]}
                }}),
            )
        } else if path == TOKENS && method == Method::POST {
            Some(json!({"type": "object", "required": ["id", "secret"], "properties": {
                "id": {"type": "integer"},
                "secret": {"type": "string", "description": "Returned once. The response is no-store."}
            }}))
        } else if status == 204 {
            None
        } else {
            Some(json!({"type": "object"}))
        };
        if let Some(schema) = payload {
            operation["responses"][status.to_string()]["content"] = json!({"application/json": {"schema": schema}});
        }
        OpenApiOperation {
            method,
            path,
            operation,
        }
    })
    .collect::<Vec<OpenApiOperation>>()
}
