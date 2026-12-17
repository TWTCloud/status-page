use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::clock;
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::monitor::{repo as monitors, Kind, Monitor, Timing};
use status_page::phase3::Phase3;
use status_page::store::incidents::{BeatStatus, DraftObserver, ImportantBeat, ImportantBeatSource, IncidentRepo};
use status_page::store::{OrgScope, Store};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.org";
const LIST: &str = "/app/o/default/incidents";
const NEW: &str = "/app/o/default/incidents/new";
const PREVIEW: &str = "/app/o/default/incidents/new/preview";
const TEMPLATES: &str = "/app/o/default/incident-templates";
const TEMPLATE_PREVIEW: &str = "/app/o/default/incident-templates/preview";
const ROLES: [(i64, &str); 4] = [(1, "owner"), (2, "admin"), (3, "editor"), (4, "viewer")];
const LOCAL: OrgScope = OrgScope { org_id: 1 };
const MARKDOWN: &str = "**Fixture** `<mark>` [guide](https://example.net/guide)\n\n<script>hidden</script>";

fn session(account: i64) -> String {
    format!("incident-fixture-session-{account}")
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    incidents: IncidentRepo,
    app: Router,
    origin: String,
    page: i64,
    second: i64,
    draft_page: i64,
    foreign_page: i64,
    monitor: i64,
    component: i64,
    hidden_component: i64,
    wrong_parent: i64,
    foreign_component: i64,
}

impl Fixture {
    async fn new() -> Self {
        Self::at(ORIGIN).await
    }

