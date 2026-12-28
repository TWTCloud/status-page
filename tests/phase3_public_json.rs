use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::Router;
use jsonschema::draft202012;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use twt_status::engine::{Beat, Sink, Status};
use twt_status::monitor::{repo as monitors, DomainSpec, Kind, Monitor, Timing};
use twt_status::{clock, error};
use url::Url;

use twt_status::public_json;
use twt_status::store::{self, incidents, public_status};

use error::{Error, Result};
use incidents::{
    AuditEvent, AuditSink, IncidentRepo, MaintenanceSource, MaintenanceTarget, PageCatalog, Ports, SnapshotSink, Window,
};
use public_json::{
    EmbedState, History, IncidentDetail, IncidentList, PagePublication, PublicIngress, PublicProjection, Summary,
};
use public_status::{HostBinding, HostBindings, PublicStatusRepo};
use store::pages::{AuditActor, PageAudit, PageAuditEvent, PageRepo};
use store::{OrgScope, Store, StoreSink};
use twt_status::crypto::Key;

const PATH_HOST: &str = "pages.example.com";
const BOUND_HOST: &str = "bound.example.net";
const CLIENT: &str = "192.0.2.10:12345";
const PROXY: &str = "198.51.100.10:12345";
const SUMMARY: &str = "/p/overview/summary.json";
const HISTORY: &str = "/p/overview/history.json";
const RESPONSE_TIMES: &str = "/p/overview/response-times.json";
const ARCHIVE: &str = "/p/overview/incidents.json";
const DETAIL: &str = "/p/overview/incidents/i-network.json";
const EMBED: &str = "/p/overview/components/api.json";

fn assert_schema(definition: &str, document: &Value) {
    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    let validator = draft202012::options()
        .should_validate_formats(true)
        .build(&json!({"$ref": format!("#/$defs/{definition}"), "$defs": schema["$defs"]}))
        .unwrap();
    if let Err(error) = validator.validate(document) {
        panic!("Invalid {definition} at {} ({error})", error.instance_path());
    }
}

fn round_trip<T: DeserializeOwned + Serialize>(definition: &str, input: &Value) {
    let document: T = serde_json::from_value(input.clone()).unwrap();
    let output = serde_json::to_value(document).unwrap();
    assert_schema(definition, &output);
}

#[test]
fn projection_ports_round_trip_the_public_contract() {
    let example: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/example.json")).unwrap();
    round_trip::<Summary>("summary", &example["summary"]);
    round_trip::<History>("history", &example["history"]);
    round_trip::<IncidentList>("incident_list", &example["incidents"]);
    round_trip::<IncidentDetail>(
        "incident_detail",
        &json!({"page": example["summary"]["page"], "incident": example["summary"]["incidents"][0]}),
    );
    for input in [
        include_str!("../docs/mockups/status/data/component.json"),
        include_str!("../docs/mockups/status/data/group.json"),
    ] {
        round_trip::<EmbedState>("embed_state", &serde_json::from_str(input).unwrap());
    }
}

const FIXTURE_SCHEMA: &str = "
    CREATE TABLE fixture_host (
        authority TEXT PRIMARY KEY, org_id INTEGER NOT NULL, page_id INTEGER NOT NULL,
        origin TEXT NOT NULL, active INTEGER NOT NULL,
        FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id)
    );
    CREATE TABLE fixture_window (
        org_id INTEGER NOT NULL, page_id INTEGER NOT NULL, rule_id INTEGER NOT NULL,
        occurrence TEXT NOT NULL, starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL,
        private_rule TEXT NOT NULL, PRIMARY KEY (org_id, page_id, rule_id, occurrence),
        FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id)
    );
";

const FIXTURE_ROWS: &str = "
    INSERT INTO organization (id, slug, name, created_at, suspended_at) VALUES
        (2, 'other', 'Private tenant name', 0, NULL), (3, 'paused', 'Private suspended name', 0, 1);
    INSERT INTO status_page (id, org_id, public_id, slug, lifecycle, visibility, title, description, locale, footer_links)
        VALUES
        (101, 1, 'p-status', 'overview', 'published', 'public', 'Public status', 'Published copy', 'fr',
            '[{\"label\":\"Support\",\"url\":\"https://help.example.org/\"}]'),
        (102, 2, 'p-other', 'other', 'published', 'public', 'Other public page', '', 'en', '[]'),
        (103, 1, 'p-draft', 'work', 'draft', 'public', 'Private draft page', '', 'en', '[]'),
        (104, 3, 'p-paused', 'paused', 'published', 'public', 'Private suspended page', '', 'en', '[]'),
        (105, 1, 'p-unlisted', 'quiet', 'published', 'unlisted', 'Unlisted page', '', 'en', '[]');
    INSERT INTO fixture_host VALUES ( 'bound.example.net', 1, 101, 'https://bound.example.net/', 1 );
    INSERT INTO monitor (
        id, org_id, name, description, active, location_id, kind, spec, interval, retry_interval, max_retries,
        timeout, resend_interval, upside_down, expiry_notification
    ) VALUES
        (201, 1, 'Private check name', 'Private check metadata', 1, 1, 'http',
            CAST('https://probe.example.net/private-target' AS BLOB), 60, 60, 2, 10, 0, 0, 0),
        (202, 1, 'Private hidden check', NULL, 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0),
        (203, 2, 'Private other check', NULL, 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0);
    INSERT INTO page_group (id, org_id, page_id, public_id, name, description, position) VALUES
        (301, 1, 101, 'g-services', 'Public services', 'Public group copy', 0),
        (302, 1, 101, 'g-empty', 'Private empty group', '', 1);
    INSERT INTO page_component (id, org_id, page_id, public_id, group_id, monitor_id, name, description, position, published)
        VALUES
        (401, 1, 101, 'api', 301, 201, 'Public API', 'Public component copy', 0, 1),
        (402, 1, 101, 'c-hidden', 301, 202, 'Private hidden component', '', 1, 0),
        (403, 2, 102, 'c-other', NULL, 203, 'Other public component', '', 0, 1),
        (404, 1, 105, 'c-quiet', NULL, 201, 'Unlisted component', '', 0, 1);
