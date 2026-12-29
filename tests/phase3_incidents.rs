use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::{response::Response, Router};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use tower::ServiceExt;
use twt_status::{clock, error};

use twt_status::http::manage_incidents;
use twt_status::store::{incidents, OrgScope, Store};

use error::{Error, Result};
use incidents::{
    Actor, AuditEvent, AuditSink, Authority, BeatStatus, Component, DraftObserver, Grant, ImportantBeat,
    ImportantBeatSource, IncidentQuery, IncidentRepo, MaintenanceSource, MaintenanceTarget, PageCatalog, Ports,
    SnapshotSink, Window,
};
use manage_incidents::Identity;

const API: &str = "/api/v1/incidents";
const ANNOUNCEMENTS: &str = "/api/v1/maintenances/1/announcements";

const FIXTURE_SCHEMA: &str = "
    CREATE TABLE recorded_audit (
        org_id INTEGER NOT NULL REFERENCES organization(id),
        action TEXT NOT NULL, actor TEXT, resource_id INTEGER NOT NULL
    );
    CREATE TABLE scheduler_window (
        org_id INTEGER NOT NULL, rule_id INTEGER NOT NULL, occurrence TEXT NOT NULL, page_id INTEGER NOT NULL,
        starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL, private_rule TEXT NOT NULL,
        PRIMARY KEY (org_id, rule_id, occurrence)
    );
    INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other organisation', 0);
    INSERT INTO status_page (org_id, id, slug, lifecycle, visibility, title, description, locale, footer_links) VALUES
        (1, 101, 'first', 'published', 'public', '', '', 'en', '[]'),
        (1, 102, 'second', 'published', 'public', '', '', 'en', '[]'),
        (2, 103, 'other', 'published', 'public', '', '', 'en', '[]'),
        (1, 104, 'draft', 'draft', 'public', '', '', 'en', '[]');
    INSERT INTO monitor (
        id, org_id, name, active, location_id, kind, spec, interval, retry_interval, max_retries, timeout,
        resend_interval, upside_down, expiry_notification
    ) VALUES
        (301, 1, 'private monitor label', 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0),
        (302, 2, 'other private monitor label', 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0);
    INSERT INTO page_component (org_id, page_id, id, monitor_id, public_id, published) VALUES
        (1, 101, 201, 301, 'api', 1), (1, 102, 202, 301, 'secondary', 1),
        (2, 103, 203, 302, 'other-api', 1), (1, 101, 204, 301, 'hidden', 0),
        (1, 104, 205, 301, 'draft-component', 1);
