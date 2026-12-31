use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::params;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tower::ServiceExt;
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::status_admin::{
    self, paths, resource_problem, StatusActor, StatusFeature, StatusForm, StatusNavigation, StatusSection,
};
use twt_status::http::admin::{
    self, credential_digest, csrf_token, AdminState, ApiProblem, Locale, PageSize, Permission, CSRF_HEADER,
    ORGANISATION_HEADER, REGISTERED_FEATURES, SESSION_COOKIE,
};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::monitor::{repo as monitors, Kind, Monitor, Timing};
use twt_status::phase3::Phase3;
use twt_status::store::incidents::{
    preview_text, AdminPagination, AnnouncementFilter, Authority, Grant, IncidentPhase,
};
use twt_status::store::pages::AuditActor;
use twt_status::store::{OrgScope, Store};

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.org";
const STATUS_ORIGIN: &str = "https://example.com";
const LOCAL: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const ROLES: [(i64, &str); 4] = [(1, "owner"), (2, "admin"), (3, "editor"), (4, "viewer")];
const PROBE_ROUTE: &str = "/app/o/{slug}/foundation-test";
const PROBE: &str = "/app/o/default/foundation-test";
const SCOPE_PROBE: &str = "/app/o/default/foundation-test/scope";

fn session(account: i64) -> String {
    format!("fixture-browser-session-{account}")
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    phase3: Phase3,
    state: AdminState,
    api: Router,
    monitor: i64,
    page: i64,
    other_page: i64,
    draft_page: i64,
    foreign_page: i64,
    active: i64,
    draft: i64,
    foreign_incident: i64,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)",
                    [],
                )?;
                for (id, role) in ROLES {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at) VALUES (?1, ?2, '', 1)",
                        params![id, format!("{role}@example.org")],
                    )?;
                    tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![id, role])?;
                    tx.execute(
                        "INSERT INTO account_session
                         (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                         VALUES (?1, ?2, ?3, ?3, ?3)",
                        params![id, credential_digest(&session(id)).as_slice(), NOW],
                    )?;
                }
                tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
                tx.execute(
                    "INSERT INTO api_token (org_id, name, hash, scope, issued_by)
                     VALUES (1, 'Fixture API access', ?1, 'write', 1)",
                    [credential_digest(&bearer()).as_slice()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let monitor = monitors::create(
            &LOCAL,
            &store,
            &key,
            Monitor {
                id: 0,
                org_id: LOCAL.org_id,
                name: "Fixture probe".into(),
                description: None,
                kind: Kind::Push,
                active: true,
                location_id: 1,
                timing: Timing::default(),
                parent: None,
                upside_down: false,
                expiry_notification: false,
                notifications: vec![],
            },
        )
        .await
        .unwrap()
        .id;
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            STATUS_ORIGIN.parse().unwrap(),
            vec![],
            None,
            Arc::new(|| NOW),
        )
        .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.access = Arc::new(Access::new(store.clone()));
        state.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        let api = router_with_phase3(AppState { store: store.clone() }, state.clone(), &phase3);
        let page = create_page(&api, "default", "primary", true).await;
        let other_page = create_page(&api, "default", "secondary", true).await;
        let draft_page = create_page(&api, "default", "preview", false).await;
        let foreign_page = create_page(&api, "other", "foreign", true).await;
        let active = id(&create_incident(&api, "default", page, "Public incident", true).await);
        let draft = id(&create_incident(&api, "default", page, "Private draft", false).await);
        let foreign_incident = id(&create_incident(&api, "other", foreign_page, "Other incident", true).await);
        Self {
            _dir: dir,
            store,
            phase3,
            state,
            api,
            monitor,
            page,
            other_page,
            draft_page,
            foreign_page,
            active,
            draft,
            foreign_incident,
        }
    }

    fn state_with_repos(&self) -> AdminState {
        self.state.clone().with_status_admin(&self.phase3)
    }

    fn with_probe(&self, state: AdminState) -> Router {
        router_with_phase3(
            AppState {
                store: self.store.clone(),
            },
            state.clone(),
            &self.phase3,
        )
        .merge(
            Router::new()
                .route(PROBE_ROUTE, get(read_probe).post(form_probe))
                .route("/app/o/{slug}/foundation-test/scope", post(scope_probe))
                .route_layer(axum::middleware::from_fn(admin::admin_headers))
                .with_state(state),
        )
    }

    async fn rule(&self, org: &str, monitor: i64, starts_at: i64) -> i64 {
        let starts = clock::stamp(starts_at);
        id(&api_write(
            &self.api,
            org,
            "/api/v1/maintenances",
            json!({
                "name":"Fixture window","monitor_ids":[monitor],
                "schedule":{"kind":"single","starts":&starts[..16],"duration_minutes":30}
            }),
        )
        .await)
    }
}

