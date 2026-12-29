use super::super::roles::{MAX_DESCRIPTION, MAX_NAME};
use super::api::{
    ASSIGNABLE_ROLES, AUDIT, DELETION, DELIVERY, DUPLICATE_ROLE, GROUP, GROUPS, INVITATION, INVITATIONS, ME, MEMBER,
    MEMBERS, ORGANISATION, ORGANISATIONS, RESEND, ROLE, ROLES, TOKEN, TOKENS,
};
use crate::http::admin::{OpenApiOperation, Permission};
use axum::http::Method;
use serde_json::{json, Map, Value};

const PUSH: &str = "/api/v1/monitors/{id}/heartbeats";

fn schema(name: &str) -> Value {
    json!({"$ref": format!("#/components/schemas/{name}")})
}

pub(crate) fn openapi_schemas() -> Map<String, Value> {
    let role_key = schema("OrganisationRoleKey");
    let permissions = schema("OrganisationPermission");
    let role_name = json!({"type": "string", "minLength": 1, "maxLength": MAX_NAME});
    let editable_permissions = Permission::DELEGABLE.iter().map(|permission| permission.as_str());
    let role_input = json!({"type": "object", "required": ["name", "permissions"], "additionalProperties": false,
        "properties": {
            "name": role_name,
            "description": {"type": ["string", "null"], "maxLength": MAX_DESCRIPTION},
            "permissions": {
                "type": "array",
                "description": "Read is always included. The caller must hold all supplied permissions.",
                "items": {"enum": editable_permissions.chain(["read"]).collect::<Vec<_>>()}
            }
        }
    });
    let role_definition = json!({"type": "object",
        "required": ["key", "name", "description", "permissions", "members", "invitations", "groups", "predefined"],
        "properties": {
            "key": role_key,
            "name": {"type": "string"},
            "description": {"type": ["string", "null"]},
            "permissions": {"type": "array", "items": permissions},
            "members": {"type": "integer", "minimum": 0},
            "invitations": {"type": "integer", "minimum": 0, "description": "Pending, unexpired invitations."},
            "groups": {"type": "integer", "minimum": 0, "description": "User groups holding this role."},
            "predefined": {"type": "boolean"}
        }
    });
    let member_view = json!({"type": "object",
        "required": ["account_id", "email", "role", "created_at", "active"],
        "properties": {
            "account_id": {"type": "integer"},
            "email": {"type": "string", "format": "email"},
            "role": role_key,
            "role_name": {"type": "string", "description": "Custom role name, when applicable."},
            "created_at": {"type": "integer"},
            "active": {"type": "boolean"}
        }
    });
    let group_view = json!({"type": "object",
        "required": ["id", "name", "role", "members"],
        "properties": {
            "id": {"type": "integer"},
            "name": {"type": "string"},
            "role": role_key,
            "role_name": {"type": "string", "description": "Custom role name, when applicable."},
            "members": {"type": "array", "items": {"type": "string", "format": "email"}}
        }
    });
    let invitation_view = json!({"type": "object",
        "required": ["id", "email", "role", "created_at", "expires_at", "accepted_at", "revoked_at"],
        "properties": {
            "id": {"type": "integer"},
            "email": {"type": "string", "format": "email"},
            "role": role_key,
            "role_name": {"type": "string", "description": "Custom role name, when available."},
            "created_at": {"type": "integer"},
            "expires_at": {"type": "integer"},
            "accepted_at": {"type": ["integer", "null"]},
            "revoked_at": {"type": ["integer", "null"]}
        }
    });
    let audit_view = json!({"type": "object",
        "required": ["id", "actor_kind", "actor_id", "resource", "resource_id", "action", "occurred_at"],
        "properties": {
            "id": {"type": "integer"},
            "actor_kind": {"enum": ["account", "token", "automation"]},
            "actor_id": {"type": "integer"},
            "actor_name": {"type": "string", "description": "Account email or token name within this organisation, when requested and the caller can list the corresponding members or tokens."},
            "resource": {"type": "string"},
            "resource_id": {"type": ["integer", "null"]},
            "action": {"type": "string"},
            "occurred_at": {"type": "integer"},
            "provider": {"type": "string"},
            "detail": {"oneOf": [
                {"type": "object", "required": ["kind", "name", "before", "after"], "properties": {
                    "kind": {"const": "role_changed"},
                    "name": {"type": "string"},
                    "before": {"type": "array", "items": permissions},
                    "after": {"type": "array", "items": permissions}
                }},
                {"type": "object", "required": ["kind", "before", "after"], "properties": {
                    "kind": {"const": "role_assigned"},
                    "before": {"oneOf": [role_key, {"type": "null"}]},
                    "after": {"oneOf": [role_key, {"type": "null"}]},
                    "before_name": {"type": "string", "description": "Previous custom role name, when applicable."},
                    "after_name": {"type": "string", "description": "New custom role name, when applicable."}
                }},
                {"type": "object", "required": ["kind", "name", "before", "after"], "properties": {
                    "kind": {"const": "group_access"},
                    "name": {"type": "string", "description": "User group the role is held through."},
                    "before": {"oneOf": [role_key, {"type": "null"}]},
                    "after": {"oneOf": [role_key, {"type": "null"}]},
                    "before_name": {"type": "string", "description": "Previous custom role name, when applicable."},
                    "after_name": {"type": "string", "description": "New custom role name, when applicable."}
                }}
            ]}
        }
    });
    [
        ("OrganisationPermission", json!({"enum": Permission::ALL})),
        ("OrganisationRoleInput", role_input),
        ("OrganisationRole", role_definition),
        ("OrganisationMember", member_view),
        ("OrganisationGroup", group_view),
        ("OrganisationInvitation", invitation_view),
        ("OrganisationAuditEntry", audit_view),
    ]
    .into_iter()
    .map(|(name, schema)| (name.to_owned(), schema))
    .collect()
}