";

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    repo: IncidentRepo,
    ports: Ports,
    snapshots: Arc<FakeSnapshot>,
    app: Router,
    org: OrgScope,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let store = Store::open(&data_dir).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(FIXTURE_SCHEMA)?;
                Ok(())
            })
            .await
            .unwrap();
        let org = store.organization("default").await.unwrap();
        let snapshots = Arc::new(FakeSnapshot {
            path: data_dir.join("status-page.sqlite3"),
            calls: Mutex::default(),
        });
        let ports = Ports {
            pages: Arc::new(FakePages),
            audit: Arc::new(FakeAudit),
            snapshots: snapshots.clone(),
            maintenance: Arc::new(FakeMaintenance),
        };
        let repo = IncidentRepo::new(store.clone(), ports.clone());
        let app = manage_incidents::router(repo.clone()).layer(middleware::from_fn(fake_identity));
        Self {
            dir,
            store,
            repo,
            ports,
            snapshots,
            app,
            org,
        }
    }

    async fn request(
        &self,
        method: Method,
        uri: &str,
        identity: &str,
        key: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        req = match identity {
            "" => req,
            "editor" => req
                .header("cookie", "session=fixture-editor")
                .header("x-csrf-token", "fixture-proof"),
            "missing-csrf" => req.header("cookie", "session=fixture-editor"),
            "viewer" => req
                .header("cookie", "session=fixture-viewer")
                .header("x-csrf-token", "fixture-proof"),
            grant => req.header("authorization", format!("Bearer {grant}")),
        };
        if let Some(key) = key {
            req = req.header("idempotency-key", key);
        }
        let response = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let code = response.status();
        if code.is_client_error() {
            assert_eq!(response.headers()["content-type"], "application/problem+json");
        }
        if code == StatusCode::UNAUTHORIZED {
            assert_eq!(response.headers()["www-authenticate"], "Bearer");
        }
        let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
        (code, serde_json::from_slice(&bytes).unwrap())
    }

    async fn create(&self, input: Value) -> i64 {
        let (status, record) = self.request(Method::POST, API, "writer", None, input).await;
        assert_eq!(status, StatusCode::CREATED, "{record}");
        record["id"].as_i64().unwrap()
    }

    async fn beat(&self, uuid: &'static str, monitor_id: i64, time: i64, status: i64, important: bool) {
        self.store
            .write(move |tx| {
                let org_id = if monitor_id == 302 { 2 } else { 1 };
                tx.execute(
                    "INSERT INTO heartbeat (uuid, org_id, monitor_id, time, status, msg, important, duration_s, retries)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'private probe response', ?6, 60, 0)",
                    params![uuid, org_id, monitor_id, time, status, important],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn public_incidents(&self, page_id: i64) -> Vec<incidents::PublishedIncident> {
        let repo = self.repo.clone();
        let org = self.org;
        self.store
            .read(move |conn| repo.published_incidents_in(&org, conn, page_id, IncidentQuery::Active, 10))
            .await
            .unwrap()
    }

    async fn page_revision(&self, page: i64) -> i64 {
        let scope = self.org;
        self.store
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT revision FROM status_page WHERE org_id = ?1 AND id = ?2",
                    params![scope.org_id, page],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn counts(&self) -> (i64, i64, i64) {
        self.store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT count(*) FROM incident), (SELECT count(*) FROM incident_update),
                            (SELECT count(*) FROM recorded_audit)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

async fn fake_identity(mut req: Request, next: Next) -> Response {
    let headers = req.headers();
    let identity = match headers.get("authorization").and_then(|value| value.to_str().ok()) {
        Some("Bearer writer") => Some((1, "writer", Authority::Bearer(Grant::Write))),
        Some("Bearer other-writer") => Some((2, "other-writer", Authority::Bearer(Grant::Write))),
        Some("Bearer read-only") => Some((1, "read-only", Authority::Bearer(Grant::Read))),
        Some("Bearer push-only") => Some((1, "push-only", Authority::Bearer(Grant::Denied))),
        Some("Bearer wrong-page") => Some((1, "wrong-page", Authority::Bearer(Grant::Pages(vec![102])))),
        Some("Bearer page-writer") => Some((1, "page-writer", Authority::Bearer(Grant::Pages(vec![101])))),
        _ => {
            let csrf_verified = headers
                .get("x-csrf-token")
                .is_some_and(|value| value == "fixture-proof");
            match headers.get("cookie").and_then(|value| value.to_str().ok()) {
                Some("session=fixture-editor") => Some((
                    1,
                    "editor",
                    Authority::Session {
                        can_edit: true,
                        csrf_verified,
                    },
                )),
                Some("session=fixture-viewer") => Some((
                    1,
                    "viewer",
                    Authority::Session {
                        can_edit: false,
                        csrf_verified,
                    },
                )),
                _ => None,
            }
        }
    };
    if let Some((org_id, id, authority)) = identity {
        req.extensions_mut().insert(Identity {
            scope: OrgScope { org_id },
            now: twt_status::clock::now(),
            actor: Actor {
                id: id.into(),
                authority,
            },
        });
    }
    next.run(req).await
}

struct FakePages;
impl PageCatalog for FakePages {
    fn published(&self, scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool> {
        conn.query_row(
            "SELECT status_page.lifecycle = 'published' FROM status_page JOIN organization ON organization.id = status_page.org_id
             WHERE org_id = ?1 AND status_page.id = ?2 AND suspended_at IS NULL",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)
    }

    fn component(&self, scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<Component> {
        conn.query_row(
            "SELECT monitor_id, public_id, published FROM page_component
             WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
            params![scope.org_id, page_id, id],
            |row| {
                Ok(Component {
                    monitor_id: row.get(0)?,
                    public_id: row.get(1)?,
                    published: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::NotFound)
    }
}

struct FakeAudit;
impl AuditSink for FakeAudit {
    fn record(&self, scope: &OrgScope, tx: &Transaction<'_>, event: AuditEvent<'_>) -> Result<()> {
        tx.execute(
            "INSERT INTO recorded_audit (org_id, action, actor, resource_id) VALUES (?1, ?2, ?3, ?4)",
            params![scope.org_id, event.action, event.actor, event.resource_id],
        )?;
        Ok(())
    }
}

struct FakeSnapshot {
    path: PathBuf,
    calls: Mutex<Vec<(i64, i64)>>,
}
impl SnapshotSink for FakeSnapshot {
    fn mark_dirty_in(&self, scope: &OrgScope, tx: &Transaction<'_>, page_id: i64) -> Result<i64> {
        Ok(tx.query_row(
            "UPDATE status_page SET revision = revision + 1 WHERE org_id = ?1 AND id = ?2 RETURNING revision",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?)
    }

    fn refresh_after_commit(&self, scope: &OrgScope, page_id: i64, revision: i64) {
        let conn = Connection::open(&self.path).unwrap();
        let committed: i64 = conn
            .query_row(
                "SELECT revision FROM status_page WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, page_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(committed >= revision);
        self.calls.lock().unwrap().push((page_id, revision));
    }
}

struct FakeMaintenance;
impl MaintenanceSource for FakeMaintenance {
    fn occurrence(&self, scope: &OrgScope, conn: &Connection, target: MaintenanceTarget<'_>) -> Result<Window> {
        if target.monitor_ids.iter().any(|id| *id != 301) {
            return Err(Error::NotFound);
        }
        conn.query_row(
            "SELECT starts_at, ends_at FROM scheduler_window
             WHERE org_id = ?1 AND rule_id = ?2 AND occurrence = ?3 AND page_id = ?4",
            params![scope.org_id, target.maintenance_id, target.occurrence, target.page_id],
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

struct SeededBeats;
impl ImportantBeatSource for SeededBeats {
    fn read_after(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        monitor_id: i64,
        after: i64,
        limit: u16,
    ) -> Result<Vec<ImportantBeat>> {
        let mut statement = conn.prepare(
            "SELECT rowid, uuid, time, status FROM heartbeat
             WHERE org_id = ?1 AND monitor_id = ?2 AND important = 1 AND rowid > ?3 ORDER BY rowid LIMIT ?4",
        )?;
        let rows = statement.query_map(params![scope.org_id, monitor_id, after, limit], |row| {
            let status = match row.get::<_, i64>(3)? {
                0 => BeatStatus::Down,
                1 => BeatStatus::Up,
                2 => BeatStatus::Pending,
                3 => BeatStatus::Maintenance,
                _ => unreachable!("fixture status"),
            };
            Ok(ImportantBeat {
                position: row.get(0)?,
                identity: row.get(1)?,
                time: row.get(2)?,
                status,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn incident(page_id: i64, component: i64) -> Value {
    json!({
        "page_id": page_id, "name": "API availability", "impact": "major",
        "body_markdown": "We are investigating.",
        "components": [{ "id": component, "override_state": "major_outage" }]
    })
}

#[tokio::test]
async fn incident_list_pages_through_the_selected_organisation_and_phase() {
    let db = Fixture::new().await;
    let first_draft = db.create(incident(101, 201)).await;
    let second_draft = db.create(incident(102, 202)).await;
    let active = db.create(incident(102, 202)).await;
    let resolved = db.create(incident(101, 201)).await;
    for id in [active, resolved] {
        let (status, problem) = db
            .request(
                Method::POST,
                &format!("{API}/{id}/publish"),
                "writer",
                None,
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{problem}");
    }
    let (status, problem) = db
        .request(
            Method::POST,
            &format!("{API}/{resolved}/resolve"),
            "writer",
            None,
            json!({"body_markdown": "Service restored."}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{problem}");
    let (status, problem) = db
        .request(Method::POST, API, "other-writer", None, incident(103, 203))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{problem}");

    let ids = |page: Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["id"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    for (query, expected) in [
        (String::new(), vec![resolved, active, second_draft, first_draft]),
        ("?phase=active".into(), vec![active]),
        ("?phase=resolved".into(), vec![resolved]),
        (
            format!("?phase=drafts&limit=1&cursor={second_draft}"),
            vec![first_draft],
        ),
    ] {
        let (status, page) = db
            .request(Method::GET, &format!("{API}{query}"), "read-only", None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(ids(page), expected, "{query}");
    }
    let (status, page) = db
        .request(
            Method::GET,
            &format!("{API}?phase=drafts&limit=1"),
            "read-only",
            None,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["next_cursor"], second_draft);
    assert_eq!(ids(page), [second_draft]);

    let (status, problem) = db.request(Method::GET, API, "page-writer", None, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(problem["code"], "forbidden");
    let (status, page) = db
        .request(
            Method::GET,
            &format!("{API}?page_id=101&phase=drafts"),
            "page-writer",
            None,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(ids(page), [first_draft]);
    for query in ["phase=unknown", "phase=drafts&phase=active"] {
        let (status, problem) = db
            .request(Method::GET, &format!("{API}?{query}"), "read-only", None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(problem["code"], "invalid_page_query");
    }
}

#[tokio::test]
async fn incident_writes_require_scope_and_csrf() {
    let db = Fixture::new().await;
    for (actor, status, code) in [
        ("", StatusCode::UNAUTHORIZED, "unauthorized"),
        ("viewer", StatusCode::FORBIDDEN, "forbidden"),
        ("missing-csrf", StatusCode::FORBIDDEN, "forbidden"),
        ("read-only", StatusCode::FORBIDDEN, "forbidden"),
        ("push-only", StatusCode::FORBIDDEN, "forbidden"),
        ("wrong-page", StatusCode::NOT_FOUND, "not_found"),
        ("other-writer", StatusCode::NOT_FOUND, "not_found"),
    ] {
        let (actual, problem) = db.request(Method::POST, API, actor, None, incident(101, 201)).await;
        assert_eq!(actual, status, "{actor}");
        assert_eq!(problem["code"], code, "{actor}");
    }
    for (page, component) in [(101, 202), (101, 203), (103, 203)] {
        assert_eq!(
            db.request(Method::POST, API, "writer", None, incident(page, component))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(db.counts().await, (0, 0, 0));

    let id = db.create(incident(101, 201)).await;
    for action in ["updates", "resolve", "publish"] {
        let uri = format!("{API}/{id}/{action}");
        assert_eq!(
            db.request(Method::POST, &uri, "", None, json!({})).await.0,
            StatusCode::UNAUTHORIZED,
        );
        for actor in ["other-writer", "wrong-page"] {
            let body = if action == "updates" {
                json!({"status": "identified", "body_markdown": "We found the issue."})
            } else {
                json!({"body_markdown": "The incident is over."})
            };
            assert_eq!(
                db.request(Method::POST, &uri, actor, None, body).await.0,
                StatusCode::NOT_FOUND
            );
        }
    }
    assert_eq!(db.counts().await, (1, 1, 1));
    assert_eq!(
        db.request(
            Method::POST,
            &format!("{API}/{id}/publish"),
            "page-writer",
            None,
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn automatic_draft_requires_confirmation() {
    let db = Fixture::new().await;
    let revision = db.page_revision(101).await;
    db.beat("other-down", 302, 90, 0, true).await;
    db.beat("episode-start", 301, 100, 0, true).await;
    db.beat("down-repeat", 301, 110, 0, false).await;
    db.beat("down-retry", 301, 120, 0, true).await;
    let observer = DraftObserver::new(db.repo.clone(), Arc::new(SeededBeats));
    let disabled = DraftObserver::new(db.repo.clone(), Arc::new(SeededBeats)).with_enabled(false);
    assert_eq!(disabled.reconcile(&db.org, 101, 201, 5).await.unwrap(), 0);
    assert_eq!(observer.reconcile(&db.org, 101, 204, 5).await.unwrap(), 0);
    assert_eq!(observer.reconcile(&db.org, 104, 205, 5).await.unwrap(), 0);
    assert_eq!(observer.reconcile(&db.org, 101, 201, 1).await.unwrap(), 1);
    let reopened_store = Store::open(&db.dir.path().join("data")).await.unwrap();
    let reopened_repo = IncidentRepo::new(reopened_store, db.ports.clone());
    let restarted = DraftObserver::new(reopened_repo, Arc::new(SeededBeats));
    assert_eq!(restarted.reconcile(&db.org, 101, 201, 1).await.unwrap(), 0);
    assert_eq!(observer.reconcile(&db.org, 101, 201, 5).await.unwrap(), 0);
    db.store
        .write(|tx| {
            tx.execute(
                "DELETE FROM incident_observer WHERE org_id = 1 AND page_id = 101 AND component_id = 201",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(restarted.reconcile(&db.org, 101, 201, 5).await.unwrap(), 0);
    assert_eq!(db.counts().await, (1, 1, 1));
    assert!(db.public_incidents(101).await.is_empty());
    assert!(db.snapshots.calls.lock().unwrap().is_empty());

    let (_, drafts) = db
        .request(Method::GET, &format!("{API}?page_id=101"), "editor", None, Value::Null)
        .await;
    let draft = &drafts["items"][0];
    assert_eq!(draft["automatic"], true);
    let publish = format!("{API}/{}/publish", draft["id"]);
    assert_eq!(
        db.request(Method::POST, &publish, "writer", None, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(db.public_incidents(101).await.is_empty());
    assert_eq!(
        db.request(Method::POST, &publish, "editor", None, Value::Null).await.0,
        StatusCode::OK
    );
    let visible = db.public_incidents(101).await;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].component_ids, ["api"]);
    assert!(!format!("{visible:?}").contains("private"));
    assert_eq!(*db.snapshots.calls.lock().unwrap(), [(101, revision + 1)]);

    db.beat("recovered", 301, 130, 1, true).await;
    db.beat("new-episode", 301, 140, 0, true).await;
    db.store
        .write(|tx| {
            tx.execute("UPDATE status_page SET locale = 'fr' WHERE org_id = 1 AND id = 101", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(restarted.reconcile(&db.org, 101, 201, 5).await.unwrap(), 1);
    assert_eq!(db.public_incidents(101).await.len(), 1);
    let drafts = db
        .store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT i.name, u.body_text FROM incident i JOIN incident_update u
                 ON u.org_id = i.org_id AND u.incident_id = i.id
                 WHERE i.org_id = 1 AND i.page_id = 101 AND i.automatic = 1 ORDER BY i.id",
            )?;
            let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        drafts,
        [
            (
                "Service disruption".into(),
                "We are investigating a service disruption.".into()
            ),
            (
                "Perturbation du service".into(),
                "Nous enquêtons sur une perturbation du service.".into()
            ),
        ]
    );
}

#[tokio::test]
async fn resolve_clears_only_its_override() {
    let db = Fixture::new().await;
    let revision = db.page_revision(101).await;
    let a = db.create(incident(101, 201)).await;
    let b = db.create(incident(101, 201)).await;
    for id in [a, b] {
        assert_eq!(
            db.request(
                Method::POST,
                &format!("{API}/{id}/publish"),
                "editor",
                None,
                Value::Null
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    db.store.write(|tx| {
        tx.execute("UPDATE page_component SET operator_override = 'operational' WHERE org_id = 1 AND page_id = 101 AND id = 201", [])?;
        Ok(())
    }).await.unwrap();
    let body = json!({"body_markdown": "Service has recovered."});
    assert_eq!(
        db.request(
            Method::POST,
            &format!("{API}/{a}/resolve"),
            "editor",
            Some("resolution"),
            body.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, problem) = db
        .request(
            Method::POST,
            &format!("{API}/{a}/updates"),
            "editor",
            None,
            json!({"status": "identified", "body_markdown": "A late update"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["code"], "validation_failed");
    assert_eq!(problem["errors"][0]["field"], "status");
    let repo = db.repo.clone();
    let org = db.org;
    let (active, operator, archived) = db
        .store
        .read(move |conn| {
            let active = repo.active_overrides_in(&org, conn, 101)?;
            let operator: String = conn.query_row(
                "SELECT operator_override FROM page_component WHERE org_id = 1 AND page_id = 101 AND id = 201",
                [],
                |row| row.get(0),
            )?;
            let archived = repo.published_incidents_in(
                &org,
                conn,
                101,
                IncidentQuery::Resolved {
                    window: None,
                    before: None,
                },
                10,
            )?;
            Ok((active, operator, archived))
        })
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].incident_id, b);
    assert_eq!(operator, "operational");
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].updates[0].status, incidents::IncidentStatus::Resolved);
    assert_eq!(archived[0].updates[0].body, "Service has recovered.");
    assert_eq!(
        *db.snapshots.calls.lock().unwrap(),
        [(101, revision + 1), (101, revision + 2), (101, revision + 4)]
    );
}

#[tokio::test]
async fn incident_write_retry_is_idempotent() {
    let db = Fixture::new().await;
    let revision = db.page_revision(101).await;
    let input = incident(101, 201);
    let (first, replay) = tokio::join!(
        db.request(Method::POST, API, "writer", Some("fixture-request"), input.clone()),
        db.request(Method::POST, API, "writer", Some("fixture-request"), input.clone()),
    );
    assert_eq!(first.0, StatusCode::CREATED);
    assert_eq!(first, replay);
    let mut different = input;
    different["name"] = json!("Another title");
    let (status, problem) = db
        .request(Method::POST, API, "writer", Some("fixture-request"), different)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["code"], "idempotency_conflict");
    assert_eq!(problem["title"], "Idempotency key already used with different data");
    assert_eq!(db.counts().await, (1, 1, 1));
    let publish = format!("{API}/{}/publish", first.1["id"]);
    for _ in 0..2 {
        assert_eq!(
            db.request(Method::POST, &publish, "writer", Some("fixture-request"), Value::Null)
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(db.counts().await, (1, 1, 2));
    assert_eq!(*db.snapshots.calls.lock().unwrap(), [(101, revision + 1)]);
}

#[tokio::test]
async fn maintenance_occurrence_matches_phase2_window() {
    let db = Fixture::new().await;
    let occurrences = [
        ("before-gap", "2026-03-22T01:30:00Z"),
        ("after-gap", "2026-04-05T00:30:00Z"),
        ("fold-earlier", "2026-10-25T00:30:00Z"),
    ];
    // These are already resolved scheduler occurrences: the spring gap is absent and the fall fold uses its first hour.
    db.store
        .write(move |tx| {
            for (key, timestamp) in occurrences {
                let from = clock::parse_stamp(timestamp).unwrap();
                tx.execute(
                    "INSERT INTO scheduler_window VALUES (1, 1, ?1, 101, ?2, ?3, 'private recurrence pattern')",
                    params![key, from, from + 3600],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut ids = Vec::new();
    for (key, _) in occurrences {
        let data = json!({
            "page_id": 101, "occurrence": key, "name": "Platform maintenance",
            "body_markdown": "We are updating the platform.", "component_ids": [201]
        });
        assert_eq!(
            db.request(Method::POST, ANNOUNCEMENTS, "", None, data.clone()).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            db.request(Method::POST, ANNOUNCEMENTS, "other-writer", None, data.clone())
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (status, announcement) = db.request(Method::POST, ANNOUNCEMENTS, "page-writer", None, data).await;
        assert_eq!(status, StatusCode::OK, "{announcement}");
        ids.push(announcement["public_id"].as_str().unwrap().to_owned());
    }
    let missing = json!({"page_id": 101, "occurrence": "spring-gap", "name": "Unavailable window",
        "body_markdown": "Public notice", "component_ids": [201]});
    assert_eq!(
        db.request(Method::POST, ANNOUNCEMENTS, "editor", None, missing).await.0,
        StatusCode::NOT_FOUND
    );

    let read = async |now: i64| {
        let repo = db.repo.clone();
        let org = db.org;
        db.store
            .read(move |conn| {
                repo.published_maintenances_in(
                    &org,
                    conn,
                    101,
                    Window {
                        starts_at: 0,
                        ends_at: i64::MAX,
                    },
                    now,
                )
            })
            .await
            .unwrap()
    };
    let latest = clock::parse_stamp(occurrences[2].1).unwrap();
    let scheduled = read(latest - 1).await;
    assert_eq!(scheduled.len(), 3);
    for ((key, time), public_id) in occurrences.into_iter().zip(&ids) {
        let event = scheduled.iter().find(|event| &event.public_id == public_id).unwrap();
        assert_eq!(event.window.starts_at, clock::parse_stamp(time).unwrap(), "{key}");
        assert_eq!(event.window.ends_at - event.window.starts_at, 3600);
        assert_eq!(event.component_ids, ["api"]);
        assert_eq!(event.name, "Platform maintenance");
        assert!(!format!("{event:?}").contains("private"));
    }
    let status = |events: &[incidents::PublishedMaintenance]| {
        events.iter().find(|event| event.public_id == ids[2]).unwrap().status
    };
    assert_eq!(status(&scheduled), incidents::MaintenanceStatus::Scheduled);
    assert_eq!(status(&read(latest).await), incidents::MaintenanceStatus::InProgress);
    db.store
        .write(move |tx| {
            tx.execute(
                "UPDATE scheduler_window SET ends_at = ?1 WHERE org_id = 1 AND occurrence = 'fold-earlier'",
                [latest + 10],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        status(&read(latest + 10).await),
        incidents::MaintenanceStatus::Completed
    );
}

#[tokio::test]
async fn incident_publication_has_no_private_markdown() {
    let db = Fixture::new().await;
    let revision = db.page_revision(101).await;
    let md = concat!(
        "We **identified** a [network issue]( <https://example.net/target)> \"private-title\").\n\n",
        "<!-- private comment -->\n\n",
        "1. [reference]: https://example.net/private-reference\n    \"private reference title\"\n\n",
        "<script>\n\n</scripture>\n\nprivate script body\n</script>"
    );
    let mut input = incident(101, 201);
    input["body_markdown"] = json!(md);
    let id = db.create(input).await;
    assert!(db.public_incidents(101).await.is_empty());
    assert_eq!(
        db.request(
            Method::POST,
            &format!("{API}/{id}/publish"),
            "editor",
            None,
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, admin) = db
        .request(Method::GET, &format!("{API}/{id}/updates"), "viewer", None, Value::Null)
        .await;
    assert_eq!(admin["items"][0]["body_markdown"], md);
    let visible = db.public_incidents(101).await;
    assert_eq!(
        visible[0].updates[0].body,
        "We identified a network issue (https://example.net/target))."
    );
    let public_id = visible[0].public_id.clone();

    let update = json!({"status": "identified", "body_markdown": "The fix **is ready**."});
    assert_eq!(
        db.request(
            Method::POST,
            &format!("{API}/{id}/updates"),
            "page-writer",
            None,
            update
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let visible = db.public_incidents(101).await;
    assert_eq!(visible[0].public_id, public_id);
    assert_eq!(visible[0].updates[0].body, "The fix is ready.");
    assert_ne!(visible[0].updates[0].public_id, visible[0].updates[1].public_id);
    assert_eq!(
        *db.snapshots.calls.lock().unwrap(),
        [(101, revision + 1), (101, revision + 2)]
    );

    db.store
        .write(|tx| {
            tx.execute(
                "UPDATE page_component SET published = 0 WHERE org_id = 1 AND page_id = 101 AND id = 201",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(db.public_incidents(101).await[0].component_ids.is_empty());
}

#[tokio::test]
async fn templates_are_reusable_only_within_their_organisation() {
    let db = Fixture::new().await;
    let templates = "/api/v1/incident-templates";
    let fields = json!({
        "name": "Availability template", "title": "API availability",
        "impact": "minor", "body_markdown": "**Investigating** connectivity."
    });
    let (result, template) = db
        .request(Method::POST, templates, "editor", None, fields.clone())
        .await;
    assert_eq!(result, StatusCode::CREATED);
    let id = template["id"].as_i64().unwrap();
    assert_eq!(
        db.request(Method::GET, templates, "other-writer", None, Value::Null)
            .await
            .1["items"],
        json!([])
    );
    assert_eq!(
        db.request(Method::PUT, &format!("{templates}/{id}"), "other-writer", None, fields)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        db.request(
            Method::POST,
            API,
            "other-writer",
            None,
            json!({"page_id": 103, "template_id": id})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    for _ in 0..2 {
        let (result, incident) = db
            .request(
                Method::POST,
                API,
                "editor",
                None,
                json!({"page_id": 101, "template_id": id}),
            )
            .await;
        assert_eq!(result, StatusCode::CREATED);
        assert_eq!(incident["name"], "API availability");
        assert_eq!(incident["impact"], "minor");
        assert!(incident["published_at"].is_null());
        let (_, updates) = db
            .request(
                Method::GET,
                &format!("{API}/{}/updates", incident["id"]),
                "editor",
                None,
                Value::Null,
            )
            .await;
        assert_eq!(updates["items"][0]["body_markdown"], "**Investigating** connectivity.");
    }
}