fn bearer() -> String {
    ["foundation", "fixture", "bearer"].join("-")
}

fn id(value: &Value) -> i64 {
    value["id"].as_i64().unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

async fn bytes(response: Response) -> axum::body::Bytes {
    to_bytes(response.into_body(), 1024 * 1024).await.unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&bytes(response).await).unwrap()
}

async fn api_request(app: &Router, method: Method, org: &str, path: &str, body: Value) -> Response {
    let owner = session(1);
    send(
        app,
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={owner}"))
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, csrf_token(&owner).expose())
            .header(ORGANISATION_HEADER, org)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

async fn api_write(app: &Router, org: &str, path: &str, body: Value) -> Value {
    let response = api_request(app, Method::POST, org, path, body).await;
    assert!(response.status().is_success(), "{path} returned {}", response.status());
    json_body(response).await
}

async fn create_page(app: &Router, org: &str, slug: &str, publish: bool) -> i64 {
    let page = id(&api_write(
        app,
        org,
        "/api/v1/pages",
        json!({"title":"Fixture page","slug":slug,"visibility":"unlisted"}),
    )
    .await);
    if publish {
        api_write(app, org, &format!("/api/v1/pages/{page}/publish"), Value::Null).await;
    }
    page
}

async fn create_incident(app: &Router, org: &str, page: i64, name: &str, publish: bool) -> Value {
    let incident = api_write(
        app,
        org,
        "/api/v1/incidents",
        json!({"page_id":page,"name":name,"impact":"minor","body_markdown":"**Fixture** message."}),
    )
    .await;
    if publish {
        api_write(
            app,
            org,
            &format!("/api/v1/incidents/{}/publish", id(&incident)),
            Value::Null,
        )
        .await
    } else {
        incident
    }
}

fn browser_request(account: i64, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)))
}

#[tokio::test]
async fn incident_message_preview_renders_public_plain_text_and_requires_edit_permission() {
    let f = Fixture::new().await;
    let path = "/api/v1/incidents/preview";
    let markdown = "# **Service rétabli**\n\nLisez [le bilan](https://example.invalid/bilan).";
    let draft = json!({"body_markdown": markdown});
    let response = api_request(&f.api, Method::POST, "default", path, draft.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_body(response).await["preview"],
        "Service rétabli\n\nLisez le bilan (https://example.invalid/bilan)."
    );

    let blank = api_request(&f.api, Method::POST, "default", path, json!({"body_markdown": "  "})).await;
    assert_eq!(blank.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json_body(blank).await["errors"][0]["field"], "body_markdown");

    let reader = browser_request(4, path)
        .method(Method::POST)
        .header(header::ORIGIN, ORIGIN)
        .header(CSRF_HEADER, csrf_token(&session(4)).expose())
        .header(ORGANISATION_HEADER, "default")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(draft.to_string()))
        .unwrap();
    assert_eq!(send(&f.api, reader).await.status(), StatusCode::FORBIDDEN);
}

async fn form_request(
    app: &Router,
    account: i64,
    path: &str,
    origin: &str,
    proof: Option<&str>,
    fields: &[(&str, &str)],
) -> Response {
    let mut fields = fields.to_vec();
    if let Some(proof) = proof {
        fields.push(("csrf_token", proof));
    }
    send(
        app,
        browser_request(account, path)
            .method(Method::POST)
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
            .unwrap(),
    )
    .await
}

fn read_only() -> Authority {
    Authority::Session {
        can_edit: false,
        csrf_verified: false,
    }
}

#[derive(Deserialize)]
struct Selection {
    page: i64,
}

fn actor_json(actor: &StatusActor) -> Value {
    let incident = actor.incident_actor();
    let Authority::Session {
        can_edit,
        csrf_verified,
    } = incident.authority
    else {
        panic!("browser authority must be a session");
    };
    let audit = match actor.page_audit_actor() {
        Ok(AuditActor::Account(id)) => Some(id),
        Ok(AuditActor::Token(_)) => panic!("browser audit identity must be an account"),
        Err(_) => None,
    };
    json!({
        "incidents": incident.id,
        "edit": can_edit,
        "csrf": csrf_verified,
        "audit": audit,
        "scope": actor.scope().org_id,
    })
}

async fn read_probe(State(state): State<AdminState>, actor: StatusActor) -> Json<Value> {
    let navigation = StatusNavigation::new(&state, actor.actor(), Locale::Fr, Some(StatusSection::Incidents));
    Json(json!({
        "actor":actor_json(&actor),
        "links":navigation.links().into_iter()
            .map(|link| json!({"href":link.href,"label":link.label,"current":link.current}))
            .collect::<Vec<_>>(),
    }))
}