";

struct TestPorts;

impl PageCatalog for TestPorts {
    fn published(&self, scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM status_page AS p JOIN organization AS o ON o.id = p.org_id
             WHERE p.org_id = ?1 AND p.id = ?2 AND p.lifecycle = 'published' AND o.suspended_at IS NULL)",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?)
    }

    fn component(&self, scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<incidents::Component> {
        conn.query_row(
            "SELECT monitor_id, public_id, published FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
            params![scope.org_id, page_id, id],
            |row| Ok(incidents::Component { monitor_id: row.get(0)?, public_id: row.get(1)?, published: row.get(2)? }),
        )
        .optional()?
        .ok_or(Error::NotFound)
    }
}

impl AuditSink for TestPorts {
    fn record(&self, _: &OrgScope, _: &Transaction<'_>, _: AuditEvent<'_>) -> Result<()> {
        Ok(())
    }
}

impl PageAudit for TestPorts {
    fn record(&self, _: &OrgScope, _: &Transaction<'_>, _: AuditActor, _: PageAuditEvent) -> Result<()> {
        Ok(())
    }
}

impl SnapshotSink for TestPorts {
    fn mark_dirty_in(&self, scope: &OrgScope, tx: &Transaction<'_>, page_id: i64) -> Result<i64> {
        Ok(tx.query_row(
            "UPDATE status_page SET revision = revision + 1 WHERE org_id = ?1 AND id = ?2 RETURNING revision",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?)
    }

    fn refresh_after_commit(&self, _: &OrgScope, _: i64, _: i64) {}
}

impl MaintenanceSource for TestPorts {
    fn occurrence(&self, scope: &OrgScope, conn: &Connection, target: MaintenanceTarget<'_>) -> Result<Window> {
        conn.query_row(
            "SELECT starts_at, ends_at FROM fixture_window
             WHERE org_id = ?1 AND page_id = ?2 AND rule_id = ?3 AND occurrence = ?4",
            params![scope.org_id, target.page_id, target.maintenance_id, target.occurrence],
            |row| {
                Ok(Window {
                    starts_at: row.get(0)?,
                    ends_at: row.get(1)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::NotFound)
    }
}

impl HostBindings for TestPorts {
    fn active_binding(&self, tx: &Transaction<'_>, host: &str) -> Result<Option<HostBinding>> {
        let binding: Option<(String, String)> = tx
            .query_row(
                "SELECT h.origin, p.public_id FROM fixture_host AS h
             JOIN status_page AS p ON (p.org_id, p.id) = (h.org_id, h.page_id)
             WHERE h.authority = ?1 AND h.active = 1",
                [host],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        binding
            .map(|(origin, page_public_id)| {
                Ok(HostBinding {
                    origin: Url::parse(&origin).map_err(|_| Error::Code("invalid fixture origin"))?,
                    page_public_id,
                })
            })
            .transpose()
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    repo: PublicStatusRepo,
    clock: Arc<AtomicI64>,
    router: Router,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let now = clock::parse_stamp("2026-12-11T00:05:00Z").unwrap();
        store
            .write(move |tx| {
                tx.execute_batch(FIXTURE_SCHEMA)?;
                tx.execute_batch(FIXTURE_ROWS)?;
                let active = seed_incident(tx, (1, 101), "i-network", now - 218, None, true)?;
                let archived = seed_incident(tx, (1, 101), "i-previous", now - 420, Some(now - 180), true)?;
                let draft = seed_incident(tx, (1, 101), "i-private-draft", now - 40, None, false)?;
                seed_incident(tx, (2, 102), "i-other", now - 30, None, true)?;
                seed_incident(tx, (1, 105), "i-quiet", now - 30, None, true)?;
                for incident in [active, archived, draft] {
                    tx.execute(
                        "INSERT INTO incident_component VALUES (1, 101, ?1, 401, NULL), (1, 101, ?1, 402, NULL)",
                        [incident],
                    )?;
                }
                tx.execute(
                    "UPDATE incident_component SET override_state = 'major_outage' WHERE incident_id = ?1",
                    [draft],
                )?;
                seed_maintenance(tx, 501, "m-next", now - 100, now + 600)?;
                seed_maintenance(tx, 502, "m-completed", now - clock::DAY, now - 7200)?;
                seed_maintenance(tx, 503, "m-withdrawn", now - 100, now + 600)?;
                tx.execute("UPDATE maintenance_announcement SET withdrawn = 1 WHERE id = 503", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let ports = Arc::new(TestPorts);
        let incidents = IncidentRepo::new(
            store.clone(),
            Ports {
                pages: ports.clone(),
                audit: ports.clone(),
                snapshots: ports.clone(),
                maintenance: ports.clone(),
            },
        );
        let repo = PublicStatusRepo::new(
            store.clone(),
            incidents,
            Url::parse("https://pages.example.com/").unwrap(),
        )
        .unwrap()
        .with_host_bindings(ports);
        let clock = Arc::new(AtomicI64::new(now));
        let router = make_router(&repo, clock.clone(), 120);
        let fixture = Self {
            _directory: directory,
            store,
            repo,
            clock,
            router,
        };
        fixture.beat(201, now - 10, Status::Up).await;
        fixture.beat(202, now - 10, Status::Down).await;
        fixture
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::Relaxed)
    }

    async fn beat(&self, monitor_id: i64, time: i64, status: Status) {
        StoreSink::new(self.store.clone())
            .record(
                Beat {
                    uuid: uuid::Uuid::new_v4(),
                    org_id: 1,
                    monitor_id,
                    time,
                    status,
                    msg: "Private heartbeat message".into(),
                    ping_ms: (status == Status::Up).then_some(25),
                    important: status != Status::Pending,
                    duration_s: 0,
                    retries: 0,
                },
                None,
            )
            .await
            .unwrap();
    }

    async fn json(&self, path: &str, definition: &str) -> Value {
        let response = send(&self.router, request(Method::GET, PATH_HOST, path)).await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        let parsed = serde_json::from_slice(&response.body).unwrap();
        assert_schema(definition, &parsed);
        parsed
    }
}

fn seed_incident(
    tx: &Transaction<'_>,
    (org, page): (i64, i64),
    id: &str,
    created: i64,
    resolved: Option<i64>,
    published: bool,
) -> rusqlite::Result<i64> {
    let status = if resolved.is_some() {
        "resolved"
    } else {
        "investigating"
    };
    let updated = resolved.unwrap_or(created);
    let name = if published {
        "Published incident"
    } else {
        "Private draft incident"
    };
    let impact = if published { "minor" } else { "critical" };
    let row_id = tx.query_row(
        "INSERT INTO incident (org_id, page_id, public_id, name, status, impact, automatic,
                               created_at, updated_at, published_at, resolved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10) RETURNING id",
        params![
            org,
            page,
            id,
            name,
            status,
            impact,
            created,
            updated,
            published.then_some(created),
            resolved
        ],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO incident_update (org_id, incident_id, public_id, status, body_markdown, body_text, display_at)
         VALUES (?1, ?2, ?3, ?4, 'Private Markdown source', 'Public timeline copy', ?5)",
        params![org, row_id, format!("u-{id}"), status, updated],
    )?;
    Ok(row_id)
}

fn seed_maintenance(tx: &Transaction<'_>, id: i64, public_id: &str, created: i64, starts: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO fixture_window VALUES (1, 101, ?1, 'private-occurrence', ?2, ?2 + 120, 'Private scheduler rule')",
        params![id, starts],
    )?;
    tx.execute(
        "INSERT INTO maintenance_announcement (id, org_id, page_id, maintenance_id, occurrence, public_id, name,
                                               body_markdown, body_text, created_at, updated_at)
         VALUES (?1, 1, 101, ?1, 'private-occurrence', ?2, 'Public maintenance',
                 'Private maintenance Markdown', 'Public maintenance copy', ?3, ?3)",
        params![id, public_id, created],
    )?;
    tx.execute(
        "INSERT INTO maintenance_announcement_component VALUES (1, 101, ?1, 401)",
        [id],
    )?;
    Ok(())
}

fn make_router(repo: &PublicStatusRepo, clock: Arc<AtomicI64>, quota: u16) -> Router {
    let ingress = PublicIngress::new(
        vec!["198.51.100.0/24".parse().unwrap()],
        NonZeroU16::new(quota).unwrap(),
    )
    .with_clock(move || clock.load(Ordering::Relaxed));
    public_json::router(repo.clone(), ingress)
}

fn request(method: Method, host: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host)
        .extension(ConnectInfo(CLIENT.parse::<SocketAddr>().unwrap()))
        .body(Body::empty())
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

async fn send(router: &Router, req: Request<Body>) -> Response {
    let (parts, body) = router.clone().oneshot(req).await.unwrap().into_parts();
    Response {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, 3_000_000).await.unwrap().to_vec(),
    }
}

fn conditional(method: Method, host: &str, path: &str, etag: HeaderValue) -> Request<Body> {
    let mut req = request(method, host, path);
    req.headers_mut().insert(header::IF_NONE_MATCH, etag);
    req
}

#[tokio::test]
async fn domain_expiry_monitors_cannot_change_public_status() {
    let fixture = Fixture::new().await;
    let before = send(&fixture.router, request(Method::GET, PATH_HOST, SUMMARY)).await;
    assert_eq!(before.status, StatusCode::OK);
    let scope = OrgScope { org_id: 1 };
    let key = Key::from_bytes(&[7; 32]);
    let monitor = monitors::create(
        &scope,
        &fixture.store,
        &key,
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: "Registration".into(),
            description: None,
            kind: Kind::Domain(DomainSpec {
                host: "example.com".into(),
                manual_expiry: None,
                confirm_registered_domain: false,
            }),
            active: true,
            location_id: 1,
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap();
    let repo = PageRepo::new(fixture.store.clone(), key, Arc::new(TestPorts));
    let mut fields = repo.get_component(&scope, 101, 401).await.unwrap().fields;
    fields.monitor_id = Some(monitor.id);
    let actor = AuditActor::Account(1);
    for rejected in [
        repo.create_component(&scope, actor, 101, fields.clone()).await,
        repo.update_component(&scope, actor, 101, 401, fields).await,
    ] {
        assert!(matches!(rejected, Err(Error::Validation(fields)) if fields[0].field == "monitor_id"));
    }

    let after = send(&fixture.router, request(Method::GET, PATH_HOST, SUMMARY)).await;
    assert_eq!(after, before);
}

#[tokio::test]
async fn anonymous_json_and_cache_headers() {
    let fixture = Fixture::new().await;
    for (path, definition, age) in [
        (SUMMARY, "summary", 60),
        (HISTORY, "history", 300),
        (ARCHIVE, "incident_list", 60),
        (DETAIL, "incident_detail", 60),
        (EMBED, "embed_state", 60),
    ] {
        let mut get = request(Method::GET, PATH_HOST, path);
        get.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("https://reader.example.org"));
        let get = send(&fixture.router, get).await;
        let head = send(&fixture.router, request(Method::HEAD, PATH_HOST, path)).await;
        assert_eq!(get.status, StatusCode::OK);
        assert_eq!(head.status, get.status);
        assert_eq!(head.headers, get.headers);
        assert!(head.body.is_empty());
        assert_eq!(get.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            get.headers[header::CACHE_CONTROL],
            format!("public, max-age=0, s-maxage={age}")
        );
        assert_eq!(get.headers["cdn-cache-control"], format!("max-age={age}"));
        assert_eq!(get.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(!get.headers.contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
        assert!(!get.headers.contains_key(header::SET_COOKIE));
        assert_schema(definition, &serde_json::from_slice(&get.body).unwrap());
    }
    let get = send(&fixture.router, request(Method::GET, PATH_HOST, SUMMARY)).await;
    let mut credentials = request(Method::GET, PATH_HOST, SUMMARY);
    credentials
        .headers_mut()
        .insert(header::COOKIE, HeaderValue::from_static("sample=ignored"));
    credentials
        .headers_mut()
        .insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer synthetic"));
    assert_eq!(send(&fixture.router, credentials).await, get);
    let validator = HeaderValue::from_str(&format!("W/{}", get.headers[header::ETAG].to_str().unwrap())).unwrap();
    let cached = send(
        &fixture.router,
        conditional(Method::HEAD, PATH_HOST, SUMMARY, validator),
    )
    .await;
    assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    assert_eq!(cached.headers[header::ETAG], get.headers[header::ETAG]);
    assert!(cached.body.is_empty());
    let mutation = send(&fixture.router, request(Method::POST, PATH_HOST, SUMMARY)).await;
    assert_eq!(mutation.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(mutation.headers[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn projection_has_only_public_fields() {
    let fixture = Fixture::new().await;
    for (path, definition) in [
        (SUMMARY, "summary"),
        (HISTORY, "history"),
        (ARCHIVE, "incident_list"),
        (DETAIL, "incident_detail"),
        ("/p/overview/incidents/m-next.json", "incident_detail"),
        (EMBED, "embed_state"),
        ("/p/overview/components/g-services.json", "embed_state"),
    ] {
        let json = fixture.json(path, definition).await;
        let bytes = json.to_string().to_ascii_lowercase();
        for canary in [
            "private",
            "probe.example.net",
            "c-hidden",
            "g-empty",
            "c-other",
            "m-withdrawn",
        ] {
            assert!(!bytes.contains(canary), "{canary} leaked in {path}");
        }
    }
    let summary = fixture.json(SUMMARY, "summary").await;
    assert_eq!(summary["components"].as_array().unwrap().len(), 2);
    assert_eq!(summary["components"][0]["id"], "g-services");
    assert_eq!(summary["components"][1]["group_id"], "g-services");
    assert_eq!(
        summary["page"]["footer_links"],
        json!([{"label":"Support","url":"https://help.example.org/"}])
    );
    assert_eq!(summary["incidents"][0]["components"].as_array().unwrap().len(), 1);
    assert_eq!(
        summary["incidents"][0]["incident_updates"][0]["body"],
        "Public timeline copy"
    );
    let page = fixture.repo.resolve_page(PATH_HOST, Some("overview")).await.unwrap();
    let frozen = fixture.repo.snapshot_documents(&page, fixture.now()).await.unwrap();
    assert_eq!(serde_json::to_value(frozen.summary).unwrap(), summary);
    assert_eq!(
        serde_json::to_value(frozen.history).unwrap(),
        fixture.json(HISTORY, "history").await
    );
    assert_eq!(
        serde_json::to_value(frozen.incident_list).unwrap(),
        fixture.json(ARCHIVE, "incident_list").await
    );
    let updates = fixture.repo.published_updates(&page, fixture.now(), 20).await.unwrap();
    assert!(updates.iter().any(|entry| entry.event_id == "m-next"));
    assert!(updates.iter().any(|entry| entry.event_id == "i-network"));
    assert!(updates
        .iter()
        .all(|entry| !entry.event_id.contains("private") && !entry.update.body.contains("Private")));
    assert!(updates
        .windows(2)
        .all(|pair| pair[0].update.display_at >= pair[1].update.display_at));
    assert_eq!(
        fixture
            .repo
            .published_updates(&page, fixture.now(), 1)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn appearance_is_published_only_when_it_differs_from_the_default() {
    let fixture = Fixture::new().await;
    let settings = ["bar_style", "layout", "theme", "powered_by", "github_link"];
    let before = fixture.json(SUMMARY, "summary").await;
    assert!(settings.iter().all(|name| before["page"].get(name).is_none()));
    let parsed: Summary = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(parsed).unwrap(),
        before,
        "documents without the settings still parse"
    );

    fixture
        .store
        .write(|tx| {
            tx.execute(
                "UPDATE status_page SET bar_style = 'rounded', layout = 'cards', theme = 'dark', powered_by = 0,
                 github_link = 0
                 WHERE id = 101",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for path in [SUMMARY, HISTORY, ARCHIVE, DETAIL] {
        let response = send(&fixture.router, request(Method::GET, PATH_HOST, path)).await;
        let document: Value = serde_json::from_slice(&response.body).unwrap();
        let page = &document["page"];
        assert_eq!(
            settings.map(|name| page[name].clone()),
            [
                json!("rounded"),
                json!("cards"),
                json!("dark"),
                json!(false),
                json!(false)
            ],
            "{path}"
        );
    }
    let page = fixture.repo.resolve_page(PATH_HOST, Some("overview")).await.unwrap();
    let frozen = fixture.repo.snapshot_documents(&page, fixture.now()).await.unwrap();
    let frozen = serde_json::to_value(frozen.summary).unwrap();
    assert_eq!(frozen["page"]["theme"], "dark");
    let parsed: Summary = serde_json::from_value(frozen.clone()).unwrap();
    assert_eq!(serde_json::to_value(parsed).unwrap(), frozen);
}

#[tokio::test]
async fn public_not_found_is_uniform() {
    let fixture = Fixture::new().await;
    let matched = send(&fixture.router, request(Method::GET, BOUND_HOST, "/summary.json")).await;
    let summary: Value = serde_json::from_slice(&matched.body).unwrap();
    assert_schema("summary", &summary);
    assert_eq!(summary["page"]["url"], "https://bound.example.net/");
    assert_eq!(
        matched,
        send(&fixture.router, request(Method::GET, BOUND_HOST, SUMMARY)).await
    );
    assert_eq!(
        matched,
        send(&fixture.router, request(Method::GET, "BOUND.example.net:443", SUMMARY)).await
    );
    let bound = fixture.repo.resolve_page(BOUND_HOST, None).await.unwrap();
    let page = fixture.repo.resolve_page(PATH_HOST, Some("overview")).await.unwrap();
    assert_eq!(page.public_id(), "p-status");
    let etag = matched.headers[header::ETAG].clone();
    let embed_etag = send(&fixture.router, request(Method::GET, PATH_HOST, EMBED))
        .await
        .headers[header::ETAG]
        .clone();
    for method in [Method::GET, Method::HEAD] {
        let missing = send(
            &fixture.router,
            request(method.clone(), PATH_HOST, "/p/missing/summary.json"),
        )
        .await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(missing.headers["cdn-cache-control"], "no-store");
        assert!(!missing.headers.contains_key(header::ETAG));
        if method == Method::HEAD {
            assert!(missing.body.is_empty());
        }
        for (host, path) in [
            ("wrong.example.net", SUMMARY),
            ("bound.example.net:80", SUMMARY),
            (BOUND_HOST, "/p/other/summary.json"),
            (PATH_HOST, "/summary.json"),
            (PATH_HOST, "/p/work/summary.json"),
            (PATH_HOST, "/p/paused/summary.json"),
            (PATH_HOST, "/p/overview/components/api"),
            (PATH_HOST, "/p/overview/components/c-hidden.json"),
            (PATH_HOST, "/p/overview/components/c-other.json"),
            (PATH_HOST, "/p/overview/incidents/i-other.json"),
            (PATH_HOST, "/p/overview/incidents/i-private-draft.json"),
            (PATH_HOST, "/p/overview/incidents/m-withdrawn.json"),
        ] {
            for validator in [etag.clone(), HeaderValue::from_static("*")] {
                let mut req = conditional(method.clone(), host, path, validator);
                req.headers_mut()
                    .insert("x-forwarded-host", HeaderValue::from_static(PATH_HOST));
                assert_eq!(send(&fixture.router, req).await, missing, "{method} {host}{path}");
            }
        }
        let mut duplicate_host = request(method.clone(), PATH_HOST, SUMMARY);
        duplicate_host
            .headers_mut()
            .append(header::HOST, HeaderValue::from_static(BOUND_HOST));
        assert_eq!(send(&fixture.router, duplicate_host).await, missing);
    }
    fixture
        .store
        .write(|tx| {
            tx.execute_batch(
                "UPDATE fixture_host SET active = 0;
                          UPDATE page_component SET published = 0 WHERE id = 401;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        fixture.repo.history(&bound, fixture.now()).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        fixture.repo.snapshot_documents(&page, fixture.now()).await,
        Err(Error::NotFound)
    ));
    let hidden = send(&fixture.router, conditional(Method::HEAD, PATH_HOST, EMBED, embed_etag)).await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND);
    let revoked = send(
        &fixture.router,
        conditional(Method::GET, BOUND_HOST, "/summary.json", etag),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::NOT_FOUND);
    let current = fixture.repo.resolve_page(PATH_HOST, Some("overview")).await.unwrap();
    assert!(current.publication_revision() > page.publication_revision());
    let published_etag = send(&fixture.router, request(Method::GET, PATH_HOST, SUMMARY))
        .await
        .headers[header::ETAG]
        .clone();
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE organization SET suspended_at = 1 WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        fixture.repo.summary(&current, fixture.now()).await,
        Err(Error::NotFound)
    ));
    let suspended = send(
        &fixture.router,
        conditional(Method::HEAD, PATH_HOST, SUMMARY, published_etag.clone()),
    )
    .await;
    assert_eq!(suspended.status, StatusCode::NOT_FOUND);
    assert_eq!(suspended.headers[header::CACHE_CONTROL], "no-store");
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE organization SET suspended_at = NULL WHERE id = 1", [])?;
            tx.execute("UPDATE status_page SET lifecycle = 'draft' WHERE id = 101", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let revoked = send(
        &fixture.router,
        conditional(Method::GET, PATH_HOST, SUMMARY, published_etag),
    )
    .await;
    assert_eq!(revoked.status, StatusCode::NOT_FOUND);
    assert_eq!(revoked.headers[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn response_times_are_compact_and_require_a_published_opt_in() {
    let fixture = Fixture::new().await;
    let router = &fixture.router;
    let get = |path| send(router, request(Method::GET, PATH_HOST, path));
    let missing = get(RESPONSE_TIMES).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");

    let hour = clock::day_start(fixture.now());
    fixture
        .store
        .write(move |tx| {
            tx.execute_batch(
                "INSERT INTO page_component (org_id, page_id, public_id, monitor_id, name, published, public_response_times)
                 VALUES (1, 101, 'c-visible', 202, 'Visible check', 1, 0),
                        (1, 103, 'c-draft-chart', 201, 'Draft response times', 1, 1);
                 UPDATE page_component SET public_response_times = 1 WHERE id IN (401, 402, 403);",
            )?;
            tx.execute(
                "INSERT INTO stat_hourly (org_id, monitor_id, timestamp, up, ping_avg) VALUES
                 (1, 201, ?1 - 168 * 3600, 1, 999),
                 (1, 201, ?1 - 167 * 3600, 1, 14.6),
                 (1, 201, ?1 - 23 * 3600, 1, 0),
                 (1, 201, ?1 - 22 * 3600, 0, NULL),
                 (1, 201, ?1 - 21 * 3600, 1, 0.4),
                 (1, 201, ?1 + 3600, 1, 999),
                 (1, 202, ?1 - 3600, 1, 444),
                 (2, 203, ?1, 1, 555)",
                [hour],
            )?;
            tx.execute(
                "INSERT INTO stat_daily (org_id, monitor_id, timestamp, up, ping_avg) VALUES
                 (1, 201, ?1 - 90 * 86400, 1, 999),
                 (1, 201, ?1 - 89 * 86400, 1, 37.2),
                 (1, 201, ?1 + 86400, 1, 999)",
                [hour],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let live = get(RESPONSE_TIMES).await;
    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(live.headers[header::CACHE_CONTROL], "public, max-age=0, s-maxage=60");
    assert_eq!(live.headers["cdn-cache-control"], "max-age=60");
    assert_eq!(live.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert!(live.body.len() < 1_500);
    let mut hourly = vec![None; 168];
    hourly[0] = Some(15);
    hourly[146] = Some(1);
    hourly[167] = Some(25);
    let mut daily = vec![None; 90];
    daily[0] = Some(37);
    daily[89] = Some(25);
    assert_eq!(
        serde_json::from_slice::<Value>(&live.body).unwrap(),
        json!({
            "page_id": "p-status", "hourly_start": hour - 167 * 3600, "daily_start": hour - 89 * clock::DAY,
            "components": {"api": {"hourly": hourly, "daily": daily}},
        })
    );
    assert_eq!(
        live.body,
        send(router, request(Method::GET, BOUND_HOST, "/response-times.json"))
            .await
            .body
    );
    assert_eq!(
        send(router, request(Method::GET, BOUND_HOST, "/p/other/response-times.json")).await,
        missing
    );
    for path in [
        "/p/work/response-times.json",
        "/p/quiet/response-times.json",
        "/p/overview/response-times.json?range=all",
    ] {
        assert_eq!(get(path).await, missing);
    }
    let head = send(router, request(Method::HEAD, PATH_HOST, RESPONSE_TIMES)).await;
    assert_eq!(head.headers, live.headers);
    assert!(head.body.is_empty());
    let etag = live.headers[header::ETAG].clone();
    assert_eq!(
        send(
            router,
            conditional(Method::GET, PATH_HOST, RESPONSE_TIMES, etag.clone())
        )
        .await
        .status,
        StatusCode::NOT_MODIFIED
    );

    let mut summary: Value = serde_json::from_slice(&get(SUMMARY).await.body).unwrap();
    let announced = summary["page"].as_object_mut().unwrap().remove("response_times");
    assert_eq!(announced, Some(true.into()));
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE page_component SET public_response_times = 0 WHERE id = 401", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        send(router, conditional(Method::GET, PATH_HOST, RESPONSE_TIMES, etag)).await,
        missing
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&get(SUMMARY).await.body).unwrap(),
        summary
    );
}

#[tokio::test]
async fn history_uses_utc_boundaries_and_retained_statistics() {
    let fixture = Fixture::new().await;
    let day = clock::day_start(fixture.now());
    fixture
        .store
        .write(|tx| {
            tx.execute_batch(
                "DELETE FROM heartbeat WHERE monitor_id = 201;
                          DELETE FROM stat_daily WHERE monitor_id = 201;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for (time, status) in [
        (day - 3 * clock::DAY, Status::Up),
        (day - 3 * clock::DAY + 60, Status::Pending),
        (day - 600, Status::Down),
        (day - 120, Status::Down),
        (day - 60, Status::Down),
        (day, Status::Down),
        (day + 60, Status::Maintenance),
        (day + 120, Status::Down),
        (day + 180, Status::Up),
        (day + 185, Status::Pending),
        (day + 240, Status::Down),
    ] {
        fixture.beat(201, time, status).await;
    }
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "DELETE FROM heartbeat WHERE org_id = 1 AND monitor_id = 201 AND time < ?1",
                [day - 2 * clock::DAY],
            )?;
            tx.execute(
                "UPDATE stat_daily SET up = 9 WHERE org_id = 1 AND monitor_id = 201 AND timestamp = ?1",
                [day - 3 * clock::DAY],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let projected = fixture.json(HISTORY, "history").await;
    assert_eq!(projected["components"].as_array().unwrap().len(), 1);
    let series = &projected["components"][0];
    assert_eq!(series["id"], "api");
    assert!((series["uptime_percent"].as_f64().unwrap() - 10.0 / 18.0 * 100.0).abs() < 1e-10);
    let days = series["days"].as_array().unwrap();
    let first = day - 89 * clock::DAY;
    for (idx, entry) in days.iter().enumerate() {
        assert_eq!(entry["date"], clock::date(first + idx as i64 * clock::DAY));
    }
    assert_eq!(days[86]["uptime_percent"], 90.0);
    assert!(days[86]["downtime_minutes"].is_null());
    assert!(days[87]["uptime_percent"].is_null());
    assert!(days[87]["downtime_minutes"].is_null());
    assert_eq!(days[87]["status"], "unknown");
    assert_eq!(days[88]["downtime_minutes"], 2);
    assert_eq!(days[89]["downtime_minutes"], 3);
    assert_eq!(days[89]["uptime_percent"], 20.0);
    for index in [88, 89] {
        assert!(days[index]["incidents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["id"] == "i-previous"));
    }
    assert!(days[89]["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|event| event["id"] != "m-next"));
    assert_eq!(
        projected["page"]["updated_at"].as_str().unwrap()[..10],
        days[89]["date"].as_str().unwrap()[..]
    );
    let embed = fixture.json(EMBED, "embed_state").await;
    assert_eq!(embed["uptime_percent"], series["uptime_percent"]);
    assert!(embed["response_time_ms"].is_null());
}

#[tokio::test]
async fn banner_state_precedence_and_future_maintenance() {
    let fixture = Fixture::new().await;
    let now = fixture.now();
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE incident SET impact = 'none' WHERE public_id = 'i-network'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let summary = fixture.json(SUMMARY, "summary").await;
    assert_eq!(summary["status"]["indicator"], "none");
    assert_eq!(summary["scheduled_maintenances"][0]["status"], "scheduled");
    assert_eq!(summary["components"][0]["status"], "operational");
    assert_eq!(summary["components"][1]["status"], "operational");
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE page_component SET latency_threshold_ms = 24 WHERE id = 401", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(fixture.json(SUMMARY, "summary").await["status"]["indicator"], "minor");
    fixture
        .store
        .write(|tx| {
            tx.execute_batch(
                "UPDATE incident_component SET override_state = 'partial_outage' WHERE incident_id =
                (SELECT id FROM incident WHERE public_id = 'i-network') AND component_id = 401;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(fixture.json(SUMMARY, "summary").await["status"]["indicator"], "major");
    fixture
        .store
        .write(|tx| {
            tx.execute(
                "UPDATE page_component SET operator_override = 'operational' WHERE id = 401",
                [],
            )?;
            tx.execute(
                "UPDATE incident SET impact = 'critical' WHERE public_id = 'i-network'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let summary = fixture.json(SUMMARY, "summary").await;
    assert_eq!(summary["components"][1]["status"], "operational");
    assert_eq!(summary["status"]["indicator"], "critical");
    fixture
        .store
        .write(|tx| {
            tx.execute_batch(
                "UPDATE incident SET impact = 'none' WHERE public_id = 'i-network';
             UPDATE incident_component SET override_state = NULL WHERE incident_id IN
                 (SELECT id FROM incident WHERE published_at IS NOT NULL);
             UPDATE page_component SET operator_override = NULL, latency_threshold_ms = NULL WHERE id = 401;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    fixture.clock.store(now + 100, Ordering::Relaxed);
    let delayed = fixture.json(EMBED, "embed_state").await;
    assert_eq!(delayed["status"], "operational");
    assert_eq!(delayed["data_delayed"], true);
    fixture.clock.store(now + 590, Ordering::Relaxed);
    assert_eq!(fixture.json(SUMMARY, "summary").await["status"]["indicator"], "unknown");
    fixture.clock.store(now + 600, Ordering::Relaxed);
    let active = fixture.json(SUMMARY, "summary").await;
    assert_eq!(active["status"]["indicator"], "maintenance");
    assert_eq!(active["scheduled_maintenances"][0]["status"], "in_progress");
    assert_eq!(
        active["scheduled_maintenances"][0]["incident_updates"][0]["status"],
        "in_progress"
    );
}

#[tokio::test]
async fn published_monitor_group_uses_effective_child_state() {
    let fixture = Fixture::new().await;
    fixture.store.write(|tx| {
        tx.execute_batch(
            "INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval,
                                 retry_interval, max_retries, timeout, resend_interval, upside_down, expiry_notification)
                 VALUES (204, 1, 'Private monitor group', 1, 1, 'group', X'00', 60, 60, 0, 10, 0, 0, 0);
             UPDATE monitor SET parent = 204 WHERE org_id = 1 AND id IN (201, 202);
             INSERT INTO page_component (org_id, page_id, public_id, monitor_id, name, published)
                 VALUES (1, 101, 'c-rollup', 204, 'Combined checks', 1);",
        )?;
        Ok(())
    }).await.unwrap();
    let embed = "/p/overview/components/c-rollup.json";
    let group = fixture.json(embed, "embed_state").await;
    assert_eq!(group["status"], "partial_outage");
    assert_eq!(group["name"], "Combined checks");
    assert!(group["uptime_percent"].is_null());
    assert!(group["response_time_ms"].is_null());
    assert_eq!(fixture.json(SUMMARY, "summary").await["status"]["indicator"], "major");
    fixture.beat(201, fixture.now() - 1, Status::Down).await;
    assert_eq!(fixture.json(embed, "embed_state").await["status"], "major_outage");
    assert_eq!(
        fixture.json(SUMMARY, "summary").await["status"]["indicator"],
        "critical"
    );
    fixture.beat(201, fixture.now(), Status::Maintenance).await;
    fixture.beat(202, fixture.now(), Status::Maintenance).await;
    assert_eq!(fixture.json(embed, "embed_state").await["status"], "under_maintenance");
}

#[tokio::test]
async fn incident_paging_is_stable_at_equal_timestamps() {
    let fixture = Fixture::new().await;
    let now = fixture.now();
    let event_time = now - clock::DAY;
    fixture
        .store
        .write(move |tx| {
            tx.execute_batch(
                "DELETE FROM incident WHERE page_id = 101;
                          DELETE FROM maintenance_announcement;
                          DELETE FROM fixture_window;",
            )?;
            for number in 0..43 {
                seed_incident(
                    tx,
                    (1, 101),
                    &format!("i-{number:02}"),
                    event_time,
                    Some(event_time + 37),
                    true,
                )?;
            }
            seed_incident(
                tx,
                (1, 101),
                "i-november",
                now - 20 * clock::DAY,
                Some(now - 19 * clock::DAY),
                true,
            )?;
            seed_maintenance(tx, 501, "m-mixed", event_time - 200, event_time)?;
            Ok(())
        })
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut path = format!("{ARCHIVE}?month=2026-12");
    for len in [20, 20, 4] {
        let page = fixture.json(&path, "incident_list").await;
        let mut ids: Vec<_> = page["incidents"]
            .as_array()
            .unwrap()
            .iter()
            .chain(page["scheduled_maintenances"].as_array().unwrap())
            .map(|event| event["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), len);
        ids.sort_unstable_by(|a, b| b.cmp(a));
        seen.extend(ids.into_iter().map(str::to_owned));
        if let Some(cursor) = page["next_cursor"].as_str() {
            path = format!("{ARCHIVE}?month=2026-12&cursor={cursor}");
            for bad_path in [
                format!("{ARCHIVE}?month=2026-11&cursor={cursor}"),
                format!("/p/other/incidents.json?month=2026-12&cursor={cursor}"),
                format!("{ARCHIVE}?cursor={cursor}"),
            ] {
                assert_eq!(
                    send(&fixture.router, request(Method::GET, PATH_HOST, &bad_path))
                        .await
                        .status,
                    StatusCode::NOT_FOUND
                );
            }
        } else {
            assert_eq!(len, 4);
        }
    }
    let expected: Vec<_> = std::iter::once("m-mixed".to_owned())
        .chain((0..43).rev().map(|n| format!("i-{n:02}")))
        .collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn unlisted_stays_out_of_index() {
    let fixture = Fixture::new().await;
    let public = send(&fixture.router, request(Method::GET, PATH_HOST, SUMMARY)).await;
    assert!(!public.headers.contains_key("x-robots-tag"));
    for (file, schema) in [
        ("summary.json", "summary"),
        ("history.json", "history"),
        ("incidents.json", "incident_list"),
        ("incidents/i-quiet.json", "incident_detail"),
        ("components/c-quiet.json", "embed_state"),
    ] {
        let path = format!("/p/quiet/{file}");
        let get = send(&fixture.router, request(Method::GET, PATH_HOST, &path)).await;
        assert_eq!(get.status, StatusCode::OK);
        assert_eq!(get.headers["x-robots-tag"], "noindex, nofollow");
        assert_schema(schema, &serde_json::from_slice(&get.body).unwrap());
        let head = send(
            &fixture.router,
            conditional(Method::HEAD, PATH_HOST, &path, get.headers[header::ETAG].clone()),
        )
        .await;
        assert_eq!(head.status, StatusCode::NOT_MODIFIED);
        assert_eq!(head.headers["x-robots-tag"], "noindex, nofollow");
    }
}

#[tokio::test]
async fn public_client_rate_limit_is_enforced() {
    let fixture = Fixture::new().await;
    let app = make_router(&fixture.repo, fixture.clock.clone(), 2);
    let get = send(&app, request(Method::GET, PATH_HOST, SUMMARY)).await;
    assert_eq!(get.status, StatusCode::OK);
    let head = conditional(Method::HEAD, PATH_HOST, SUMMARY, get.headers[header::ETAG].clone());
    assert_eq!(send(&app, head).await.status, StatusCode::NOT_MODIFIED);
    let mut spoof = request(Method::GET, PATH_HOST, EMBED);
    spoof
        .headers_mut()
        .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
    let limited = send(&app, spoof).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        limited.headers[header::RETRY_AFTER],
        (60 - fixture.now().rem_euclid(60)).to_string()
    );

    for (chain, status) in [
        ("203.0.113.20, 192.0.2.10, 198.51.100.11", StatusCode::TOO_MANY_REQUESTS),
        ("203.0.113.20, 192.0.2.11, 198.51.100.11", StatusCode::OK),
    ] {
        let mut req = request(Method::GET, PATH_HOST, SUMMARY);
        req.extensions_mut()
            .insert(ConnectInfo(PROXY.parse::<SocketAddr>().unwrap()));
        req.headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static(chain));
        assert_eq!(send(&app, req).await.status, status);
    }
    fixture.clock.fetch_add(60, Ordering::Relaxed);
    assert_eq!(
        send(&app, request(Method::GET, PATH_HOST, SUMMARY)).await.status,
        StatusCode::OK
    );
}
