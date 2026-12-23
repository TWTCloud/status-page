use status_page::collector_contract::*;
use status_page::crypto::Secret;
use status_page::engine::{Beat, Status};
use status_page::monitor::{HttpSpec, Kind, Timing};
use status_page::probe::TlsInfo;
use status_page::store::OrgScope;
use uuid::Uuid;

const FIRST: OrgScope = OrgScope { org_id: 1 };
const SECOND: OrgScope = OrgScope { org_id: 2 };
const SHARED: i64 = 10;
const PRIVATE: i64 = 11;

fn assignment(scope: OrgScope, location_id: i64) -> ScopedAssignment {
    ScopedAssignment {
        scope,
        location_id,
        monitor_id: scope.org_id,
        generation: AssignmentGeneration::new(2).unwrap(),
    }
}

fn http_probe() -> Kind {
    let mut spec = HttpSpec::new("https://example.com/".parse().unwrap());
    spec.query = Some(Secret::new("probe-secret-fixture"));
    Kind::Http(spec)
}

#[test]
fn foreign_location_is_indistinguishable_from_missing() {
    let private = Location {
        id: PRIVATE,
        kind: LocationKind::Private { owner: FIRST },
    };
    assert_eq!(resolve_location(FIRST, PRIVATE, Some(&private)), Ok(&private));
    assert_eq!(
        resolve_location(SECOND, PRIVATE, Some(&private)).unwrap_err(),
        resolve_location(SECOND, PRIVATE, None).unwrap_err(),
    );
    let shared = Location {
        id: SHARED,
        kind: LocationKind::Shared {
            region: "test-region".into(),
        },
    };
    assert_eq!(resolve_location(SECOND, SHARED, Some(&shared)), Ok(&shared));
}

#[test]
fn agent_scope_is_collector_bound() {
    let shared = AgentPrincipal::shared(SHARED);
    let private = AgentPrincipal::private(PRIVATE, FIRST);
    let shared_location = Location {
        id: SHARED,
        kind: LocationKind::Shared {
            region: "test-region".into(),
        },
    };
    let private_location = Location {
        id: PRIVATE,
        kind: LocationKind::Private { owner: FIRST },
    };
    for scope in [FIRST, SECOND] {
        let assigned = assignment(scope, SHARED);
        assert!(assigned.authorizes(shared, &shared_location, assigned.generation));
        assert!(!assigned.authorizes(private, &shared_location, assigned.generation));
    }
    let owned = assignment(FIRST, PRIVATE);
    assert!(owned.authorizes(private, &private_location, owned.generation));
    assert!(!owned.authorizes(shared, &private_location, owned.generation));
    assert!(!assignment(SECOND, PRIVATE).authorizes(private, &private_location, owned.generation));
    assert!(!owned.authorizes(AgentPrincipal::shared(PRIVATE), &private_location, owned.generation));
}

#[test]
fn stale_assignment_cannot_commit() {
    let current = assignment(FIRST, PRIVATE);
    let agent = AgentPrincipal::private(PRIVATE, FIRST);
    let location = Location {
        id: PRIVATE,
        kind: LocationKind::Private { owner: FIRST },
    };
    assert!(!current.authorizes(agent, &location, AssignmentGeneration::INITIAL));
    assert!(current.authorizes(agent, &location, current.generation));
}