async fn form_probe(StatusForm { actor, form }: StatusForm<Selection>) -> Json<Value> {
    Json(json!({"actor":actor_json(&actor),"page":form.page}))
}

async fn scope_probe(
    State(state): State<AdminState>,
    StatusForm { actor, form }: StatusForm<Selection>,
) -> Result<StatusCode, ApiProblem> {
    state
        .status_admin()?
        .pages
        .get(&actor.scope(), form.page)
        .await
        .map_err(resource_problem)?;
    actor.actor().require(Permission::ManageIncidents)?;
    actor.page_audit_actor()?;
    Ok(StatusCode::NO_CONTENT)
}

#[test]
fn check_and_collector_labels_use_everyday_terms() {
    for (key, french, english) in [
        ("monitors.recent", "Vérifications récentes", "Recent checks"),
        ("monitors.beat_history", "Historique des vérifications", "Check history"),
        (
            "monitors.no_beats",
            "Aucune vérification enregistrée.",
            "No checks recorded.",
        ),
        ("monitors.push_check", "Réception de signaux", "Incoming signals"),
        ("collectors.last_beat", "Dernier contact", "Last contact"),
    ] {
        assert_eq!(Locale::Fr.text(key), french);
        assert_eq!(Locale::En.text(key), english);
    }
    assert!(Locale::Fr
        .messages()
        .values()
        .all(|message| !message.to_lowercase().contains("battement")));
}

#[test]
fn shared_paths_catalogues_and_public_text_have_stable_contracts() {
    assert!(status_admin::openapi().is_empty());
    assert_eq!(paths::pages("example"), "/app/o/example/pages");
    assert_eq!(paths::page_edit("example", 2), "/app/o/example/pages/2/edit");
    assert_eq!(
        paths::page_components("example", 2),
        "/app/o/example/pages/2/components"
    );
    assert_eq!(paths::incidents("example"), "/app/o/example/incidents");
    assert_eq!(paths::incident("example", 3), "/app/o/example/incidents/3");
    assert_eq!(
        paths::incident_templates("example"),
        "/app/o/example/incident-templates"
    );
    assert_eq!(
        paths::maintenance_announcements("example", 4),
        "/app/o/example/maintenances/4/announcements"
    );

    assert!(Locale::En.messages().keys().eq(Locale::Fr.messages().keys()));
    for key in [
        "nav.pages",
        "nav.incidents",
        "nav.incident_templates",
        "nav.maintenance_announcements",
        "status_admin.error.not_found",
        "status_admin.error.forbidden",
        "status_admin.error.invalid_csrf",
        "status_admin.error.validation_failed",
        "status_admin.error.idempotency_conflict",
        "status_admin.error.internal_error",
    ] {
        for locale in [Locale::En, Locale::Fr] {
            assert_ne!(locale.text(key), key);
            assert!(!locale.text(key).trim().is_empty());
        }
    }
    assert_eq!(
        preview_text("**Update** for [readers](https://example.net).").unwrap(),
        "Update for readers (https://example.net)."
    );
    for (markdown, text) in [
        (
            "[Guide](<https://example.net/a b> \"Title\") end",
            "Guide (https://example.net/a b) end",
        ),
        ("[https://example.net](https://example.net)", "https://example.net"),
        (
            "![Chart](https://example.net/chart.png) [mail](mailto:team@example.net)",
            "Chart mail",
        ),
        ("[page](/internal) [note][ref]", "page note"),
    ] {
        assert_eq!(preview_text(markdown).unwrap(), text);
    }
    assert_eq!(preview_text("<!-- private -->\n\nPublic").unwrap(), "Public");
    assert!(preview_text("<script>hidden</script>").is_err());
}

