use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use jiff::Timestamp;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use twt_status::crypto::Key;
use twt_status::http::admin::contract::{
    AccessLookup, AdapterFuture, IdentityLookup, MaintenanceLookup, Membership, Organisation, Role, SessionIdentity,
    TokenIdentity, TokenScope,
};
use twt_status::http::admin::maintenance::{page_occurrence, PageTarget, Resolver};
use twt_status::http::admin::{self, AdminState, Locale, SESSION_COOKIE};
use twt_status::store::{OrgScope, Store};
use url::Url;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const OTHER_SCOPE: OrgScope = OrgScope { org_id: 2 };
const API: &str = "/api/v1/maintenances";
const APP: &str = "/app/o/default/maintenances";

struct Access;

impl AccessLookup for Access {
    fn membership(&self, account: i64, slug: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        let membership = (slug == "default").then(|| Membership {
            organisation: organisation(SCOPE),
            permissions: if account == 1 { Role::Editor } else { Role::Viewer }.permissions(),
        });
        Box::pin(async move { Ok(membership) })
    }

    fn bearer(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async move {
            for (id, scope, token_scope) in [
                (1, SCOPE, TokenScope::Write),
                (2, OTHER_SCOPE, TokenScope::Write),
                (3, SCOPE, TokenScope::Read),
            ] {
                if digest == admin::credential_digest(&token(id)) {
                    return Ok(Some(TokenIdentity {
                        id,
                        organisation: organisation(scope),
                        scope: token_scope,
                        issuer_permissions: Some(Role::Editor.permissions()),
                    }));
                }
            }
            Ok(None)
        })
    }
}

fn organisation(scope: OrgScope) -> Organisation {
    let (slug, name) = if scope == SCOPE {
        ("default", "Atelier")
    } else {
        ("other", "Other")
    };
    Organisation {
        scope,
        slug: slug.into(),
        name: name.into(),
    }
}

struct Identity;

impl IdentityLookup for Identity {
    fn session(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            Ok((1..=2)
                .find(|id| digest == admin::credential_digest(&session(*id)))
                .map(|id| SessionIdentity {
                    account_id: id,
                    locale: if id == 1 { Locale::Fr } else { Locale::En },
                    time_zone: "America/Montreal".into(),
                    platform_admin: false,
                    verified_email: None,
                    confirmation: Default::default(),
                    reauthenticated_at: None,
                }))
        })
    }

    fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }
}

fn token(id: i64) -> String {
    format!("sp_{id:043}")
}

fn session(id: i64) -> String {
    format!("{id:043}")
}

fn stamp(value: &str) -> i64 {
    value.parse::<Timestamp>().unwrap().as_second()
}

struct Fixture {
    dir: TempDir,
    store: Store,
    now: Arc<AtomicI64>,
    app: Router,
    resolver: Resolver,
}

impl Fixture {
    async fn new(now: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 0);
                     INSERT INTO monitor (
                       id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                       max_retries, timeout, resend_interval, parent, upside_down, expiry_notification
                     ) VALUES
                       (1, 1, 'Services publics', 1, 1, 'group', X'', 60, 60, 0, 10, 0, NULL, 0, 0),
                       (2, 1, 'Groupe Web', 1, 1, 'group', X'', 60, 60, 0, 10, 0, 1, 0, 0),
                       (3, 1, 'Site vitrine', 1, 1, 'push', X'', 60, 60, 0, 10, 0, 2, 0, 0),
                       (4, 1, 'Résolution du domaine', 1, 1, 'push', X'', 60, 60, 0, 10, 0, NULL, 0, 0),
                       (5, 2, 'External fixture', 1, 1, 'push', X'', 60, 60, 0, 10, 0, NULL, 0, 0);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let now = Arc::new(AtomicI64::new(stamp(now)));
        let clock = now.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(Key::from_bytes(&[7; 32]), Url::parse("https://example.com").unwrap())
            .with_clock(move || clock.load(Ordering::Relaxed));
        state.access = Arc::new(Access);
        state.identity = Arc::new(Identity);
        Self {
            dir,
            resolver: Resolver::new(store.clone()),
            store,
            now,
            app: admin::router(state),
        }
    }

    async fn timezone(&self, zone: &'static str) {
        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO organization_preference (org_id, time_zone) VALUES (1, ?1)
                     ON CONFLICT (org_id) DO UPDATE SET time_zone = excluded.time_zone",
                    [zone],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    fn set_time(&self, value: &str) {
        self.now.store(stamp(value), Ordering::Relaxed);
    }

    async fn api(
        &self,
        id: Option<i64>,
        method: Method,
        uri: &str,
        body: Option<Value>,
        key: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(id) = id {
            request = request.header(header::AUTHORIZATION, format!("Bearer {}", token(id)));
        }
        if let Some(key) = key {
            request = request.header("idempotency-key", key);
        }
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let response = self
            .app
            .clone()
            .oneshot(
                request
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        let (status, body) = response_text(response).await;
        (
            status,
            if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&body).unwrap()
            },
        )
    }

    async fn create(&self, target: i64, schedule: Value) -> i64 {
        let (status, body) = self
            .api(Some(1), Method::POST, API, Some(draft(target, schedule)), None)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_i64().unwrap()
    }

    async fn covered(&self, monitor: i64, at: &str) -> bool {
        self.resolver.in_maintenance(SCOPE, monitor, stamp(at)).await.unwrap()
    }
}

