use async_trait::async_trait;
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::error::Result;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::status_admin::paths;
use twt_status::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::monitor::{repo as monitors, Kind, Monitor, Timing};
use twt_status::phase3::Phase3;
use twt_status::public_snapshot::{Publication, SnapshotStorage};
use twt_status::store::pages::{AdminLayout, AuditActor, ComponentStatus, PageRepo};
use twt_status::store::{OrgScope, Store};
use uuid::Uuid;

const LOCAL: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const ORIGIN: &str = "https://example.net";
const STATUS_ORIGIN: &str = "https://example.com";
const PRIVATE_REASON: &str = "Private review: reduce the request rate <temporarily>";
const REPLACEMENT_REASON: &str = "Review changed";

fn session(account: i64) -> String {
    format!("layout-fixture-session-{account}")
}

#[derive(Default)]
struct CapturedSnapshots(Mutex<Vec<Bytes>>);

#[async_trait]
impl SnapshotStorage for CapturedSnapshots {
    async fn manifest(&self, _: &Publication) -> Result<Option<Bytes>> {
        Ok(None)
    }

    async fn generation_range(&self, _: &Publication, _: Uuid, _: Range<usize>) -> Result<Option<Bytes>> {
        Ok(None)
    }

    async fn stage_generation(&self, _: &Publication, _: Uuid, bytes: Bytes) -> Result<()> {
        self.0.lock().unwrap().push(bytes);
        Ok(())
    }

    async fn commit_manifest(&self, _: &Publication, bytes: Bytes) -> Result<()> {
        self.0.lock().unwrap().push(bytes);
        Ok(())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    phase: Phase3,
    snapshots: Arc<CapturedSnapshots>,
    pages: PageRepo,
    app: Router,
    origin: String,
    page: i64,
    monitor: i64,
    monitor_group: i64,
    foreign_monitor: i64,
}

impl Fixture {
    async fn new() -> Self {
        Self::at_origin(ORIGIN).await
    }