#[tokio::test]
async fn session_capability_requires_a_verified_browser_form() {
    let f = Fixture::new().await;
    let app = f.with_probe(f.state_with_repos());
    for (account, _) in ROLES {
        let edit = account != 4;
        let read = send(&app, browser_request(account, PROBE).body(Body::empty()).unwrap()).await;
        assert_eq!(read.status(), StatusCode::OK);
        let read = json_body(read).await;
        assert_eq!(
            read["actor"],
            json!({"incidents":format!("account:{account}"),"edit":edit,"csrf":false,"audit":null,"scope":1})
        );
        let token = csrf_token(&session(account));
        let form = form_request(&app, account, PROBE, ORIGIN, Some(token.expose()), &[("page", "1")]).await;
        assert_eq!(form.status(), StatusCode::OK);
        assert_eq!(form.headers()[header::CACHE_CONTROL], "no-store");
        let body = json_body(form).await;
        assert_eq!(body["actor"]["csrf"], true);
        assert_eq!(body["actor"]["edit"], edit);
        assert_eq!(body["actor"]["audit"], json!(edit.then_some(account)));

        let page = f.page.to_string();
        let result = form_request(
            &app,
            account,
            SCOPE_PROBE,
            ORIGIN,
            Some(token.expose()),
            &[("page", &page)],
        )
        .await;
        assert_eq!(
            result.status(),
            if edit {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::FORBIDDEN
            }
        );
    }

    let viewer_token = csrf_token(&session(4));
    let owner_token = csrf_token(&session(1));
    let foreign = f.foreign_page.to_string();
    for (proof, origin) in [
        (None, ORIGIN),
        (Some("invalid"), ORIGIN),
        (Some(owner_token.expose()), ORIGIN),
        (Some(viewer_token.expose()), STATUS_ORIGIN),
    ] {
        let result = form_request(&app, 4, SCOPE_PROBE, origin, proof, &[("page", &foreign)]).await;
        assert_eq!(result.status(), StatusCode::FORBIDDEN);
        assert_eq!(json_body(result).await["code"], "invalid_csrf");
    }
    let malformed = form_request(
        &app,
        4,
        SCOPE_PROBE,
        ORIGIN,
        Some(viewer_token.expose()),
        &[("page", "invalid")],
    )
    .await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    for method in [Method::GET, Method::POST] {
        let response = send(
            &app,
            Request::builder()
                .method(method)
                .uri(PROBE)
                .header(header::AUTHORIZATION, format!("Bearer {}", bearer()))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("page=1"))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    let wrong_org = send(
        &app,
        browser_request(4, "/app/o/other/foundation-test")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let wrong_org_status = wrong_org.status();
    let wrong_org_body = bytes(wrong_org).await;
    for page in [f.foreign_page, i64::MAX] {
        let result = form_request(
            &app,
            4,
            SCOPE_PROBE,
            ORIGIN,
            Some(viewer_token.expose()),
            &[("page", &page.to_string())],
        )
        .await;
        assert_eq!(result.status(), wrong_org_status);
        assert_eq!(bytes(result).await, wrong_org_body);
    }
}

#[tokio::test]
async fn registered_features_keep_working_with_a_partial_status_bundle() {
    let f = Fixture::new().await;
    assert_eq!(f.state.status_admin().err().unwrap(), ApiProblem::not_found());
    let configured = f.state_with_repos();
    for (feature, name) in [
        (StatusFeature::Pages, "pages"),
        (StatusFeature::PageLayout, "page_layout"),
        (StatusFeature::Incidents, "incidents"),
        (StatusFeature::MaintenanceAnnouncements, "maintenance_announcements"),
    ] {
        assert!(!feature.is_available(&f.state));
        assert_eq!(feature.is_available(&configured), REGISTERED_FEATURES.contains(&name));
    }
    let repo = configured.status_admin().unwrap();
    let draft = repo.pages.get(&LOCAL, f.draft_page).await.unwrap();
    let published = repo.pages.get(&LOCAL, f.page).await.unwrap();
    assert_eq!(repo.page_path_url(&draft).as_str(), "https://example.com/p/preview/");
    assert!(repo.published_page_url(&draft).is_none());
    assert_eq!(
        repo.published_page_url(&published).unwrap().as_str(),
        "https://example.com/p/primary/"
    );

    for (state, installed) in [(f.state.clone(), false), (configured, true)] {
        let app = f.with_probe(state);
        let page = f.page.to_string();
        let token = csrf_token(&session(1));
        let probe = form_request(&app, 1, SCOPE_PROBE, ORIGIN, Some(token.expose()), &[("page", &page)]).await;
        assert_eq!(
            probe.status(),
            if installed {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::NOT_FOUND
            }
        );
        let response = send(&app, browser_request(4, PROBE).body(Body::empty()).unwrap()).await;
        let navigation = json_body(response).await;
        let links = navigation["links"].as_array().unwrap();
        assert!(links.iter().any(|link| link["href"] == "/app/o/default/monitors"));
        assert!(!links.iter().any(|link| link["href"] == "/app/o/default/members"));
        for (feature, href) in [
            ("pages", paths::pages("default")),
            ("incidents", paths::incidents("default")),
        ] {
            let present = REGISTERED_FEATURES.contains(&feature);
            let link = links.iter().find(|link| link["href"] == href);
            assert_eq!(link.is_some(), installed && present);
            if let Some(link) = link {
                assert_eq!(link["current"], feature == "incidents");
            }
            if !present {
                let response = send(&app, browser_request(4, &href).body(Body::empty()).unwrap()).await;
                assert_eq!(response.status(), StatusCode::NOT_FOUND);
            }
        }

        for path in ["/healthz", "/assets/admin/admin.css"] {
            let response = send(&app, Request::get(path).body(Body::empty()).unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
        let page = send(
            &app,
            Request::get("/p/primary/")
                .header(header::HOST, "example.com")
                .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 12345))))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let docs = Request::get("/api/v1/openapi.json");
        let before = json_body(send(&f.api, docs.body(Body::empty()).unwrap()).await).await;
        let after =
            json_body(send(&app, Request::get("/api/v1/openapi.json").body(Body::empty()).unwrap()).await).await;
        assert_eq!(before, after);
        let operations = after["paths"].as_object().unwrap();
        let status_operations: BTreeMap<_, _> = operations
            .iter()
            .filter(|(path, _)| {
                [
                    "/api/v1/pages",
                    "/api/v1/incidents",
                    "/api/v1/incident-templates",
                    "/api/v1/sms-gateway",
                    "/p/{slug}/",
                    "/subscriptions/",
                ]
                .iter()
                .any(|prefix| path.starts_with(prefix))
                    || (path.starts_with("/api/v1/maintenances/") && path.contains("/announcements"))
            })
            .map(|(path, methods)| {
                (
                    path.as_str(),
                    methods
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            status_operations,
            BTreeMap::from([
                ("/api/v1/pages", vec!["get", "post"]),
                ("/api/v1/pages/{page}", vec!["delete", "get", "put"]),
                ("/api/v1/pages/{page}/publish", vec!["post"]),
                ("/api/v1/pages/{page}/unpublish", vec!["post"]),
                ("/api/v1/pages/{page}/automation", vec!["get", "put"]),
                ("/api/v1/pages/{page}/supplier-preview", vec!["post"]),
                ("/api/v1/pages/{page}/subscriptions", vec!["get", "put"]),
                ("/api/v1/pages/{page}/subscribers", vec!["get", "post"]),
                ("/api/v1/pages/{page}/subscribers/{subscriber}", vec!["delete"]),
                ("/api/v1/sms-gateway", vec!["get", "put"]),
                ("/subscriptions/browser", vec!["post"]),
                ("/p/{slug}/subscriptions/browser", vec!["post"]),
                ("/p/{slug}/unsubscribe/{token}/confirm", vec!["get", "post"]),
                ("/api/v1/pages/{page}/groups", vec!["get", "post"]),
                ("/api/v1/pages/{page}/groups/reorder", vec!["put"]),
                ("/api/v1/pages/{page}/groups/{group}", vec!["delete", "get", "put"]),
                ("/api/v1/pages/{page}/components", vec!["get", "post"]),
                ("/api/v1/pages/{page}/components/reorder", vec!["put"]),
                ("/api/v1/pages/{page}/components/overrides", vec!["put"]),
                ("/api/v1/pages/{page}/components/override-reasons", vec!["get"]),
                ("/api/v1/pages/{page}/domains", vec!["get", "post"]),
                ("/api/v1/pages/{page}/domains/{domain}", vec!["delete"]),
                ("/api/v1/pages/{page}/domains/{domain}/check", vec!["post"]),
                ("/api/v1/pages/{page}/branding", vec!["get"]),
                ("/api/v1/pages/{page}/branding/{kind}", vec!["delete", "put"]),
                (
                    "/api/v1/pages/{page}/components/{component}",
                    vec!["delete", "get", "put"]
                ),
                ("/api/v1/incidents", vec!["get", "post"]),
                ("/api/v1/incidents/latest-by-page", vec!["get"]),
                ("/api/v1/incidents/scheduled", vec!["get"]),
                ("/api/v1/incidents/{id}", vec!["get", "patch"]),
                ("/api/v1/incidents/{id}/updates", vec!["get", "post"]),
                ("/api/v1/incidents/{id}/publish", vec!["post"]),
                ("/api/v1/incidents/preview", vec!["post"]),
                ("/api/v1/incidents/{id}/resolve", vec!["post"]),
                ("/api/v1/incidents/{id}/take-over", vec!["post"]),
                ("/api/v1/incidents/{id}/report", vec!["get", "put"]),
                ("/api/v1/incidents/{id}/report/publish", vec!["post"]),
                ("/api/v1/incidents/{id}/report/withdraw", vec!["post"]),
                ("/api/v1/incident-templates", vec!["get", "post"]),
                ("/api/v1/incident-templates/{id}", vec!["put"]),
                ("/api/v1/maintenances/{id}/announcements", vec!["post"]),
                ("/api/v1/maintenances/{rule}/announcements/{id}", vec!["delete", "get"]),
                ("/api/v1/maintenances/{id}/announcements/composer", vec!["get"]),
                ("/api/v1/maintenances/{id}/announcements/history", vec!["get"]),
                ("/api/v1/maintenances/{id}/announcements/preview", vec!["post"]),
                ("/api/v1/maintenances/{id}/announcements/publish", vec!["post"]),
            ])
        );
        assert!(!operations.keys().any(|path| path.starts_with("/app/")));
    }
}

#[tokio::test]
async fn latest_published_uses_creation_order_and_stable_ties() {
    let f = Fixture::new().await;
    let tied = create_incident(&f.api, "default", f.page, "Equal creation time", true).await;
    let older = id(&create_incident(&f.api, "default", f.page, "Published later", true).await);
    let secondary = id(&create_incident(&f.api, "default", f.other_page, "Other page", true).await);
    let tied_id = id(&tied);
    let (active, draft) = (f.active, f.draft);
    f.store.write(move |tx| {
        for (id, created) in [(active, 20), (tied_id, 20), (older, 10), (draft, 30)] {
            tx.execute("UPDATE incident SET created_at = ?1 WHERE org_id = 1 AND id = ?2", params![created, id])?;
        }
        tx.execute(
            "UPDATE incident SET published_at = updated_at + 60, updated_at = updated_at + 60 WHERE org_id = 1 AND id = ?1",
            [older],
        )?;
        Ok(())
    }).await.unwrap();
    let first_candidate = api_request(
        &f.api,
        Method::GET,
        "default",
        &format!("/api/v1/incidents/{active}"),
        Value::Null,
    )
    .await;
    let first_candidate = json_body(first_candidate).await;
    let expected = if first_candidate["public_id"].as_str().unwrap() > tied["public_id"].as_str().unwrap() {
        active
    } else {
        tied_id
    };

    let state = f.state_with_repos();
    let repo = &state.status_admin().unwrap().incidents;
    let codec = state.cursor_codec().unwrap();
    let options = AdminPagination {
        codec: &codec,
        size: PageSize::new(Some(1)).unwrap(),
        cursor: None,
    };
    let latest = repo
        .admin_latest_published(&LOCAL, &read_only(), options)
        .await
        .unwrap();
    let first = &latest.items[0];
    assert_eq!((first.page_id, first.id), (f.page, expected));
    assert_eq!(first.created_at, 20);
    assert!(first.published_at.is_some());
    let next = AdminPagination {
        cursor: latest.next_cursor.as_deref(),
        ..options
    };
    assert!(next.cursor.is_some());
    let second = repo.admin_latest_published(&LOCAL, &read_only(), next).await.unwrap();
    assert_eq!((second.items[0].page_id, second.items[0].id), (f.other_page, secondary));
    assert!(second.next_cursor.is_none());
    assert_eq!(
        repo.admin_latest_published(&OTHER, &read_only(), options)
            .await
            .unwrap()
            .items[0]
            .id,
        f.foreign_incident
    );
    assert_eq!(
        repo.admin_latest_published(&OTHER, &read_only(), next)
            .await
            .unwrap_err(),
        ApiProblem::not_found()
    );

    f.store
        .write(|tx| {
            tx.execute("UPDATE organization SET suspended_at = ?1 WHERE id = 2", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        repo.admin_latest_published(&OTHER, &read_only(), options)
            .await
            .unwrap_err(),
        ApiProblem::not_found()
    );
}

#[tokio::test]
async fn latest_by_page_finds_published_incidents_behind_many_drafts() {
    let f = Fixture::new().await;
    let secondary = id(&create_incident(&f.api, "default", f.other_page, "Other page", true).await);
    let page = f.page;
    f.store
        .write(move |tx| {
            let mut insert = tx.prepare(
                "INSERT INTO incident (org_id, page_id, name, impact, status, automatic, created_at, updated_at)
                 VALUES (1, ?1, 'Newer draft', 'minor', 'investigating', 0, ?2, ?2)",
            )?;
            for _ in 0..100 {
                insert.execute(params![page, NOW + 60])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let recent = api_request(
        &f.api,
        Method::GET,
        "default",
        &format!("/api/v1/incidents?page_id={page}&limit=100"),
        Value::Null,
    )
    .await;
    assert_eq!(recent.status(), StatusCode::OK);
    let recent = json_body(recent).await;
    let items = recent["items"].as_array().unwrap();
    assert_eq!(items.len(), 100);
    assert!(items.iter().all(|incident| incident["published_at"].is_null()));

    let route = "/api/v1/incidents/latest-by-page?limit=1";
    let response = send(
        &f.api,
        browser_request(4, route)
            .header(ORGANISATION_HEADER, "default")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let first = json_body(response).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["page_id"], f.page);
    assert_eq!(first["items"][0]["id"], f.active);
    assert_eq!(first["items"][0]["published_at"], NOW);

    let mut next = url::Url::parse(&format!("{ORIGIN}{route}")).unwrap();
    next.query_pairs_mut()
        .append_pair("cursor", first["next_cursor"].as_str().unwrap());
    let response = send(
        &f.api,
        browser_request(4, next.as_str())
            .header(ORGANISATION_HEADER, "default")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let last = json_body(response).await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["page_id"], f.other_page);
    assert_eq!(last["items"][0]["id"], secondary);
    assert!(last["next_cursor"].is_null());

    let response = send(
        &f.api,
        Request::builder()
            .uri(route)
            .header(header::AUTHORIZATION, format!("Bearer {}", bearer()))
            .header(ORGANISATION_HEADER, "default")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn incident_reads_scope_phase_page_template_and_cursor() {
    let f = Fixture::new().await;
    let resolved = id(&create_incident(&f.api, "default", f.page, "Resolved entry", true).await);
    api_write(
        &f.api,
        "default",
        &format!("/api/v1/incidents/{resolved}/resolve"),
        json!({"body_markdown":"Fixed."}),
    )
    .await;
    let older_draft = id(&create_incident(&f.api, "default", f.page, "Backdated draft", false).await);
    let _other_draft = create_incident(&f.api, "default", f.other_page, "Another page", false).await;
    f.store
        .write(move |tx| {
            tx.execute(
                "UPDATE incident SET created_at = 0 WHERE org_id = 1 AND id = ?1",
                [older_draft],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let state = f.state_with_repos();
    let repo = &state.status_admin().unwrap().incidents;
    let codec = state.cursor_codec().unwrap();
    let options = AdminPagination {
        codec: &codec,
        size: PageSize::new(Some(1)).unwrap(),
        cursor: None,
    };
    let reader = read_only();
    for (phase, expected) in [(IncidentPhase::Active, f.active), (IncidentPhase::Resolved, resolved)] {
        let page = repo
            .admin_incidents(&LOCAL, &reader, phase, None, options)
            .await
            .unwrap();
        assert_eq!(page.items.iter().map(|item| item.id).collect::<Vec<_>>(), [expected]);
        assert!(page.next_cursor.is_none());
    }
    let drafts = repo
        .admin_incidents(&LOCAL, &reader, IncidentPhase::Drafts, Some(f.page), options)
        .await
        .unwrap();
    assert_eq!(drafts.items[0].id, f.draft);
    assert!(drafts.items[0].published_at.is_none());
    let next = AdminPagination {
        cursor: drafts.next_cursor.as_deref(),
        ..options
    };
    assert!(next.cursor.is_some());
    let remainder = repo
        .admin_incidents(&LOCAL, &reader, IncidentPhase::Drafts, Some(f.page), next)
        .await
        .unwrap();
    assert_eq!(remainder.items[0].id, older_draft);
    assert!(remainder.next_cursor.is_none());
    for (scope, phase, page) in [
        (OTHER, IncidentPhase::Drafts, Some(f.page)),
        (LOCAL, IncidentPhase::Drafts, Some(f.other_page)),
        (LOCAL, IncidentPhase::Drafts, None),
        (LOCAL, IncidentPhase::Active, Some(f.page)),
    ] {
        assert_eq!(
            repo.admin_incidents(&scope, &reader, phase, page, next)
                .await
                .unwrap_err(),
            ApiProblem::not_found()
        );
    }
    for page in [f.foreign_page, i64::MAX] {
        assert_eq!(
            repo.admin_incidents(&LOCAL, &reader, IncidentPhase::Active, Some(page), options)
                .await
                .unwrap_err(),
            ApiProblem::not_found()
        );
    }
    let corrupt = AdminPagination {
        cursor: Some("invalid"),
        ..options
    };
    assert_eq!(
        repo.admin_incidents(&LOCAL, &reader, IncidentPhase::Drafts, Some(f.page), corrupt)
            .await
            .unwrap_err(),
        ApiProblem::not_found()
    );
    assert_eq!(
        repo.admin_latest_published(&LOCAL, &reader, next).await.unwrap_err(),
        ApiProblem::not_found()
    );
    let scoped_grant = Authority::Bearer(Grant::Pages(vec![f.page]));
    assert_eq!(
        repo.admin_incidents(&LOCAL, &scoped_grant, IncidentPhase::Active, None, options)
            .await
            .unwrap_err(),
        ApiProblem::forbidden()
    );

    let mut templates = Vec::new();
    for org in ["default", "other"] {
        templates.push(id(&api_write(
            &f.api,
            org,
            "/api/v1/incident-templates",
            json!({"name":"Notice","title":"Fixture template","impact":"major","body_markdown":"**Example**"}),
        )
        .await));
    }
    let template = repo.admin_template(&LOCAL, &reader, templates[0]).await.unwrap();
    assert_eq!(template.fields.title, "Fixture template");
    assert_eq!(template.fields.body_markdown, "**Example**");
    for id in [templates[1], i64::MAX] {
        assert_eq!(
            repo.admin_template(&LOCAL, &reader, id).await.unwrap_err(),
            ApiProblem::not_found()
        );
    }
    assert_eq!(
        repo.admin_template(&LOCAL, &Authority::Bearer(Grant::Denied), templates[0])
            .await
            .unwrap_err(),
        ApiProblem::forbidden()
    );
}

#[tokio::test]
async fn announcement_reads_scope_page_and_rule_and_use_the_calendar_window() {
    let f = Fixture::new().await;
    let component = id(&api_write(
        &f.api,
        "default",
        &format!("/api/v1/pages/{}/components", f.page),
        json!({"monitor_id":f.monitor,"name":"Fixture component","published":true}),
    )
    .await);
    let start = (clock::now().max(NOW) + clock::DAY).div_euclid(60) * 60;
    let rule = f.rule("default", f.monitor, start).await;
    let other_rule = f.rule("default", f.monitor, start + 3600).await;
    let payload = |occurrence: i64| {
        json!({
            "page_id":f.page,"occurrence":occurrence.to_string(),"component_ids":[component],
            "name":"Upcoming update","body_markdown":"Fixture **update**."
        })
    };
    let first = id(&api_write(
        &f.api,
        "default",
        &format!("/api/v1/maintenances/{rule}/announcements"),
        payload(start),
    )
    .await);
    let second = id(&api_write(
        &f.api,
        "default",
        &format!("/api/v1/maintenances/{other_rule}/announcements"),
        payload(start + 3600),
    )
    .await);
    let state = f.state_with_repos();
    let repo = &state.status_admin().unwrap().incidents;
    let codec = state.cursor_codec().unwrap();
    let options = AdminPagination {
        codec: &codec,
        size: PageSize::new(Some(1)).unwrap(),
        cursor: None,
    };
    let reader = read_only();
    let rule_filter = AnnouncementFilter::Maintenance(rule);
    let by_rule = repo
        .admin_announcements(&LOCAL, &reader, rule_filter, options, NOW)
        .await
        .unwrap();
    assert_eq!(by_rule.items[0].id, first);
    assert_eq!(by_rule.items[0].page_id, f.page);
    assert_eq!(by_rule.items[0].maintenance_id, rule);
    let window = by_rule.items[0].window.unwrap();
    assert_eq!((window.starts_at, window.ends_at), (start, start + 1800));

    let page_filter = AnnouncementFilter::Page(f.page);
    let by_page = repo
        .admin_announcements(&LOCAL, &reader, page_filter, options, NOW)
        .await
        .unwrap();
    assert_eq!(by_page.items[0].id, second);
    let next = AdminPagination {
        cursor: by_page.next_cursor.as_deref(),
        ..options
    };
    assert!(next.cursor.is_some());
    let last = repo
        .admin_announcements(&LOCAL, &reader, page_filter, next, NOW)
        .await
        .unwrap();
    assert_eq!(last.items[0].id, first);
    assert!(last.next_cursor.is_none());
    for (scope, filter, pagination) in [
        (LOCAL, rule_filter, next),
        (LOCAL, AnnouncementFilter::All, next),
        (LOCAL, AnnouncementFilter::Page(f.foreign_page), options),
        (OTHER, rule_filter, options),
        (OTHER, page_filter, next),
        (LOCAL, AnnouncementFilter::Maintenance(i64::MAX), options),
    ] {
        assert_eq!(
            repo.admin_announcements(&scope, &reader, filter, pagination, NOW)
                .await
                .unwrap_err(),
            ApiProblem::not_found()
        );
    }
    let wrong_parent = repo.announcement(&LOCAL, &reader, other_rule, first).await.unwrap_err();
    let missing = repo
        .announcement(&LOCAL, &reader, other_rule, i64::MAX)
        .await
        .unwrap_err();
    let problem = resource_problem(missing);
    assert_eq!(resource_problem(wrong_parent), problem);
    assert_eq!(problem, ApiProblem::not_found());
    let withdrawn = api_request(
        &f.api,
        Method::DELETE,
        "default",
        &format!("/api/v1/maintenances/{rule}/announcements/{first}"),
        Value::Null,
    )
    .await;
    assert_eq!(withdrawn.status(), StatusCode::OK);
    assert!(repo
        .admin_announcements(&LOCAL, &reader, rule_filter, options, NOW)
        .await
        .unwrap()
        .items
        .is_empty());
}
