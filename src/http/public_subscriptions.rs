//! The requests a visitor of a status page may send. Each answers the same whether or not the
//! address is known, and no GET changes anything: mail software opens the links it receives.

use super::admin::OpenApiOperation;
use super::public_pages::Admitted;
use crate::crypto::Secret;
use crate::error::Error;
use crate::page_files::CSP;
use crate::public_json::{error_response, method_not_allowed, page_error, secure_page};
use crate::store::pages::Locale;
use crate::subscribers::{BrowserReply, BrowserRequest, Followed, Request as Subscription, Subscribers, Visit};
use askama::Template;
use axum::extract::rejection::{FormRejection, JsonRejection};
use axum::extract::{DefaultBodyLimit, Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, MethodRouter};
use axum::{Form, Json, Router};
use serde::Deserialize;
use std::collections::HashMap;

const MAX_BODY: usize = 8 * 1024;

#[derive(Clone)]
struct Visitors {
    subscribers: Subscribers,
    /// The one other origin that may show the form: the static host of the page files.
    origin: HeaderValue,
}

pub(super) fn router(subscribers: Subscribers) -> Router {
    let origin = subscribers.page_origin().origin().ascii_serialization();
    let visitors = Visitors {
        subscribers,
        origin: HeaderValue::from_str(&origin).expect("an ASCII origin"),
    };
    let mut router = Router::new();
    for prefix in ["", "/p/{slug}"] {
        router = router
            .route(&format!("{prefix}/subscriptions"), visitor_route(post(request)))
            .route(&format!("{prefix}/subscriptions/confirm"), visitor_route(post(confirm)))
            .route(&format!("{prefix}/subscriptions/browser"), visitor_route(post(browser)));
    }
    // Named by the identifier of the page, which outlives its address.
    let leaving = get(ask_to_leave)
        .post(leave)
        .fallback(|| async { method_not_allowed() });
    router
        .route("/p/{slug}/unsubscribe/{token}", leaving)
        .route(
            "/p/{slug}/unsubscribe/{token}/confirm",
            get(ask_sms_code).post(confirm_sms),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(visitors)
}

fn visitor_route(route: MethodRouter<Visitors>) -> MethodRouter<Visitors> {
    route.options(preflight).fallback(|| async { method_not_allowed() })
}

type Params = Path<HashMap<String, String>>;

fn visit(input: Admitted, params: &HashMap<String, String>) -> Visit {
    Visit {
        host: input.host,
        slug: params.get("slug").cloned(),
        client: input.client,
    }
}

async fn request(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(params): Params,
    body: Result<Json<Subscription>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return visitors.answer(Err(Error::Validation(Vec::new())), StatusCode::ACCEPTED);
    };
    match visitors.subscribers.request(visit(input, &params), body).await {
        Ok(false) => visitors.answer(Ok(()), StatusCode::TOO_MANY_REQUESTS),
        result => visitors.answer(result.map(drop), StatusCode::ACCEPTED),
    }
}

async fn browser(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(params): Params,
    headers: HeaderMap,
    body: Result<Json<BrowserRequest>, JsonRejection>,
) -> Response {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|value| value.to_str().ok()) else {
        return visitors.answer(Err(Error::NotFound), StatusCode::NO_CONTENT);
    };
    let Ok(Json(body)) = body else {
        return visitors.answer(Err(Error::Validation(Vec::new())), StatusCode::NO_CONTENT);
    };
    let mut response = match visitors
        .subscribers
        .browser(visit(input, &params), origin.to_owned(), body)
        .await
    {
        Ok(BrowserReply::Key(key)) => Json(serde_json::json!({ "application_server_key": key })).into_response(),
        Ok(BrowserReply::Done) => StatusCode::NO_CONTENT.into_response(),
        Ok(BrowserReply::Busy) => StatusCode::TOO_MANY_REQUESTS.into_response(),
        Ok(BrowserReply::Full) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "browser_subscription_limit" })),
        )
            .into_response(),
        Err(error) => error_response(error),
    };
    let headers = response.headers_mut();
    visitors.allow(headers);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    token: String,
}

async fn confirm(
    State(visitors): State<Visitors>,
    Extension(input): Extension<Admitted>,
    Path(params): Params,
    body: Result<Json<Confirmation>, JsonRejection>,
) -> Response {
    let Ok(Json(Confirmation { token })) = body else {
        return visitors.answer(Err(Error::Validation(Vec::new())), StatusCode::NO_CONTENT);
    };
    let result = visitors.subscribers.confirm(visit(input, &params), token).await;
    visitors.answer(result, StatusCode::NO_CONTENT)
}