    async fn at_origin(origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let now = clock::now();
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)",
                    [],
                )?;
                for (id, role) in [(1, "owner"), (2, "admin"), (3, "editor"), (4, "viewer")] {
                    let locale = if id == 3 { "fr" } else { "en" };
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, locale) VALUES (?1, ?2, '', 1, ?3)",
                        params![id, format!("{role}@example.org"), locale],
                    )?;
                    tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![id, role])?;
                    tx.execute(
                    "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?3, ?3)",
                    params![id, credential_digest(&session(id)).as_slice(), now],
                )?;
                }
                tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let monitor = source(&store, &key, LOCAL, "Public website", Kind::Push).await;
        let monitor_group = source(&store, &key, LOCAL, "Public probes", Kind::Group).await;
        let foreign_monitor = source(&store, &key, OTHER, "Other source", Kind::Push).await;
        let snapshots = Arc::new(CapturedSnapshots::default());
        let phase = Phase3::new(
            store.clone(),
            &key,
            STATUS_ORIGIN.parse().unwrap(),
            vec![],
            Some(snapshots.clone()),
            Arc::new(move || now),
        )
        .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), origin.parse().unwrap())
            .with_clock(move || now)
            .with_status_admin(&phase);
        state.access = Arc::new(Access::new(store.clone()));
        state.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        let pages = state.status_admin().unwrap().pages.clone();
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase);
        let mut fixture = Self {
            _dir: dir,
            store,
            phase,
            snapshots,
            pages,
            app,
            origin: origin.to_owned(),
            page: 0,
            monitor,
            monitor_group,
            foreign_monitor,
        };
        fixture.page = fixture.create_page("default", "example").await;
        fixture
    }

    fn base(&self) -> String {
        paths::page_components("default", self.page)
    }

    async fn layout(&self) -> AdminLayout {
        self.pages.admin_layout(&LOCAL, self.page).await.unwrap()
    }

    async fn digest(&self) -> (i64, u32, Vec<i64>, Vec<i64>, usize) {
        let audit = self
            .store
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM audit_event", [], |row| row.get::<_, u32>(0))?))
            .await
            .unwrap();
        let layout = self.layout().await;
        (
            layout.page.revision,
            audit,
            layout.groups.iter().map(|row| row.id).collect(),
            layout.components.iter().map(|row| row.id).collect(),
            layout.override_reasons.len(),
        )
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn get(&self, account: i64, path: &str) -> Response {
        self.send(browser_request(account, path).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&self, account: i64, path: &str, fields: &[(&str, &str)]) -> Response {
        let token = csrf_token(&session(account));
        self.form(account, path, fields, &self.origin, Some(token.expose()))
            .await
    }

    async fn form(
        &self,
        account: i64,
        path: &str,
        fields: &[(&str, &str)],
        origin: &str,
        token: Option<&str>,
    ) -> Response {
        let mut fields = fields.to_vec();
        if let Some(token) = token {
            fields.push(("csrf_token", token));
        }
        self.send(
            browser_request(account, path)
                .method(Method::POST)
                .header(header::ORIGIN, origin)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn api(&self, method: Method, org: &str, path: &str, body: Value) -> Response {
        let token = csrf_token(&session(1));
        self.send(
            browser_request(1, path)
                .method(method)
                .header(header::ORIGIN, &self.origin)
                .header(CSRF_HEADER, token.expose())
                .header(ORGANISATION_HEADER, org)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn create_page(&self, org: &str, slug: &str) -> i64 {
        let response = self
            .api(
                Method::POST,
                org,
                "/api/v1/pages",
                json!({
                    "title": "Services publics", "slug": slug, "locale": "fr",
                }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let page = json_body(response).await["id"].as_i64().unwrap();
        assert_eq!(
            self.api(Method::POST, org, &format!("/api/v1/pages/{page}/publish"), Value::Null)
                .await
                .status(),
            StatusCode::OK
        );
        page
    }

    async fn group(&self, org: &str, page: i64, name: &str, position: u32) -> i64 {
        let res = self
            .api(
                Method::POST,
                org,
                &format!("/api/v1/pages/{page}/groups"),
                json!({"name": name, "position": position}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        json_body(res).await["id"].as_i64().unwrap()
    }

    async fn component(&self, org: &str, page: i64, body: Value) -> i64 {
        let res = self
            .api(Method::POST, org, &format!("/api/v1/pages/{page}/components"), body)
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        json_body(res).await["id"].as_i64().unwrap()
    }

    async fn public(&self) -> Response {
        self.send(
            Request::builder()
                .uri("/p/example/summary.json")
                .header(header::HOST, "example.com")
                .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 5123))))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }
}

async fn source(store: &Store, key: &Key, scope: OrgScope, name: &str, kind: Kind) -> i64 {
    monitors::create(
        &scope,
        store,
        key,
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: name.into(),
            description: Some("monitor-only canary".into()),
            kind,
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
    .id
}

fn browser_request(account: i64, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)))
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 262_144).await.unwrap().to_vec()).unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&body(response).await).unwrap()
}

fn label_fields<'a>(monitor: &'a str, group: &'a str, threshold: &'a str) -> [(&'static str, &'a str); 5] {
    [
        ("monitor_id", monitor),
        ("group_id", group),
        ("latency_threshold_ms", threshold),
        ("name", "Public interface"),
        ("description", "Visible when published"),
    ]
}

fn location(response: &Response) -> &str {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()[header::LOCATION].to_str().unwrap()
}

#[tokio::test]
async fn response_times_require_an_explicit_choice_for_each_monitor() {
    let f = Fixture::new().await;
    let base = format!("/api/v1/pages/{}/components", f.page);
    let fields = |monitor| json!({"monitor_id":monitor,"name":"Example service","published":true});
    let created = f.api(Method::POST, "default", &base, fields(f.monitor)).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let component = json_body(created).await;
    assert_eq!(component["public_response_times"], false);
    let path = format!("{base}/{}", component["id"]);
    let revision = f.layout().await.page.revision;

    for (org, monitor, status) in [
        ("default", f.monitor_group, StatusCode::UNPROCESSABLE_ENTITY),
        ("default", f.foreign_monitor, StatusCode::NOT_FOUND),
        ("other", f.monitor, StatusCode::NOT_FOUND),
        ("default", f.monitor, StatusCode::OK),
    ] {
        let mut body = fields(monitor);
        body["public_response_times"] = json!(true);
        let response = f.api(Method::PUT, org, &path, body).await;
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            assert_eq!(json_body(response).await["public_response_times"], true);
        }
    }
    assert_eq!(f.layout().await.page.revision, revision + 1);

    let same_monitor = f.api(Method::PUT, "default", &path, fields(f.monitor)).await;
    assert_eq!(same_monitor.status(), StatusCode::OK);
    assert_eq!(json_body(same_monitor).await["public_response_times"], true);

    let changed_monitor = f.api(Method::PUT, "default", &path, fields(f.monitor_group)).await;
    assert_eq!(changed_monitor.status(), StatusCode::OK);
    assert_eq!(json_body(changed_monitor).await["public_response_times"], false);
}