    async fn at(origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store.write(|tx| {
            tx.execute("INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)", [])?;
            for (account, role) in ROLES {
                tx.execute("INSERT INTO account (id, email, password_hash, created_at) VALUES (?1, ?2, '', 1)",
                    params![account, format!("{role}@example.org")])?;
                tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![account, role])?;
                tx.execute("INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                    VALUES (?1, ?2, ?3, ?3, ?3)", params![account, credential_digest(&session(account)).as_slice(), NOW])?;
            }
            tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
            tx.execute("INSERT INTO organization_preference (org_id, time_zone) VALUES (1, 'Europe/Paris')", [])?;
            Ok(())
        }).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            "https://example.com".parse().unwrap(),
            vec![],
            None,
            Arc::new(|| NOW),
        )
        .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), origin.parse().unwrap())
            .with_status_admin(&phase3)
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key.clone(), vec![]));
        state.access = Arc::new(Access::new(store.clone()));
        let incidents = state.status_admin().unwrap().incidents.clone();
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        let mut fixture = Self {
            _dir: dir,
            store,
            incidents,
            app,
            origin: origin.to_owned(),
            page: 0,
            second: 0,
            draft_page: 0,
            foreign_page: 0,
            monitor: 0,
            component: 0,
            hidden_component: 0,
            wrong_parent: 0,
            foreign_component: 0,
        };
        let local = fixture.monitor(&key, LOCAL).await;
        let foreign = fixture.monitor(&key, OrgScope { org_id: 2 }).await;
        fixture.monitor = local;
        fixture.page = fixture.page("default", "services", "Services publics", true).await;
        fixture.second = fixture.page("default", "documentation", "Documentation", true).await;
        fixture.draft_page = fixture.page("default", "internal", "Services internes", false).await;
        fixture.foreign_page = fixture.page("other", "foreign", "Other services", true).await;
        fixture.component = fixture
            .component("default", fixture.page, local, "API publique", true)
            .await;
        fixture.hidden_component = fixture
            .component("default", fixture.page, local, "File interne", false)
            .await;
        fixture.wrong_parent = fixture
            .component("default", fixture.second, local, "Documentation web", true)
            .await;
        fixture.foreign_component = fixture
            .component("other", fixture.foreign_page, foreign, "Other component", true)
            .await;
        fixture
    }

    async fn monitor(&self, key: &Key, scope: OrgScope) -> i64 {
        monitors::create(
            &scope,
            &self.store,
            key,
            Monitor {
                id: 0,
                org_id: scope.org_id,
                name: "Fixture monitor".into(),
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
        .id
    }

    async fn api(&self, method: Method, org: &str, path: &str, payload: Value) -> Value {
        let credential = session(1);
        let response = self
            .send(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={credential}"))
                    .header(header::ORIGIN, &self.origin)
                    .header(CSRF_HEADER, csrf_token(&credential).expose())
                    .header(ORGANISATION_HEADER, org)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        let text = body(response).await;
        assert!(status.is_success(), "{path}: {status}, {text}");
        serde_json::from_str(&text).unwrap()
    }

    async fn page(&self, org: &str, slug: &str, title: &str, publish: bool) -> i64 {
        let page = id(&self
            .api(
                Method::POST,
                org,
                "/api/v1/pages",
                json!({"slug":slug,"title":title,"visibility":"unlisted"}),
            )
            .await);
        if publish {
            self.api(Method::POST, org, &format!("/api/v1/pages/{page}/publish"), Value::Null)
                .await;
        }
        page
    }

    async fn component(&self, org: &str, page: i64, monitor: i64, name: &str, published: bool) -> i64 {
        id(&self
            .api(
                Method::POST,
                org,
                &format!("/api/v1/pages/{page}/components"),
                json!({"monitor_id":monitor,"name":name,"published":published}),
            )
            .await)
    }

    async fn incident(&self, org: &str, page: i64, title: &str, published: bool) -> i64 {
        let incident = id(&self
            .api(
                Method::POST,
                org,
                "/api/v1/incidents",
                json!({
                    "page_id":page,"name":title,"impact":"minor","body_markdown":"Fixture **incident**."
                }),
            )
            .await);
        if published {
            self.api(
                Method::POST,
                org,
                &format!("/api/v1/incidents/{incident}/publish"),
                Value::Null,
            )
            .await;
        }
        incident
    }

    async fn template(&self, org: &str, name: &str) -> i64 {
        id(&self.api(Method::POST, org, "/api/v1/incident-templates", json!({
            "name":name,"title":"API latency","impact":"critical","body_markdown":"Follow **the investigation**."
        })).await)
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn get(&self, account: i64, path: &str) -> Response {
        self.send(
            Request::builder()
                .uri(path)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn public(&self, path: &str) -> String {
        let response = self
            .send(
                Request::builder()
                    .uri(path)
                    .header(header::HOST, "example.com")
                    .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 12345))))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        body(response).await
    }

    async fn post(&self, account: i64, path: &str, fields: &[(&str, String)]) -> Response {
        self.post_with(account, path, fields, Some(account), &self.origin).await
    }

    async fn post_with(
        &self,
        account: i64,
        path: &str,
        fields: &[(&str, String)],
        proof: Option<i64>,
        origin: &str,
    ) -> Response {
        let mut fields = fields.to_vec();
        if let Some(proof) = proof {
            let token = if proof == 0 {
                "invalid".to_owned()
            } else {
                csrf_token(&session(proof)).expose().to_owned()
            };
            fields.push(("csrf_token", token));
        }
        self.send(
            Request::builder()
                .method(Method::POST)
                .uri(path)
                .header(header::ORIGIN, origin)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn changes(&self) -> [i64; 7] {
        self.store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT
            (SELECT count(*) FROM incident), (SELECT count(*) FROM incident_update),
            (SELECT count(*) FROM incident_component), (SELECT count(*) FROM incident_template),
            (SELECT count(*) FROM incident_request), (SELECT count(*) FROM audit_event),
            (SELECT sum(revision) FROM status_page)",
                    [],
                    |row| {
                        Ok([
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ])
                    },
                )?)
            })
            .await
            .unwrap()
    }
}

fn id(value: &Value) -> i64 {
    value["id"].as_i64().unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 262_144).await.unwrap().to_vec()).unwrap()
}

async fn html(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    body(response).await
}

fn form_key(key: &str) -> Vec<(&str, String)> {
    vec![("key", key.to_owned())]
}

fn draft(page: i64, key: &str, markdown: &str) -> Vec<(&'static str, String)> {
    vec![
        ("page", page.to_string()),
        ("template", String::new()),
        ("key", key.to_owned()),
        ("title", "Responses are delayed".into()),
        ("impact", "major".into()),
        ("body_markdown", markdown.to_owned()),
    ]
}

