use rusqlite::{params, Connection};
use status_page::collector_contract::{
    fixtures, AckOutcome, AgentAuthorization, AgentConfiguration, Capabilities, CollectorContact, HeartbeatBatch,
    HeartbeatIngestion, ProtocolError, ReceiveClock, ReplayCompletion, UpdateFailure,
};
use status_page::crypto::Key;
use status_page::engine::retention::Cutoff;
use status_page::engine::Sink;
use status_page::store::{collectors::CollectorStore, OrgScope, Store, StoreSink};
use status_page::update_docker::FailureReason;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;
use uuid::Uuid;

const NOW: i64 = fixtures::NOW;
const PRIVATE: [u8; 32] = [3; 32];
const SHARED: [u8; 32] = [4; 32];
const MONITOR_SQL: &str =
    "INSERT INTO monitor (id, org_id, name, location_id, active, kind, spec, interval, retry_interval,
                          max_retries, timeout, resend_interval, upside_down, expiry_notification)
     VALUES (?1, ?2, 'Probe ' || ?1, ?3, 1, ?4, x'00', 60, 60, 1, 30, 0, 0, 1)";

fn private_dir() -> TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn key() -> Key {
    Key::from_bytes(&[8; 32])
}

fn adapter(store: &Store) -> CollectorStore {
    CollectorStore::with_clock(store.clone(), key(), || NOW)
}