#[tokio::test]
async fn editing_supplier_component_in_legacy_layout_preserves_its_source() {
    let f = Fixture::new().await;
    let configured = f
        .pages
        .create_component(
            &LOCAL,
            AuditActor::Account(1),
            f.page,
            serde_json::from_value(json!({
                "supplier": { "url": "https://status.example.test", "component_id": "service" },
                "name": "Supplier service",
                "published": true,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let base = f.base();
    let editor = body(
        f.get(3, &format!("{base}?panel=edit_component&item={}", configured.id))
            .await,
    )
    .await;
    assert!(editor.contains("https://status.example.test/api/v2/summary.json"));
    let form = editor
        .split_once("id=\"component-form\"")
        .unwrap()
        .1
        .split_once("</form>")
        .unwrap()
        .0;
    assert!(!form.contains("name=\"monitor_id\""));
    assert!(!form.contains("name=\"latency_threshold_ms\""));
    let response = f
        .post(
            3,
            &format!("{base}/{}", configured.id),
            &[("name", "Renamed service"), ("published", "1")],
        )
        .await;
    assert!(location(&response).contains("component_saved"));
    let edited = f.layout().await.components.remove(0);
    assert_eq!(edited.fields.name, "Renamed service");
    assert_eq!(edited.fields.supplier, configured.fields.supplier);
    assert_eq!(edited.fields.monitor_id, None);
}

#[tokio::test]
async fn scoped_source_crud_publication_confirmation_and_reader() {
    let f = Fixture::new().await;
    let base = f.base();
    let initial = f.get(3, &base).await;
    assert_eq!(initial.headers()[header::CACHE_CONTROL], "no-store");
    let html = body(initial).await;
    for text in [
        "lang=\"fr\"",
        "Public website · Push",
        "Public probes · Groupe de moniteurs",
    ] {
        assert!(html.contains(text), "{text}");
    }
    for text in ["Other source", "monitor-only canary"] {
        assert!(!html.contains(text), "{text}");
    }
    assert_eq!(f.get(3, "/assets/admin/page_layout.js").await.status(), StatusCode::OK);
    let response = f
        .post(
            3,
            &format!("{base}/groups"),
            &[("name", "Web"), ("description", "Interfaces")],
        )
        .await;
    assert!(location(&response).contains("group_saved"));
    let group = f.layout().await.groups[0].id;
    let group_id = group.to_string();
    let monitor = f.monitor.to_string();
    let monitor_group = f.monitor_group.to_string();
    let before = f.digest().await;
    for threshold in ["0", "-1", "4294967296"] {
        let invalid = f.post(3, &base, &label_fields(&monitor, &group_id, threshold)).await;
        assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body(invalid).await;
        assert!(html.contains("Public interface") && html.contains("aria-invalid=\"true\""));
    }
    let mut fields = label_fields(&monitor, &group_id, "750").to_vec();
    fields.push(("published", "1"));
    let confirm = f.post(3, &base, &fields).await;
    assert_eq!(confirm.status(), StatusCode::OK);
    let html = body(confirm).await;
    // The question and its answer sit together at the top, where the page lands.
    let (_, question) = html.split_once("id=\"layout-problem\"").unwrap();
    let (question, _) = question.split_once("</div>\n  </div>").unwrap();
    assert!(question.contains("form=\"component-form\" name=\"confirm_publication\" value=\"1\""));
    assert!(question.contains("Confirmer la publication"));
    assert!(html.contains("<form class=\"stack\" id=\"component-form\""));
    assert_eq!(f.digest().await, before);
    fields.push(("confirm_publication", "1"));
    assert!(location(&f.post(3, &base, &fields).await).contains("component_saved"));
    let row = f.layout().await.components.remove(0);
    assert_eq!(row.fields.latency_threshold_ms, Some(750));
    assert!(row.fields.published);
    let component = format!("{base}/{}", row.id);
    let group_two = f.group("default", f.page, "Alternate", 1).await;
    let group_two_id = group_two.to_string();
    let mut edits = label_fields(&monitor_group, &group_two_id, "").to_vec();
    let confirm = f.post(3, &component, &edits).await;
    assert_eq!(confirm.status(), StatusCode::OK);
    assert!(body(confirm).await.contains("Confirmer le retrait"));
    edits.push(("confirm_publication", "1"));
    assert_eq!(f.post(3, &component, &edits).await.status(), StatusCode::SEE_OTHER);
    let row = f.layout().await.components.remove(0);
    assert_eq!(row.fields.monitor_id, Some(f.monitor_group));
    assert_eq!(row.fields.latency_threshold_ms, None);
    assert_eq!(row.fields.group_id, Some(group_two));
    assert!(!row.fields.published);
    let html = body(f.get(4, &base).await).await;
    assert!(html.contains("lang=\"en\"") && html.contains("Public interface"));
    for control in [
        "Order and settings",
        "component-latency",
        "override-editor",
        "name=\"direction\"",
    ] {
        assert!(!html.contains(control), "{control}");
    }
    let confirmation = f.get(3, &format!("{base}?panel=delete_group&item={group_two}")).await;
    assert!(body(confirmation)
        .await
        .contains("seront déplacés dans « Sans groupe »"));
    assert_eq!(
        f.post(3, &format!("{base}/groups/{group_two}/delete"), &[])
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(f.layout().await.components[0].fields.group_id, None);
    assert_eq!(
        f.post(3, &format!("{component}/delete"), &[]).await.status(),
        StatusCode::SEE_OTHER
    );
    assert!(f.layout().await.components.is_empty());
}

#[tokio::test]
async fn every_mutation_checks_csrf_references_and_live_role() {
    let f = Fixture::new().await;
    let base = f.base();
    let group = f.group("default", f.page, "Display group", 0).await;
    f.group("default", f.page, "Second group", 1).await;
    let component = f
        .component("default", f.page, json!({"monitor_id":f.monitor,"name":"First"}))
        .await;
    f.component("default", f.page, json!({"monitor_id":f.monitor,"name":"Second"}))
        .await;
    let same_org = f.create_page("default", "second").await;
    let wrong_group = f.group("default", same_org, "Wrong group", 0).await;
    let wrong_component = f.component("default", same_org, json!({"monitor_id":f.monitor})).await;
    let foreign = f.create_page("other", "other").await;
    let foreign_group = f.group("other", foreign, "Foreign group", 0).await;
    let foreign_component = f
        .component("other", foreign, json!({"monitor_id":f.foreign_monitor}))
        .await;
    let revision = f.layout().await.page.revision.to_string();
    let id = component.to_string();
    let monitor = f.monitor.to_string();
    let group_form = [("name", "Changed")];
    let component_form = label_fields(&monitor, "", "");
    let override_form = [
        ("component_id", id.as_str()),
        ("status", "operational"),
        ("reason", "Fixture"),
    ];
    let movement = [("revision", revision.as_str()), ("direction", "down")];
    let routes: [(_, &[_]); 9] = [
        (format!("{base}/groups"), &group_form),
        (format!("{base}/groups/{group}"), &group_form),
        (format!("{base}/groups/{group}/delete"), &[]),
        (format!("{base}/groups/{group}/move"), &movement),
        (base.clone(), &component_form),
        (format!("{base}/{component}"), &component_form),
        (format!("{base}/{component}/delete"), &[]),
        (format!("{base}/{component}/move"), &movement),
        (format!("{base}/override"), &override_form),
    ];
    let before = f.digest().await;
    let proper = csrf_token(&session(1));
    let crossed = csrf_token(&session(2));
    for (route, fields) in &routes {
        assert_eq!(
            f.post(4, route, fields).await.status(),
            StatusCode::FORBIDDEN,
            "{route}"
        );
        for (origin, proof) in [
            (ORIGIN, None),
            (ORIGIN, Some("invalid")),
            (ORIGIN, Some(crossed.expose())),
            (STATUS_ORIGIN, Some(proper.expose())),
        ] {
            assert_eq!(
                f.form(1, route, fields, origin, proof).await.status(),
                StatusCode::FORBIDDEN,
                "{route}"
            );
        }
    }
    let missing = f.get(4, &format!("{base}?panel=edit_component&item=99999")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let common = body(missing).await;
    for account in [1, 4] {
        let mut cases = Vec::new();
        for page in [foreign, 99999] {
            cases.push(f.get(account, &paths::page_components("default", page)).await);
            cases.push(
                f.post(account, &paths::page_components("default", page), &component_form)
                    .await,
            );
        }
        for group in [wrong_group, foreign_group, 99999] {
            cases.push(f.post(account, &format!("{base}/groups/{group}"), &group_form).await);
            cases.push(f.post(account, &format!("{base}/groups/{group}/delete"), &[]).await);
            cases.push(f.post(account, &format!("{base}/groups/{group}/move"), &movement).await);
            cases.push(
                f.post(account, &base, &label_fields(&monitor, &group.to_string(), "0"))
                    .await,
            );
        }
        for component in [wrong_component, foreign_component, 99999] {
            cases.push(
                f.get(account, &format!("{base}?panel=edit_component&item={component}"))
                    .await,
            );
            cases.push(f.post(account, &format!("{base}/{component}"), &component_form).await);
            cases.push(f.post(account, &format!("{base}/{component}/delete"), &[]).await);
            cases.push(f.post(account, &format!("{base}/{component}/move"), &movement).await);
            cases.push(
                f.post(
                    account,
                    &format!("{base}/override"),
                    &[("component_id", &component.to_string()), ("status", "")],
                )
                .await,
            );
        }
        for monitor in [f.foreign_monitor, 99999] {
            cases.push(
                f.post(account, &base, &label_fields(&monitor.to_string(), "", "0"))
                    .await,
            );
        }
        for response in cases {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, common);
        }
    }
    assert_eq!(f.digest().await, before);

    for account in [1, 2, 3] {
        let owned_group = f.group("default", f.page, "Owned", 99).await;
        let owned_component = f
            .component("default", f.page, json!({"monitor_id":f.monitor,"position":99}))
            .await;
        for (route, fields) in [
            (format!("{base}/groups"), group_form.as_slice()),
            (format!("{base}/groups/{owned_group}"), group_form.as_slice()),
            (base.clone(), component_form.as_slice()),
            (format!("{base}/{owned_component}"), component_form.as_slice()),
            (format!("{base}/override"), override_form.as_slice()),
        ] {
            assert_eq!(
                f.post(account, &route, fields).await.status(),
                StatusCode::SEE_OTHER,
                "{route}"
            );
        }
        for route in [
            format!("{base}/groups/{owned_group}/move"),
            format!("{base}/{owned_component}/move"),
        ] {
            let revision = f.layout().await.page.revision.to_string();
            assert_eq!(
                f.post(account, &route, &[("revision", &revision), ("direction", "up")])
                    .await
                    .status(),
                StatusCode::SEE_OTHER
            );
        }
        for route in [
            format!("{base}/groups/{owned_group}/delete"),
            format!("{base}/{owned_component}/delete"),
        ] {
            assert_eq!(f.post(account, &route, &[]).await.status(), StatusCode::SEE_OTHER);
        }
    }
}

#[tokio::test]
async fn complete_permutation_keeps_hidden_and_other_group_positions() {
    let f = Fixture::new().await;
    let base = f.base();
    let first = f.group("default", f.page, "Web", 0).await;
    let second = f.group("default", f.page, "Mail", 1).await;
    let mut ids = Vec::new();
    for (position, name, group, published) in [
        (0, "One", first, true),
        (1, "Other one", second, true),
        (2, "Hidden", first, false),
        (3, "Other two", second, true),
        (4, "Two", first, true),
    ] {
        ids.push(
            f.component(
                "default",
                f.page,
                json!({
                    "monitor_id":f.monitor,"group_id":group,"name":name,"published":published,"position":position,
                }),
            )
            .await,
        );
    }
    let [one, other_one, hidden, other_two, two]: [i64; 5] = ids.try_into().unwrap();
    let route = format!("{base}/{two}/move");
    let current = f.layout().await.page.revision.to_string();
    let response = f.post(1, &route, &[("revision", &current), ("direction", "up")]).await;
    let target = location(&response);
    assert!(target.ends_with(&format!("#component-{two}")));
    let html = body(f.get(1, target.split('#').next().unwrap()).await).await;
    assert!(html.contains("Two · position 2 of 3."));
    assert!(html.contains(&format!("id=\"component-{two}\" tabindex=\"-1\"")));
    assert!(html.contains("autofocus aria-describedby=\"layout-feedback\""));
    assert_eq!(f.digest().await.3, vec![one, other_one, two, other_two, hidden]);
    let before = f.digest().await;
    assert_eq!(
        f.post(1, &route, &[("revision", &current), ("direction", "up")])
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let api = format!("/api/v1/pages/{}/components/reorder", f.page);
    assert_eq!(
        f.api(Method::PUT, "default", &api, json!({"ids":[two, one]}))
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(f.digest().await, before);
    let revision = f.layout().await.page.revision.to_string();
    assert_eq!(
        f.post(1, &route, &[("revision", &revision), ("direction", "up")])
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(f.digest().await.3, vec![two, other_one, one, other_two, hidden]);
    let revision = f.layout().await.page.revision.to_string();
    let group = f
        .post(
            1,
            &format!("{base}/groups/{second}/move"),
            &[("revision", &revision), ("direction", "up")],
        )
        .await;
    assert!(location(&group).ends_with(&format!("#group-{second}")));
    assert_eq!(f.digest().await.2, vec![second, first]);
    let public = f.public().await;
    assert_eq!(public.status(), StatusCode::OK);
    let public = json_body(public).await;
    let names = public["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Mail", "Other one", "Other two", "Web", "Two", "One"]);
    let before = f.digest().await;
    f.store
        .write(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_reorder BEFORE INSERT ON audit_event
            WHEN NEW.action = 'page.component.reorder' BEGIN SELECT RAISE(ABORT, 'fixture rejection'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let revision = f.layout().await.page.revision.to_string();
    assert_eq!(
        f.post(1, &route, &[("revision", &revision), ("direction", "down")])
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(f.digest().await, before);
}

#[tokio::test]
async fn upgrade_from_0009_keeps_existing_override_without_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open_phase_three_fixture(&data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let monitor = source(&store, &key, LOCAL, "Legacy monitor", Kind::Push).await;
    store
        .write(move |tx| {
            for migration in [
                include_str!("../src/store/migrations/0007_collectors.sql"),
                include_str!("../src/store/migrations/0008_collector_results.sql"),
                include_str!("../src/store/migrations/0009_collector_administration.sql"),
            ] {
                tx.execute_batch(migration)?;
            }
            tx.pragma_update(None, "user_version", 9)?;
            tx.execute(
            "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
             VALUES (1, 1, 'legacy', 'published', 'public', 'Legacy page', '', 'en', '[]')", [],
        )?;
            tx.execute(
                "INSERT INTO page_component (id, org_id, page_id, monitor_id, name, published, operator_override)
             VALUES (1, 1, 1, ?1, 'Legacy component', 1, 'major_outage')",
                [monitor],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let backup = Connection::open(data.join("before-0010.sqlite3")).unwrap();
    assert_eq!(
        backup
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        9
    );
    assert!(!backup
        .prepare("SELECT 1 FROM sqlite_schema WHERE name = 'page_component_override_reason'")
        .unwrap()
        .exists([])
        .unwrap());
    store
        .read(|conn| {
            assert_eq!(
                conn.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
                Store::SCHEMA_VERSION
            );
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
    let phase = Phase3::new(
        store.clone(),
        &key,
        STATUS_ORIGIN.parse().unwrap(),
        vec![],
        None,
        Arc::new(clock::now),
    )
    .unwrap();
    let state = AdminState::new(store).with_status_admin(&phase);
    let layout = state
        .status_admin()
        .unwrap()
        .pages
        .admin_layout(&LOCAL, 1)
        .await
        .unwrap();
    assert_eq!(
        layout.components[0].operator_override,
        Some(ComponentStatus::MajorOutage)
    );
    assert!(layout.override_reasons.is_empty());
}

#[tokio::test]
async fn override_reason_is_atomic_and_excluded_from_all_serialized_payloads() {
    let f = Fixture::new().await;
    let base = f.base();
    let id = f
        .component(
            "default",
            f.page,
            json!({"monitor_id":f.monitor,"name":"Public probe","published":true}),
        )
        .await;
    let id_text = id.to_string();
    let route = format!("{base}/override");
    let submit = |status, reason| {
        [
            ("component_id", id_text.as_str()),
            ("status", status),
            ("reason", reason),
        ]
    };
    let incident = f
        .api(
            Method::POST,
            "default",
            "/api/v1/incidents",
            json!({
                "page_id": f.page, "name": "Fixture incident", "impact": "minor", "body_markdown": "Public update",
                "components": [{ "id": id, "override_state": "major_outage" }],
            }),
        )
        .await;
    assert_eq!(incident.status(), StatusCode::CREATED);
    let incident_id = json_body(incident).await["id"].as_i64().unwrap();
    assert!(f
        .api(
            Method::POST,
            "default",
            &format!("/api/v1/incidents/{incident_id}/publish"),
            Value::Null
        )
        .await
        .status()
        .is_success());
    let public = || async { json_body(f.public().await).await["components"][0]["status"].clone() };
    assert_eq!(public().await, "major_outage");
    let empty = f.digest().await;
    let invalid = "a".repeat(241);
    assert_eq!(
        f.post(3, &route, &submit("operational", &invalid)).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(f.digest().await, empty);
    assert_eq!(
        f.post(3, &route, &submit("operational", PRIVATE_REASON)).await.status(),
        StatusCode::SEE_OTHER
    );
    let layout = f.layout().await;
    assert_eq!(layout.override_reasons[&id], PRIVATE_REASON);
    assert_eq!(
        layout.components[0].operator_override,
        Some(ComponentStatus::Operational)
    );
    assert_eq!(f.digest().await.1, empty.1 + 1);
    let browser = body(f.get(3, &format!("{base}?panel=force&item={id}")).await).await;
    assert!(
        browser.contains("Forcé par un opérateur")
            && browser.contains("Private review: reduce the request rate &#60;temporarily&#62;")
    );
    assert_eq!(public().await, "operational");
    let manage = f
        .api(
            Method::GET,
            "default",
            &format!("/api/v1/pages/{}/components/{id}", f.page),
            Value::Null,
        )
        .await;
    assert_eq!(manage.status(), StatusCode::OK);
    let manage = body(manage).await;
    let public_json = body(f.public().await).await;
    for response in [&manage, &public_json] {
        assert!(!response.contains("reason") && !response.contains(PRIVATE_REASON));
    }
    assert!(public_json.contains("Public probe") && !public_json.contains("monitor_id"));
    f.phase.publish_snapshots_once().await.unwrap();
    {
        let captured = f.snapshots.0.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert!(captured
            .iter()
            .any(|object| String::from_utf8_lossy(object).contains("Public probe")));
        assert!(captured
            .iter()
            .all(|object| !String::from_utf8_lossy(object).contains(PRIVATE_REASON)));
    }

    f.store
        .write(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_override BEFORE INSERT ON audit_event
            WHEN NEW.action = 'page.component.override' BEGIN SELECT RAISE(ABORT, 'fixture rejection'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = f.digest().await;
    for (status, reason) in [("under_maintenance", REPLACEMENT_REASON), ("", "")] {
        assert_eq!(
            f.post(3, &route, &submit(status, reason)).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let layout = f.layout().await;
        assert_eq!(
            layout.components[0].operator_override,
            Some(ComponentStatus::Operational)
        );
        assert_eq!(layout.override_reasons[&id], PRIVATE_REASON);
        assert_eq!(f.digest().await, before);
    }
    f.store
        .write(|tx| {
            tx.execute_batch("DROP TRIGGER reject_override")?;
            Ok(())
        })
        .await
        .unwrap();

    let api = format!("/api/v1/pages/{}/components/overrides", f.page);
    assert_eq!(
        f.api(
            Method::PUT,
            "default",
            &api,
            json!({
                "overrides": [{"component_id":id,"status":"operational"}],
            })
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let same_state = f.layout().await;
    assert_eq!(
        same_state.components[0].operator_override,
        Some(ComponentStatus::Operational)
    );
    assert!(same_state.override_reasons.is_empty());
    assert_eq!(
        f.post(3, &route, &submit("partial_outage", REPLACEMENT_REASON))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(f.layout().await.override_reasons[&id], REPLACEMENT_REASON);
    assert_eq!(public().await, "partial_outage");
    assert_eq!(
        f.post(3, &route, &submit("partial_outage", "")).await.status(),
        StatusCode::SEE_OTHER
    );
    assert!(f.layout().await.override_reasons.is_empty());
    assert_eq!(
        f.post(3, &route, &submit("degraded_performance", PRIVATE_REASON))
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        f.post(3, &route, &submit("", PRIVATE_REASON)).await.status(),
        StatusCode::SEE_OTHER
    );
    let cleared = f.layout().await;
    assert!(cleared.override_reasons.is_empty());
    assert_eq!(cleared.components[0].operator_override, None);
    assert_eq!(public().await, "major_outage");

    assert_eq!(
        f.post(3, &route, &submit("operational", PRIVATE_REASON)).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        f.post(3, &format!("{base}/{id}/delete"), &[]).await.status(),
        StatusCode::SEE_OTHER
    );
    let reasons = f
        .store
        .read(|conn| {
            Ok(
                conn.query_row("SELECT count(*) FROM page_component_override_reason", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(reasons, 0);
}

#[allow(dead_code)]
#[path = "phase3_skeleton/browser.rs"]
mod webdriver;

struct BrowserServer(tokio::task::JoinHandle<()>);

impl Drop for BrowserServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn activate_with_enter(browser: &webdriver::Browser) {
    // Include the character event that activates a focused native button.
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyDown", "key": "Enter", "code": "Enter",
                "windowsVirtualKeyCode": 13, "text": "\r", "unmodifiedText": "\r",
            }),
        )
        .await;
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13}),
        )
        .await;
}

async fn expect_move_redirect(submissions: &mut tokio::sync::mpsc::UnboundedReceiver<StatusCode>) {
    let response = tokio::time::timeout(std::time::Duration::from_secs(8), submissions.recv())
        .await
        .expect("Enter should submit the focused move button");
    assert_eq!(
        response,
        Some(StatusCode::SEE_OTHER),
        "the browser POST should reorder and redirect"
    );
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn browser_keyboard_move_restores_item_focus_with_and_without_scripts() {
    let _slot = webdriver::BROWSER_SLOT.lock().await;
    let Some(browser) = webdriver::Browser::start().await else {
        return;
    };
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let f = Fixture::at_origin(&origin).await;
    let group = f.group("default", f.page, "Services web", 0).await;
    f.group("default", f.page, "Messagerie", 1).await;
    let first = f
        .component(
            "default",
            f.page,
            json!({
                "monitor_id":f.monitor, "group_id":group, "name":"Site web", "published":true, "position":0,
            }),
        )
        .await;
    let second = f
        .component(
            "default",
            f.page,
            json!({
                "monitor_id":f.monitor_group, "group_id":group, "name":"Recherche", "published":false, "position":1,
            }),
        )
        .await;
    let base = f.base();
    let destination = base.clone();
    let (observed, mut submissions) = tokio::sync::mpsc::unbounded_channel();
    let app = f
        .app
        .clone()
        .route(
            "/fixture/sign-in",
            axum::routing::get(move || async move {
                (
                    [(
                        header::SET_COOKIE,
                        format!(
                            "{SESSION_COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Lax",
                            session(3)
                        ),
                    )],
                    axum::response::Redirect::to(&destination),
                )
            }),
        )
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: axum::middleware::Next| {
                let observed = observed.clone();
                async move {
                    let movement = request.method() == Method::POST && request.uri().path().ends_with("/move");
                    let response = next.run(request).await;
                    if movement {
                        let _ = observed.send(response.status());
                    }
                    response
                }
            },
        ));
    let _server = BrowserServer(tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }));
    browser.cdp("Network.enable", json!({})).await;
    browser
        .cdp("Network.setBlockedURLs", json!({"urls": ["*assets/admin/*.js"]}))
        .await;
    browser.visit(&format!("{origin}/fixture/sign-in")).await;
    assert_eq!(browser.eval("return document.documentElement.lang;").await, "fr");
    browser
        .eval(&format!("document.querySelector('#component-{second}').focus();"))
        .await;
    browser.key("Tab", 9).await;
    assert_eq!(browser.eval("return document.activeElement.value;").await, "up");
    activate_with_enter(&browser).await;
    expect_move_redirect(&mut submissions).await;
    browser.until(&format!("location.hash === '#component-{second}'")).await;
    browser
        .until(&format!("document.activeElement.id === 'component-{second}'"))
        .await;
    assert_eq!(
        browser
            .eval("return document.querySelector('#layout-feedback').textContent.trim();")
            .await,
        "Recherche · position 1 sur 2."
    );
    assert_eq!(f.digest().await.3, vec![second, first]);

    browser.cdp("Network.setBlockedURLs", json!({"urls": []})).await;
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": 390, "height": 844, "deviceScaleFactor": 1, "mobile": false,
            }),
        )
        .await;
    browser.visit(&format!("{origin}{base}")).await;
    assert_eq!(
        browser
            .eval("return document.documentElement.scrollWidth <= innerWidth;")
            .await,
        true
    );
    browser
        .eval(&format!("document.querySelector('#group-{group}').focus();"))
        .await;
    browser.key("Tab", 9).await;
    assert_eq!(browser.eval("return document.activeElement.value;").await, "down");
    activate_with_enter(&browser).await;
    expect_move_redirect(&mut submissions).await;
    browser.until(&format!("location.hash === '#group-{group}'")).await;
    browser
        .until(&format!("document.activeElement.id === 'group-{group}'"))
        .await;
    assert_eq!(
        browser
            .eval("return document.querySelector('#layout-feedback').textContent.trim();")
            .await,
        "Services web · position 2 sur 2."
    );
    browser.close().await;
}