fn draft(target: i64, schedule: Value) -> Value {
    json!({"name": "Routine service", "monitor_ids": [target], "schedule": schedule})
}

async fn response_text(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn six_strategies_resolve_in_iana_zone() {
    let fixture = Fixture::new("2026-07-06T09:00:00Z").await;
    fixture.timezone("Europe/Paris").await;
    let manual = fixture.create(4, json!({"kind": "manual"})).await;
    assert!(!fixture.covered(4, "2026-07-06T09:00:00Z").await);
    assert_eq!(
        fixture
            .api(Some(1), Method::POST, &format!("{API}/{manual}/start"), None, None)
            .await
            .0,
        StatusCode::OK
    );
    assert!(fixture.covered(4, "2026-07-06T09:00:00Z").await);

    for (schedule, before, start, end) in [
        (
            json!({"kind": "single", "starts": "2026-07-06T12:00", "duration_minutes": 30}),
            "2026-07-06T09:59:59Z",
            "2026-07-06T10:00:00Z",
            "2026-07-06T10:30:00Z",
        ),
        (
            json!({"kind": "interval", "starts": "2026-07-06T12:00", "every_days": 2, "duration_minutes": 30}),
            "2026-07-08T09:59:59Z",
            "2026-07-08T10:00:00Z",
            "2026-07-08T10:30:00Z",
        ),
        (
            json!({"kind": "weekdays", "days": [3], "time": "17:00", "duration_minutes": 30}),
            "2026-07-08T14:59:59Z",
            "2026-07-08T15:00:00Z",
            "2026-07-08T15:30:00Z",
        ),
        (
            json!({"kind": "monthdays", "days": [9], "time": "10:00", "duration_minutes": 30}),
            "2026-07-09T07:59:59Z",
            "2026-07-09T08:00:00Z",
            "2026-07-09T08:30:00Z",
        ),
        (
            json!({"kind": "cron", "expression": "*/15 11 31 JUL FRI", "duration_minutes": 5}),
            "2026-07-10T08:59:59Z",
            "2026-07-10T09:00:00Z",
            "2026-07-10T09:05:00Z",
        ),
    ] {
        let id = fixture.create(3, schedule).await;
        assert!(!fixture.covered(3, before).await, "{before}");
        assert!(fixture.covered(3, start).await, "{start}");
        assert!(!fixture.covered(3, end).await, "{end}");
        assert_eq!(
            fixture
                .api(Some(1), Method::DELETE, &format!("{API}/{id}"), None, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
}

#[tokio::test]
async fn maintenance_follows_the_organisation_zone() {
    let fixture = Fixture::new("2026-07-06T06:00:00Z").await;
    fixture
        .create(
            3,
            json!({"kind": "weekdays", "days": [1], "time": "10:00", "duration_minutes": 1}),
        )
        .await;
    assert!(fixture.covered(3, "2026-07-06T10:00:00Z").await);
    assert!(!fixture.covered(3, "2026-07-06T08:00:00Z").await);
    fixture.timezone("Europe/Paris").await;
    assert!(!fixture.covered(3, "2026-07-06T10:00:00Z").await);
    assert!(fixture.covered(3, "2026-07-06T08:00:00Z").await);

    // The account reads America/Montreal, where this window starts at 04:00.
    let calendar = Request::get(APP)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(2)))
        .body(Body::empty())
        .unwrap();
    let (_, html) = response_text(fixture.app.clone().oneshot(calendar).await.unwrap()).await;
    assert!(html.contains("Europe/Paris") && html.contains("10:00"), "{html}");
    assert!(!html.contains("04:00"), "{html}");
}

#[tokio::test]
async fn a_single_maintenance_uses_paris_summer_time_in_2100() {
    let fixture = Fixture::new("2099-12-31T00:00:00Z").await;
    fixture.timezone("Europe/Paris").await;
    fixture
        .create(
            3,
            json!({"kind": "single", "starts": "2100-07-01T09:00", "duration_minutes": 5}),
        )
        .await;
    // The old fixed +01:00 offset put this occurrence at 08:00 UTC.
    assert!(fixture.covered(3, "2100-07-01T07:00:00Z").await);
    assert!(!fixture.covered(3, "2100-07-01T08:00:00Z").await);
}

#[tokio::test]
async fn a_recurring_maintenance_keeps_paris_dst_after_the_end_of_2099() {
    let fixture = Fixture::new("2099-12-01T00:00:00Z").await;
    fixture.timezone("Europe/Paris").await;
    fixture
        .create(
            3,
            json!({"kind": "monthdays", "days": [1], "time": "09:00", "duration_minutes": 5}),
        )
        .await;
    assert!(fixture.covered(3, "2099-12-01T08:00:00Z").await);
    assert!(fixture.covered(3, "2100-01-01T08:00:00Z").await);
    assert!(fixture.covered(3, "2100-07-01T07:00:00Z").await);
    assert!(!fixture.covered(3, "2100-07-01T08:00:00Z").await);
}

#[tokio::test]
async fn recurrence_handles_clock_changes() {
    let fixture = Fixture::new("2025-03-29T00:00:00Z").await;
    fixture.timezone("Europe/Paris").await;
    for schedule in [
        json!({"kind": "weekdays", "days": [7], "time": "02:30", "duration_minutes": 15}),
        json!({"kind": "monthdays", "days": [26, 30], "time": "02:30", "duration_minutes": 15}),
        json!({"kind": "cron", "expression": "30 2 * * 7", "duration_minutes": 15}),
    ] {
        let id = fixture.create(3, schedule).await;
        assert!(!fixture.covered(3, "2025-03-30T00:30:00Z").await);
        assert!(!fixture.covered(3, "2025-03-30T01:30:00Z").await);
        assert!(fixture.covered(3, "2025-10-26T00:30:00Z").await);
        assert!(!fixture.covered(3, "2025-10-26T01:30:00Z").await);
        assert_eq!(
            fixture
                .api(Some(1), Method::DELETE, &format!("{API}/{id}"), None, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
    fixture
        .create(
            4,
            json!({"kind": "single", "starts": "2025-03-30T02:30", "duration_minutes": 15}),
        )
        .await;
    assert!(!fixture.covered(4, "2025-03-30T01:30:00Z").await);

    fixture
        .create(
            3,
            json!({"kind": "interval", "starts": "2025-03-29T08:00", "every_days": 1, "duration_minutes": 5}),
        )
        .await;
    assert!(!fixture.covered(3, "2025-03-28T07:00:00Z").await);
    assert!(fixture.covered(3, "2025-03-30T07:00:00Z").await);
    assert!(!fixture.covered(3, "2025-03-30T06:00:00Z").await);
}

#[tokio::test]
async fn southern_recurrence_skips_the_gap_and_uses_the_first_fold_instant() {
    let fixture = Fixture::new("2025-04-05T00:00:00Z").await;
    fixture.timezone("Australia/Sydney").await;
    fixture
        .create(
            3,
            json!({"kind": "weekdays", "days": [7], "time": "02:30", "duration_minutes": 15}),
        )
        .await;
    assert!(fixture.covered(3, "2025-04-05T15:30:00Z").await);
    assert!(!fixture.covered(3, "2025-04-05T16:30:00Z").await);
    assert!(!fixture.covered(3, "2025-10-04T15:30:00Z").await);
    assert!(!fixture.covered(3, "2025-10-04T16:30:00Z").await);
    assert!(fixture.covered(3, "2025-10-11T15:30:00Z").await);
}

#[tokio::test]
async fn calendar_midnight_gap_starts_the_cell_at_the_transition() {
    let fixture = Fixture::new("2025-09-05T00:00:00Z").await;
    fixture.timezone("America/Santiago").await;
    fixture
        .create(
            3,
            json!({"kind": "single", "starts": "2025-09-06T23:30", "duration_minutes": 30}),
        )
        .await;
    // Sunday starts at 01:00 local (04:00 UTC). Saturday's window ends there.
    let calendar = format!("{API}/calendar?week=2025-09-07");
    let (status, before) = fixture.api(Some(1), Method::GET, &calendar, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        before["days"][5],
        json!({"date": "2025-09-06", "active": false, "scheduled": true})
    );
    assert_eq!(
        before["days"][6],
        json!({"date": "2025-09-07", "active": false, "scheduled": false})
    );
    fixture
        .create(
            4,
            json!({"kind": "single", "starts": "2025-09-07T01:00", "duration_minutes": 1}),
        )
        .await;
    let (status, after) = fixture.api(Some(1), Method::GET, &calendar, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after["days"][6],
        json!({"date": "2025-09-07", "active": false, "scheduled": true})
    );
    assert_eq!(
        after["items"][0]["scheduled"]["starts_at"],
        stamp("2025-09-07T04:00:00Z")
    );
}

#[tokio::test]
async fn calendar_handles_month_end_leap_day_and_an_iso_week_across_years() {
    let fixture = Fixture::new("2024-12-29T00:00:00Z").await;
    fixture.timezone("Europe/Paris").await;
    fixture
        .create(
            3,
            json!({"kind": "monthdays", "days": [29, 31], "time": "09:00", "duration_minutes": 15}),
        )
        .await;
    assert!(fixture.covered(3, "2024-01-31T08:00:00Z").await);
    assert!(!fixture.covered(3, "2023-02-28T08:00:00Z").await);
    assert!(fixture.covered(3, "2024-02-29T08:00:00Z").await);
    assert!(!fixture.covered(3, "2024-03-01T08:00:00Z").await);
    let (status, body) = fixture
        .api(
            Some(1),
            Method::GET,
            &format!("{API}/calendar?week=2025-01-03"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["week"], "2024-12-30");
    assert_eq!(
        body["days"]
            .as_array()
            .unwrap()
            .iter()
            .map(|day| day["date"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "2024-12-30",
            "2024-12-31",
            "2025-01-01",
            "2025-01-02",
            "2025-01-03",
            "2025-01-04",
            "2025-01-05"
        ]
    );
    assert_eq!(body["days"][1]["scheduled"], true);
    assert_eq!(body["days"][2]["scheduled"], false);
}

#[tokio::test]
async fn malformed_civil_inputs_keep_the_same_validation_codes() {
    let fixture = Fixture::new("2026-07-06T09:00:00Z").await;
    for (schedule, code) in [
        (
            json!({"kind": "single", "starts": "2027-02-29T12:00", "duration_minutes": 15}),
            "invalid_start",
        ),
        (
            json!({"kind": "single", "starts": "2028-02-29T12", "duration_minutes": 15}),
            "invalid_start",
        ),
        (
            json!({"kind": "single", "starts": "2028-02-29T24:00", "duration_minutes": 15}),
            "invalid_start",
        ),
        (
            json!({"kind": "weekdays", "days": [7], "time": "24:00", "duration_minutes": 15}),
            "invalid_time",
        ),
        (
            json!({"kind": "weekdays", "days": [7], "time": "12", "duration_minutes": 15}),
            "invalid_time",
        ),
    ] {
        let (status, body) = fixture
            .api(Some(1), Method::POST, API, Some(draft(3, schedule)), None)
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], code);
    }
    for date in ["2027-02-29", "2028-02", "2028-2-29", "2028-02-29T24:00"] {
        let (status, body) = fixture
            .api(Some(1), Method::GET, &format!("{API}/calendar?week={date}"), None, None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "invalid_week");
    }
}

#[tokio::test]
async fn maintenance_reflects_iana_2026f_rule_changes() {
    let fixture = Fixture::new("1966-06-30T00:00:00Z").await;
    for (zone, local, old_utc, new_utc) in [
        // IANA 2026f retains Cuba's summer offset past November 1, 2026.
        (
            "America/Havana",
            "2026-11-02T09:00",
            "2026-11-02T14:00:00Z",
            "2026-11-02T13:00:00Z",
        ),
        // The IANA 2026d US rules included in 2026f replace these links to
        // city zones. The previous database applied local DST in July 1966.
        (
            "CST6CDT",
            "1966-07-01T09:00",
            "1966-07-01T14:00:00Z",
            "1966-07-01T15:00:00Z",
        ),
        (
            "EST5EDT",
            "1966-07-01T09:00",
            "1966-07-01T13:00:00Z",
            "1966-07-01T14:00:00Z",
        ),
        (
            "MST7MDT",
            "1966-07-01T09:00",
            "1966-07-01T15:00:00Z",
            "1966-07-01T16:00:00Z",
        ),
        (
            "PST8PDT",
            "1966-07-01T09:00",
            "1966-07-01T16:00:00Z",
            "1966-07-01T17:00:00Z",
        ),
    ] {
        fixture.timezone(zone).await;
        let id = fixture
            .create(3, json!({"kind": "single", "starts": local, "duration_minutes": 15}))
            .await;
        assert!(fixture.covered(3, new_utc).await, "{zone} {new_utc}");
        assert!(!fixture.covered(3, old_utc).await, "{zone} {old_utc}");
        assert_eq!(
            fixture
                .api(Some(1), Method::DELETE, &format!("{API}/{id}"), None, None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
}

#[tokio::test]
async fn overlapping_windows_survive_restart() {
    let fixture = Fixture::new("2026-07-06T14:00:00Z").await;
    let first = fixture
        .create(
            3,
            json!({"kind": "single", "starts": "2026-07-06T14:00", "duration_minutes": 30}),
        )
        .await;
    fixture
        .create(
            3,
            json!({"kind": "single", "starts": "2026-07-06T14:15", "duration_minutes": 45}),
        )
        .await;
    assert!(fixture.covered(3, "2026-07-06T14:29:59Z").await);
    let reopened = Resolver::new(Store::open(&fixture.dir.path().join("data")).await.unwrap());
    for (time, covered) in [
        ("2026-07-06T14:05:00Z", true),
        ("2026-07-06T14:29:59Z", true),
        ("2026-07-06T14:30:00Z", true),
        ("2026-07-06T15:00:00Z", false),
    ] {
        assert_eq!(reopened.in_maintenance(SCOPE, 3, stamp(time)).await.unwrap(), covered);
    }
    assert_eq!(
        fixture
            .api(Some(1), Method::DELETE, &format!("{API}/{first}"), None, None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(!fixture.covered(3, "2026-07-06T14:05:00Z").await);
    assert!(fixture.covered(3, "2026-07-06T14:29:59Z").await);
}

#[tokio::test]
async fn manual_start_and_end_are_idempotent() {
    let fixture = Fixture::new("2026-07-06T14:00:00Z").await;
    let id = fixture.create(3, json!({"kind": "manual"})).await;
    let start = format!("{API}/{id}/start");
    let end = format!("{API}/{id}/end");
    let (_, first_start) = fixture.api(Some(1), Method::POST, &start, None, None).await;
    fixture.set_time("2026-07-06T14:15:00Z");
    let (_, repeated_start) = fixture.api(Some(1), Method::POST, &start, None, None).await;
    assert_eq!(first_start, repeated_start);
    assert_eq!(first_start["started_at"], stamp("2026-07-06T14:00:00Z"));
    let (_, first_end) = fixture.api(Some(1), Method::POST, &end, None, None).await;
    fixture.set_time("2026-07-06T14:30:00Z");
    let (_, repeated_end) = fixture.api(Some(1), Method::POST, &end, None, None).await;
    assert_eq!(first_end, repeated_end);
    assert_eq!(first_end["ended_at"], stamp("2026-07-06T14:15:00Z"));
    assert!(!fixture.covered(3, "2026-07-06T14:15:00Z").await);
    fixture
        .store
        .read(move |conn| {
            let audit: i64 = conn.query_row(
                "SELECT count(*) FROM audit_event WHERE org_id = 1 AND resource = 'maintenance'
             AND resource_id = ?1 AND action IN ('started', 'ended')",
                [id],
                |row| row.get(0),
            )?;
            assert_eq!(audit, 2);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn group_maintenance_applies_to_descendants() {
    let fixture = Fixture::new("2026-07-06T14:00:00Z").await;
    let (status, _) = fixture
        .api(
            Some(1),
            Method::POST,
            &format!("{API}/now"),
            Some(json!({"monitor_id": 1, "duration_minutes": 10})),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    for id in 1..=3 {
        assert!(fixture.covered(id, "2026-07-06T14:00:00Z").await);
        assert!(!fixture.covered(id, "2026-07-06T14:10:00Z").await);
    }
    assert!(!fixture.covered(4, "2026-07-06T14:00:00Z").await);
    assert!(!fixture.covered(5, "2026-07-06T14:00:00Z").await);
}

#[tokio::test]
async fn wrong_org_cannot_target_or_end_maintenance() {
    let fixture = Fixture::new("2026-07-06T14:00:00Z").await;
    let id = fixture.create(3, json!({"kind": "manual"})).await;
    assert_eq!(
        fixture
            .api(Some(1), Method::POST, &format!("{API}/{id}/start"), None, None)
            .await
            .0,
        StatusCode::OK
    );
    let missing = id + 900;
    for (method, tail) in [
        (Method::GET, ""),
        (Method::POST, "/end"),
        (Method::PUT, ""),
        (Method::DELETE, ""),
    ] {
        let body = (method == Method::PUT).then(|| draft(5, json!({"kind": "manual"})));
        let foreign = fixture
            .api(
                Some(2),
                method.clone(),
                &format!("{API}/{id}{tail}"),
                body.clone(),
                None,
            )
            .await;
        let absent = fixture
            .api(Some(2), method, &format!("{API}/{missing}{tail}"), body, None)
            .await;
        assert_eq!(foreign.0, StatusCode::NOT_FOUND);
        assert_eq!(foreign, absent);
    }
    for (method, path) in [(Method::POST, API.to_owned()), (Method::PUT, format!("{API}/{id}"))] {
        for token in [1, 3] {
            let foreign = fixture
                .api(
                    Some(token),
                    method.clone(),
                    &path,
                    Some(draft(5, json!({"kind": "manual"}))),
                    None,
                )
                .await;
            let absent = fixture
                .api(
                    Some(token),
                    method.clone(),
                    &path,
                    Some(draft(999, json!({"kind": "manual"}))),
                    None,
                )
                .await;
            assert_eq!(foreign.0, StatusCode::NOT_FOUND);
            assert_eq!(foreign, absent);
        }
    }
    assert_eq!(
        fixture
            .api(Some(3), Method::POST, &format!("{API}/{id}/end"), None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert!(fixture.covered(3, "2026-07-06T14:01:00Z").await);
}

#[tokio::test]
async fn calendar_marks_scheduled_and_active_per_rule_and_page() {
    let fixture = Fixture::new("2026-12-11T14:00:00Z").await;
    let mut disabled = draft(
        3,
        json!({"kind": "single", "starts": "2026-12-13T20:00", "duration_minutes": 30}),
    );
    disabled["enabled"] = json!(false);
    let (status, disabled) = fixture.api(Some(1), Method::POST, API, Some(disabled), None).await;
    assert_eq!(status, StatusCode::CREATED);
    let active = fixture
        .create(
            3,
            json!({"kind": "single", "starts": "2026-12-11T13:45", "duration_minutes": 30}),
        )
        .await;
    let planned = fixture
        .create(
            4,
            json!({"kind": "single", "starts": "2026-12-12T22:00", "duration_minutes": 30}),
        )
        .await;
    let calendar = format!("{API}/calendar?week=2026-12-07&limit=2");
    let (status, body) = fixture.api(Some(1), Method::GET, &calendar, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["time_zone"], "UTC");
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        body["days"][4],
        json!({"date": "2026-12-11", "active": true, "scheduled": false})
    );
    assert_eq!(
        body["days"][5],
        json!({"date": "2026-12-12", "active": false, "scheduled": true})
    );
    assert_eq!(body["items"][0]["maintenance"]["id"], planned);
    assert_eq!(
        body["items"][0]["scheduled"]["starts_at"],
        stamp("2026-12-12T22:00:00Z")
    );
    assert_eq!(body["items"][1]["maintenance"]["id"], active);
    assert_eq!(body["items"][1]["active"]["starts_at"], stamp("2026-12-11T13:45:00Z"));
    assert_eq!(
        body["items"][0]["days"][4],
        json!({"date": "2026-12-11", "active": false, "scheduled": false})
    );
    assert_eq!(body["items"][0]["days"][5], body["days"][5]);
    assert_eq!(body["items"][1]["days"][4], body["days"][4]);
    assert_eq!(
        body["items"][1]["days"][5],
        json!({"date": "2026-12-12", "active": false, "scheduled": false})
    );

    let cursor = body["next_cursor"].as_str().unwrap();
    let next = format!("{calendar}&cursor={cursor}");
    let (status, page) = fixture.api(Some(1), Method::GET, &next, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["maintenance"]["id"], disabled["id"]);
    assert_eq!(page["items"][0]["maintenance"]["enabled"], false);
    assert_eq!(page["items"][0]["days"], page["days"]);
    let days = page["days"].as_array().unwrap();
    assert_eq!(days.len(), 7);
    for day in days {
        assert_eq!(day["active"], false);
        assert_eq!(day["scheduled"], false);
    }
    assert_eq!(page["next_cursor"], Value::Null);

    let path = format!("{API}/calendar?limit=1&rule_id={active}");
    let (status, targeted) = fixture.api(Some(3), Method::GET, &path, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(targeted["items"], json!([body["items"][1]]));
    assert_eq!(targeted["days"], targeted["items"][0]["days"]);
    assert_eq!(targeted["next_cursor"], Value::Null);
    let foreign = fixture.api(Some(2), Method::GET, &path, None, None).await;
    let missing = fixture
        .api(
            Some(2),
            Method::GET,
            &format!("{API}/calendar?rule_id=987654"),
            None,
            None,
        )
        .await;
    assert_eq!(foreign, missing);
    assert_eq!(foreign.0, StatusCode::NOT_FOUND);
    for id in ["0", "-1", "9223372036854775808"] {
        let invalid = format!("{API}/calendar?rule_id={id}");
        assert_eq!(
            fixture.api(Some(1), Method::GET, &invalid, None, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        fixture
            .api(Some(1), Method::GET, &format!("{path}&cursor={cursor}"), None, None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn the_final_calendar_week_keeps_occurrences_through_the_last_civil_day() {
    let fixture = Fixture::new("9999-12-27T00:00:00Z").await;
    fixture
        .create(
            3,
            json!({"kind": "monthdays", "days": [31], "time": "23:55", "duration_minutes": 5}),
        )
        .await;
    let (status, body) = fixture
        .api(
            Some(1),
            Method::GET,
            &format!("{API}/calendar?week=9999-12-31"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["week"], "9999-12-27");
    assert_eq!(body["days"].as_array().unwrap().last().unwrap()["date"], "9999-12-31");
    assert_eq!(body["items"][0]["scheduled"]["starts_at"], 253_402_300_500_i64);
}

#[tokio::test]
async fn immediately_started_windows_keep_the_exact_instant_in_a_fold() {
    let fixture = Fixture::new("2026-10-25T01:30:45Z").await;
    fixture.timezone("Europe/Paris").await;
    let now = format!("{API}/now");
    let body = json!({"monitor_id": 3, "duration_minutes": 1});
    let (status, first) = fixture
        .api(Some(1), Method::POST, &now, Some(body.clone()), Some("request-a"))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        fixture
            .api(Some(1), Method::POST, &now, Some(body), Some("request-a"))
            .await,
        (status, first)
    );
    assert_eq!(
        fixture
            .api(
                Some(1),
                Method::POST,
                &now,
                Some(json!({"monitor_id": 3, "duration_minutes": 2})),
                Some("request-a")
            )
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        fixture
            .api(
                Some(1),
                Method::POST,
                &now,
                Some(json!({"monitor_id": 3, "duration_minutes": 1441})),
                None
            )
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    fixture.timezone("UTC").await;
    assert!(!fixture.covered(3, "2026-10-25T00:30:45Z").await);
    assert!(!fixture.covered(3, "2026-10-25T01:30:44Z").await);
    assert!(fixture.covered(3, "2026-10-25T01:30:45Z").await);
    assert!(!fixture.covered(3, "2026-10-25T01:31:45Z").await);
}

#[tokio::test]
async fn immediate_edit_keeps_its_anchor_when_local_seconds_are_omitted() {
    let fixture = Fixture::new("2026-10-25T01:30:00Z").await;
    fixture.timezone("Europe/Paris").await;
    let (status, immediate) = fixture
        .api(
            Some(1),
            Method::POST,
            &format!("{API}/now"),
            Some(json!({"monitor_id": 3, "duration_minutes": 5})),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let response = fixture
        .api(
            Some(1),
            Method::PUT,
            &format!("{API}/{}", immediate["id"]),
            Some(draft(
                3,
                json!({"kind": "single", "starts": "2026-10-25T02:30", "duration_minutes": 10}),
            )),
            None,
        )
        .await;
    assert_eq!(response.0, StatusCode::OK);
    assert!(!fixture.covered(3, "2026-10-25T00:30:00Z").await);
    assert!(fixture.covered(3, "2026-10-25T01:39:59Z").await);
    assert!(!fixture.covered(3, "2026-10-25T01:40:00Z").await);
}

#[tokio::test]
async fn calendar_cursor_is_bound_to_organisation_and_week() {
    let fixture = Fixture::new("2026-12-11T14:00:00Z").await;
    let first = fixture.create(3, json!({"kind": "manual"})).await;
    fixture.create(4, json!({"kind": "manual"})).await;
    let path = format!("{API}/calendar?limit=1&week=2026-12-07");
    assert_eq!(
        fixture.api(None, Method::GET, &path, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, first_page) = fixture.api(Some(3), Method::GET, &path, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let cursor = first_page["next_cursor"].as_str().unwrap();
    let next = format!("{path}&cursor={cursor}");
    assert_eq!(
        fixture.api(Some(3), Method::GET, &next, None, None).await.1["items"][0]["maintenance"]["id"],
        first
    );
    for (token, path) in [
        (2, next),
        (1, format!("{API}/calendar?week=2026-12-14&cursor={cursor}")),
        (1, format!("{API}?cursor={cursor}")),
    ] {
        assert_eq!(
            fixture.api(Some(token), Method::GET, &path, None, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn page_occurrence_requires_current_scoped_coverage() {
    let fixture = Fixture::new("2026-07-06T14:00:00Z").await;
    let id = fixture
        .create(
            1,
            json!({"kind": "single", "starts": "2026-07-06T15:00", "duration_minutes": 30}),
        )
        .await;
    let (status, calendar) = fixture
        .api(Some(1), Method::GET, &format!("{API}/calendar"), None, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let key = calendar["items"][0]["scheduled"]["key"].as_str().unwrap().to_owned();
    fixture
        .store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let target = |published_monitor_ids| PageTarget {
                maintenance_id: id,
                occurrence: &key,
                published_monitor_ids,
            };
            let window = page_occurrence(SCOPE, &tx, target(&[2, 3]))?;
            assert_eq!(window.starts_at, stamp("2026-07-06T15:00:00Z"));
            assert_eq!(window.ends_at, Some(stamp("2026-07-06T15:30:00Z")));
            for ids in [&[3, 5][..], &[4], &[]] {
                assert_eq!(
                    page_occurrence(SCOPE, &tx, target(ids)),
                    Err(twt_status::error::Error::NotFound)
                );
            }
            assert_eq!(
                page_occurrence(OTHER_SCOPE, &tx, target(&[5])),
                Err(twt_status::error::Error::NotFound)
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn browser_forms_use_the_same_scoped_commands_without_javascript() {
    let fixture = Fixture::new("2026-12-11T14:00:00Z").await;
    let get = |id| {
        Request::get(APP)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(id)))
            .body(Body::empty())
            .unwrap()
    };
    let (status, html) = response_text(fixture.app.clone().oneshot(get(1)).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Planifier une maintenance"));
    assert!(html.contains("Résolution du domaine"));
    assert!(!html.contains("External fixture"));
    let (_, html) = response_text(fixture.app.clone().oneshot(get(2)).await.unwrap()).await;
    assert!(html.contains("<h1>Maintenance</h1>"));
    assert!(!html.contains("data-maintenance-form"));
    let rule = fixture.create(3, json!({"kind": "manual"})).await;
    let edit = Request::get(format!("{APP}/{rule}/edit"))
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(1)))
        .body(Body::empty())
        .unwrap();
    let (_, html) = response_text(fixture.app.clone().oneshot(edit).await.unwrap()).await;
    let (before, _) = html.split_once(&format!("{APP}/{rule}/delete")).unwrap();
    assert!(before.rfind("<details") > before.rfind("</details>"));

    let submit = |csrf: &str| {
        Request::post(APP)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(1)))
        .header(header::ORIGIN, "https://example.com")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(format!("csrf_token={csrf}&name=Routine&kind=weekdays&monitor_id=3&monitor_id=4&day=5&day=6&time=14%3A00&duration_minutes=15")))
        .unwrap()
    };
    let invalid = fixture.app.clone().oneshot(submit("invalid")).await.unwrap();
    assert_eq!(invalid.status(), StatusCode::FORBIDDEN);
    let saved = fixture
        .app
        .clone()
        .oneshot(submit(admin::csrf_token(&session(1)).expose()))
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::SEE_OTHER);
    assert!(fixture.covered(3, "2026-12-11T14:00:00Z").await);
    assert!(fixture.covered(4, "2026-12-12T14:00:00Z").await);
}