#[derive(Template)]
#[template(path = "public/unsubscribe.html")]
struct LeavePage {
    language: &'static str,
    title: &'static str,
    text: String,
    done: bool,
    code_label: Option<&'static str>,
    code_error: Option<&'static str>,
    stop: Option<(String, &'static str)>,
}

impl LeavePage {
    fn new(followed: Followed, done: bool) -> Self {
        let Followed { title: page, locale } = followed;
        match locale {
            Locale::Fr => Self {
                language: "fr",
                title: "Se désabonner",
                text: if done {
                    "Votre désabonnement est enregistré et votre adresse supprimée.".into()
                } else {
                    format!("Ne plus recevoir les messages d’incident de {page} ?")
                },
                done,
                code_label: None,
                code_error: None,
                stop: None,
            },
            Locale::En => Self {
                language: "en",
                title: "Unsubscribe",
                text: if done {
                    "You are unsubscribed. Your address has been deleted.".into()
                } else {
                    format!("Stop receiving the incident messages of {page}?")
                },
                done,
                code_label: None,
                code_error: None,
                stop: None,
            },
        }
    }
}

/// Mail software opens the links it receives: this only asks.
async fn ask_to_leave(State(visitors): State<Visitors>, Path((page, token)): Path<(String, String)>) -> Response {
    leave_page(visitors.subscribers.followed(page, token).await, false)
}

/// The press on the page. Mail clients also call this address themselves (RFC 8058).
async fn leave(State(visitors): State<Visitors>, Path((page, token)): Path<(String, String)>) -> Response {
    leave_page(visitors.subscribers.leave(page, token).await, true)
}

fn leave_page(followed: crate::error::Result<Followed>, done: bool) -> Response {
    link_page(followed.map(|followed| LeavePage::new(followed, done)))
}

#[derive(Deserialize)]
struct SmsCode {
    code: Secret,
}

async fn ask_sms_code(State(visitors): State<Visitors>, Path((page, token)): Path<(String, String)>) -> Response {
    let stop = format!("/p/{page}/unsubscribe/{token}");
    sms_code_page(
        visitors.subscribers.sms_confirmation(page, token, None).await,
        false,
        stop,
    )
}

async fn confirm_sms(
    State(visitors): State<Visitors>,
    Path((page, token)): Path<(String, String)>,
    form: std::result::Result<Form<SmsCode>, FormRejection>,
) -> Response {
    let code = form.ok().map(|Form(form)| form.code);
    let stop = format!("/p/{page}/unsubscribe/{token}");
    sms_code_page(
        visitors.subscribers.sms_confirmation(page, token, code).await,
        true,
        stop,
    )
}

fn sms_code_page(challenge: crate::error::Result<(Followed, String, bool)>, submitted: bool, stop: String) -> Response {
    let mut invalid_code = false;
    let page = challenge.map(|(followed, purpose, done)| {
        invalid_code = submitted && !done;
        let fr = followed.locale == Locale::Fr;
        let words = |french, english| if fr { french } else { english };
        let text = if done {
            if purpose == "test" {
                words(
                    "Votre SMS d’essai a été mis en file d’attente.",
                    "Your test SMS has been queued.",
                )
                .to_owned()
            } else {
                words(
                    "Votre numéro est confirmé. Vous pourrez arrêter les SMS depuis chaque message.",
                    "Your number is confirmed. You can stop SMS from each message.",
                )
                .to_owned()
            }
        } else {
            let action = match purpose.as_str() {
                "team" => words(
                    "Recevez les alertes d’équipe de l’organisation.",
                    "Receive the organisation’s team alerts.",
                ),
                "test" => words("Recevez un SMS d’essai.", "Receive a test SMS."),
                _ => words(
                    "Recevez les messages d’incident de cette page.",
                    "Receive incident messages for this page.",
                ),
            };
            format!("{} · {action}", followed.title)
        };
        LeavePage {
            language: if fr { "fr" } else { "en" },
            title: words("Confirmer le numéro", "Confirm the number"),
            text,
            done,
            code_label: Some(words(
                "Code à six chiffres reçu par SMS",
                "Six-digit code received by SMS",
            )),
            code_error: invalid_code.then(|| {
                words(
                    "Le code est incorrect ou la limite d’essais est atteinte.",
                    "The code is incorrect or the attempt limit has been reached.",
                )
            }),
            stop: Some((stop, words("Arrêter les SMS", "Stop SMS"))),
        }
    });
    let mut response = link_page(page);
    if invalid_code && response.status().is_success() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

fn link_page(page: crate::error::Result<LeavePage>) -> Response {
    let html = page.and_then(|page| page.render().map_err(|_| Error::Code("cannot render a page")));
    let html = match html {
        Ok(html) => html,
        Err(error) => return page_error(error),
    };
    let mut response = Html(html).into_response();
    let headers = response.headers_mut();
    secure_page(headers);
    let policy = CSP.replacen("form-action 'none'", "form-action 'self'", 1);
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).expect("an ASCII policy"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
    headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    response
}

async fn preflight(State(visitors): State<Visitors>) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    visitors.allow(headers);
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("POST"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    response
}

impl Visitors {
    fn answer(&self, result: crate::error::Result<()>, success: StatusCode) -> Response {
        let mut response = match result {
            Ok(()) => success.into_response(),
            Err(error) => error_response(error),
        };
        let headers = response.headers_mut();
        self.allow(headers);
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert("cdn-cache-control", HeaderValue::from_static("no-store"));
        response
    }

    fn allow(&self, headers: &mut HeaderMap) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, self.origin.clone());
        headers.insert(header::VARY, HeaderValue::from_static("origin"));
    }
}

