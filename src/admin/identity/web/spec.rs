use super::*;
use crate::http::admin::OpenApiOperation;
use axum::http::Method;
use serde_json::{json, Map, Value};

#[derive(Clone, Copy)]
enum Security {
    Anonymous,
    PreSession,
    Session,
}

pub fn openapi() -> Vec<OpenApiOperation> {
    use Security::*;
    let accepted = object(&[("result", text())], &["result"]);
    let next = object(&[("next", json!({"enum": ["authenticated", "second_factor"]}))], &["next"]);
    let email = object(&[("email", text())], &["email"]);
    let code = object(&[("code", secret())], &["code"]);
    let invite = vec![("email", text()), ("code", secret())];
    let factor = vec![("totp", secret()), ("recovery_code", secret())];
    let security = object_with_password(factor.clone(), &[]);
    let reauthentication = [("password", secret()), ("totp", secret()), ("recovery_code", secret())];
    let prefs = object(
        &[("locale", json!({"enum": ["en", "fr"]})), ("time_zone", text())],
        &["locale", "time_zone"],
    );
    let account = object(
        &[
            ("email", text()), ("email_verified", boolean()), ("locale", json!({"enum": ["en", "fr"]})),
            ("time_zone", text()), ("two_factor_enabled", boolean()), ("reauthenticated", boolean()),
            ("csrf_token", text()),
        ],
        &["email", "email_verified", "locale", "time_zone", "two_factor_enabled", "reauthenticated", "csrf_token"],
    );
    let providers = list(object(
        &[("name", text()), ("label", text()), ("reauthenticates", boolean())],
        &["name", "label", "reauthenticates"],
    ));
    let pre_session = object(
        &[("csrf_token", text()), ("providers", providers.clone()), ("proxy", boolean()), ("local", boolean())],
        &["csrf_token", "providers", "proxy", "local"],
    );
    let identities = object(
        &[
            ("password", boolean()), ("password_sign_in", boolean()), ("proxy", boolean()),
            ("linked", list(object(&[("id", integer()), ("label", text())], &["id", "label"]))),
            ("available", providers.clone()), ("reauthenticate", providers),
        ],
        &["password", "password_sign_in", "proxy", "linked", "available", "reauthenticate"],
    );
    let url = object(&[("url", text())], &["url"]);
    let linked = object(&[("result", json!({"enum": ["linked", "already_linked"]}))], &["result"]);
    vec![
        get(PRE_SESSION_API, "Start a browser pre-session and list the ways to sign in", Anonymous, pre_session),
        post(SIGN_IN, "Sign in with a password", PreSession,
            object_with_password(vec![("email", text())], &["email"]), 200, next.clone()),
        post(SECOND_FACTOR, "Complete sign-in with one second factor", PreSession,
            object(&factor, &[]), 200, next.clone()),
        post(RECOVER, "Request a password reset code", PreSession, email.clone(), 202, accepted.clone()),
        post(RESET, "Reset a password using its emailed code", PreSession,
            object_with_password(vec![("code", secret())], &["code"]), 204, Value::Null),
        post(EMAIL_SIGN_IN, "Request an email sign-in code", PreSession, email.clone(), 202, accepted.clone()),
        post(EMAIL_CONFIRM, "Confirm sign-in using an emailed code", PreSession, code.clone(), 200, next.clone()),
        post(SIGN_OUT, "Revoke the current session", Session, object(&[], &[]), 204, Value::Null),
        post(INVITE, "Accept an invitation by creating an account", PreSession,
            object_with_password(invite.clone(), &["email", "code"]), 204, Value::Null),
        post(INVITE_EXISTING, "Accept an invitation with a verified account", Session,
            object(&invite, &["email", "code"]), 204, Value::Null),
        post(SIGN_UP, "Request a sign-up code, where sign-up is open", PreSession, email.clone(), 202, accepted.clone()),
        post(SIGN_UP_CONFIRM, "Create an account and its organisation using an emailed code", PreSession,
            object_with_password(vec![("email", text()), ("code", secret()), ("organisation", text())],
                &["email", "code", "organisation"]), 204, Value::Null),
        get(ACCOUNT.api, "Read account preferences and security status", Session, account),
        post(PREFERENCES, "Update personal preferences", Session, prefs, 204, Value::Null),
        post(VERIFY_SEND, "Request an email verification code", Session, object(&[], &[]), 202, accepted),
        post(VERIFY, "Verify the current account's email address", Session, code, 204, Value::Null),
        post(REAUTH, "Confirm identity before sensitive actions, with what the platform settings ask for", Session,
            object(&reauthentication, &[]), 204, Value::Null),
        post(TOTP_START, "Start authenticator setup or replacement", Session, security.clone(), 200,
            object(&[("setup_key", text())], &["setup_key"])),
        post(TOTP_CONFIRM, "Enable the authenticator and return one-time recovery codes", Session,
            object(&[("totp", secret())], &["totp"]), 200,
            object(&[("recovery_codes", json!({"type": "array", "items": text()}))], &["recovery_codes"])),
        post(TOTP_DISABLE, "Disable two-factor authentication", Session, security, 204, Value::Null),
        post(OIDC_SIGN_IN, "Start a sign-in at an identity provider", PreSession, object(&[], &[]), 200, url.clone()),
        post(PROXY_SIGN_IN, "Sign in with the identity a trusted proxy asserts", PreSession, object(&[], &[]), 200,
            next.clone()),
        post(OIDC_INVITE, "Start accepting an invitation at an identity provider", PreSession,
            object(&invite, &["email", "code"]), 200, url.clone()),
        post(PROXY_INVITE, "Accept an invitation with the identity a trusted proxy asserts", PreSession,
            object(&invite, &["email", "code"]), 200, next),
        get(IDENTITIES_API, "List the linked identity providers and what may still be linked", Session, identities),
        post(OIDC_LINK, "Start linking an identity provider to the account", Session,
            object(&reauthentication, &[]), 200, url.clone()),
        post(PROXY_LINK, "Link the identity a trusted proxy asserts", Session,
            object(&reauthentication, &[]), 200, linked),
        post(UNLINK, "Unlink an identity provider", Session,
            object(&[("identity", integer())], &["identity"]), 204, Value::Null),
        post(OIDC_REAUTH, "Start confirming identity at a linked provider", Session,
            object(&[("return_to", text())], &[]), 200, url),
    ]
}