#[test]
fn unsupported_kind_is_unavailable_without_discarding_the_snapshot() {
    let request = ProtocolOffer::parse("2,1", "1.0.0", "http,future-check", "proxy").unwrap();
    assert_eq!(request.negotiate().unwrap(), ProtocolVersion::V1);
    let shared = LocationKind::Shared {
        region: "test-region".into(),
    };
    assert_eq!(
        eligibility(&shared, &request.capabilities, "future-check", Transport::Direct),
        Err(UnavailableReason::LocationPolicy),
    );
    assert_eq!(
        eligibility(&shared, &request.capabilities, "http", Transport::Proxy),
        Err(UnavailableReason::LocationPolicy),
    );
    let private = LocationKind::Private { owner: FIRST };
    assert_eq!(
        eligibility(&private, &request.capabilities, "future-check", Transport::Direct),
        Err(UnavailableReason::UnsupportedKind),
    );
    assert_eq!(
        eligibility(&private, &request.capabilities, "http", Transport::Proxy),
        Ok(())
    );
    assert_eq!(
        eligibility(
            &LocationKind::Local,
            &Capabilities::compiled(),
            "future-check",
            Transport::Direct
        ),
        Err(UnavailableReason::UnsupportedKind),
    );
    for kind in ["push", "group"] {
        assert_eq!(
            eligibility(&shared, &request.capabilities, kind, Transport::Direct),
            Err(UnavailableReason::LocalOnly),
        );
    }
    let mut wire = fixtures::snapshot();
    let mut unknown = wire["assignments"][0].clone();
    unknown["settings"]["monitor_id"] = 2.into();
    unknown["probe"] = serde_json::json!({"type":"future-check", "spec":{"data":"ignored"}});
    wire["assignments"].as_array_mut().unwrap().push(unknown);
    let snapshot: ExecutionSnapshot = serde_json::from_value(wire).unwrap();
    assert!(snapshot.assignments[0].probe.kind().is_ok());
    let unknown = snapshot.assignments[1].probe.kind().unwrap_err();
    assert_eq!(unknown.as_str(), "future-check");
    assert!(!serde_json::to_string(&snapshot.wire()).unwrap().contains("ignored"));
}

#[test]
fn secrets_only_appear_in_the_assigned_execution_snapshot() {
    let current = assignment(FIRST, PRIVATE);
    let placement = Location {
        id: PRIVATE,
        kind: LocationKind::Private { owner: FIRST },
    };
    let settings = ExecutionSettings::new(current, Timing::default());
    let capabilities = Capabilities::compiled();
    assert!(matches!(
        ExecutionAssignment::project(
            AgentPrincipal::private(PRIVATE, SECOND),
            current,
            &placement,
            &capabilities,
            settings.clone(),
            "http",
            || panic!("a foreign credential must not open secrets"),
        ),
        Err(ProjectionError::Unauthorized),
    ));
    let for_agent = ExecutionAssignment::project(
        AgentPrincipal::private(PRIVATE, FIRST),
        current,
        &placement,
        &capabilities,
        settings,
        "http",
        || Ok(http_probe()),
    )
    .unwrap();
    let snapshot = ExecutionSnapshot {
        collector_id: PRIVATE,
        revision: ConfigRevision(1),
        assignments: vec![for_agent],
        unavailable: vec![],
    };
    assert!(!format!("{snapshot:?}").contains("probe-secret-fixture"));
    assert!(serde_json::to_string(&snapshot.wire())
        .unwrap()
        .contains("probe-secret-fixture"));

    let beat = Beat {
        uuid: Uuid::new_v4(),
        org_id: FIRST.org_id,
        monitor_id: current.monitor_id,
        time: fixtures::NOW,
        status: Status::Up,
        msg: "probe-secret-fixture".into(),
        ping_ms: Some(5),
        important: true,
        duration_s: 30,
        retries: 0,
    };
    let tls = TlsInfo {
        not_after: fixtures::NOW + 100,
        fingerprint_sha256: "ab".repeat(32),
        subject: beat.msg.clone(),
        issuer: beat.msg.clone(),
    };
    let envelope = BeatEnvelope::from_beat(&beat, current.generation, Some(&tls)).unwrap();
    let json = serde_json::to_value(envelope).unwrap();
    assert_eq!(json["uuid"], beat.uuid.to_string());
    assert_eq!(json["diagnostic"], "up");
    for field in ["org_id", "msg", "notify"] {
        assert!(json.get(field).is_none());
    }
    assert!(!json.to_string().contains("probe-secret-fixture"));
}