pub(super) fn openapi() -> impl Iterator<Item = OpenApiOperation> {
    use serde_json::json;
    ["/p/{slug}/subscriptions/browser", "/subscriptions/browser"].into_iter().map(|path| {
        let mut parameters = vec![json!({"name": "Origin", "in": "header", "required": true, "schema": {"type": "string"}})];
        if path.contains("{slug}") {
            parameters.push(json!({"name": "slug", "in": "path", "required": true, "schema": {"type": "string"}}));
        }
        let keys = json!({
            "endpoint": {"type": "string", "format": "uri", "maxLength": 2048},
            "p256dh": {"type": "string", "description": "Base64url-encoded browser public key."},
            "auth": {"type": "string", "description": "Base64url-encoded browser authentication secret."}
        });
        let mut subscribe = keys.clone();
        subscribe["action"] = json!({"const": "subscribe"});
        subscribe["components"] = json!({"type": "array", "minItems": 1, "maxItems": 50, "items": {"type": "string"},
            "description": "Public component identifiers. Omit to follow the whole page."});
        subscribe["every_update"] = json!({"type": "boolean", "default": false});
        let mut unsubscribe = keys;
        unsubscribe["action"] = json!({"const": "unsubscribe"});
        OpenApiOperation {
            path, method: Method::POST,
            operation: json!({
                "summary": "Get the browser notification key, subscribe, or unsubscribe",
                "tags": ["Status pages"],
                "security": [],
                "parameters": parameters,
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"oneOf": [
                    {"type": "object", "required": ["action"], "additionalProperties": false, "properties": {"action": {"const": "key"}}},
                    {"type": "object", "required": ["action", "endpoint", "p256dh", "auth"], "additionalProperties": false, "properties": subscribe},
                    {"type": "object", "required": ["action", "endpoint", "p256dh", "auth"], "additionalProperties": false, "properties": unsubscribe}
                ]}}}},
                "responses": {
                    "200": {"description": "Public VAPID key", "content": {"application/json": {"schema": {
                        "type": "object", "required": ["application_server_key"], "properties": {"application_server_key": {"type": "string"}}
                    }}}},
                    "204": {"description": "Subscription saved or removed"},
                    "400": {"description": "Invalid subscription"},
                    "404": {"description": "Page, origin or subscription channel unavailable"},
                    "429": {"description": "Request rate or page subscription limit reached. The page limit returns error browser_subscription_limit."}
                }
            }),
        }
    }).chain([Method::GET, Method::POST].into_iter().map(|method| {
        let mut operation = json!({
            "summary": "Confirm an SMS invitation from its link",
            "tags": ["Status pages"],
            "security": [],
            "parameters": [
                {"name":"slug","in":"path","required":true,"schema":{"type":"string"},"description":"Public page identifier."},
                {"name":"token","in":"path","required":true,"schema":{"type":"string"}}
            ],
            "responses": {
                "200":{"description":"Confirmation form or result","content":{"text/html":{"schema":{"type":"string"}}}},
                "404":{"description":"Invitation expired, used or unavailable"},
                "422":{"description":"Code rejected"}
            }
        });
        if method == Method::POST {
            operation["requestBody"] = json!({"required":true,"content":{"application/x-www-form-urlencoded":{
                "schema":{"type":"object","required":["code"],"properties":{"code":{"type":"string","pattern":"^[0-9]{6}$"}}}
            }}});
        }
        OpenApiOperation { path: "/p/{slug}/unsubscribe/{token}/confirm", method, operation }
    }))
}
