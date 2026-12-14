use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::clock;
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::status_admin::paths::maintenance_announcements;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::monitor::{repo as monitors, Kind, Monitor, Timing};
use status_page::phase3::Phase3;
use status_page::store::{OrgScope, Store};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

const PUBLIC_ORIGIN: &str = "https://example.com";
const ADMIN_ORIGIN: &str = "https://example.org";
const ROLES: [(i64, &str, &str); 4] = [
    (1, "owner", "en"),
    (2, "admin", "en"),
    (3, "editor", "fr"),
    (4, "viewer", "en"),
];
const NOW: i64 = 1_774_785_600; // 2026-03-29 12:00 UTC, the day of the Paris DST change.
const START: &str = "2026-03-29T22:00";
const NEXT_WEEK: &str = "2026-04-05T22:00";
const BODY: &str =
    "**Planned update.** Literal `<b>`.\n\n<!-- fixture-private-text -->\n\n[Service guide](https://example.net/)";

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    now: Arc<AtomicI64>,
    page: i64,
    other_page: i64,
    foreign_page: i64,
    draft_page: i64,
    group: i64,
    direct_monitor: i64,
    component: i64,
    ancestor_component: i64,
    hidden_component: i64,
    uncovered_component: i64,
    wrong_page_component: i64,
    foreign_component: i64,
    foreign_monitor: i64,
}

struct Reply(StatusCode, HeaderMap, String);

impl Reply {
    fn expect(self, status: StatusCode) -> Self {
        assert_eq!(self.0, status, "{}", self.2);
        self
    }