#[test]
fn shared_snapshot_projects_two_organisations_and_private_projects_one() {
    let shared = Location {
        id: SHARED,
        kind: LocationKind::Shared {
            region: "test-region".into(),
        },
    };
    let private = Location {
        id: PRIVATE,
        kind: LocationKind::Private { owner: FIRST },
    };
    let capabilities = Capabilities::compiled();
    let project = |scope, location: &Location, principal| {
        let assigned = assignment(scope, location.id);
        ExecutionAssignment::project(
            principal,
            assigned,
            location,
            &capabilities,
            ExecutionSettings::new(assigned, Timing::default()),
            "http",
            || Ok(http_probe()),
        )
    };
    let shared_agent = AgentPrincipal::shared(SHARED);
    let private_agent = AgentPrincipal::private(PRIVATE, FIRST);
    let snapshot = ExecutionSnapshot {
        collector_id: SHARED,
        revision: ConfigRevision(1),
        assignments: [FIRST, SECOND]
            .into_iter()
            .map(|scope| project(scope, &shared, shared_agent).unwrap())
            .collect(),
        unavailable: Vec::new(),
    };
    let wire = serde_json::to_value(snapshot.wire()).unwrap();
    assert_eq!(wire["assignments"][0]["settings"]["org_id"], FIRST.org_id);
    assert_eq!(wire["assignments"][1]["settings"]["org_id"], SECOND.org_id);
    assert!(matches!(
        project(SECOND, &private, private_agent),
        Err(ProjectionError::Unauthorized)
    ));
    assert_eq!(
        project(FIRST, &private, private_agent).unwrap().settings.org_id,
        FIRST.org_id
    );
}

#[test]
fn wire_examples_match_crate_dtos_and_openapi_31() {
    use serde_json::Value;
    let operations = openapi();
    let get = &operations[0];
    let post = &operations[1];
    assert_eq!((get.method.as_str(), get.path), ("GET", MONITORS_PATH));
    assert_eq!((post.method.as_str(), post.path), ("POST", HEARTBEATS_PATH));
    let config = &get.operation["responses"]["200"]["content"]["application/json"];
    let batch = &post.operation["requestBody"]["content"]["application/json"];
    let ack = &post.operation["responses"]["200"]["content"]["application/json"];
    let problem = &post.operation["responses"]["422"]["content"]["application/problem+json"];
    fn validate(example: &Value, schema: &Value) {
        jsonschema::draft202012::new(schema).unwrap().validate(example).unwrap();
    }
    for media in [config, batch, ack, problem] {
        validate(&media["example"], &media["schema"]);
    }
    let snapshot: ExecutionSnapshot = serde_json::from_value(config["example"].clone()).unwrap();
    validate(&serde_json::to_value(snapshot.wire()).unwrap(), &config["schema"]);
    let batch: HeartbeatBatch = serde_json::from_value(batch["example"].clone()).unwrap();
    assert!(batch.beats[0].is_live_at(fixtures::NOW));
    let ack: BatchAck = serde_json::from_value(ack["example"].clone()).unwrap();
    assert_eq!(batch.beats[0].uuid(), ack.results[0].uuid);
    assert_eq!(
        get.operation["responses"]["304"]["headers"]["Cache-Control"]["schema"]["const"],
        "no-store"
    );
    assert_eq!(post.operation["requestBody"]["x-max-body-bytes"], MAX_BATCH_BYTES);
}

