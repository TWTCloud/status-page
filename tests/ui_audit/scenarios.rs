use super::{appearance, Cookie, Fixture, Screen, ADMIN, FROZEN_PUBLIC, NOW, OWNER, PUBLIC, UNAVAILABLE_PUBLIC};
use axum::http::StatusCode;
use rusqlite::params;
use serde_json::{json, Value};
use twt_status::crypto::Key;
use twt_status::engine::{Beat, Sink, Status};
use twt_status::http::admin::credential_digest;
use twt_status::monitor::{repo, Kind, Monitor, Timing};
use twt_status::store::{OrgScope, Store, StoreSink};
use uuid::Uuid;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
// Reconciliation after a browser form can start an existing active monitor.
// A loopback URL with destination port zero cannot reach a listening service.
const PROBE_PATH: &str = "http://127.0.0.1:0/example-probe";
const MAINTENANCE_START: &str = "1797249600"; // 2026-12-14T12:00:00Z occurrence key.
const TOKEN_FIELDS: [(&str, &str); 4] = [
    ("name", "Example integration token"),
    ("scope", "read"),
    ("expires_on", ""),
    ("request_key", "example-token-issue"),
];
// Every type the monitor form can render, including protocols that need an
// optional feature to run. The ordinary monitor-create capture covers HTTP.
const MONITOR_VARIANTS: &[&str] = &[
    "keyword",
    "json-query",
    "dns",
    "port",
    "ping",
    "push",
    "group",
    "snmp",
    "mysql",
    "postgres",
    "sqlserver",
    "mongodb",
    "redis",
    "smtp",
    "grpc-keyword",
    "mqtt",
    "rabbitmq",
    "kafka-producer",
    "radius",
    "sip-options",
    "websocket-upgrade",
    "docker",
    "game-server",
    "tailscale-ping",
    "globalping",
];