fn template_form(id: Option<i64>, key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("template", id.map(|id| id.to_string()).unwrap_or_default()),
        ("key", key.to_owned()),
        ("name", "Incident pattern".into()),
        ("title", "Public title from pattern".into()),
        ("impact", "minor".into()),
        ("body_markdown", MARKDOWN.into()),
    ]
}

fn update(key: &str, state: &str) -> Vec<(&'static str, String)> {
    vec![
        ("key", key.to_owned()),
        ("status", state.to_owned()),
        ("body_markdown", MARKDOWN.into()),
    ]
}

fn edit(key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("key", key.to_owned()),
        ("title", "Corrected incident".into()),
        ("impact", "critical".into()),
    ]
}

fn location(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()[header::LOCATION].to_str().unwrap().to_owned()
}

fn older_link(html: &str) -> String {
    let (before, _) = html.split_once("\" rel=\"next\"").expect("next link");
    before
        .rsplit_once("href=\"")
        .unwrap()
        .1
        .replace("&amp;", "&")
        .replace("&#38;", "&")
}

struct DownBeat;
impl ImportantBeatSource for DownBeat {
    fn read_after(
        &self,
        _: &OrgScope,
        _: &rusqlite::Connection,
        _: i64,
        after: i64,
        _: u16,
    ) -> status_page::error::Result<Vec<ImportantBeat>> {
        Ok(if after == 0 {
            vec![ImportantBeat {
                position: 1,
                identity: "fixture-down".into(),
                time: NOW,
                status: BeatStatus::Down,
            }]
        } else {
            Vec::new()
        })
    }
}