    fn json(self) -> Value {
        serde_json::from_str(&self.2).unwrap()
    }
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
                tx.execute(
                    "INSERT INTO organization_preference (org_id, time_zone) VALUES (1, 'Europe/Paris')",
                    [],
                )?;
                for (id, role, locale) in ROLES {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, locale, time_zone)
                     VALUES (?1, ?2, '', 1, ?3, 'America/New_York')",
                        params![id, format!("{role}@example.org"), locale],
                    )?;
                    tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![id, role])?;
                    tx.execute(
                    "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?3, ?3)",
                    params![id, credential_digest(&session(id)).as_slice(), NOW],
                )?;
                }
                tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let now = Arc::new(AtomicI64::new(NOW));
        let time = now.clone();
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            PUBLIC_ORIGIN.parse().unwrap(),
            vec![],
            None,
            Arc::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap();
        let time = now.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ADMIN_ORIGIN.parse().unwrap())
            .with_clock(move || time.load(Ordering::Relaxed))
            .with_status_admin(&phase3);
        state.access = Arc::new(Access::new(store.clone()));
        state.identity = Arc::new(Identity::new(store.clone(), key.clone(), vec![]));
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        let group = monitor(&store, &key, 1, Kind::Group, None, "Parent").await;
        let nested = monitor(&store, &key, 1, Kind::Group, Some(group), "Nested").await;
        let ancestor_monitor = monitor(&store, &key, 1, Kind::Push, Some(nested), "Descendant").await;
        let direct_monitor = monitor(&store, &key, 1, Kind::Push, None, "Direct").await;
        let uncovered_monitor = monitor(&store, &key, 1, Kind::Push, None, "Uncovered").await;
        let foreign_monitor = monitor(&store, &key, 2, Kind::Push, None, "Foreign").await;
        let page = page_at(&app, "default", "primary", "Public services", true).await;
        let other_page = page_at(&app, "default", "no-target", "Unrelated services", true).await;
        let draft_page = page_at(&app, "default", "draft", "Draft services", false).await;
        let foreign_page = page_at(&app, "other", "foreign", "Other services", true).await;
        let component = component_at(&app, "default", page, direct_monitor, "Direct component", true).await;
        let ancestor_component =
            component_at(&app, "default", page, ancestor_monitor, "Ancestor component", true).await;
        let hidden_component = component_at(&app, "default", page, ancestor_monitor, "Hidden component", false).await;
        let uncovered_component =
            component_at(&app, "default", page, uncovered_monitor, "Uncovered component", true).await;
        let wrong_page_component = component_at(
            &app,
            "default",
            other_page,
            uncovered_monitor,
            "Other page component",
            true,
        )
        .await;
        let foreign_component =
            component_at(&app, "other", foreign_page, foreign_monitor, "Foreign component", true).await;
        component_at(&app, "default", draft_page, direct_monitor, "Draft component", true).await;
        Self {
            _dir: dir,
            store,
            app,
            now,
            page,
            other_page,
            foreign_page,
            draft_page,
            group,
            direct_monitor,
            component,
            ancestor_component,
            hidden_component,
            uncovered_component,
            wrong_page_component,
            foreign_component,
            foreign_monitor,
        }
    }

    async fn create_rule(&self, org: &str, targets: &[i64], schedule: Value) -> i64 {
        api(
            &self.app,
            Method::POST,
            org,
            "/api/v1/maintenances",
            rule(targets, schedule),
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn replace_rule(&self, id: i64, targets: &[i64], schedule: Value) {
        api(
            &self.app,
            Method::PUT,
            "default",
            &format!("/api/v1/maintenances/{id}"),
            rule(targets, schedule),
        )
        .await;
    }

    async fn get(&self, account: i64, path: &str) -> Reply {
        send(&self.app, request(path, Some(account)).body(Body::empty()).unwrap()).await
    }

    async fn post(&self, account: i64, path: &str, fields: &[(String, String)]) -> Reply {
        let proof = csrf_token(&session(account));
        self.post_with(account, path, fields, Some(ADMIN_ORIGIN), Some(proof.expose()))
            .await
    }

    async fn post_with(
        &self,
        account: i64,
        path: &str,
        fields: &[(String, String)],
        origin: Option<&str>,
        proof: Option<&str>,
    ) -> Reply {
        let mut fields = fields.to_vec();
        let mut request = request(path, Some(account))
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(proof) = proof {
            fields.push(("csrf_token".into(), proof.into()));
        }
        send(
            &self.app,
            request
                .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn review(&self, account: i64, detail: &str, fields: &[(String, String)]) -> String {
        let reply = self
            .post(account, &format!("{detail}/preview"), fields)
            .await
            .expect(StatusCode::OK);
        hidden(&reply.2, "review").into()
    }

    async fn summary(&self) -> Value {
        send(
            &self.app,
            request("/p/primary/summary.json", None).body(Body::empty()).unwrap(),
        )
        .await
        .expect(StatusCode::OK)
        .json()
    }

    async fn effects(&self) -> (i64, i64, i64, i64, i64) {
        let page = self.page;
        self.store
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT count(*) FROM maintenance_announcement),
                        (SELECT count(*) FROM maintenance_announcement WHERE withdrawn = 1),
                        (SELECT count(*) FROM incident_request),
                        (SELECT count(*) FROM audit_event), revision
                 FROM status_page WHERE id = ?1",
                    [page],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

fn session(account: i64) -> String {
    format!("fixture-announcement-session-{account}")
}

async fn monitor(store: &Store, key: &Key, org_id: i64, kind: Kind, parent: Option<i64>, name: &str) -> i64 {
    monitors::create(
        &OrgScope { org_id },
        store,
        key,
        Monitor {
            id: 0,
            org_id,
            name: format!("Private fixture probe {name}"),
            description: None,
            kind,
            active: true,
            location_id: 1,
            timing: Timing::default(),
            parent,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        },
    )
    .await
    .unwrap()
    .id
}

fn request(path: &str, account: Option<i64>) -> axum::http::request::Builder {
    let mut request = Request::builder().uri(path).header(header::HOST, "example.com");
    if let Some(account) = account {
        request = request.header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)));
    }
    request
}

async fn send(app: &Router, mut request: Request<Body>) -> Reply {
    request
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    let body = to_bytes(body, 1024 * 1024).await.unwrap();
    Reply(parts.status, parts.headers, String::from_utf8(body.to_vec()).unwrap())
}

async fn api(app: &Router, method: Method, org: &str, path: &str, value: Value) -> Value {
    let reply = send(
        app,
        request(path, Some(1))
            .method(method)
            .header(header::ORIGIN, ADMIN_ORIGIN)
            .header(CSRF_HEADER, csrf_token(&session(1)).expose())
            .header(ORGANISATION_HEADER, org)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
    )
    .await;
    assert!(reply.0.is_success(), "{path}: {} {}", reply.0, reply.2);
    reply.json()
}

async fn page_at(app: &Router, org: &str, slug: &str, title: &str, publish: bool) -> i64 {
    let page = api(
        app,
        Method::POST,
        org,
        "/api/v1/pages",
        json!({"slug":slug,"title":title,"visibility":"unlisted"}),
    )
    .await;
    let id = page["id"].as_i64().unwrap();
    if publish {
        api(
            app,
            Method::POST,
            org,
            &format!("/api/v1/pages/{id}/publish"),
            Value::Null,
        )
        .await;
    }
    id
}

async fn component_at(app: &Router, org: &str, page: i64, monitor: i64, name: &str, published: bool) -> i64 {
    api(
        app,
        Method::POST,
        org,
        &format!("/api/v1/pages/{page}/components"),
        json!({"monitor_id":monitor,"name":name,"published":published}),
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

fn rule(targets: &[i64], schedule: Value) -> Value {
    json!({"name":"Private calendar rule", "monitor_ids":targets, "schedule":schedule})
}

fn weekly(duration: u32) -> Value {
    json!({"kind":"weekdays", "days":[7], "time":"22:00", "duration_minutes":duration})
}

fn utc(local: &str, zone: chrono_tz::Tz) -> i64 {
    chrono::NaiveDateTime::parse_from_str(local, "%Y-%m-%dT%H:%M")
        .unwrap()
        .and_local_timezone(zone)
        .single()
        .unwrap()
        .timestamp()
}

fn form(page: i64, start: i64, title: &str, components: &[i64]) -> Vec<(String, String)> {
    let mut fields = vec![
        ("page_id".into(), page.to_string()),
        ("occurrence".into(), start.to_string()),
        ("title".into(), title.into()),
        ("body_markdown".into(), BODY.into()),
    ];
    fields.extend(components.iter().map(|id| ("component".into(), id.to_string())));
    fields
}

fn hidden<'a>(html: &'a str, name: &str) -> &'a str {
    html.split_once(&format!("name=\"{name}\" value=\""))
        .unwrap_or_else(|| panic!("missing {name}"))
        .1
        .split('"')
        .next()
        .unwrap()
}

fn location(reply: &Reply) -> &str {
    reply.1[header::LOCATION].to_str().unwrap()
}

#[tokio::test]
async fn compose_uses_scoped_published_targets_and_calendar_occurrences() {
    let f = Fixture::new().await;
    let rule = f.create_rule("default", &[f.group, f.direct_monitor], weekly(50)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, chrono_tz::Europe::Paris);
    let later = utc(NEXT_WEEK, chrono_tz::Europe::Paris);
    let html = f.get(3, &base).await.expect(StatusCode::OK).2;
    assert!(html.contains(r#"<meta name="referrer" content="same-origin">"#));
    for value in [
        "lang=\"fr\"",
        "Europe/Paris",
        "29/03/2026 22:00 +02:00 – 22:50 +02:00",
        "05/04/2026 22:00 +02:00 – 22:50 +02:00",
        "Public services",
        "Direct component",
        "Ancestor component",
        "Occurrences suivantes",
    ] {
        assert!(html.contains(value), "missing {value}");
    }
    assert_eq!(hidden(&html, "occurrence"), start.to_string());
    for label in [
        "Unrelated services",
        "Other services",
        "Draft services",
        "Hidden component",
        "Uncovered component",
        "America/New_York",
    ] {
        assert!(!html.contains(label), "unexpected {label}");
    }
    let second = f
        .get(3, &format!("{base}?page_id={}&occurrence={later}", f.page))
        .await
        .expect(StatusCode::OK)
        .2;
    assert_eq!(hidden(&second, "occurrence"), later.to_string());
    let selected = f
        .get(3, &format!("{base}?page_id={}", f.other_page))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(selected.contains("Aucun composant publié de cette page n’est couvert par cette fenêtre"));
    assert!(!selected.contains("id=\"announcement-form\""));
    let invalid = f
        .post(
            3,
            &format!("{base}/preview"),
            &form(f.other_page, start, "Kept title", &[]),
        )
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(invalid.2.contains("Cochez au moins un composant éligible."));
    let invalid = f
        .post(3, &format!("{base}/preview"), &form(f.page, start, "Kept title", &[]))
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(invalid.2.contains("value=\"Kept title\""));
    assert!(invalid.2.contains("autofocus"));

    let past = f
        .create_rule(
            "default",
            &[f.direct_monitor],
            json!({
                "kind":"single", "starts":"2026-03-26T22:00", "duration_minutes":30,
            }),
        )
        .await;
    let html = f
        .get(1, &maintenance_announcements("default", past))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(html.contains("No future occurrence for this window"));
    let without_pages = f.create_rule("default", &[f.direct_monitor], weekly(30)).await;
    api(
        &f.app,
        Method::POST,
        "default",
        &format!("/api/v1/pages/{}/unpublish", f.page),
        Value::Null,
    )
    .await;
    let html = f
        .get(1, &maintenance_announcements("default", without_pages))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(html.contains("No published status page has an eligible component for this window"));
}

#[tokio::test]
async fn time_zone_forms_keep_the_same_names_and_order_without_zoneinfo() {
    const CHILD: &str = "STATUS_PAGE_TEST_EMPTY_TZDIR";
    if std::env::var_os(CHILD).is_none() {
        let empty = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "time_zone_forms_keep_the_same_names_and_order_without_zoneinfo",
            ])
            .env(CHILD, "1")
            .env("TZDIR", empty.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let f = Fixture::new().await;
    let organisation = f.get(1, "/app/o/default/settings").await.expect(StatusCode::OK).2;
    let choices = organisation.split_once("<datalist id=\"org-zones\">").unwrap().1;
    let choices = choices.split_once("</datalist>").unwrap().0;
    let names: Vec<_> = choices
        .split("<option value=\"")
        .skip(1)
        .map(|option| option.split_once('"').unwrap().0)
        .collect();
    assert_eq!(names.len(), 597);
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, names.join("\n").as_bytes());
    let fingerprint: String = digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        fingerprint,
        "e662bd9ba4b0674e7070f14a950012a955ed21928cfb151b8fdfbbfe3d60d30d"
    );

    let account = f.get(1, "/app/account").await.expect(StatusCode::OK).2;
    let choices = account
        .split_once(r#"<select id="account-zone" name="time_zone">"#)
        .unwrap()
        .1;
    let choices = choices.split_once("</select>").unwrap().0;
    let account_names: Vec<_> = choices
        .split("<option")
        .skip(1)
        .map(|option| option.split_once('>').unwrap().1.split_once("</option>").unwrap().0)
        .collect();
    assert_eq!(account_names, names);
    assert!(choices.contains("<option selected>America/New_York</option>"));

    for (method, path) in [
        (Method::PATCH, "/api/v1/organisation"),
        (Method::POST, "/api/v1/account/preferences"),
    ] {
        for unknown in ["Unknown/Zone", "europe/paris", "Factory"] {
            let mut fields = json!({ "time_zone": unknown });
            if method == Method::POST {
                fields["locale"] = json!("en");
            }
            let response = send(
                &f.app,
                request(path, Some(1))
                    .method(method.clone())
                    .header(header::ORIGIN, ADMIN_ORIGIN)
                    .header(CSRF_HEADER, csrf_token(&session(1)).expose())
                    .header(ORGANISATION_HEADER, "default")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(fields.to_string()))
                    .unwrap(),
            )
            .await
            .expect(StatusCode::UNPROCESSABLE_ENTITY)
            .json();
            assert_eq!(response["errors"], json!([{"field": "time_zone", "code": "invalid"}]));
        }
    }

    let rule = f.create_rule("default", &[f.direct_monitor], weekly(50)).await;
    let response = f
        .get(3, &maintenance_announcements("default", rule))
        .await
        .expect(StatusCode::OK);
    assert!(response.2.contains("29/03/2026 22:00 +02:00 – 22:50 +02:00"));
}

#[tokio::test]
async fn invalid_token_expiry_reports_the_same_field_error() {
    let f = Fixture::new().await;
    for expires_on in ["2026-02-29", "2028-02", "2028-02-29T24:00"] {
        let reply = f
            .post(
                1,
                "/app/o/default/tokens",
                &[
                    ("name".into(), "Report access".into()),
                    ("scope".into(), "read".into()),
                    ("expires_on".into(), expires_on.into()),
                    ("request_key".into(), "expiry-check".into()),
                ],
            )
            .await
            .expect(StatusCode::UNPROCESSABLE_ENTITY)
            .json();
        assert_eq!(reply["errors"], json!([{"field": "expires_at", "code": "invalid"}]));
    }
}

#[tokio::test]
async fn publish_replaces_one_occurrence_and_withdraws_without_changing_the_schedule() {
    let f = Fixture::new().await;
    let targets = [f.direct_monitor, f.group];
    let rule = f.create_rule("default", &targets, weekly(50)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, chrono_tz::Europe::Paris);
    let mut fields = form(f.page, start, "Scheduled update", &[f.component, f.ancestor_component]);
    let before = f.effects().await;
    let unconfirmed = f
        .post(3, &format!("{base}/publish"), &fields)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(unconfirmed.2.contains("Vérifiez de nouveau l’annonce"));
    let preview = f
        .post(3, &format!("{base}/preview"), &fields)
        .await
        .expect(StatusCode::OK);
    let rendered = preview
        .2
        .split_once("class=\"announcement-copy\">")
        .unwrap()
        .1
        .split("</p>")
        .next()
        .unwrap();
    assert!(rendered.contains("Planned update. Literal"));
    assert!(
        rendered.contains("&lt;b&gt;") || rendered.contains("&#60;b&#62;"),
        "{rendered}"
    );
    assert!(rendered.contains("Service guide"));
    for private in ["<b>", "**", "fixture-private-text", "example.net"] {
        assert!(!rendered.contains(private), "{rendered}");
    }
    assert_eq!(f.effects().await, before);

    fields.push(("review".into(), hidden(&preview.2, "review").into()));
    let path = format!("{base}/publish");
    let reply = f.post(3, &path, &fields).await.expect(StatusCode::SEE_OTHER);
    let detail = location(&reply).split('?').next().unwrap();
    let once = f.effects().await;
    assert_eq!(once, (before.0 + 1, before.1, before.2 + 1, before.3 + 1, before.4 + 1));
    assert_eq!(
        location(&f.post(3, &path, &fields).await.expect(StatusCode::SEE_OTHER)),
        location(&reply)
    );
    assert_eq!(f.effects().await, once);
    let reopened = f.get(3, location(&reply)).await.expect(StatusCode::OK).2;
    assert!(reopened.contains("Annonce publiée."));
    assert!(reopened.contains("value=\"Scheduled update\""));

    let summary = f.summary().await;
    let event = &summary["scheduled_maintenances"][0];
    assert_eq!(event["status"], "scheduled");
    assert_eq!(event["scheduled_for"], clock::stamp(start));
    assert_eq!(event["scheduled_until"], clock::stamp(start + 50 * 60));
    let public_id = event["id"].as_str().unwrap().to_owned();
    let public_html = send(&f.app, request("/p/primary/", None).body(Body::empty()).unwrap())
        .await
        .expect(StatusCode::OK)
        .2;
    let public_detail = send(
        &f.app,
        request(&format!("/p/primary/incidents/{public_id}.json"), None)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .expect(StatusCode::OK)
    .json();
    assert_eq!(public_detail["incident"]["name"], "Scheduled update");
    for private in [
        "fixture-private-text",
        "Private calendar rule",
        "Private fixture probe",
        "csrf-token",
        "maintenance_id",
        "body_markdown",
    ] {
        assert!(!summary.to_string().contains(private));
        assert!(!public_detail.to_string().contains(private));
        assert!(!public_html.contains(private));
    }

    let mixed = form(
        f.page,
        utc(NEXT_WEEK, chrono_tz::Europe::Paris),
        "Wrong occurrence",
        &[f.component],
    );
    f.post(1, &format!("{detail}/preview"), &mixed)
        .await
        .expect(StatusCode::NOT_FOUND);
    let mut replacement = form(f.page, start, "Revised update", &[f.ancestor_component]);
    let review = f.review(2, detail, &replacement).await;
    replacement.push(("review".into(), review));
    let reply = f
        .post(2, &format!("{detail}/publish"), &replacement)
        .await
        .expect(StatusCode::SEE_OTHER);
    assert!(location(&reply).starts_with(&format!("{detail}?")));
    assert_eq!(f.effects().await.0, once.0);
    let current = f.summary().await;
    assert_eq!(current["scheduled_maintenances"][0]["id"], public_id);
    assert_eq!(current["scheduled_maintenances"][0]["name"], "Revised update");

    f.replace_rule(rule, &targets, weekly(75)).await;
    let current = f.summary().await;
    assert_eq!(
        current["scheduled_maintenances"][0]["scheduled_until"],
        clock::stamp(start + 75 * 60)
    );
    let history = f.get(4, &format!("{base}/history")).await.expect(StatusCode::OK).2;
    assert!(history.contains("Revised update"));
    assert!(history.contains("23:15 +02:00"));
    f.now.store(start + 60, Ordering::Relaxed);
    assert_eq!(f.summary().await["scheduled_maintenances"][0]["status"], "in_progress");
    let reopened = f.get(1, detail).await.expect(StatusCode::OK).2;
    assert!(!reopened.contains("id=\"announcement-form\""));
    let key = [("request_key".into(), hidden(&reopened, "request_key").into())];
    let path = format!("{detail}/withdraw");
    let withdrawn = f.post(1, &path, &key).await.expect(StatusCode::SEE_OTHER);
    let effects = f.effects().await;
    f.post(1, &path, &key).await.expect(StatusCode::SEE_OTHER);
    assert_eq!(f.effects().await, effects);
    let history = f.get(1, location(&withdrawn)).await.expect(StatusCode::OK).2;
    assert!(history.contains("Announcement withdrawn."));
    assert!(!history.contains("Revised update"));
    assert!(f.summary().await["scheduled_maintenances"]
        .as_array()
        .unwrap()
        .is_empty());
    let calendar = f.get(1, &base).await.expect(StatusCode::OK).2;
    assert!(calendar.contains("Private calendar rule"));
    assert_eq!(
        hidden(&calendar, "occurrence"),
        utc(NEXT_WEEK, chrono_tz::Europe::Paris).to_string()
    );
}

#[tokio::test]
async fn publication_revalidates_current_schedule_and_confirmation() {
    let f = Fixture::new().await;
    let targets = [f.direct_monitor, f.group];
    let rule = f.create_rule("default", &targets, weekly(30)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, chrono_tz::Europe::Paris);
    let mut fields = form(f.page, start, "Uncommitted update", &[f.component]);
    let review = f.review(1, &base, &fields).await;
    fields.push(("review".into(), review));
    let path = format!("{base}/publish");
    let original = f.effects().await;
    f.post(2, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    let mut edited = fields.clone();
    edited[2].1 = "Edited after review".into();
    f.post(1, &path, &edited).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, original);

    f.replace_rule(rule, &targets, weekly(45)).await;
    let after_calendar = f.effects().await;
    let stale = f.post(1, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(stale.2.contains("Review the announcement again"));
    assert!(stale.2.contains("value=\"Uncommitted update\""));
    assert!(stale.2.contains("22:45 +02:00"));
    assert_eq!(f.effects().await, after_calendar);

    fields.pop();
    let review = f.review(1, &base, &fields).await;
    fields.push(("review".into(), review));
    f.replace_rule(
        rule,
        &targets,
        json!({"kind":"weekdays", "days":[7], "time":"23:00", "duration_minutes":45}),
    )
    .await;
    let after_move = f.effects().await;
    let stale = f.post(1, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(stale.2.contains("This occurrence is no longer available"));
    assert!(stale.2.contains("value=\"Uncommitted update\""));
    assert_eq!(hidden(&stale.2, "occurrence"), (start + 3600).to_string());
    assert_eq!(f.effects().await, after_move);
    let impossible = f
        .post(
            1,
            &format!("{base}/preview"),
            &form(f.page, start - 60, "Invalid occurrence", &[f.component]),
        )
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(impossible.2.contains("This occurrence is no longer available"));
    let mut noncanonical = form(f.page, start + 3600, "Noncanonical occurrence", &[f.component]);
    noncanonical[1].1.insert(0, '+');
    f.post(1, &format!("{base}/preview"), &noncanonical)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, after_move);
}

#[tokio::test]
async fn scoped_identity_and_csrf_precede_all_announcement_actions() {
    let f = Fixture::new().await;
    let rule = f.create_rule("default", &[f.direct_monitor], weekly(60)).await;
    let other_rule = f.create_rule("default", &[f.group], weekly(60)).await;
    let foreign_rule = f.create_rule("other", &[f.foreign_monitor], weekly(60)).await;
    let base = maintenance_announcements("default", rule);
    let other_base = maintenance_announcements("default", other_rule);
    let foreign_base = maintenance_announcements("other", foreign_rule);
    let disguised = maintenance_announcements("default", foreign_rule);
    let missing = maintenance_announcements("default", i64::MAX);
    let start = utc(START, chrono_tz::Europe::Paris);
    let mut fields = form(f.page, start, "Local announcement", &[f.component]);
    let confirmation = f.review(1, &base, &fields).await;
    fields.push(("review".into(), confirmation));
    let reply = f
        .post(1, &format!("{base}/publish"), &fields)
        .await
        .expect(StatusCode::SEE_OTHER);
    let detail = location(&reply).split('?').next().unwrap();
    let local_id = detail.rsplit('/').next().unwrap();
    let mut foreign_fields = form(
        f.foreign_page,
        utc(START, chrono_tz::UTC),
        "Foreign announcement",
        &[f.foreign_component],
    );
    let confirmation = f.review(1, &foreign_base, &foreign_fields).await;
    foreign_fields.push(("review".into(), confirmation));
    let foreign_reply = f
        .post(1, &format!("{foreign_base}/publish"), &foreign_fields)
        .await
        .expect(StatusCode::SEE_OTHER);
    let foreign_id = location(&foreign_reply)
        .split('?')
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();

    let history = f.get(4, &format!("{base}/history")).await.expect(StatusCode::OK).2;
    assert!(history.contains("Local announcement"));
    assert!(!history.contains("Foreign announcement"));
    let viewer = f.get(4, detail).await.expect(StatusCode::OK).2;
    assert!(viewer.contains("Local announcement"));
    assert!(!viewer.contains(r#"name="referrer""#));
    for action in ["id=\"announcement-form\"", "/publish\"", "/withdraw\""] {
        assert!(!viewer.contains(action));
    }
    let editor = f.get(3, detail).await.expect(StatusCode::OK).2;
    let key = [("request_key".into(), hidden(&editor, "request_key").into())];
    let before = f.effects().await;
    let not_found = f.get(4, &missing).await.expect(StatusCode::NOT_FOUND).2;
    for path in [
        disguised.clone(),
        format!("{base}/{foreign_id}"),
        format!("{other_base}/{local_id}"),
        format!("{base}?page_id={}", f.foreign_page),
    ] {
        assert_eq!(f.get(4, &path).await.expect(StatusCode::NOT_FOUND).2, not_found);
    }

    let proof = csrf_token(&session(3));
    let other_proof = csrf_token(&session(1));
    for (href, submitted) in [
        (format!("{base}/preview"), fields.as_slice()),
        (format!("{base}/publish"), &fields),
        (format!("{detail}/preview"), &fields),
        (format!("{detail}/publish"), &fields),
        (format!("{detail}/withdraw"), &key),
    ] {
        f.post(4, &href, submitted).await.expect(StatusCode::FORBIDDEN);
        for (origin, token) in [
            (Some(ADMIN_ORIGIN), None),
            (Some(ADMIN_ORIGIN), Some("invalid")),
            (Some(ADMIN_ORIGIN), Some(other_proof.expose())),
            (Some(PUBLIC_ORIGIN), Some(proof.expose())),
            (Some("null"), Some(proof.expose())),
            (None, Some(proof.expose())),
        ] {
            let reply = f
                .post_with(3, &href, submitted, origin, token)
                .await
                .expect(StatusCode::FORBIDDEN);
            assert_eq!(reply.json()["code"], "invalid_csrf");
        }
    }
    let no_proof = f
        .post_with(3, &format!("{disguised}/preview"), &fields, Some(ADMIN_ORIGIN), None)
        .await
        .expect(StatusCode::FORBIDDEN);
    assert_eq!(no_proof.json()["code"], "invalid_csrf");

    for action in ["preview", "publish"] {
        for path in [
            &missing,
            &disguised,
            &format!("{other_base}/{local_id}"),
            &format!("{base}/{foreign_id}"),
        ] {
            let reply = f
                .post(4, &format!("{path}/{action}"), &fields)
                .await
                .expect(StatusCode::NOT_FOUND);
            assert_eq!(reply.2, not_found);
        }
        for (page, component) in [
            (f.foreign_page, f.foreign_component),
            (f.draft_page, f.component),
            (i64::MAX, f.component),
            (f.page, f.foreign_component),
            (f.page, f.wrong_page_component),
            (f.page, f.uncovered_component),
            (f.page, f.hidden_component),
            (f.page, i64::MAX),
        ] {
            let invalid = form(page, start, "Invalid scope", &[component]);
            let reply = f
                .post(4, &format!("{base}/{action}"), &invalid)
                .await
                .expect(StatusCode::NOT_FOUND);
            assert_eq!(reply.2, not_found);
        }
    }
    for id in [
        &format!("{disguised}/{foreign_id}"),
        &format!("{base}/{foreign_id}"),
        &format!("{other_base}/{local_id}"),
        &format!("{base}/{}", i64::MAX),
    ] {
        let reply = f
            .post(4, &format!("{id}/withdraw"), &key)
            .await
            .expect(StatusCode::NOT_FOUND);
        assert_eq!(reply.2, not_found);
    }
    assert_eq!(f.effects().await, before);
}