#[test]
fn receive_clock_batch_bounds_and_item_age_have_independent_boundaries() {
    let batch: HeartbeatBatch = serde_json::from_value(fixtures::batch()).unwrap();
    for offset in [-60, 60] {
        assert!(ReceiveClock(fixtures::NOW + offset)
            .validate(batch.clone(), MAX_BATCH_BYTES)
            .is_ok());
    }
    for offset in [-61, 61] {
        assert!(matches!(
            ReceiveClock(fixtures::NOW + offset).validate(batch.clone(), 512),
            Err(ProtocolError::ClockSkew)
        ));
    }
    assert!(matches!(
        ReceiveClock(fixtures::NOW).validate(batch.clone(), MAX_BATCH_BYTES + 1),
        Err(ProtocolError::BodyTooLarge)
    ));
    let overfull = HeartbeatBatch {
        beats: vec![batch.beats[0].clone(); MAX_BATCH_BEATS + 1],
        ..batch.clone()
    };
    assert!(matches!(
        ReceiveClock(fixtures::NOW).validate(overfull, 512),
        Err(ProtocolError::InvalidBatch)
    ));
    let beat = &batch.beats[0];
    assert!(beat.is_live_at(fixtures::NOW + 599));
    assert!(!beat.is_live_at(fixtures::NOW + 600));
    assert!(beat.admissible_at(fixtures::NOW - 60));
    assert!(!beat.admissible_at(fixtures::NOW - 61));
    assert!(beat.admissible_at(fixtures::NOW + REPLAY_HORIZON_S as i64));
    assert!(!beat.admissible_at(fixtures::NOW + REPLAY_HORIZON_S as i64 + 1));

    let marker = ReplayCompletion { id: Uuid::new_v4() };
    let completion = HeartbeatBatch {
        sent_at: fixtures::NOW,
        queue: QueueTelemetry::default(),
        replay_id: Some(marker.id),
        replay_complete: Some(marker),
        beats: vec![],
    };
    assert!(ReceiveClock(fixtures::NOW).validate(completion.clone(), 512).is_ok());
    let mismatched = HeartbeatBatch {
        replay_id: None,
        ..completion
    };
    assert!(matches!(
        ReceiveClock(fixtures::NOW).validate(mismatched, 512),
        Err(ProtocolError::InvalidBatch)
    ));
}

#[tokio::test]
async fn released_poll_rechecks_grant_and_detects_a_change_before_subscribing() {
    let grant = AgentGrant::new(AgentPrincipal::shared(SHARED), [1; 32]);
    let snapshot: ExecutionSnapshot = serde_json::from_value(fixtures::snapshot()).unwrap();
    let fake = fakes::Agent::new(
        grant.clone(),
        ConfigRead {
            snapshot: snapshot.clone(),
            etag: "\"first\"".into(),
        },
    );
    assert!(matches!(
        fake.authorize([2; 32], fixtures::NOW).await,
        Err(ProtocolError::Unauthorized)
    ));
    assert!(fake.authorize([1; 32], fixtures::NOW).await.unwrap() == grant);
    let first = fake
        .read(&grant, &Capabilities::compiled(), fixtures::NOW)
        .await
        .unwrap();
    fake.replace(ConfigRead {
        snapshot: ExecutionSnapshot {
            revision: ConfigRevision(2),
            ..snapshot
        },
        etag: "\"second\"".into(),
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        fake.wait_for_change(&grant, first.snapshot.revision),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!fake
        .record_contact(&grant, first.snapshot.revision, fixtures::NOW)
        .await
        .unwrap());
    assert_eq!(fake.last_contact_at(), None);
    assert!(fake
        .record_contact(&grant, ConfigRevision(2), fixtures::NOW)
        .await
        .unwrap());
    assert_eq!(fake.last_contact_at(), Some(fixtures::NOW));
    fake.revoke();
    assert!(matches!(
        fake.read(&grant, &Capabilities::compiled(), fixtures::NOW).await,
        Err(ProtocolError::Unauthorized)
    ));
}

#[test]
fn freshness_uses_contact_and_the_current_generation() {
    let generation = AssignmentGeneration::INITIAL;
    let observed = Some(LiveObservation {
        generation,
        observed_at: 20,
        status: Status::Down,
    });
    let view = |now, last_contact, interruption, generation| {
        FreshnessView::remote(
            CollectorContact::at(last_contact, now),
            generation,
            observed,
            interruption,
            now,
        )
    };
    assert!(!view(20, None, None, generation).current);
    assert!(view(109, Some(20), None, generation).current);
    assert_eq!(
        view(110, Some(20), None, generation),
        FreshnessView {
            current: false,
            observed: Some(Status::Down),
            data_delayed: true,
        }
    );
    assert_eq!(view(709, Some(20), None, generation).observed, Some(Status::Down));
    assert_eq!(view(710, Some(20), None, generation).observed, None);
    assert!(!view(500, Some(500), Some(110), generation).current);
    assert!(view(500, Some(500), None, generation).current);
    assert!(!view(500, Some(500), None, AssignmentGeneration::new(2).unwrap()).current);
}

#[test]
fn agent_headers_use_one_bearer_and_allow_no_query() {
    use http::{header, Request};
    use status_page::http::admin::agent_bearer_digest;
    let mut request = Request::get(MONITORS_PATH).body(()).unwrap();
    assert_eq!(
        agent_bearer_digest(&request.clone().into_parts().0)
            .unwrap_err()
            .status(),
        401
    );
    let credential = Uuid::new_v4().simple().to_string();
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, format!("Bearer {credential}").parse().unwrap());
    assert_eq!(
        agent_bearer_digest(&request.clone().into_parts().0).unwrap(),
        status_page::http::admin::credential_digest(&credential)
    );
    *request.uri_mut() = format!("{MONITORS_PATH}?anything=1").parse().unwrap();
    assert_eq!(agent_bearer_digest(&request.into_parts().0).unwrap_err().status(), 400);
    let mut headers = http::HeaderMap::new();
    headers.insert(PROTOCOL_HEADER, "2,1".parse().unwrap());
    headers.insert(VERSION_HEADER, "1.0.0".parse().unwrap());
    headers.insert(KINDS_HEADER, "http, future-check".parse().unwrap());
    assert_eq!(
        ProtocolOffer::from_config_headers(&headers).unwrap().negotiate(),
        Ok(ProtocolVersion::V1)
    );
    assert_eq!(
        ProtocolVersion::from_upload_headers(&headers),
        Err(ProtocolError::InvalidHeaders)
    );
    assert_eq!(
        ProtocolOffer::parse("2", "1.0.0", "http", "").unwrap().negotiate(),
        Err(ProtocolError::UnsupportedVersion)
    );
    headers.append(PROTOCOL_HEADER, "1".parse().unwrap());
    assert!(matches!(
        ProtocolOffer::from_config_headers(&headers),
        Err(ProtocolError::InvalidHeaders)
    ));
}

