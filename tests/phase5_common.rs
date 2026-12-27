use serde_json::{json, Value};
use status_page::collector_contract::{
    fixtures, AgentPrincipal, AssignmentGeneration, Capabilities, ExecutionAssignment, ExecutionSettings, Location,
    LocationKind, ProjectionError, ScopedAssignment, Transport, UnavailableReason,
};
use status_page::crypto::Key;
use status_page::engine::{apply, MonitorState, Status};
use status_page::error::Error;
use status_page::import::{export, import};
use status_page::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
use status_page::probe::{Deadline, Failure};
use status_page::store::{OrgScope, Store};
use std::io::Write;
use std::time::Duration;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const PASSWORD: &str = "fixture-phase5-password";

fn redis() -> Value {
    json!({"type":"redis", "spec":{"host":"example.com", "tls":{"mode":"verified"},
        "password":PASSWORD, "key":"readiness"}})
}

fn http() -> Value {
    json!({"type":"http", "spec":{"url":"https://example.com"}})
}

async fn apply_import(store: &Store, key: &Key, document: Value) -> status_page::error::Result<()> {
    let mut input = tempfile::NamedTempFile::new().unwrap();
    write!(input, "{document}").unwrap();
    import(store, key, input.path()).await?;
    Ok(())
}

fn document(kind: Value) -> Value {
    json!({"monitors":[{"name":"Readiness", "kind":kind}]})
}