#[tokio::test]
async fn filters_and_cursors_preserve_draft_active_and_resolved_views() {
    let f = Fixture::new().await;
    for (view, empty) in [
        ("active", "No active incidents"),
        ("drafts", "No drafts"),
        ("resolved", "No resolved incidents"),
        ("scheduled", "No upcoming maintenance"),
    ] {
        let text = html(f.get(4, &format!("{LIST}?view={view}")).await).await;
        assert!(text.contains(empty));
        assert!(!text.contains(&format!("href=\"{NEW}")));
    }
    let manual = f.incident("default", f.page, "First manual draft", false).await;
    assert_eq!(
        DraftObserver::new(f.incidents.clone(), Arc::new(DownBeat))
            .reconcile(&LOCAL, f.page, f.component, 10)
            .await
            .unwrap(),
        1
    );
    f.incident("default", f.second, "Second page draft", false).await;
    f.incident("other", f.foreign_page, "Foreign draft", false).await;
    f.incident("default", f.page, "Active on primary", true).await;
    let resolved = f.incident("default", f.page, "Resolved on primary", true).await;
    f.api(
        Method::POST,
        "default",
        &format!("/api/v1/incidents/{resolved}/resolve"),
        json!({"body_markdown":"Service restored."}),
    )
    .await;
    let active = html(f.get(4, LIST).await).await;
    assert!(active.contains("Active on primary"));
    assert!(!active.contains("Resolved on primary"));
    assert!(!active.contains("First manual draft"));
    let history = html(f.get(4, &format!("{LIST}?view=resolved")).await).await;
    assert!(history.contains("Resolved on primary"));
    assert!(!history.contains("Active on primary"));
    let selection = format!("{LIST}?view=drafts&page={}", f.page);
    let both = html(f.get(4, &selection).await).await;
    assert!(both.contains("First manual draft"));
    assert!(both.contains("Automatic draft"));
    assert!(both.contains("Service disruption"));
    assert!(!both.contains("Second page draft"));
    assert!(!both.contains("Foreign draft"));
    assert!(both.contains(&format!("href=\"{LIST}/{manual}\"")));
    for number in 0..24 {
        f.incident("default", f.page, &format!("Additional draft {number}"), false)
            .await;
    }
    let first = html(f.get(4, &selection).await).await;
    assert!(!first.contains("First manual draft"));
    let next = older_link(&first);
    assert!(next.starts_with(&format!("{selection}&cursor=")));
    let last = html(f.get(4, &next).await).await;
    assert!(last.contains("First manual draft"));
    assert!(!last.contains("Additional draft"));
    assert!(!last.contains("rel=\"next\""));
    assert_eq!(
        f.get(4, &next.replace("view=drafts", "view=active")).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.get(
            4,
            &next.replace(&format!("page={}", f.page), &format!("page={}", f.second))
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.get(4, &format!("{LIST}?page={}", f.foreign_page)).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn templates_are_scoped_and_preview_is_escaped_in_both_languages() {
    let f = Fixture::new().await;
    let local = f.template("default", "Latency pattern").await;
    let foreign = f.template("other", "Private foreign pattern").await;
    let blank = html(f.get(1, NEW).await).await;
    assert!(!blank.contains("value=\"API latency\""));
    let entry = html(f.get(1, &format!("{NEW}?page={}&template={local}", f.second)).await).await;
    assert!(entry.contains("value=\"API latency\""));
    assert!(entry.contains("value=\"critical\" checked"));
    assert!(entry.contains("Follow **the investigation**."));
    assert!(entry.contains("Documentation web"));
    assert!(!entry.contains("API publique"));
    assert!(!entry.contains("Private foreign pattern"));
    let absent = f.get(4, &format!("{NEW}?template={}", i64::MAX)).await;
    let foreign_read = f.get(4, &format!("{NEW}?template={foreign}")).await;
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
    assert_eq!(foreign_read.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(absent).await, body(foreign_read).await);
    let viewer = html(f.get(4, &format!("{TEMPLATES}?template={local}")).await).await;
    assert!(viewer.contains("Latency pattern"));
    assert!(!viewer.contains("Save template"));
    assert!(!viewer.contains("Private foreign pattern"));
    let before = f.changes().await;
    for (lang, label) in [("en", "Public message preview"), ("fr", "Aperçu du message public")] {
        f.store
            .write(move |tx| {
                tx.execute("UPDATE account SET locale = ?1 WHERE id = 1", [lang])?;
                Ok(())
            })
            .await
            .unwrap();
        let response = html(f.post(1, PREVIEW, &draft(f.page, "preview-key", MARKDOWN)).await).await;
        assert!(response.contains(&format!("lang=\"{lang}\"")));
        assert!(response.contains(label));
        let text = response
            .split_once("id=\"public-text\"")
            .unwrap()
            .1
            .split_once("</div>")
            .unwrap()
            .0;
        assert!(text.contains("Fixture"));
        assert!(text.contains("guide (https://example.net/guide)"));
        assert!(
            text.contains("&lt;mark&gt;") || text.contains("&#60;mark&#62;"),
            "{text}"
        );
        for forbidden in ["<mark>", "<strong>", "hidden"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
    assert_eq!(f.changes().await, before);
}

#[tokio::test]
async fn actions_are_separate_forward_only_and_replay_once() {
    let f = Fixture::new().await;
    let component = format!("component_{}", f.component);
    let forced = format!("override_{}", f.component);
    let mut fields = draft(f.page, "draft-key", MARKDOWN);
    fields.extend([
        (component.as_str(), "on".into()),
        (forced.as_str(), "degraded_performance".into()),
    ]);
    let before = f.changes().await;
    let draft_path = location(f.post(3, NEW, &fields).await);
    assert_eq!(location(f.post(3, NEW, &fields).await), draft_path);
    let counts = f.changes().await;
    assert_eq!(
        counts,
        [
            before[0] + 1,
            before[1] + 1,
            before[2] + 1,
            before[3],
            before[4] + 1,
            before[5] + 1,
            before[6]
        ]
    );
    fields[3].1 = "Different request with the same key".into();
    assert_eq!(f.post(3, NEW, &fields).await.status(), StatusCode::CONFLICT);
    assert_eq!(f.changes().await, counts);
    let detail = draft_path.split_once('?').unwrap().0;
    let publish = format!("{detail}/publish");
    let resolve = format!("{detail}/resolve");
    let updates = format!("{detail}/updates");
    let status_path = "/p/services/summary.json";
    assert!(!f.public(status_path).await.contains("Responses are delayed"));
    let draft_html = html(f.get(3, &draft_path).await).await;
    assert!(draft_html.contains("Incident draft created."));
    assert!(draft_html.contains("Confirm publication"));
    assert!(draft_html.contains("API publique"));
    assert!(draft_html.contains("Investigating"));
    assert!(!draft_html.contains("Publish resolution"));
    let resolution = update("resolve-key", "resolved");
    assert_eq!(
        f.post(3, &resolve, &resolution).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(f.changes().await, counts);
    let publish_key = form_key("publish-key");
    let published = location(f.post(3, &publish, &publish_key).await);
    let after_publish = f.changes().await;
    assert_eq!(location(f.post(3, &publish, &publish_key).await), published);
    assert_eq!(f.changes().await, after_publish);
    assert!(after_publish[6] > counts[6]);
    let active = html(f.get(3, &published).await).await;
    assert!(active.contains("Publish resolution"));
    assert!(active.contains(r#"datetime="2027-01-15T08:00:00+00:00""#));
    assert!(!active.contains("Confirm publication"));
    assert!(f.public(status_path).await.contains("Responses are delayed"));
    assert!(f
        .public(status_path)
        .await
        .contains("guide (https://example.net/guide)"));
    let summary = "/p/services/summary.json";
    assert!(f.public(summary).await.contains("degraded_performance"));
    let identified = update("identify-key", "identified");
    assert!(location(f.post(3, &updates, &identified).await).ends_with("notice=updated"));
    let monitoring = update("monitoring-key", "monitoring");
    let followed = location(f.post(3, &updates, &monitoring).await);
    let monitored = f.changes().await;
    assert_eq!(location(f.post(3, &updates, &monitoring).await), followed);
    for invalid in ["investigating", "identified", "resolved"] {
        let response = f.post(3, &updates, &update("bad-transition", invalid)).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body(response).await.contains("form-errors"));
        assert_eq!(f.changes().await, monitored);
    }
    let resolved = location(f.post(3, &resolve, &resolution).await);
    let closed = f.changes().await;
    assert_eq!(location(f.post(3, &resolve, &resolution).await), resolved);
    assert_eq!(f.changes().await, closed);
    assert_eq!(closed[1], monitored[1] + 1);
    assert!(!f.public(summary).await.contains("degraded_performance"));
    assert!(f
        .public("/p/services/incidents.json")
        .await
        .contains("Responses are delayed"));
    let resolved_html = html(f.get(3, &resolved).await).await;
    assert!(
        resolved_html.contains("This incident’s forced statuses were cleared.")
            || resolved_html.contains("forced statuses were cleared.")
    );
    for control in [
        "Publish resolution",
        "Publish update",
        "Edit incident details",
        "Confirm publication",
    ] {
        assert!(!resolved_html.contains(control));
    }
    for (path, fields) in [
        (resolve.as_str(), update("again", "resolved")),
        (updates.as_str(), update("too-late", "monitoring")),
        (detail, edit("no-edit")),
    ] {
        assert_eq!(
            f.post(3, path, &fields).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(f.changes().await, closed);
    }
}

#[tokio::test]
async fn incidents_without_a_status_page_point_to_the_first_one() {
    let f = Fixture::new().await;
    let create = "href=\"/app/o/default/pages/new\">Create the first page";
    let before = html(f.get(1, LIST).await).await;
    assert!(before.contains("Create an incident") && !before.contains(create));

    f.store
        .write(|tx| {
            tx.execute("DELETE FROM status_page WHERE org_id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let editor = html(f.get(3, LIST).await).await;
    assert!(editor.contains("Create a page first.") && editor.contains(create));
    let viewer = html(f.get(4, LIST).await).await;
    assert!(viewer.contains("this organisation has none yet") && !viewer.contains(create));
}

#[tokio::test]
async fn each_role_uses_the_same_session_routes_and_viewers_cannot_submit() {
    let f = Fixture::new().await;
    for (account, _) in ROLES {
        let db_draft = f.incident("default", f.page, "Role test draft", false).await;
        let db_active = f.incident("default", f.page, "Role test active", true).await;
        let db_template = f.template("default", "Role test template").await;
        let detail = format!("{LIST}/{db_draft}");
        let active = format!("{LIST}/{db_active}");
        let writable = account != 4;
        let displayed = html(f.get(account, &detail).await).await;
        assert_eq!(displayed.contains("Confirm publication"), writable);
        assert_eq!(displayed.contains("Edit incident details"), writable);
        let displayed = html(f.get(account, &active).await).await;
        assert_eq!(displayed.contains("Publish resolution"), writable);
        assert_eq!(displayed.contains("Publish update"), writable);
        let displayed = html(f.get(account, TEMPLATES).await).await;
        assert_eq!(displayed.contains("Save template"), writable);
        assert_eq!(
            f.get(account, NEW).await.status(),
            if writable {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        let requests = [
            (
                PREVIEW.to_owned(),
                draft(f.page, "role-preview", MARKDOWN),
                StatusCode::OK,
            ),
            (
                NEW.to_owned(),
                draft(f.page, "role-create", MARKDOWN),
                StatusCode::SEE_OTHER,
            ),
            (detail.clone(), edit("role-edit"), StatusCode::SEE_OTHER),
            (
                format!("{detail}/publish"),
                form_key("role-publish"),
                StatusCode::SEE_OTHER,
            ),
            (
                format!("{active}/updates/preview"),
                update("role-preview", "identified"),
                StatusCode::OK,
            ),
            (
                format!("{active}/updates"),
                update("role-update", "identified"),
                StatusCode::SEE_OTHER,
            ),
            (
                format!("{active}/resolve"),
                update("role-resolve", "resolved"),
                StatusCode::SEE_OTHER,
            ),
            (
                TEMPLATE_PREVIEW.to_owned(),
                template_form(Some(db_template), "role-preview"),
                StatusCode::OK,
            ),
            (
                TEMPLATES.to_owned(),
                template_form(None, "role-template"),
                StatusCode::SEE_OTHER,
            ),
            (
                TEMPLATES.to_owned(),
                template_form(Some(db_template), "role-replace"),
                StatusCode::SEE_OTHER,
            ),
        ];
        for (path, fields, expected) in requests {
            let before = f.changes().await;
            let response = f.post(account, &path, &fields).await;
            assert_eq!(
                response.status(),
                if writable { expected } else { StatusCode::FORBIDDEN },
                "{path}, account {account}"
            );
            if !writable || expected == StatusCode::OK {
                assert_eq!(f.changes().await, before);
            }
        }
        if writable {
            let detail = html(f.get(account, &detail).await).await;
            assert!(detail.contains("Corrected incident"));
            let replaced = html(f.get(account, &format!("{TEMPLATES}?template={db_template}")).await).await;
            assert!(replaced.contains("Public title from pattern"));
        }
    }
}

#[tokio::test]
async fn csrf_origin_and_scoped_resources_precede_every_mutation() {
    let f = Fixture::new().await;
    let local = f.incident("default", f.page, "Local draft", false).await;
    let foreign = f.incident("other", f.foreign_page, "Foreign draft", false).await;
    let foreign_template = f.template("other", "Foreign template").await;
    let detail = format!("{LIST}/{local}");
    let requests = [
        (NEW.to_owned(), draft(f.page, "security-test", MARKDOWN)),
        (PREVIEW.to_owned(), draft(f.page, "security-test", MARKDOWN)),
        (detail.clone(), edit("security-test")),
        (format!("{detail}/publish"), form_key("security-test")),
        (format!("{detail}/updates"), update("security-test", "identified")),
        (
            format!("{detail}/updates/preview"),
            update("security-test", "identified"),
        ),
        (format!("{detail}/resolve"), update("security-test", "resolved")),
        (TEMPLATES.to_owned(), template_form(None, "security-test")),
        (TEMPLATE_PREVIEW.to_owned(), template_form(None, "security-test")),
    ];
    let before = f.changes().await;
    for (path, fields) in &requests {
        for (proof, origin) in [
            (None, ORIGIN),
            (Some(0), ORIGIN),
            (Some(2), ORIGIN),
            (Some(1), "https://example.net"),
        ] {
            let response = f.post_with(1, path, fields, proof, origin).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
            assert!(body(response).await.contains("invalid_csrf"));
        }
    }
    let missing = i64::MAX;
    let not_found = f.get(4, &format!("{LIST}/{missing}")).await;
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    let problem = body(not_found).await;
    let targets = [
        ("", edit("foreign")),
        ("/publish", form_key("foreign")),
        ("/resolve", update("foreign", "resolved")),
        ("/updates", update("foreign", "monitoring")),
        ("/updates/preview", update("foreign", "monitoring")),
    ];
    for (suffix, fields) in targets {
        for id in [foreign, missing] {
            let response = f.post(4, &format!("{LIST}/{id}{suffix}"), &fields).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, problem);
        }
    }
    for id in [foreign_template, missing] {
        for path in [TEMPLATES, TEMPLATE_PREVIEW] {
            let response = f.post(4, path, &template_form(Some(id), "foreign")).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, problem);
        }
        for path in [NEW, PREVIEW] {
            let mut fields = draft(f.page, "foreign", MARKDOWN);
            fields[1].1 = id.to_string();
            let response = f.post(4, path, &fields).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, problem);
        }
    }
    for page in [f.foreign_page, missing] {
        for path in [NEW, PREVIEW] {
            let response = f.post(4, path, &draft(page, "foreign", MARKDOWN)).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, problem);
        }
    }
    for id in [f.foreign_component, f.wrong_parent, missing] {
        // Even an override for an unchecked component references its page.
        let field = format!("override_{id}");
        let mut create = draft(f.page, "foreign", MARKDOWN);
        create.push((&field, "unknown".into()));
        let mut edit = edit("foreign");
        edit.push((&field, "unknown".into()));
        for (path, fields) in [(NEW, &create), (PREVIEW, &create), (detail.as_str(), &edit)] {
            let response = f.post(4, path, fields).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(body(response).await, problem);
        }
    }
    assert_eq!(f.changes().await, before);
}

#[tokio::test]
async fn publication_rechecks_the_page_and_selected_components() {
    let f = Fixture::new().await;
    let field = format!("component_{}", f.hidden_component);
    let mut fields = draft(f.page, "hidden-draft", MARKDOWN);
    fields.push((&field, "on".into()));
    let unpublished_component = location(f.post(1, NEW, &fields).await);
    let unpublished_page = location(f.post(1, NEW, &draft(f.draft_page, "unpublished-page", MARKDOWN)).await);
    let counts = f.changes().await;
    for target in [unpublished_component, unpublished_page] {
        let detail = target.split_once('?').unwrap().0;
        let view = html(f.get(1, detail).await).await;
        assert!(view.contains("Publish the status page and the selected components first."));
        assert!(!view.contains("Confirm publication"));
        let response = f.post(1, &format!("{detail}/publish"), &form_key("blocked")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(body(response).await.contains("not_found"));
        assert_eq!(f.changes().await, counts);
    }
}

#[tokio::test]
async fn scheduled_view_uses_announcement_occurrences_and_filters_by_page() {
    let f = Fixture::new().await;
    let start = (clock::now().max(NOW) + clock::DAY).div_euclid(60) * 60;
    let zone = jiff::tz::TimeZoneDatabase::bundled().get("Europe/Paris").unwrap();
    let local = jiff::Timestamp::from_second(start).unwrap().to_zoned_datetime(zone);
    let id = id(&f
        .api(
            Method::POST,
            "default",
            "/api/v1/maintenances",
            json!({
                "name":"Fixture maintenance","monitor_ids":[f.monitor],
                "schedule":{"kind":"single","starts":local.strftime("%Y-%m-%dT%H:%M").to_string(),"duration_minutes":30}
            }),
        )
        .await);
    f.api(
        Method::POST,
        "default",
        &format!("/api/v1/maintenances/{id}/announcements"),
        json!({
            "page_id":f.page,"occurrence":start.to_string(),"component_ids":[f.component],
            "name":"Upcoming maintenance notice","body_markdown":"A scheduled update."
        }),
    )
    .await;
    let selected = html(f.get(4, &format!("{LIST}?view=scheduled&page={}", f.page)).await).await;
    assert!(selected.contains("Upcoming maintenance notice"));
    assert!(selected.contains(&local.strftime("%:z").to_string()));
    if !status_page::http::admin::REGISTERED_FEATURES.contains(&"maintenance_announcements") {
        assert!(!selected.contains(&format!("/maintenances/{id}/announcements")));
    }
    let other = html(f.get(4, &format!("{LIST}?view=scheduled&page={}", f.second)).await).await;
    assert!(other.contains("No upcoming maintenance"));
    assert!(!other.contains("Upcoming maintenance notice"));
}

#[path = "phase3_skeleton/browser.rs"]
#[allow(dead_code)]
mod webdriver;

async fn press_space(browser: &webdriver::Browser) {
    for phase in ["rawKeyDown", "keyUp"] {
        browser
            .cdp(
                "Input.dispatchKeyEvent",
                json!({
                    "type":phase, "key":" ", "code":"Space", "windowsVirtualKeyCode":32
                }),
            )
            .await;
    }
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn browser_incident_forms_use_keyboard_and_fit_narrow_viewports() {
    let _slot = webdriver::BROWSER_SLOT.lock().await;
    let Some(browser) = webdriver::Browser::start().await else {
        return;
    };
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let f = Fixture::at(&origin).await;
    f.template("default", "Latence de l’API").await;
    f.store
        .write(|tx| {
            tx.execute("UPDATE account SET locale = 'fr' WHERE id = 3", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let app = f.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let cookie = browser
        .cdp(
            "Network.setCookie",
            json!({
                "name": SESSION_COOKIE, "value":session(3), "url":origin, "secure":true, "httpOnly":true, "path":"/"
            }),
        )
        .await;
    assert_eq!(cookie["success"], true);
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":1280,"height":920,"deviceScaleFactor":1,"mobile":false}),
        )
        .await;
    browser.visit(&format!("{origin}{NEW}?page={}", f.page)).await;
    browser
        .until("document.documentElement.lang === 'fr' && Boolean(document.getElementById('incident-title'))")
        .await;
    let checkbox = format!("component_{}", f.component);
    let override_id = format!("override-{}", f.component);
    assert_eq!(
        browser
            .eval(&format!("return document.getElementById('{override_id}').disabled;"))
            .await,
        true
    );
    browser
        .eval(&format!("document.querySelector('[name={checkbox}]').focus();"))
        .await;
    press_space(&browser).await;
    browser
        .until(&format!("!document.getElementById('{override_id}').disabled"))
        .await;
    browser.key("Tab", 9).await;
    browser
        .until(&format!("document.activeElement.id === '{override_id}'"))
        .await;
    browser.eval("document.getElementById('incident-title').value = 'Réponses lentes de l’API'; document.getElementById('incident-message').value = '**Texte** du brouillon.'; document.querySelector('button[formaction]').focus();").await;
    press_space(&browser).await;
    browser.until("location.pathname.endsWith('/new/preview')").await;
    browser.until("document.readyState === 'complete'").await;
    assert_eq!(
        browser
            .eval("return document.querySelector('#public-text')?.textContent.trim();")
            .await,
        "Texte du brouillon."
    );
    assert_eq!(browser.eval("return document.activeElement.id;").await, "public-text");
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":390,"height":844,"deviceScaleFactor":1,"mobile":false}),
        )
        .await;
    assert_eq!(
        browser
            .eval("return document.documentElement.scrollWidth <= innerWidth;")
            .await,
        true
    );
    browser
        .eval("document.querySelector('.status-editor .form-actions button').focus();")
        .await;
    press_space(&browser).await;
    browser.until("document.querySelector('h1')?.textContent === 'Réponses lentes de l’API' && document.querySelector('[role=status]')?.textContent.includes('Brouillon')").await;
    assert_eq!(
        browser
            .eval("return document.documentElement.scrollWidth <= innerWidth;")
            .await,
        true
    );
    server.abort();
}