fn problem(name: &str) -> Value {
    json!({"$ref": format!("#/components/responses/OrganisationAccess{name}")})
}

pub(crate) fn openapi_responses() -> Map<String, Value> {
    [
        ("InvalidRequest", "Invalid request"),
        ("AuthenticationRequired", "Authentication required"),
        ("PermissionRequired", "Permission or reauthentication required"),
        ("ResourceUnavailable", "Resource unavailable in scope"),
        ("Conflict", "Conflict"),
        ("InvalidField", "Invalid field"),
        ("RateLimitExceeded", "Bearer rate limit exceeded"),
    ]
    .into_iter()
    .map(|(name, description)| {
        (
            format!("OrganisationAccess{name}"),
            json!({"description": description, "content": {
                "application/problem+json": {"schema": {"type": "object"}}
            }}),
        )
    })
    .collect()
}

pub fn openapi() -> Vec<OpenApiOperation> {
    let role_key = schema("OrganisationRoleKey");
    let role_change = json!({"type": "object", "required": ["role"], "additionalProperties": false,
        "properties": {"role": role_key}});
    let invite = json!({"type": "object", "required": ["email", "role"], "additionalProperties": false,
        "properties": {"email": {"type": "string", "format": "email"}, "role": role_key}
    });
    let role_name = json!({"type": "string", "minLength": 1, "maxLength": MAX_NAME});
    let duplicate = json!({"type": "object", "required": ["name"], "additionalProperties": false,
        "properties": {"name": role_name}
    });
    let role_option = json!({"type": "object", "required": ["key", "name"],
        "properties": {"key": role_key, "name": {"type": "string"}}
    });
    let losses = json!({"type": "object", "required": ["monitors", "pages", "members", "incidents"], "properties": {
        "monitors": {"type": "integer", "minimum": 0},
        "pages": {"type": "integer", "minimum": 0},
        "members": {"type": "integer", "minimum": 0, "description": "Accounts losing access, user groups included."},
        "incidents": {"type": "integer", "minimum": 0}
    }});
    let delivery = json!({"type": "object", "required": ["email"], "properties": {"email": {"type": "boolean"}}});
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
        (Method::GET, DELETION, "Count what deleting the organisation takes away", 200, false, None),
        (Method::GET, ROLES, "List predefined and organisation roles", 200, false, None),
        (Method::POST, ROLES, "Create an organisation role", 201, false, Some(schema("OrganisationRoleInput"))),
        (Method::GET, ASSIGNABLE_ROLES, "List roles the caller can assign", 200, false, None),
        (Method::GET, ROLE, "Read an organisation role", 200, false, None),
        (Method::PATCH, ROLE, "Replace an organisation role's definition", 200, false, Some(schema("OrganisationRoleInput"))),
        (Method::DELETE, ROLE, "Delete an unused organisation role", 204, false, None),
        (Method::POST, DUPLICATE_ROLE, "Duplicate an organisation or predefined role", 201, false, Some(duplicate)),
        (Method::GET, MEMBERS, "List members", 200, true, None),
        (Method::GET, MEMBER, "Read a membership", 200, false, None),
        (
            Method::PATCH,
            MEMBER,
            "Change a member's role",
            200,
            false,
            Some(role_change.clone()),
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
        (Method::GET, DELIVERY, "Tell whether invitations can leave by email", 200, false, None),
        (Method::GET, INVITATION, "Read invitation metadata", 200, false, None),
        (
            Method::PATCH,
            INVITATION,
            "Change the role offered by an invitation",
            200,
            false,
            Some(role_change),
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
        (Method::GET, ME, "Read the signed-in account's organisations and rights", 200, false, None),
        (Method::GET, GROUPS, "List the user groups with access to the organisation", 200, false, None),
        (Method::DELETE, GROUP, "Withdraw a user group's access to the organisation", 204, false, None),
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
        let role_management = matches!(path, ROLES | ROLE | DUPLICATE_ROLE);
        let reauthentication = (path == ORGANISATION && method == Method::DELETE)
            || (path == TOKENS && method == Method::POST)
            || (path == ROLE && (method == Method::PATCH || method == Method::DELETE));
        let creating_organisation = path == ORGANISATIONS;
        let mut parameters = Vec::new();
        if !(creating_organisation || path == ME) {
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
        if path.contains("{role}") {
            parameters.push(json!({"in": "path", "name": "role", "required": true, "schema": role_key}));
        }
        if paginated {
            parameters.push(json!({"in": "query", "name": "limit", "schema": {
                "type": "integer", "minimum": 1, "maximum": 100
            }}));
            parameters.push(json!({"in": "query", "name": "cursor", "schema": {"type": "string"}}));
        }
        if path == AUDIT {
            parameters.push(json!({
                "in": "query",
                "name": "include_actor_names",
                "description": "Include author names where the caller has access to the corresponding members or tokens.",
                "schema": {"type": "boolean", "default": false}
            }));
        }
        let mut operation = json!({
            "summary": summary,
            "parameters": parameters,
            "responses": {
                status.to_string(): {"description": summary},
                "400": problem("InvalidRequest"),
                "401": problem("AuthenticationRequired"),
                "403": problem("PermissionRequired"),
                "404": problem("ResourceUnavailable"),
                "409": problem("Conflict"),
                "422": problem("InvalidField"),
                "429": problem("RateLimitExceeded")
            }
        });
        if let Some(schema) = body {
            operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
        }
        if role_management {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!(match path {
                ROLE if reauthentication =>
                    "Requires Manage roles and recent reauthentication. Only custom roles whose permissions the caller holds may be changed or deleted.",
                ROLES if method == Method::POST =>
                    "Requires Manage roles. The caller must hold all supplied permissions.",
                DUPLICATE_ROLE =>
                    "Requires Manage roles. Owner-only permissions are omitted and the caller must hold the copied permissions.",
                _ => "Requires Manage roles."
            });
        } else if reauthentication {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!("Requires verified recent reauthentication.");
        }
        if path == ASSIGNABLE_ROLES {
            operation["description"] = json!("Requires Manage members. Returns roles whose full permissions are held by the caller.");
        }
        if path == DELETION {
            operation["description"] = json!("Requires the right to delete the organisation.");
        }
        if path == DELIVERY {
            operation["description"] = json!("Requires Manage members. While false, new invitations wait for email to be set up.");
        }
        if creating_organisation {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!("Requires platform administration or permission to create organisations.");
        }
        if path == ME {
            operation["security"] = json!([{"sessionAuth": []}]);
            operation["description"] = json!("Requires a browser session.");
        }
        if path == PUSH {
            operation["security"] = json!([{"bearerAuth": []}]);
            operation["description"] = json!("Requires a Push credential bound to the addressed monitor.");
        }
        if path == ROLE && method == Method::DELETE {
            operation["responses"]["409"] = json!({
                "description": "Role still in use, or a predefined role",
                "content": {"application/problem+json": {"schema": {"type": "object", "properties": {
                    "code": {"enum": ["role_in_use", "predefined_role", "idempotency_conflict"]},
                    "members": {"type": "integer", "minimum": 0, "description": "Present when role_in_use."},
                    "invitations": {"type": "integer", "minimum": 0, "description": "Present when role_in_use."},
                    "groups": {"type": "integer", "minimum": 0, "description": "Present when role_in_use."}
                }}}}
            });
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
            let item = match path {
                MEMBERS => schema("OrganisationMember"),
                INVITATIONS => schema("OrganisationInvitation"),
                AUDIT => schema("OrganisationAuditEntry"),
                _ => json!({"type": "object"}),
            };
            Some(
                json!({"type": "object", "required": ["items", "next_cursor"], "properties": {
                    "items": {"type": "array", "items": item},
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
            Some(match path {
                ROLES if method == Method::GET => json!({"type": "array", "items": schema("OrganisationRole")}),
                ROLES | ROLE | DUPLICATE_ROLE => schema("OrganisationRole"),
                ASSIGNABLE_ROLES => json!({"type": "array", "items": role_option}),
                GROUPS => json!({"type": "array", "items": schema("OrganisationGroup")}),
                MEMBER => schema("OrganisationMember"),
                DELETION => losses.clone(),
                DELIVERY => delivery.clone(),
                INVITATIONS | INVITATION | RESEND => schema("OrganisationInvitation"),
                _ => json!({"type": "object"}),
            })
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