#[tokio::test]
async fn phase5_secrets_are_sealed_and_write_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    apply_import(&store, &key, document(redis())).await.unwrap();
    let sealed: Vec<u8> = store
        .read(|conn| Ok(conn.query_row("SELECT spec FROM monitor", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert!(!sealed.windows(PASSWORD.len()).any(|part| part == PASSWORD.as_bytes()));
    let exported = export(&SCOPE, &store, &key).await.unwrap();
    assert_eq!(exported["monitors"][0]["kind"]["spec"]["password"], json!({"set":true}));
    assert!(!exported.to_string().contains(PASSWORD));
    apply_import(&store, &key, exported.clone()).await.unwrap();
    let monitor = repo::list(&SCOPE, &store, &key).await.unwrap().pop().unwrap();
    let Kind::Redis(spec) = monitor.kind else {
        panic!("expected Redis")
    };
    assert_eq!(spec.password.unwrap().expose(), PASSWORD);
    let mut new_monitor = exported;
    new_monitor["monitors"][0]["name"] = json!("New monitor");
    assert!(matches!(
        apply_import(&store, &key, new_monitor).await,
        Err(Error::Validation(_))
    ));
}

fn assignment() -> ScopedAssignment {
    ScopedAssignment {
        scope: SCOPE,
        monitor_id: 1,
        location_id: 2,
        generation: AssignmentGeneration::INITIAL,
    }
}

fn assignment_settings(transport: Transport) -> ExecutionSettings {
    let mut settings = ExecutionSettings::new(assignment(), Timing::default());
    settings.transport = transport;
    settings
}

#[test]
fn foreign_config_is_404() {
    let location = Location {
        id: 2,
        kind: LocationKind::Private { owner: SCOPE },
    };
    let foreign = AgentPrincipal::private(location.id, OrgScope { org_id: 2 });
    let result = ExecutionAssignment::project(
        foreign,
        assignment(),
        &location,
        &Capabilities::compiled(),
        assignment_settings(Transport::Direct),
        "http",
        || panic!("opened foreign settings"),
    );
    assert!(matches!(result, Err(ProjectionError::Unauthorized)));
}

#[test]
fn shared_rejection_precedes_resolution() {
    let location = Location {
        id: 2,
        kind: LocationKind::Shared {
            region: "Fixture".into(),
        },
    };
    let platform = AgentPrincipal::shared(location.id);
    let caps = status_page::collector_contract::ProtocolOffer::parse("1", "1.1.0", "http,redis", "proxy")
        .unwrap()
        .capabilities;
    for (kind, transport) in [("http", Transport::Proxy), ("redis", Transport::Direct)] {
        let result = ExecutionAssignment::project(
            platform,
            assignment(),
            &location,
            &caps,
            assignment_settings(transport),
            kind,
            || panic!("opened settings for a rejected assignment"),
        );
        assert!(matches!(
            result,
            Err(ProjectionError::Unavailable(UnavailableReason::LocationPolicy))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn phase5_deadline_includes_resolution() {
    let deadline = Deadline::new(Duration::from_secs(5));
    let addresses = deadline
        .resolve_with(async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Ok(["192.0.2.1:6379".parse().unwrap()])
        })
        .await
        .unwrap();
    assert_eq!(addresses.len(), 1);
    assert_eq!(deadline.remaining(), Duration::from_secs(1));
    assert_eq!(
        deadline.run(tokio::time::sleep(Duration::from_secs(2))).await,
        Err(Failure::Timeout)
    );
}

#[test]
fn driver_diagnostics_are_redacted() {
    let error = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, PASSWORD);
    let result = Failure::from_io(&error).result();
    let mut unclassified = result.clone();
    unclassified.msg = error.to_string();
    assert_eq!(unclassified.phase5_safe().unwrap().msg, "unexpected reply");
    assert!(Failure::Unavailable.result().phase5_safe().is_none());
    assert_eq!(result.msg, "connection refused");
    assert_eq!(result.ping_ms, None);
    assert_eq!(result.tls, None);
}

#[test]
fn test_now_and_beat_use_safe_messages() {
    for failure in Failure::ALL {
        let Some(result) = failure.result().phase5_safe() else {
            continue;
        };
        let monitor = Monitor {
            id: 1,
            org_id: 1,
            name: "Fixture".into(),
            description: None,
            active: true,
            location_id: 1,
            kind: Kind::Http(HttpSpec::new("https://example.com".parse().unwrap())),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        };
        let (beat, _, _) = apply(
            &mut MonitorState::default(),
            &monitor,
            Some(result.clone()),
            false,
            fixtures::NOW,
        );
        assert_eq!(beat.status, Status::Down);
        assert_eq!(beat.msg, result.msg);
        assert!(beat.msg.chars().count() <= 200);
        assert!(!beat.msg.contains(PASSWORD));
        assert!(matches!(
            failure.test_code(),
            "failed" | "timeout" | "target_not_allowed"
        ));
    }
}

#[tokio::test]
async fn old_monitor_has_no_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    apply_import(&store, &key, document(http())).await.unwrap();
    let monitor = repo::list(&SCOPE, &store, &key).await.unwrap().pop().unwrap();
    assert_eq!(monitor.kind.transport(), Transport::Direct);
    let output = export(&SCOPE, &store, &key).await.unwrap();
    assert!(output["monitors"][0]["kind"]["spec"].get("proxy").is_none());
}

#[cfg(not(feature = "probe-redis"))]
#[tokio::test]
async fn disabled_kind_roundtrips_but_cannot_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    apply_import(&store, &key, document(redis())).await.unwrap();
    let monitor = repo::list(&SCOPE, &store, &key).await.unwrap().pop().unwrap();
    assert!(status_page::monitor::validate(&monitor).is_ok());
    assert_eq!(monitor.kind.name(), "redis");
    assert!(!Capabilities::compiled().supports_kind("redis"));
}

#[test]
fn collector_without_feature_is_unavailable() {
    let location = Location {
        id: 2,
        kind: LocationKind::Private { owner: SCOPE },
    };
    let advertised = status_page::collector_contract::ProtocolOffer::parse("1", "1.1.0", "http", "")
        .unwrap()
        .capabilities;
    let result = ExecutionAssignment::project(
        AgentPrincipal::private(location.id, SCOPE),
        assignment(),
        &location,
        &advertised,
        assignment_settings(Transport::Direct),
        "redis",
        || panic!("opened unavailable settings"),
    );
    assert!(matches!(
        result,
        Err(ProjectionError::Unavailable(UnavailableReason::UnsupportedKind))
    ));
}

#[tokio::test]
async fn socks4_rejects_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    for scheme in ["socks4", "socks4a"] {
        let mut kind = http();
        kind["spec"]["proxy"] = json!({"scheme":scheme,"host":"example.com","port":1080,
            "auth":{"username":"fixture-user","password":PASSWORD}});
        let Err(Error::Validation(fields)) = apply_import(&store, &key, document(kind)).await else {
            panic!("must reject SOCKS4 credentials with a field error");
        };
        assert!(fields.iter().any(|field| field.field == "proxy_auth"));
    }
}

#[tokio::test]
async fn migrates_all_v1_1_0_monitor_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let key = Key::from_bytes(&[7; 32]);
    let before = {
        let store = Store::open_phase_four_fixture(&data).await.unwrap();
        apply_import(&store, &key, json!({"monitors":[
            {"name":"Group", "kind":{"type":"group"}},
            {"name":"HTTP", "parent":"Group", "kind":http()},
            {"name":"Keyword", "kind":{"type":"keyword", "spec":{"http":{"url":"https://example.com"}, "check":{"keyword":"ready"}}}},
            {"name":"JSON", "kind":{"type":"json-query", "spec":{"http":{"url":"https://example.com"}, "check":{"path":"$.ready","operator":"==","expected":true}}}},
            {"name":"DNS", "kind":{"type":"dns", "spec":{"host":"example.com", "record_type":"A", "servers":"192.0.2.1"}}},
            {"name":"Port", "kind":{"type":"port", "spec":{"host":"example.com", "port":443}}},
            {"name":"Ping", "kind":{"type":"ping", "spec":{"host":"192.0.2.1"}}},
            {"name":"Push", "kind":{"type":"push"}, "token":"sp_fixture"}
        ]})).await.unwrap();
        store.write(|db| {
            db.execute("INSERT INTO monitor_tag (org_id,monitor_id,tag) SELECT org_id,id,'fixture' FROM monitor WHERE name='HTTP'", [])?;
            Ok(())
        }).await.unwrap();
        export(&SCOPE, &store, &key).await.unwrap()
    };
    let store = Store::open(&data).await.unwrap();
    let after = export(&SCOPE, &store, &key).await.unwrap();
    assert_eq!(before, after);
    store
        .read(|db| {
            assert_eq!(
                db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
                Store::SCHEMA_VERSION
            );
            assert_eq!(
                db.query_row("SELECT count(*) FROM monitor_tag", [], |r| r.get::<_, i64>(0))?,
                1
            );
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn sql_shape_rejects_raw_queries_and_keeps_parameters_out_of_the_statement() {
    use status_page::monitor::{Scalar, SqlDialect, SqlRead};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    for kind in ["mysql", "postgres", "sqlserver"] {
        let raw = json!({"type":kind, "spec":{"query":"SELECT 1"}});
        let Err(Error::Validation(fields)) = apply_import(&store, &key, document(raw)).await else {
            panic!("expected a field error for raw SQL");
        };
        assert_eq!(fields[0].field, "read");
        assert_eq!(fields[0].code, "use_relation_column_and_where_equal");
    }
    let mut read: SqlRead = serde_json::from_value(json!({"relation":"public.checks", "column":"value",
        "where_equal":{"column":"key","value":PASSWORD}}))
    .unwrap();
    for dialect in [SqlDialect::Mysql, SqlDialect::Postgres, SqlDialect::SqlServer] {
        let statement = read.statement(dialect).unwrap();
        assert!(!statement.sql.contains(PASSWORD));
        assert!(statement.sql.contains(dialect.parameter()));
        assert_eq!(statement.parameter, Some(&Scalar::Text(PASSWORD.into())));
    }
    read.relation = "invalid relation".into();
    assert!(read.statement(SqlDialect::Postgres).is_err());
}

#[tokio::test]
async fn proxy_alias_and_credentials_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let mut kind = http();
    kind["spec"]["proxy"] = json!({"scheme":"socks", "host":"example.com", "port":1080,
        "auth":{"username":"fixture-user", "password":PASSWORD}});
    apply_import(&store, &key, document(kind)).await.unwrap();
    let exported = export(&SCOPE, &store, &key).await.unwrap();
    let proxy = &exported["monitors"][0]["kind"]["spec"]["proxy"];
    assert_eq!(proxy["scheme"], "socks5h");
    assert_eq!(proxy["auth"]["password"], json!({"set":true}));
    apply_import(&store, &key, exported).await.unwrap();
    let monitor = repo::list(&SCOPE, &store, &key).await.unwrap().pop().unwrap();
    assert_eq!(monitor.kind.transport(), Transport::Proxy);
    let Kind::Http(spec) = monitor.kind else {
        panic!("expected HTTP")
    };
    assert_eq!(spec.proxy.unwrap().auth.unwrap().password.expose(), PASSWORD);
}

#[tokio::test]
async fn api_and_form_report_unavailable_without_running_or_revealing_credentials() {
    use axum::body::{to_bytes, Body};
    use axum::extract::ConnectInfo;
    use axum::http::{header, Method, Request, StatusCode};
    use axum::response::Response;
    use status_page::http::admin::{credential_digest, csrf_token, runtime::Runtime, SESSION_COOKIE};
    use status_page::settings::Settings;
    use std::{net::SocketAddr, sync::Arc};
    use tower::ServiceExt;
    use uuid::Uuid;

    const ORIGIN: &str = "https://status.example.com";
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let session = Uuid::new_v4().to_string();
    let digest = credential_digest(&session);
    store.write(move |tx| {
        tx.execute_batch(
            "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1);
             INSERT INTO account (id, email, password_hash, platform_admin, created_at) VALUES (1, 'owner@example.com', '', 1, 1);
             INSERT INTO membership VALUES (1, 1, 'owner', 1), (2, 1, 'owner', 1);",
        )?;
        tx.execute("INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
            VALUES (1, ?1, ?2, ?2, ?2, ?2)", (digest.as_slice(), fixtures::NOW))?;
        Ok(())
    }).await.unwrap();
    let settings: Settings = serde_json::from_value(json!({"listen":"127.0.0.1:0", "public_url":ORIGIN,
        "data_dir":data, "secret_key_file":dir.path().join("key")}))
    .unwrap();
    let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, Arc::new(|| fixtures::NOW))
        .await
        .unwrap();
    let app = runtime.router();
    let send = |method: Method, path: &str, organisation: &str, body: Value| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "status.example.com")
            .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", csrf_token(&session).expose())
            .header("x-organisation", organisation)
            .header("idempotency-key", Uuid::new_v4().to_string());
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        let mut request = request.body(body).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1234))));
        app.clone().oneshot(request)
    };
    async fn read(response: Response, expected: StatusCode) -> Value {
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(status, expected, "{}", String::from_utf8_lossy(&body));
        serde_json::from_slice(&body).unwrap()
    }
    let openapi = read(
        send(Method::GET, "/api/v1/openapi.json", "default", Value::Null)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    for (schema, secret_format) in [("MonitorProbeWrite", "oneOf"), ("MonitorProbeView", "properties")] {
        let probes = openapi["components"]["schemas"][schema]["oneOf"].as_array().unwrap();
        let redis = probes
            .iter()
            .find(|probe| probe["properties"]["type"]["const"] == "redis")
            .unwrap();
        let credentials = &redis["properties"]["spec"]["properties"]["password"]["anyOf"][0];
        assert!(credentials[secret_format].is_array() || credentials[secret_format].is_object());
    }
    let mut desired = json!({"name":"Readiness", "kind":redis()});
    let available = Capabilities::compiled().supports_kind("redis");
    let (id, created) = if available {
        let created = read(
            send(Method::POST, "/api/v1/monitors", "default", desired.clone())
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        (created["id"].as_i64().unwrap(), created)
    } else {
        // A portable import can supply an existing configuration after a build downgrade.
        apply_import(&store, &key, document(redis())).await.unwrap();
        let id = repo::list(&SCOPE, &store, &key).await.unwrap()[0].id;
        let created = read(
            send(Method::GET, &format!("/api/v1/monitors/{id}"), "default", Value::Null)
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(created["unavailable_reason"], "location_unsupported_kind");
        let tested = read(
            send(
                Method::POST,
                &format!("/api/v1/monitors/{id}/test"),
                "default",
                json!({}),
            )
            .await
            .unwrap(),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        assert_eq!(tested["code"], "location_probe_unavailable");
        runtime.start_checks().await.unwrap();
        store
            .read(|db| {
                for table in ["heartbeat", "notification_outbox"] {
                    assert_eq!(
                        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, u32>(0))?,
                        0
                    );
                }
                Ok(())
            })
            .await
            .unwrap();
        (id, created)
    };
    assert_eq!(created["kind"]["spec"]["password"], json!({"set":true}));
    assert!(!created.to_string().contains(PASSWORD));
    let path = format!("/api/v1/monitors/{id}");
    assert_eq!(
        send(Method::GET, &path, "other", Value::Null).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let edit = send(
        Method::GET,
        &format!("/app/o/default/monitors/{id}/edit"),
        "default",
        Value::Null,
    )
    .await
    .unwrap();
    assert_eq!(edit.status(), StatusCode::OK);
    let edit = to_bytes(edit.into_body(), 262_144).await.unwrap();
    let html = std::str::from_utf8(&edit).unwrap();
    assert!(html.contains("Secret saved") && html.contains("clear_password"));
    assert!(!html.contains(PASSWORD));
    if !available {
        runtime.registry().stop_all().await;
        return;
    }
    desired["kind"]["spec"]["password"] = json!({"set":true});
    let kept = read(
        send(Method::PUT, &path, "default", desired.clone()).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(kept["kind"]["spec"]["password"], json!({"set":true}));
    desired["kind"]["spec"]["password"] = json!("fixture-replacement");
    read(
        send(Method::PUT, &path, "default", desired.clone()).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    let Kind::Redis(spec) = repo::get(&SCOPE, &store, &key, id).await.unwrap().kind else {
        panic!("expected Redis")
    };
    assert_eq!(spec.password.unwrap().expose(), "fixture-replacement");
    desired["kind"]["spec"]["password"] = Value::Null;
    let cleared = read(
        send(Method::PUT, &path, "default", desired).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(cleared["kind"]["spec"].get("password").is_none());
    runtime.registry().stop_all().await;
}
