use super::{schedule, API, CALENDAR, DETAIL, END, NOW, START};
use crate::http::admin::OpenApiOperation;
use axum::http::Method;
use serde_json::{json, Value};

pub fn openapi() -> Vec<OpenApiOperation> {
    [
        (Method::GET, API, "listMaintenances", "List maintenance rules", 200),
        (Method::POST, API, "createMaintenance", "Create a maintenance rule", 201),
        (Method::GET, DETAIL, "getMaintenance", "Read a maintenance rule", 200),
        (Method::PUT, DETAIL, "replaceMaintenance", "Replace a maintenance rule", 200),
        (Method::DELETE, DETAIL, "deleteMaintenance", "Delete a maintenance rule", 204),
        (Method::POST, START, "startMaintenance", "Start a manual maintenance", 200),
        (Method::POST, END, "endMaintenance", "End a manual maintenance", 200),
        (Method::POST, NOW, "startImmediateMaintenance", "Start a bounded window on one monitor or group", 201),
        (Method::GET, CALENDAR, "maintenanceCalendar", "Project the active and next scheduled windows per rule in a local week", 200),
    ]
    .into_iter()
    .map(|(method, path, operation_id, summary, status)| {
        let mut parameters = vec![json!({"$ref": "#/components/parameters/Organisation"})];
        if path.contains("{id}") {
            parameters.push(json!({"name": "id", "in": "path", "required": true, "schema": id()}));
        }
        if method != Method::GET {
            parameters.push(json!({"$ref": "#/components/parameters/CsrfToken"}));
            parameters.push(json!({"$ref": "#/components/parameters/IdempotencyKey"}));
        }
        if method == Method::GET && (path == API || path == CALENDAR) {
            parameters.push(query("cursor", json!({"type": "string"})));
            parameters.push(query("limit", json!({"type": "integer", "minimum": 1, "maximum": 100})));
        }
        if path == CALENDAR {
            parameters.push(query("rule_id", json!({
                "type": "integer", "minimum": 1,
                "description": "Project only this rule in the organisation. Cannot be combined with a cursor."
            })));
            parameters.push(query("week", json!({
                "type": "string", "format": "date",
                "description": "A date in the requested week, Monday to Sunday in the organisation's zone. Defaults to the current week."
            })));
        }
        let response = match path {
            API if method == Method::GET => Some(page(rule(true))),
            CALENDAR => Some(calendar()),
            _ if status == 204 => None,
            _ => Some(rule(true)),
        };
        let success = response.map_or_else(
            || json!({"description": "Deleted"}),
            |schema| json!({"description": "Success", "content": {"application/json": {"schema": schema}}}),
        );
        let mut operation = json!({
            "operationId": operation_id, "summary": summary, "tags": ["Maintenance"], "parameters": parameters,
            "responses": {
                (status.to_string()): success,
                "400": {"description": "Invalid query or idempotency key"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Permission or CSRF check failed"},
                "404": {"description": "Unknown resource, target or cursor"},
                "409": {"description": "Command or idempotency conflict"},
                "422": {"description": "Invalid input"},
                "429": {"description": "Token rate limit reached"}
            }
        });
        let input = match (path, &method) {
            (NOW, _) => Some(json!({
                "type": "object", "required": ["monitor_id", "duration_minutes"], "additionalProperties": false,
                "properties": {"monitor_id": id(), "duration_minutes": duration(schedule::MAX_NOW_DURATION)}
            })),
            (API, &Method::POST) | (DETAIL, &Method::PUT) => Some(rule(false)),
            _ => None,
        };
        if let Some(schema) = input {
            operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
        }
        OpenApiOperation { method, path, operation }
    })
    .collect()
}

fn query(name: &str, schema: Value) -> Value {
    json!({"name": name, "in": "query", "schema": schema})
}

fn id() -> Value {
    json!({"type": "integer", "minimum": 1})
}

fn duration(max: u32) -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": max})
}