async fn monitor(store: &Store, key: &Key, name: &str, description: &str, kind: Kind, active: bool) -> i64 {
    repo::create(
        &SCOPE,
        store,
        key,
        Monitor {
            id: 0,
            org_id: SCOPE.org_id,
            name: name.into(),
            description: Some(description.into()),
            active,
            location_id: 1,
            kind,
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

async fn add_results(store: &Store, monitor: i64, unstable: bool) {
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE monitor SET created_at = ?1 WHERE org_id = ?2 AND id = ?3",
                params![NOW - 23 * 3600, SCOPE.org_id, monitor],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let sink = StoreSink::new(store.clone());
    for offset in (0..35).rev() {
        let failed = unstable && offset % 8 == 3;
        sink.record(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: SCOPE.org_id,
                monitor_id: monitor,
                time: NOW - 60 - offset * 2400,
                status: if failed { Status::Down } else { Status::Up },
                msg: if failed {
                    "Example service returned an error"
                } else {
                    "Example service responded"
                }
                .into(),
                ping_ms: (!failed).then_some((offset % 8 * 3 + 18) as u32),
                important: failed || offset == 0,
                duration_s: 0,
                retries: 0,
            },
            None,
        )
        .await
        .unwrap();
    }
}

fn id(value: &Value) -> i64 {
    value["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("expected a resource id in {value}"))
}

async fn incident(fixture: &Fixture, page: i64, component: i64, name: &str, copy: &str) -> i64 {
    id(&fixture
        .api(
            "/api/v1/incidents",
            json!({
                "page_id": page, "name": name, "impact": "minor", "body_markdown": copy,
                "components": [{ "id": component, "override_state": "degraded_performance" }],
            }),
            StatusCode::CREATED,
        )
        .await)
}

pub(super) async fn install(fixture: &mut Fixture, pairing: &Fixture, store: &Store, key: &Key, password: &str) {
    let http = Kind::Http(serde_json::from_value(json!({"url": PROBE_PATH})).unwrap());
    let monitor = monitor(
        store,
        key,
        "Example customer portal",
        "Checks the fixture customer portal.",
        http.clone(),
        true,
    )
    .await;
    let worker = self::monitor(
        store,
        key,
        "Example mail queue",
        "Receives fixture heartbeats.",
        Kind::Push,
        true,
    )
    .await;
    let remote_monitor = self::monitor(
        store,
        key,
        "Example nightly job",
        "Paused while the fixture is maintained.",
        http,
        false,
    )
    .await;
    add_results(store, monitor, true).await;
    add_results(store, worker, false).await;

    let page = id(&fixture
        .api(
            "/api/v1/pages",
            json!({
                "title": "Example Services", "slug": "example-services", "visibility": "public", "locale": "en",
                "description": "Availability and planned maintenance for the example services.",
            }),
            StatusCode::CREATED,
        )
        .await);
    let draft_page = id(&fixture.api("/api/v1/pages", json!({
        "title": "Services de démonstration", "slug": "services-fictifs", "visibility": "unlisted", "locale": "fr",
    }), StatusCode::CREATED).await);
    let groups = format!("/api/v1/pages/{page}/groups");
    let group = id(&fixture
        .api(
            &groups,
            json!({ "name": "Customer applications", "description": "Example services available to customers." }),
            StatusCode::CREATED,
        )
        .await);
    let components = format!("/api/v1/pages/{page}/components");
    let component = id(&fixture
        .api(
            &components,
            json!({
                "monitor_id": monitor, "group_id": group, "name": "Customer portal",
                "description": "Sign-in and account pages.", "published": true,
            }),
            StatusCode::CREATED,
        )
        .await);
    fixture
        .api(
            &components,
            json!({ "monitor_id": worker, "name": "Mail delivery", "published": true }),
            StatusCode::CREATED,
        )
        .await;
    fixture
        .api(&format!("/api/v1/pages/{page}/publish"), Value::Null, StatusCode::OK)
        .await;
    let frozen = id(&fixture.api("/api/v1/pages", json!({
        "title": "Services de démonstration archivés", "slug": "frozen-services", "visibility": "unlisted", "locale": "fr",
    }), StatusCode::CREATED).await);
    fixture.api(&format!("/api/v1/pages/{frozen}/components"), json!({
        "monitor_id": monitor, "name": "Portail client", "description": "Connexion et comptes de démonstration.", "published": true,
    }), StatusCode::CREATED).await;
    fixture
        .api(&format!("/api/v1/pages/{frozen}/publish"), Value::Null, StatusCode::OK)
        .await;
    let unavailable = id(&fixture.api("/api/v1/pages", json!({
        "title": "Unavailable Example Services", "slug": "unavailable-services", "visibility": "unlisted", "locale": "en",
    }), StatusCode::CREATED).await);
    fixture
        .api(
            &format!("/api/v1/pages/{unavailable}/publish"),
            Value::Null,
            StatusCode::OK,
        )
        .await;

    let active = incident(
        fixture,
        page,
        component,
        "Customer portal response times",
        "We are investigating slower page responses in the example portal.",
    )
    .await;
    fixture
        .api(
            &format!("/api/v1/incidents/{active}/publish"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    let resolved = incident(
        fixture,
        page,
        component,
        "Account pages were delayed",
        "The example portal was serving requests slowly.",
    )
    .await;
    fixture
        .api(
            &format!("/api/v1/incidents/{resolved}/publish"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    fixture
        .api(
            &format!("/api/v1/incidents/{resolved}/resolve"),
            json!({"body_markdown":"The example portal has recovered."}),
            StatusCode::OK,
        )
        .await;
    let draft = incident(
        fixture,
        page,
        component,
        "Investigate example deployment",
        "A draft for the example operations team.",
    )
    .await;
    let template = id(&fixture
        .api(
            "/api/v1/incident-templates",
            json!({
                "name": "Slow HTTP responses", "title": "Customer portal response times", "impact": "minor",
                "body_markdown": "We are investigating slower responses from the example service.",
            }),
            StatusCode::CREATED,
        )
        .await);

    let maintenance = id(&fixture
        .api(
            "/api/v1/maintenances",
            json!({
                "name": "Example portal maintenance", "monitor_ids": [monitor],
                "schedule": { "kind": "single", "starts": "2026-12-14T12:00", "duration_minutes": 45 },
            }),
            StatusCode::CREATED,
        )
        .await);
    let announcement = id(&fixture.api(&format!("/api/v1/maintenances/{maintenance}/announcements"), json!({
        "page_id": page, "occurrence": MAINTENANCE_START, "name": "Scheduled portal update",
        "body_markdown": "The example portal may restart during the maintenance window.", "component_ids": [component],
    }), StatusCode::OK).await);
    let notification = id(&fixture.api("/api/v1/notifications", json!({
        "type": "email", "name": "Example operations inbox", "secrets": {"recipient": "operations@example.test"},
    }), StatusCode::CREATED).await);

    // The page and incident APIs use the system clock when writing. Give the
    // resulting rows fixed timestamps and stable public anchors before serving.
    store
        .write(move |tx| {
            tx.execute("UPDATE page_group SET updated_at = ?1", [NOW])?;
            tx.execute("UPDATE page_component SET updated_at = ?1", [NOW])?;
            tx.execute(
                "UPDATE incident SET created_at = ?1 - 120, updated_at = ?1 - 30,
                        published_at = CASE WHEN published_at IS NOT NULL THEN ?1 - 90 END,
                        resolved_at = CASE WHEN resolved_at IS NOT NULL THEN ?1 - 30 END",
                [NOW],
            )?;
            tx.execute("UPDATE incident_update SET display_at = ?1 - 120 + id * 12", [NOW])?;
            tx.execute(
                "UPDATE maintenance_announcement SET created_at = ?1, updated_at = ?1",
                [NOW],
            )?;
            tx.execute("UPDATE audit_event SET occurred_at = ?1 - 120 + id", [NOW])?;
            tx.execute(
                "UPDATE status_page SET public_id = 'p-example-services' WHERE id = ?1",
                [page],
            )?;
            tx.execute(
                "UPDATE page_component SET public_id = 'c-customer-portal' WHERE id = ?1",
                [component],
            )?;
            tx.execute(
                "UPDATE incident SET public_id = 'i-portal-latency' WHERE id = ?1",
                [active],
            )?;
            tx.execute(
                "UPDATE incident SET public_id = 'i-portal-recovered' WHERE id = ?1",
                [resolved],
            )?;
            tx.execute(
                "UPDATE maintenance_announcement SET public_id = 'm-portal-update' WHERE id = ?1",
                [announcement],
            )?;
            tx.execute("UPDATE status_page SET updated_at = ?1", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();

    let fresh = fixture.sessions["owner"].clone();
    let response = fixture.form(&format!("{ADMIN}/tokens"), &fresh, &TOKEN_FIELDS).await;
    fixture
        .prepared(
            "access-reauthentication-required",
            response,
            StatusCode::FORBIDDEN,
            |html| html,
        )
        .await;
    let digest = credential_digest(&fresh.value);
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE account_session SET reauthenticated_at = ?1 WHERE token_hash = ?2",
                params![NOW, digest.as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let collector = prepare_collector(fixture, pairing, store, &fresh).await;
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE monitor SET location_id = ?1 WHERE org_id = ?2 AND id = ?3",
                params![collector, SCOPE.org_id, remote_monitor],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let shared = id(&fixture
        .api(
            "/api/v1/platform/collectors",
            json!({
                "name": "Example shared collector", "region": "Example Region",
            }),
            StatusCode::CREATED,
        )
        .await);
    prepare_forms(fixture, store, &fresh, password, draft_page).await;

    let monitor_href = format!("{ADMIN}/monitors/{monitor}");
    let monitor_detail = fixture.get(&monitor_href, Some(&fresh)).await;
    fixture
        .prepared(
            "monitor-delete-confirmation",
            monitor_detail,
            StatusCode::OK,
            |mut html| {
                // Open the existing disclosure around the rendered delete form.
                let delete_form = format!("action=\"{monitor_href}/delete\"");
                let form = html.find(&delete_form).expect("monitor delete form");
                let disclosure = html[..form].rfind("<details>").expect("monitor delete disclosure");
                assert!(!html[disclosure..form].contains("</details>"));
                html.insert_str(disclosure + "<details".len(), " open");
                html
            },
        )
        .await;

    let layout = format!("{ADMIN}/pages/{page}/components");
    let announcement_root = format!("{ADMIN}/maintenances/{maintenance}/announcements");
    fixture.screens.extend([
        Screen::new("sign-in", "/app/sign-in").session("guest"),
        Screen::new("sign-in-second-factor", "/app/sign-in/second-factor").session("mfa"),
        Screen::new("recover-password", "/app/recover").session("guest"),
        Screen::new("email-sign-in", "/app/email-sign-in").session("guest"),
        Screen::new("accept-invitation", "/app/invitations/accept").session("guest"),
        Screen::admin("accept-invitation-existing", "/app/invitations/accept"),
        Screen::admin("reauthenticate", "/app/account/reauthenticate"),
        Screen::admin("account", "/app/account"),
        Screen::new("account-french", "/app/account").session("editor"),
        Screen::admin("organisations", "/app/organisations"),
        Screen::admin("platform-settings", "/platform/settings"),
        Screen::admin("organisation-settings", format!("{ADMIN}/settings")),
        Screen::admin("members", format!("{ADMIN}/members")),
        Screen::admin("tokens", format!("{ADMIN}/tokens")),
        Screen::admin("monitors", format!("{ADMIN}/monitors")),
        Screen::admin("monitors-preview", format!("{ADMIN}/monitors?preview={monitor}")),
        Screen::new("monitors-reader", format!("{ADMIN}/monitors")).session("viewer"),
        Screen::admin("monitors-empty", "/app/o/empty/monitors"),
        Screen::admin("monitor-create", format!("{ADMIN}/monitors/new")),
        Screen::admin("monitor-edit", format!("{ADMIN}/monitors/{monitor}/edit")),
        Screen::admin("monitor-clone", format!("{ADMIN}/monitors/{monitor}/clone")),
        Screen::admin("monitor-detail", monitor_href),
        Screen::admin("monitor-detail-remote", format!("{ADMIN}/monitors/{remote_monitor}")),
        Screen::admin(
            "monitor-results",
            format!("{ADMIN}/monitors/{monitor}?period=7d&table=true"),
        ),
        Screen::admin("incidents", format!("{ADMIN}/incidents")),
        Screen::admin("incidents-empty", "/app/o/empty/incidents"),
        Screen::new("incidents-reader", format!("{ADMIN}/incidents")).session("viewer"),
        Screen::admin("incident-create", format!("{ADMIN}/incidents/new")),
        Screen::admin("incident-detail", format!("{ADMIN}/incidents/{active}")),
        Screen::admin("incident-draft", format!("{ADMIN}/incidents/{draft}")),
        Screen::admin("incident-resolved", format!("{ADMIN}/incidents/{resolved}")),
        Screen::admin(
            "incident-templates",
            format!("{ADMIN}/incident-templates?template={template}"),
        ),
        Screen::admin("pages", format!("{ADMIN}/pages")),
        Screen::new("pages-reader", format!("{ADMIN}/pages")).session("viewer"),
        Screen::admin("pages-empty", "/app/o/empty/pages"),
        Screen::admin("page-create", format!("{ADMIN}/pages/new")),
        Screen::admin("page-draft", format!("{ADMIN}/pages/{draft_page}/edit")),
        Screen::admin("page-edit", format!("{ADMIN}/pages/{page}/edit")),
        Screen::new("page-reader", format!("{ADMIN}/pages/{page}/edit")).session("viewer"),
        Screen::admin("page-components", &layout),
        Screen::admin(
            "page-component-edit",
            format!("{layout}?panel=edit_component&item={component}"),
        ),
        Screen::admin(
            "page-component-override",
            format!("{layout}?panel=force&item={component}"),
        ),
        Screen::new("page-components-reader", &layout).session("viewer"),
        Screen::admin("maintenances", format!("{ADMIN}/maintenances")),
        Screen::new("maintenances-reader", format!("{ADMIN}/maintenances")).session("viewer"),
        Screen::admin("maintenance-edit", format!("{ADMIN}/maintenances/{maintenance}/edit")),
        Screen::admin("announcement-create", &announcement_root),
        Screen::admin("announcement-edit", format!("{announcement_root}/{announcement}")),
        Screen::admin("announcement-history", format!("{announcement_root}/history")),
        Screen::admin("notifications", format!("{ADMIN}/notifications")),
        Screen::admin("notification-edit", format!("{ADMIN}/notifications/{notification}")),
        Screen::new("notifications-reader", format!("{ADMIN}/notifications")).session("viewer"),
        Screen::admin("collectors", format!("{ADMIN}/collectors")),
        Screen::admin("collector-create", format!("{ADMIN}/collectors/new")),
        Screen::admin("collector-detail", format!("{ADMIN}/collectors/{collector}")),
        Screen::admin("platform-collectors", "/platform/collectors"),
        Screen::admin("platform-collector-create", "/platform/collectors/new"),
        Screen::admin("platform-collector-detail", format!("/platform/collectors/{shared}")),
        Screen::new("error-signed-out", format!("{ADMIN}/monitors")).status(StatusCode::UNAUTHORIZED),
        Screen::new("error-forbidden", format!("{ADMIN}/members"))
            .session("viewer")
            .status(StatusCode::FORBIDDEN),
        Screen::admin("error-not-found", format!("{ADMIN}/missing")).status(StatusCode::NOT_FOUND),
        Screen::new("public-overview", format!("{PUBLIC}/")).ready(".status-banner"),
        Screen::new("public-overview-frozen", FROZEN_PUBLIC).ready(".frozen"),
        Screen::new("public-unavailable", UNAVAILABLE_PUBLIC).ready("#view .unavailable"),
        Screen::new(
            "public-history",
            format!("{PUBLIC}/history?from=2026-12-14&to=2026-12-14"),
        )
        .ready(".day-group"),
        Screen::new(
            "public-history-empty",
            format!("{PUBLIC}/history?from=2026-11-01&to=2026-11-30"),
        )
        .ready("#view .archive-empty"),
        Screen::new("public-incident", format!("{PUBLIC}/incidents/i-portal-latency")).ready(".event-timeline"),
        Screen::new("public-maintenance", format!("{PUBLIC}/incidents/m-portal-update")).ready(".event-timeline"),
        Screen::new("public-not-found", "/p/missing/").status(StatusCode::NOT_FOUND),
        Screen::new("public-incident-not-found", format!("{PUBLIC}/incidents/i-missing")).status(StatusCode::NOT_FOUND),
    ]);
    fixture.screens.extend(MONITOR_VARIANTS.iter().map(|kind| {
        Screen::admin(
            format!("monitor-create-{kind}"),
            format!("{ADMIN}/monitors/new?kind={kind}"),
        )
    }));
    // Keep the existing audit-log example separate from the import scenarios.
    let audit_log = fixture.get(&format!("{ADMIN}/audit"), Some(&fresh)).await;
    fixture
        .prepared("audit-log", audit_log, StatusCode::OK, |html| html)
        .await;
    appearance::prepare(fixture, draft_page).await;
}

async fn prepare_collector(fixture: &mut Fixture, pairing: &Fixture, store: &Store, fresh: &Cookie) -> i64 {
    let path = format!("{ADMIN}/collectors/new");
    let response = pairing
        .form(
            &path,
            fresh,
            &[
                ("name", "Example regional collector"),
                ("region", ""),
                ("request_key", "e5014599-e880-43b4-b78f-0d8c0bded8b2"),
            ],
        )
        .await;
    fixture
        .prepared("collector-pair", response, StatusCode::CREATED, |html| {
            let (_, code) = html.split_once("<code id=\"pairing-token\">").unwrap();
            let (code, _) = code.split_once("</code>").unwrap();
            assert!(!code.is_empty());
            assert!(html.contains("https://status.example.com"));
            html.replace(code, "fixture-collector-pairing-code")
        })
        .await;

    let response = pairing
        .form(
            &path,
            fresh,
            &[
                ("name", "Example regional collector"),
                ("region", ""),
                ("request_key", "e5014599-e880-43b4-b78f-0d8c0bded8b2"),
            ],
        )
        .await;
    fixture
        .prepared("collector-feedback", response, StatusCode::CONFLICT, |html| html)
        .await;
    store
        .read(|db| {
            Ok(db.query_row(
                "SELECT id FROM location WHERE org_id = 1 AND name = 'Example regional collector'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

async fn prepare_forms(fixture: &mut Fixture, store: &Store, fresh: &Cookie, password: &str, page: i64) {
    let response = fixture.form(&format!("{ADMIN}/tokens"), fresh, &TOKEN_FIELDS).await;
    fixture
        .prepared("token-issued", response, StatusCode::CREATED, |html| {
            hide(&html, "<code>", "fixture-integration-token")
        })
        .await;
    let response = fixture
        .form(
            &format!("{ADMIN}/pages/{page}/edit"),
            fresh,
            &[
                ("title", "Changes kept in the example form"),
                ("slug", "not a public slug"),
                ("locale", "en"),
                ("visibility", "unlisted"),
            ],
        )
        .await;
    fixture
        .prepared("page-field-error", response, StatusCode::UNPROCESSABLE_ENTITY, |html| {
            html
        })
        .await;

    let guest = fixture.sessions["guest"].clone();
    let response = fixture
        .form(
            "/app/sign-in",
            &guest,
            &[("email", OWNER), ("password", "wrong example password")],
        )
        .await;
    fixture
        .prepared("sign-in-error", response, StatusCode::UNAUTHORIZED, |html| html)
        .await;
    let response = fixture.form("/app/recover", &guest, &[("email", OWNER)]).await;
    fixture
        .prepared("recover-code-requested", response, StatusCode::ACCEPTED, |html| html)
        .await;
    let response = fixture.form("/app/email-sign-in", &guest, &[("email", OWNER)]).await;
    fixture
        .prepared("email-code-requested", response, StatusCode::ACCEPTED, |html| html)
        .await;

    let response = fixture
        .form("/app/account/totp/start", fresh, &[("password", password)])
        .await;
    fixture
        .prepared("account-two-factor-setup", response, StatusCode::OK, |html| {
            hide(&html, "<code>", "ABCD EFGH IJKL MNOP QRST UVWX YZ23 4567")
        })
        .await;

    // Stage a pending challenge for the actual second-factor form, leaving the
    // regular account ready for the browser's password sign-in journey.
    let mfa = fixture.open_pre_session().await;
    let pre = twt_status::http::admin::credential_digest(&mfa.value);
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO account_challenge (account_id, pre_session_id, kind, token_hash, created_at, expires_at)
             SELECT a.id, p.id, 'mfa', p.token_hash, ?1, ?2 FROM account a, pre_session p
             WHERE a.email = ?3 AND p.token_hash = ?4",
                params![NOW, NOW + 300, OWNER, pre.as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    fixture.sessions.insert("mfa", mfa);
}

fn hide(html: &str, marker: &str, replacement: &str) -> String {
    let (beginning, rest) = html.split_once(marker).expect("one-time value markup");
    let (_, ending) = rest.split_once("</code>").expect("closing tag after one-time value");
    format!("{beginning}{marker}{replacement}</code>{ending}")
}