fn text() -> Value {
    json!({"type": "string"})
}

fn secret() -> Value {
    json!({"type": "string", "writeOnly": true})
}

fn boolean() -> Value {
    json!({"type": "boolean"})
}

fn integer() -> Value {
    json!({"type": "integer"})
}

fn list(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

fn object(fields: &[(&str, Value)], required: &[&str]) -> Value {
    let properties: Map<_, _> = fields.iter().map(|(name, schema)| (name.to_string(), schema.clone())).collect();
    json!({"type": "object", "properties": properties, "required": required})
}

fn object_with_password(mut fields: Vec<(&str, Value)>, required: &[&str]) -> Value {
    fields.push(("password", secret()));
    let mut required = required.to_vec();
    required.push("password");
    object(&fields, &required)
}

fn get(path: &'static str, summary: &'static str, security: Security, response: Value) -> OpenApiOperation {
    operation(Method::GET, path, summary, security, None, 200, response)
}

fn post(
    paths: Paths, summary: &'static str, security: Security, request: Value, status: u16, response: Value,
) -> OpenApiOperation {
    operation(Method::POST, paths.api, summary, security, Some(request), status, response)
}

fn operation(
    method: Method, path: &'static str, summary: &'static str, security: Security,
    request: Option<Value>, status: u16, response: Value,
) -> OpenApiOperation {
    let security = match security {
        Security::Anonymous => json!([]),
        Security::PreSession => json!([{"preSessionAuth": []}]),
        Security::Session => json!([{"sessionAuth": []}]),
    };
    let success = if status == 204 {
        json!({"description": "Completed"})
    } else {
        json!({"description": "Completed", "content": {"application/json": {"schema": response}}})
    };
    let problem = |description: &str| json!({
        "description": description,
        "content": {"application/problem+json": {"schema": {"type": "object"}}},
    });
    let mut responses = Map::new();
    responses.insert(status.to_string(), success);
    for (status, description) in [
        ("400", "Malformed request"), ("401", "Invalid credentials or expired session"),
        ("403", "Invalid request origin or CSRF token"), ("404", "Not offered by this instance"),
        ("422", "Invalid input"),
        ("429", "Retry after the delay in Retry-After"), ("503", "Identity service unavailable"),
    ] {
        responses.insert(status.to_owned(), problem(description));
    }
    let mut operation = json!({"summary": summary, "tags": ["Identity"], "security": security, "responses": responses});
    if let Some(schema) = request {
        let mut parameters =
            vec![json!({"in": "header", "name": "X-CSRF-Token", "required": true, "schema": text()})];
        if path.contains("{provider}") {
            parameters.push(json!({"in": "path", "name": "provider", "required": true, "schema": text()}));
        }
        operation["parameters"] = json!(parameters);
        operation["requestBody"] = json!({"required": true, "content": {"application/json": {"schema": schema}}});
    }
    OpenApiOperation { method, path, operation }
}