fn rule(response: bool) -> Value {
    let mut schema = json!({
        "type": "object", "required": ["name", "monitor_ids", "schedule"],
        "additionalProperties": false,
        "properties": {
            "name": {"type": "string", "minLength": 1, "maxLength": super::repo::MAX_NAME},
            "description": {"type": ["string", "null"], "maxLength": super::repo::MAX_DESCRIPTION},
            "enabled": {"type": "boolean", "default": true},
            "monitor_ids": {"type": "array", "minItems": 1, "maxItems": super::repo::MAX_TARGETS, "items": id()},
            "schedule": {"oneOf": [
                strategy("manual", None),
                strategy("single", Some(json!({"starts": local_datetime()}))),
                strategy("interval", Some(json!({"starts": local_datetime(), "every_days": duration(u32::MAX)}))),
                strategy("weekdays", Some(json!({"days": days(7), "time": local_time()}))),
                strategy("monthdays", Some(json!({"days": days(31), "time": local_time()}))),
                strategy("cron", Some(json!({"expression": {
                    "type": "string", "maxLength": 128, "examples": ["0 23 * * FRI"],
                    "description": "Five fields: minute, hour, day of month, month, day of week. Supports lists, ranges and steps."
                }})))
            ]}
        }
    });
    if response {
        schema["properties"]["id"] = id();
        schema["properties"]["started_at"] = timestamp(true);
        schema["properties"]["ended_at"] = timestamp(true);
        schema["properties"]["created_at"] = timestamp(false);
        schema["properties"]["monitor_ids"]["minItems"] = json!(0);
        schema["required"] = json!([
            "id",
            "name",
            "description",
            "enabled",
            "monitor_ids",
            "schedule",
            "started_at",
            "ended_at",
            "created_at"
        ]);
    }
    schema
}

fn strategy(kind: &str, fields: Option<Value>) -> Value {
    let mut properties = fields.unwrap_or_else(|| json!({}));
    if kind != "manual" {
        properties["duration_minutes"] = duration(schedule::MAX_DURATION);
    }
    properties["kind"] = json!({"const": kind});
    let required = properties.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn timestamp(nullable: bool) -> Value {
    let kind = if nullable {
        json!(["integer", "null"])
    } else {
        json!("integer")
    };
    json!({"type": kind, "description": "UTC Unix seconds"})
}

fn local_datetime() -> Value {
    json!({"type": "string", "description": "A local date and time in the organisation's IANA zone", "examples": ["2026-12-12T22:00"]})
}

fn local_time() -> Value {
    json!({"type": "string", "description": "A local time in the organisation's IANA zone", "examples": ["23:00"]})
}

fn days(max: u32) -> Value {
    json!({
        "type": "array", "minItems": 1, "maxItems": max, "uniqueItems": true,
        "items": {"type": "integer", "minimum": 1, "maximum": max},
        "description": if max == 7 { "ISO weekdays, Monday = 1" } else { "Days of month, starting at 1" }
    })
}

fn page(item: Value) -> Value {
    json!({
        "type": "object", "properties": {
            "items": {"type": "array", "items": item},
            "next_cursor": {"type": ["string", "null"]}
        }
    })
}

fn calendar() -> Value {
    let occurrence = json!({
        "type": ["object", "null"], "properties": {
            "key": {"type": "string", "description": "Stable start key for this rule's occurrence"},
            "starts_at": timestamp(false), "ends_at": timestamp(true)
        }
    });
    let mut page = page(json!({
        "type": "object", "properties": {
            "maintenance": rule(true),
            "active": occurrence,
            "scheduled": occurrence,
            "days": calendar_days("Daily status indicators for this rule")
        }
    }));
    page["properties"]["week"] = json!({"type": "string", "format": "date"});
    page["properties"]["time_zone"] = json!({"type": "string"});
    page["properties"]["days"] = calendar_days("Daily status indicators for all the rules in this page");
    page
}

fn calendar_days(description: &str) -> Value {
    json!({
        "type": "array", "description": description,
        "items": {"type": "object", "properties": {
            "date": {"type": "string", "format": "date"},
            "active": {"type": "boolean"}, "scheduled": {"type": "boolean"}
        }}
    })
}