#[tokio::test]
async fn collector_routes_stay_unmounted_and_admin_adapter_is_unavailable_by_default() {
    use axum::body::Body;
    use axum::extract::State;
    use axum::routing::get;
    use axum::Router;
    use http::{header, Request};
    use status_page::http::admin::contract::{AdapterFuture, IdentityLookup, SessionIdentity};
    use status_page::http::admin::{credential_digest, AdminState, Locale, SessionRequest, SESSION_COOKIE};
    use status_page::http::{router_with_admin, AppState};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use tower::ServiceExt;

    struct SessionFixture([u8; 32]);
    impl IdentityLookup for SessionFixture {
        fn session(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
            Box::pin(async move {
                Ok((digest == self.0).then_some(SessionIdentity {
                    account_id: 1,
                    locale: Locale::En,
                    time_zone: "UTC".into(),
                    platform_admin: true,
                    verified_email: None,
                    confirmation: Default::default(),
                    reauthenticated_at: Some(fixtures::NOW),
                }))
            })
        }
        fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
            Box::pin(async { Ok(false) })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = status_page::store::Store::open(dir.path()).await.unwrap();
    let mut admin = AdminState::new(store.clone()).with_clock(|| fixtures::NOW);
    let cookie = Uuid::new_v4().simple().to_string();
    admin.identity = Arc::new(SessionFixture(credential_digest(&cookie)));
    let production = router_with_admin(AppState { store }, admin.clone());
    for (method, path) in [
        ("GET", MONITORS_PATH),
        ("POST", HEARTBEATS_PATH),
        ("GET", "/api/v1/collectors"),
    ] {
        let response = production
            .clone()
            .oneshot(Request::builder().method(method).uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
    }
    let fixture = Router::new()
        .route(
            "/fixture",
            get(|State(state): State<AdminState>, session: SessionRequest| async move {
                let actor = CollectorAdminActor::Platform(&session);
                state.collectors.list(actor, state.now()).await.map(|_| ())
            }),
        )
        .with_state(admin);
    let reply = fixture
        .oneshot(
            Request::get("/fixture")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), 503);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "application/problem+json");
}