async fn populate(store: &Store) {
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1);
                 INSERT INTO account (id, email, password_hash, created_at) VALUES (1, 'owner@example.org', '', 1);
                 UPDATE account SET platform_admin = 1, email_verified_at = 1 WHERE id = 1;
                 INSERT INTO membership VALUES (1, 1, 'owner', 1);
                 INSERT INTO location (id, org_id, name, kind) VALUES (10, 1, 'Private', 'agent');
                 INSERT INTO location (id, name, kind, region) VALUES (20, 'Shared', 'agent', 'test-region');
                 INSERT INTO notification (id, org_id, name, kind, config, is_default)
                 VALUES (1, 1, 'Default', 'webhook', x'00', 1),
                        (2, 2, 'Other default', 'webhook', x'00', 1);
                 INSERT INTO setting VALUES ('phase4_fixture', 'present');",
            )?;
            tx.execute(MONITOR_SQL, params![1, 1, 10, "http"])?;
            tx.execute(MONITOR_SQL, params![2, 2, 20, "http"])?;
            tx.execute("INSERT INTO monitor_notification VALUES (1, 1, 1)", [])?;
            tx.execute(
                "INSERT INTO api_token (org_id, name, hash, scope, agent_id, issued_by)
                 VALUES (1, 'Private', ?1, 'agent', 10, 1)",
                [PRIVATE.as_slice()],
            )?;
            tx.execute(
                "INSERT INTO platform_agent_token (collector_id, hash, issued_by, created_at)
                 VALUES (20, ?1, 1, 1)",
                [SHARED.as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn fixture() -> (TempDir, Store) {
    let dir = private_dir();
    let store = Store::open(dir.path()).await.unwrap();
    populate(&store).await;
    (dir, store)
}

async fn generation(store: &Store, id: i64) -> i64 {
    store
        .read(move |conn| {
            Ok(
                conn.query_row("SELECT assignment_generation FROM monitor WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .unwrap()
}

fn batch(now: i64, monitor: i64, generation: i64, observed_at: i64) -> HeartbeatBatch {
    let mut value = fixtures::batch();
    value["sent_at"] = now.into();
    value["beats"][0]["monitor_id"] = monitor.into();
    value["beats"][0]["generation"] = generation.into();
    value["beats"][0]["observed_at"] = observed_at.into();
    value["beats"][0]["status"] = "down".into();
    value["beats"][0]["diagnostic"] = "down".into();
    value["beats"][0]["tls"] = serde_json::json!({
        "not_after": NOW + 100_000, "fingerprint_sha256": "a".repeat(64)
    });
    serde_json::from_value(value).unwrap()
}

fn receive(now: i64, batch: HeartbeatBatch) -> status_page::collector_contract::ReceivedBatch {
    ReceiveClock(now).validate(batch, 1024).unwrap()
}

async fn counts(store: &Store) -> (i64, i64, i64, i64, i64) {
    store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT count(*) FROM collector_receipt), (SELECT count(*) FROM heartbeat),
                        (SELECT coalesce(sum(down + up), 0) FROM stat_daily),
                        (SELECT count(*) FROM cert_notice), (SELECT count(*) FROM notification_outbox)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn upgrade_0006_preserves_push_and_quarantines_legacy_agent() {
    let dir = private_dir();
    let store = Store::open_phase_three_fixture(dir.path()).await.unwrap();
    store
        .write(|tx| {
            tx.execute(MONITOR_SQL, params![1, 1, 1, "push"])?;
            tx.execute_batch(
                "INSERT INTO api_token (org_id, name, hash, scope, monitor_id, last_used_at)
                     VALUES (1, 'Push', zeroblob(32), 'push', 1, 23);
                 INSERT INTO api_token (org_id, name, hash, scope) VALUES (1, 'Unbound', randomblob(32), 'agent');
                 INSERT INTO account (id, email, password_hash, created_at) VALUES (1, 'owner@example.net', '', 1);
                 INSERT INTO membership VALUES (1, 1, 'owner', 1);
                 INSERT INTO location (id, org_id, name, kind) VALUES (10, 1, 'Private', 'agent');",
            )?;
            tx.execute(
                "INSERT INTO api_token (org_id, name, hash, scope, agent_id, issued_by)
                 VALUES (1, 'Bound', ?1, 'agent', 10, 1)",
                [PRIVATE.as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let store = Store::open(dir.path()).await.unwrap();
    let phase_four = Connection::open(dir.path().join("before-0010.sqlite3")).unwrap();
    assert_eq!(
        phase_four
            .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        9
    );
    store
        .read(|conn| {
            let push = conn.query_row(
                "SELECT hash, org_id, monitor_id, agent_id, last_used_at FROM api_token WHERE scope = 'push'",
                [],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )?;
            assert_eq!(push, (vec![0; 32], 1, 1, None, 23));
            assert!(!conn
                .prepare("SELECT 1 FROM api_token WHERE scope = 'agent' AND agent_id IS NULL AND revoked_at IS NULL")?
                .exists([])?);
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        adapter(&store).authorize([0; 32], NOW).await,
        Err(ProtocolError::Unauthorized)
    ));
    let bound = adapter(&store).authorize(PRIVATE, NOW).await.unwrap();
    assert_eq!(bound.principal.collector_id, 10);
}

#[tokio::test]
async fn failed_migration_leaves_a_retryable_database_and_snapshot() {
    let dir = private_dir();
    let store = Store::open_phase_three_fixture(dir.path()).await.unwrap();
    store
        .write(|tx| {
            tx.execute_batch(
                "CREATE TABLE collector_receipt (blocker TEXT); INSERT INTO collector_receipt VALUES ('keep');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    assert!(Store::open(dir.path()).await.is_err());
    let live_path = dir.path().join("status-page.sqlite3");
    for path in [&live_path, &dir.path().join("before-0008.sqlite3")] {
        let conn = Connection::open(path).unwrap();
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            7
        );
        assert!(conn
            .prepare("SELECT 1 FROM collector_receipt WHERE blocker = 'keep'")
            .unwrap()
            .exists([])
            .unwrap());
        assert!(conn.prepare("SELECT 1 FROM collector_contact").is_err());
    }
    Connection::open(live_path)
        .unwrap()
        .execute("DROP TABLE collector_receipt", [])
        .unwrap();
    Store::open(dir.path()).await.unwrap();
}

#[tokio::test]
async fn committed_batch_retry_has_one_effect() {
    let (dir, store) = fixture().await;
    let input = batch(NOW, 1, generation(&store, 1).await, NOW);
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    store
        .write(|tx| {
            tx.execute_batch("CREATE TRIGGER fail_upload BEFORE INSERT ON notification_outbox BEGIN SELECT RAISE(ABORT, 'fault'); END;")?;
            Ok(())
        })
        .await
        .unwrap();

    assert!(repo.ingest(&grant, receive(NOW, input.clone())).await.is_err());
    assert_eq!(counts(&store).await, (0, 0, 0, 0, 0));
    drop(repo);
    drop(store);
    let store = Store::open(dir.path()).await.unwrap();
    store
        .write(|tx| Ok(tx.execute("DROP TRIGGER fail_upload", [])?))
        .await
        .unwrap();
    let repo = adapter(&store);
    let first = repo.ingest(&grant, receive(NOW, input.clone())).await.unwrap();
    assert_eq!(first.results[0].outcome, AckOutcome::Accepted);
    let expected = counts(&store).await;
    assert_eq!(expected.0, 1);
    assert_eq!(expected.1, 1);
    assert_eq!(expected.2, 1);
    assert!(expected.3 > 0 && expected.4 > expected.3);
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    let repo = adapter(&store);
    let (a, b) = tokio::join!(
        repo.ingest(&grant, receive(NOW, input.clone())),
        repo.ingest(&grant, receive(NOW, input.clone())),
    );
    for retry in [a, b] {
        assert_eq!(retry.unwrap().results[0].outcome, AckOutcome::Duplicate);
    }
    let mut conflict = input.clone();
    conflict.beats[0].ping_ms = Some(999);
    assert_eq!(
        repo.ingest(&grant, receive(NOW, conflict)).await.unwrap().results[0].outcome,
        AckOutcome::Refused
    );
    assert_eq!(counts(&store).await, expected);

    StoreSink::new(store.clone())
        .prune_batch(Cutoff::Heartbeats(NOW + 1))
        .await
        .unwrap();
    assert_eq!(
        repo.ingest(&grant, receive(NOW, input)).await.unwrap().results[0].outcome,
        AckOutcome::Duplicate
    );
    assert_eq!(counts(&store).await, (1, 0, expected.2, expected.3, expected.4));
}

#[tokio::test]
async fn stale_assignment_cannot_commit() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let input = batch(NOW, 1, generation(&store, 1).await, NOW);
    store
        .write(|tx| {
            assert!(tx
                .execute("UPDATE monitor SET location_id = 10 WHERE id = 2", [])
                .is_err());
            tx.execute_batch(
                "UPDATE monitor SET location_id = 1 WHERE id = 1; UPDATE monitor SET location_id = 10 WHERE id = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        repo.ingest(&grant, receive(NOW, input)).await.unwrap().results[0].outcome,
        AckOutcome::Refused
    );
    assert_eq!(counts(&store).await, (0, 0, 0, 0, 0));
    let stale_local = status_page::engine::Beat {
        uuid: Uuid::new_v4(),
        org_id: 1,
        monitor_id: 1,
        time: NOW,
        status: status_page::engine::Status::Down,
        msg: "Fixture".into(),
        ping_ms: None,
        important: true,
        duration_s: 0,
        retries: 0,
    };
    let sink = StoreSink::new(store.clone());
    assert_eq!(
        sink.record(stale_local.clone(), Some(status_page::engine::Notify::Down))
            .await,
        Err(status_page::error::Error::NotFound),
    );
    let scope = OrgScope { org_id: 1 };
    store
        .write(|tx| Ok(tx.execute("UPDATE monitor SET location_id = 1 WHERE id = 1", [])?))
        .await
        .unwrap();
    let assignment = repo.assignment(scope, 1).await.unwrap();
    assert!(sink.is_current_local(assignment).await.unwrap());
    store
        .write(|tx| {
            tx.execute_batch(
                "UPDATE monitor SET location_id = 10 WHERE id = 1; UPDATE monitor SET location_id = 1 WHERE id = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(!sink.is_current_local(assignment).await.unwrap());
    assert!(matches!(
        sink.restore_local_assignment(assignment).await,
        Err(status_page::error::Error::NotFound)
    ));
    assert_eq!(
        sink.record_local_assignment(assignment, stale_local, Some(status_page::engine::Notify::Down), None)
            .await,
        Err(status_page::error::Error::NotFound),
    );
    assert_eq!(counts(&store).await, (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn late_beats_update_only_history() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let input = batch(NOW, 1, generation(&store, 1).await, NOW - 600);
    assert_eq!(
        repo.ingest(&grant, receive(NOW, input)).await.unwrap().results[0].outcome,
        AckOutcome::Accepted
    );
    assert_eq!(counts(&store).await, (1, 1, 1, 0, 0));
    let scope = OrgScope { org_id: 1 };
    assert!(store.latest_certificate(&scope, 1).await.unwrap().is_none());
    assert!(repo
        .assignment_freshness(scope, 1, NOW)
        .await
        .unwrap()
        .observed
        .is_none());
    store
        .read(|conn| {
            assert!(!conn.prepare("SELECT 1 FROM incident_important_beat")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn recent_replay_cannot_set_or_replace_current_assignment_observation() {
    use status_page::engine::Status;
    use status_page::store::collectors::remote_observation_in;

    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let scope = OrgScope { org_id: 1 };
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let previous = generation(&store, 1).await;
    let before_move = batch(NOW, 1, previous, NOW);
    repo.ingest(&grant, receive(NOW, before_move)).await.unwrap();
    store
        .write(|tx| Ok(tx.execute("UPDATE monitor SET spec = x'01' WHERE org_id = 1 AND id = 1", [])?))
        .await
        .unwrap();
    let current = generation(&store, 1).await;
    assert_ne!(current, previous);

    let observation = async || {
        store
            .read(move |conn| remote_observation_in(conn, scope, 1))
            .await
            .unwrap()
    };
    let initial = observation().await;
    assert_eq!(initial.interrupted_at, None);
    assert_eq!(initial.sample, None);
    let replay_id = Uuid::new_v4();
    for (offset, replay, status) in [(1, true, "down"), (2, false, "up"), (3, true, "down")] {
        let now = NOW + offset;
        let before = counts(&store).await;
        let mut input = serde_json::to_value(batch(now, 1, current, now)).unwrap();
        input["beats"][0]["uuid"] = Uuid::new_v4().to_string().into();
        input["beats"][0]["status"] = status.into();
        input["beats"][0]["diagnostic"] = status.into();
        if replay {
            input["replay_id"] = serde_json::json!(replay_id);
        }
        let input: HeartbeatBatch = serde_json::from_value(input).unwrap();
        assert!(input.beats[0].is_live_at(now));
        let ack = repo.ingest(&grant, receive(now, input)).await.unwrap();
        assert_eq!(ack.results[0].outcome, AckOutcome::Accepted);
        let after = counts(&store).await;
        assert_eq!((after.0, after.1, after.2), (before.0 + 1, before.1 + 1, before.2 + 1));
        if replay {
            assert_eq!((after.3, after.4), (before.3, before.4));
        }
        let latest = observation().await;
        assert_eq!(latest.interrupted_at, None);
        let fresh = latest.freshness_at(now);
        if offset == 1 {
            assert!(latest.sample.is_none());
            assert!(!fresh.current);
        } else {
            assert_eq!(latest.sample.unwrap().observed_at, NOW + 2);
            assert_eq!(fresh.observed, Some(Status::Up));
            assert!(fresh.current);
        }
    }

    store
        .read(move |conn| {
            let evidence: (i64, i64) = conn.query_row(
                "SELECT count(*) FILTER (WHERE incident_eligible = 0), count(*) FILTER (WHERE incident_eligible = 1)
                 FROM heartbeat WHERE org_id = 1 AND monitor_id = 1 AND assignment_generation = ?1",
                [current],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(evidence, (2, 1));
            Ok(())
        })
        .await
        .unwrap();
}

async fn event_counts(store: &Store) -> (i64, i64) {
    store.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(*) FILTER (WHERE org_id IS NULL), count(*) FILTER (WHERE org_id IS NOT NULL) FROM collector_event",
            [], |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }).await.unwrap()
}

#[tokio::test]
async fn offline_thresholds_survive_restart() {
    let (dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(SHARED, NOW).await.unwrap();
    let input = batch(NOW, 2, generation(&store, 2).await, NOW);
    repo.ingest(&grant, receive(NOW, input)).await.unwrap();
    let scope = OrgScope { org_id: 2 };
    repo.scan_offline(NOW + 89).await.unwrap();
    assert_eq!(event_counts(&store).await, (0, 0));
    store.write(|tx| {
        tx.execute_batch("CREATE TRIGGER fail_episode BEFORE INSERT ON collector_event WHEN NEW.org_id IS NULL BEGIN SELECT RAISE(ABORT, 'fault'); END;")?;
        Ok(())
    }).await.unwrap();
    assert!(repo.scan_offline(NOW + 90).await.is_err());
    assert_eq!(event_counts(&store).await, (0, 0));
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    store
        .write(|tx| Ok(tx.execute("DROP TRIGGER fail_episode", [])?))
        .await
        .unwrap();
    let repo = adapter(&store);
    repo.scan_offline(NOW + 90).await.unwrap();
    assert_eq!(event_counts(&store).await, (1, 1));
    assert_eq!(
        repo.contact(20, NOW + 90).await.unwrap(),
        CollectorContact::Offline { since: NOW + 90 }
    );
    assert!(repo
        .assignment_freshness(scope, 2, NOW + 689)
        .await
        .unwrap()
        .observed
        .is_some());
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    let repo = adapter(&store);
    repo.scan_offline(NOW + 690).await.unwrap();
    assert_eq!(event_counts(&store).await, (1, 1));
    assert!(repo
        .assignment_freshness(scope, 2, NOW + 690)
        .await
        .unwrap()
        .observed
        .is_none());
}

#[tokio::test]
async fn replay_marker_retry_has_one_summary() {
    let (dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(SHARED, NOW).await.unwrap();
    store
        .write(|tx| Ok(tx.execute(MONITOR_SQL, params![3, 1, 20, "http"])?))
        .await
        .unwrap();
    let replay_id = Uuid::new_v4();
    let mut input = batch(NOW, 2, generation(&store, 2).await, NOW - 600);
    let mut second = serde_json::to_value(batch(NOW, 3, generation(&store, 3).await, NOW - 700)).unwrap();
    second["beats"][0]["uuid"] = Uuid::new_v4().to_string().into();
    let second: HeartbeatBatch = serde_json::from_value(second).unwrap();
    input.beats.extend(second.beats);
    input.queue.dropped_total = 17;
    input.replay_id = Some(replay_id);
    repo.ingest(&grant, receive(NOW, input.clone())).await.unwrap();
    // Age the committed receipts out before the completion marker arrives.
    store
        .write(|tx| {
            Ok(tx.execute(
                "UPDATE collector_receipt SET received_at = 0 WHERE collector_id = 20",
                [],
            )?)
        })
        .await
        .unwrap();
    repo.scan_offline(NOW).await.unwrap();
    assert_eq!(counts(&store).await.0, 0);
    input.beats.clear();
    input.replay_complete = Some(ReplayCompletion { id: replay_id });
    store.write(|tx| {
        tx.execute_batch("CREATE TRIGGER fail_replay BEFORE INSERT ON collector_event WHEN NEW.org_id IS NULL BEGIN SELECT RAISE(ABORT, 'fault'); END;")?;
        Ok(())
    }).await.unwrap();
    assert!(repo.ingest(&grant, receive(NOW, input.clone())).await.is_err());
    assert_eq!(event_counts(&store).await, (0, 0));
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    store
        .write(|tx| Ok(tx.execute("DROP TRIGGER fail_replay", [])?))
        .await
        .unwrap();
    let repo = adapter(&store);
    let ack = repo.ingest(&grant, receive(NOW, input.clone())).await.unwrap();
    assert_eq!(ack.replay.unwrap().outcome, AckOutcome::Accepted);
    assert_eq!(event_counts(&store).await, (1, 2));
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    let repo = adapter(&store);
    let ack = repo.ingest(&grant, receive(NOW, input)).await.unwrap();
    assert_eq!(ack.replay.unwrap().outcome, AckOutcome::Duplicate);
    assert_eq!(event_counts(&store).await, (1, 2));
    use status_page::store::collectors::CollectorEventKind;
    for (scope, observed) in [(OrgScope { org_id: 1 }, NOW - 700), (OrgScope { org_id: 2 }, NOW - 600)] {
        let events = repo.events(Some(scope), 0, 10).await.unwrap();
        assert_eq!(
            events[0].1.kind,
            CollectorEventKind::CollectorReplay {
                count: 1,
                first_observed_at: observed,
                last_observed_at: observed,
                dropped_total: None,
            }
        );
    }
    let platform = repo.events(None, 0, 10).await.unwrap();
    assert_eq!(
        platform[0].1.kind,
        CollectorEventKind::CollectorReplay {
            count: 2,
            first_observed_at: NOW - 700,
            last_observed_at: NOW - 600,
            dropped_total: Some(17),
        }
    );
}

#[tokio::test]
async fn a_collector_keeps_a_bounded_history() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let generation = generation(&store, 1).await;

    let mut input = batch(NOW, 1, generation, NOW);
    let first = serde_json::to_value(&input.beats[0]).unwrap();
    input.beats = [NOW; 12]
        .into_iter()
        .chain([NOW - 60, NOW - 120])
        .map(|observed_at| {
            let mut beat = first.clone();
            beat["uuid"] = Uuid::new_v4().to_string().into();
            beat["observed_at"] = observed_at.into();
            serde_json::from_value(beat).unwrap()
        })
        .collect();
    let ack = repo.ingest(&grant, receive(NOW, input)).await.unwrap();
    let outcomes: Vec<_> = ack.results.iter().map(|result| result.outcome).collect();
    assert_eq!(outcomes[..10], [AckOutcome::Accepted; 10]);
    assert_eq!(outcomes[10..12], [AckOutcome::Refused; 2]);
    assert_eq!(outcomes[12..], [AckOutcome::Accepted; 2]);

    store
        .write(|tx| {
            tx.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
                 INSERT INTO collector_replay (collector_id, replay_id) SELECT 10, 'replay-' || i FROM n;
                 INSERT INTO collector_replay (collector_id, replay_id) VALUES (20, 'other');
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
                 INSERT INTO collector_event (collector_id, org_id, kind, episode, occurred_at, payload)
                 SELECT 10, 1, 'collector_offline', i, i, '{}' FROM n;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let replay_id = Uuid::new_v4();
    let mut late = batch(NOW, 1, generation, NOW - 3_600);
    late.replay_id = Some(replay_id);
    let ack = repo.ingest(&grant, receive(NOW, late.clone())).await.unwrap();
    assert_eq!(ack.results[0].outcome, AckOutcome::Accepted);
    late.beats.clear();
    late.replay_complete = Some(ReplayCompletion { id: replay_id });
    repo.ingest(&grant, receive(NOW, late)).await.unwrap();
    let kept = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT count(*) FROM collector_replay WHERE collector_id = 10),
                        (SELECT count(*) FROM collector_replay WHERE collector_id = 20),
                        (SELECT count(*) FROM collector_event WHERE collector_id = 10),
                        (SELECT max(kind = 'collector_replay') FROM collector_event)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(kept, (1_000, 1, 1_000, true));
}

#[tokio::test]
async fn rotation_and_removal_recheck_held_grant() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let caps = Capabilities::compiled();
    let before = repo.read(&grant, &caps, NOW).await.unwrap();
    store
        .write(|tx| {
            assert!(tx.execute("DELETE FROM location WHERE id = 10", []).is_err());
            assert!(tx
                .execute(
                    "UPDATE api_token SET hash = ?1 WHERE agent_id = 10",
                    [SHARED.as_slice()]
                )
                .is_err());
            tx.execute("UPDATE location SET name = 'Renamed' WHERE id = 10", [])?;
            tx.execute("UPDATE api_token SET revoked_at = ?1 WHERE agent_id = 10", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        repo.record_contact(&grant, before.snapshot.revision, NOW).await,
        Err(ProtocolError::Unauthorized)
    ));
    store.write(|tx| {
        tx.execute_batch("DELETE FROM monitor WHERE org_id = 1; DELETE FROM location WHERE id = 10; DELETE FROM api_token WHERE org_id = 1; DELETE FROM notification WHERE org_id = 1; DELETE FROM organization WHERE id = 1;")?;
        Ok(())
    }).await.unwrap();
    assert!(repo.authorize(SHARED, NOW).await.is_ok());
}

/// A collector stops for good once it is refused, so a suspension must leave it connected.
#[tokio::test]
async fn a_private_collector_outlives_the_suspension_of_its_organisation() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let caps = Capabilities::compiled();
    let checks = |read: &status_page::collector_contract::ConfigRead| {
        read.snapshot.assignments.len() + read.snapshot.unavailable.len()
    };
    assert_eq!(checks(&repo.read(&grant, &caps, NOW).await.unwrap()), 1);
    for (suspended_at, expected) in [(Some(NOW), 0), (None, 1)] {
        store
            .write(move |tx| {
                tx.execute("UPDATE organization SET suspended_at = ?1 WHERE id = 1", [suspended_at])?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(repo.authorize(PRIVATE, NOW).await.is_ok());
        let read = repo.read(&grant, &caps, NOW).await.unwrap();
        assert_eq!(checks(&read), expected);
        assert!(repo.record_contact(&grant, read.snapshot.revision, NOW).await.unwrap());
        let sent = batch(NOW, 1, generation(&store, 1).await, NOW);
        let outcome = repo.ingest(&grant, receive(NOW, sent)).await.unwrap();
        assert_eq!(
            outcome.results[0].outcome == AckOutcome::Refused,
            suspended_at.is_some()
        );
    }
}

#[tokio::test]
async fn poll_releases_only_current_snapshot_and_commits_contact_once() {
    use status_page::collector_contract::AgentGrant;
    use status_page::crypto::Secret;
    use status_page::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
    use url::Url;

    let (dir, store) = fixture().await;
    let scope = OrgScope { org_id: 1 };
    let marker = Uuid::new_v4().simple().to_string();
    let mut spec = HttpSpec::new(Url::parse("https://example.net").unwrap());
    spec.method = "POST".into();
    spec.body = Some(Secret::new(marker.clone()));
    let monitor = repo::create(
        &scope,
        &store,
        &key(),
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: "Sealed".into(),
            description: None,
            active: true,
            location_id: 10,
            kind: Kind::Http(spec),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap();
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let shared = repo.authorize(SHARED, NOW).await.unwrap();
    let substituted = AgentGrant::new(shared.principal, grant.digest());
    let caps = Capabilities::compiled();
    assert!(matches!(
        repo.read(&substituted, &caps, NOW).await,
        Err(ProtocolError::Unauthorized)
    ));
    let snapshot = repo.read(&grant, &caps, NOW).await.unwrap();
    assert_eq!(snapshot.snapshot.assignments[0].settings.monitor_id, monitor.id);
    assert_eq!(snapshot.snapshot.unavailable.len(), 1);
    let wire = serde_json::to_string(&snapshot.snapshot.wire()).unwrap();
    assert!(wire.contains(&marker));
    let other = repo.read(&shared, &caps, NOW).await.unwrap();
    assert!(!serde_json::to_string(&other.snapshot.wire()).unwrap().contains(&marker));

    store
        .write(move |tx| {
            tx.execute("UPDATE monitor SET interval = 90 WHERE id = ?1", [monitor.id])?;
            tx.execute_batch(
                "CREATE TRIGGER fail_contact BEFORE UPDATE OF binary_version ON collector_contact
             BEGIN SELECT RAISE(ABORT, 'fault'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        repo.wait_for_change(&grant, snapshot.snapshot.revision),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!repo
        .record_contact(&grant, snapshot.snapshot.revision, NOW)
        .await
        .unwrap());
    let next = repo.read(&grant, &caps, NOW).await.unwrap();
    assert_ne!(snapshot.etag, next.etag);
    assert!(repo
        .record_contact_with_capabilities(&grant, next.snapshot.revision, NOW, &caps)
        .await
        .is_err());
    assert_eq!(repo.contact(10, NOW).await.unwrap(), CollectorContact::Pending);
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    store
        .write(|tx| Ok(tx.execute("DROP TRIGGER fail_contact", [])?))
        .await
        .unwrap();
    let repo = adapter(&store);
    assert!(repo
        .record_contact_with_capabilities(&grant, next.snapshot.revision, NOW, &caps)
        .await
        .unwrap());
    drop(repo);
    drop(store);

    let store = Store::open(dir.path()).await.unwrap();
    let repo = adapter(&store);
    assert!(repo
        .record_contact_with_capabilities(&grant, next.snapshot.revision, NOW, &caps)
        .await
        .unwrap());
    assert_eq!(repo.contact(10, NOW).await.unwrap(), CollectorContact::Online);
    store
        .read(move |conn| {
            let version: String = conn.query_row(
                "SELECT binary_version FROM collector_contact WHERE collector_id = 10",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(version, caps.binary_version);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_shared_collector_that_ignores_the_target_policy_receives_no_monitor_while_it_is_on() {
    use status_page::collector_contract::TARGET_POLICY_OPTION;
    use status_page::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
    use status_page::target_policy::TargetPolicy;
    use url::Url;

    let (_dir, store) = fixture().await;
    let scope = OrgScope { org_id: 1 };
    for (name, location_id) in [("On the private collector", 10), ("On the shared collector", 20)] {
        let monitor = Monitor {
            id: 0,
            org_id: scope.org_id,
            name: name.into(),
            description: None,
            active: true,
            location_id,
            kind: Kind::Http(HttpSpec::new(Url::parse("https://example.net").unwrap())),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        };
        repo::create(&scope, &store, &key(), monitor).await.unwrap();
    }
    let repo = adapter(&store);
    let earlier = Capabilities::compiled();
    let mut current = Capabilities::compiled();
    current.options.push(TARGET_POLICY_OPTION.into());
    for (enabled, credential, caps, assigned) in [
        (false, SHARED, &earlier, 1),
        (true, SHARED, &earlier, 0),
        (true, SHARED, &current, 1),
        (true, PRIVATE, &earlier, 1),
    ] {
        let policy = TargetPolicy {
            enabled,
            denied_networks: Vec::new(),
        };
        store.write(move |tx| policy.save(tx)).await.unwrap();
        let grant = repo.authorize(credential, NOW).await.unwrap();
        assert_eq!(repo.target_rules(&grant).await.unwrap().is_some(), enabled);
        let snapshot = repo.read(&grant, caps, NOW).await.unwrap().snapshot;
        assert_eq!(snapshot.assignments.len(), assigned);
        if assigned == 0 {
            let sent = serde_json::to_value(snapshot.wire()).unwrap();
            let unavailable = sent["unavailable"].as_array().unwrap();
            assert_eq!(unavailable.len(), 2);
            assert!(unavailable.iter().all(|monitor| monitor["reason"] == "location_policy"));
        }
    }
}

#[tokio::test]
async fn shared_collector_events_reach_the_worker_and_the_platform_mail_queue() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(SHARED, NOW).await.unwrap();
    let input = batch(NOW, 2, generation(&store, 2).await, NOW);
    repo.ingest(&grant, receive(NOW, input)).await.unwrap();
    repo.scan_offline(NOW + 90).await.unwrap();
    store.read(|conn| {
        let jobs = conn.query_row(
            "SELECT (SELECT count(*) FROM notification_outbox WHERE collector_event_id IS NOT NULL AND monitor_id IS NULL AND org_id = 2),
                    (SELECT count(*) FROM mail_job WHERE kind = 'collector_notice' AND org_id IS NULL AND payload IS NOT NULL)",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        assert_eq!(jobs, (1, 1));
        Ok(())
    }).await.unwrap();
    // An invalid sealed channel proves the worker decoded the collector
    // payload without requiring a monitor or sending across the network.
    status_page::notify::Worker::new(store.clone(), key())
        .unwrap()
        .run_once(NOW + 90)
        .await
        .unwrap();
    store
        .read(|conn| {
            let outcome: String =
                conn.query_row("SELECT last_delivery_outcome FROM notification WHERE id = 2", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(outcome, "invalid_channel");
            assert!(!conn
                .prepare("SELECT 1 FROM notification_outbox WHERE collector_event_id IS NOT NULL")?
                .exists([])?);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn administration_rotates_a_live_credential_and_rolls_back_a_failed_rotation() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
        routing::get,
        Router,
    };
    use status_page::collector_contract::{
        CollectorAdminActor, CollectorAdministration, CollectorChange, CollectorCommand,
    };
    use status_page::http::admin::{
        access::Access, credential_digest, identity::Identity, AdminState, ApiProblem, OrgRequest, SESSION_COOKIE,
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    let (_dir, store) = fixture().await;
    let cookie = Uuid::new_v4().simple().to_string();
    let digest = credential_digest(&cookie);
    store.write(move |tx| {
        tx.execute(
            "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
             VALUES (1, ?1, ?2, ?2, ?2, ?2)",
            params![digest.as_slice(), NOW],
        )?;
        tx.execute_batch(
            "CREATE TRIGGER fail_rotation BEFORE INSERT ON api_token
             WHEN NEW.scope = 'agent' BEGIN SELECT RAISE(ABORT, 'fault'); END;",
        )?;
        Ok(())
    }).await.unwrap();
    let mut state = AdminState::new(store.clone()).with_clock(|| NOW);
    state.identity = Arc::new(Identity::new(store.clone(), key(), Vec::new()));
    state.access = Arc::new(Access::new(store.clone()));
    let repo = adapter(&store);
    let app = Router::new().route("/fixture", get(move |req: OrgRequest| async move {
        let actor = CollectorAdminActor::Organisation(req.actor());
        let old = repo.authorize(PRIVATE, NOW).await.unwrap();
        let rename = repo.apply(actor, CollectorCommand::Rename { id: 10, name: "Renamed".into() }, NOW).await?;
        assert!(matches!(rename, CollectorChange::Saved(summary) if summary.name == "Renamed" && summary.assignment_count == 1));
        let shared = repo.get(actor, 20, NOW).await?;
        assert_eq!(shared.assignment_count, 0);
        assert!(shared.queue.is_none());
        let issue = CollectorCommand::IssueCredential { id: 10, expires_at: Some(NOW + 60) };
        let failure = repo.apply(actor, issue.clone(), NOW).await.err().unwrap();
        assert_eq!(failure.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(repo.authorize(PRIVATE, NOW).await.is_ok());

        store.write(|tx| Ok(tx.execute("DROP TRIGGER fail_rotation", [])?)).await.unwrap();
        let CollectorChange::Credential { secret, .. } = repo.apply(actor, issue, NOW).await? else {
            panic!("expected a one-time credential")
        };
        let new_digest = credential_digest(secret.expose());
        assert!(matches!(repo.authorize(PRIVATE, NOW).await, Err(ProtocolError::Unauthorized)));
        let replacement = repo.authorize(new_digest, NOW).await.unwrap();
        let caps = Capabilities::compiled();
        assert!(matches!(repo.read(&old, &caps, NOW).await, Err(ProtocolError::Unauthorized)));
        assert!(matches!(repo.authorize(new_digest, NOW + 60).await, Err(ProtocolError::Unauthorized)));
        let blocked = repo.apply(actor, CollectorCommand::Remove { id: 10 }, NOW).await.err().unwrap();
        assert_eq!(blocked.code(), "collector_assigned");
        store.write(|tx| Ok(tx.execute("UPDATE monitor SET location_id = 1 WHERE org_id = 1 AND id = 1", [])?)).await.unwrap();
        assert!(matches!(repo.apply(actor, CollectorCommand::Remove { id: 10 }, NOW).await?, CollectorChange::Removed));
        assert!(matches!(repo.read(&replacement, &caps, NOW).await, Err(ProtocolError::Unauthorized)));
        Ok::<_, ApiProblem>(StatusCode::NO_CONTENT)
    })).with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/fixture")
                .header("x-organisation", "default")
                .header("cookie", format!("{SESSION_COOKIE}={cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_collector_update_order_lasts_until_the_version_runs_or_fails() {
    let (_dir, store) = fixture().await;
    let repo = adapter(&store);
    let grant = repo.authorize(PRIVATE, NOW).await.unwrap();
    let order = |version: String| {
        store.write(move |tx| {
            Ok(tx.execute(
                "INSERT OR REPLACE INTO collector_update (collector_id, version, requested_at)
                 VALUES (10, ?1, 0)",
                [version],
            )?)
        })
    };
    let orders = || {
        store.read(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*), MAX(failed_at), MAX(reason) FROM collector_update",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )?)
        })
    };
    assert_eq!(repo.requested_update(&grant).await, Ok(None));
    order("9.0.0".into()).await.unwrap();
    assert_eq!(repo.requested_update(&grant).await, Ok(Some("9.0.0".into())));

    let failure = |version: &str| UpdateFailure {
        version: version.into(),
        reason: Some(FailureReason::Timeout),
    };
    repo.update_failed(&grant, &failure("8.0.0"), NOW).await.unwrap();
    assert_eq!(repo.requested_update(&grant).await, Ok(Some("9.0.0".into())));
    repo.update_failed(&grant, &failure("9.0.0"), NOW).await.unwrap();
    assert_eq!(repo.requested_update(&grant).await, Ok(None));
    assert_eq!(orders().await.unwrap(), (1, Some(NOW), Some("timeout".into())));

    let caps = Capabilities::compiled();
    order(caps.binary_version.clone()).await.unwrap();
    let read = repo.read(&grant, &caps, NOW).await.unwrap();
    assert!(repo
        .record_contact_with_capabilities(&grant, read.snapshot.revision, NOW, &caps)
        .await
        .unwrap());
    assert_eq!(orders().await.unwrap().0, 0, "the collector runs what was asked");

    // It reached the server before its health check ended, then was rolled back.
    repo.update_failed(&grant, &failure(&caps.binary_version), NOW)
        .await
        .unwrap();
    assert_eq!(orders().await.unwrap(), (1, Some(NOW), Some("timeout".into())));
    assert_eq!(repo.requested_update(&grant).await, Ok(None));
}
