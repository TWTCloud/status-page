use super::*;
use crate::monitor::{Monitor, Timing};
use serde_json::json;

const SCOPE: OrgScope = OrgScope { org_id: 1 };

fn key() -> Key {
    Key::from_bytes(&[7; 32])
}

fn midnight() -> i64 {
    clock::parse_stamp("2030-01-01T00:00:00Z").unwrap()
}

async fn add(store: &Store, name: &str, manual_expiry: Option<String>) -> i64 {
    let monitor = monitors::create(
        &SCOPE,
        store,
        &key(),
        Monitor {
            id: 0,
            org_id: SCOPE.org_id,
            name: name.into(),
            description: None,
            active: true,
            location_id: 1,
            kind: Kind::Domain(DomainSpec {
                host: "example.com".into(),
                manual_expiry,
                confirm_registered_domain: false,
            }),
            timing: Timing::DOMAIN,
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap();
    let id = monitor.id;
    store
        .write(move |tx| {
            tx.execute("UPDATE monitor SET created_at = 1 WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
        .unwrap();
    id
}

async fn team_channel(store: &Store) {
    store
        .write(|tx| {
            tx.execute(
            "INSERT INTO notification (org_id, name, kind, config, is_default) VALUES (1, 'Team', 'webhook', X'00', 1)",
            [],
        )?;
            Ok(())
        })
        .await
        .unwrap();
}

fn registry(expires_on: i64, statuses: Vec<DomainStatus>) -> Option<Registration> {
    Some(Registration {
        expiry: Some(clock::date(expires_on).parse().unwrap()),
        statuses,
    })
}

async fn check(store: &Store, id: i64, now: i64, response: Option<Registration>) {
    store
        .write(move |tx| {
            let spec = claim(tx, SCOPE, &key(), id, now)?.expect("check is due");
            record(tx, SCOPE, &key(), id, &spec, Observation::new(now, &spec, response))
        })
        .await
        .unwrap();
}

async fn outbox(store: &Store) -> Vec<Event> {
    store
        .read(|conn| {
            let mut query = conn.prepare("SELECT payload FROM notification_outbox ORDER BY id")?;
            let rows = query.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.map(|row| serde_json::from_str(&row.unwrap()).unwrap()).collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn domain_checks_are_spread_and_claimed_once_per_day_across_restarts() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("data");
    let store = Store::open(&db).await.unwrap();
    let first = add(&store, "First", None).await;
    let second = add(&store, "Second", None).await;
    let today = midnight();
    let first_slot = today + (9 * 60 + 17) * 60;
    let second_slot = today + (18 * 60 + 34) * 60;
    assert!(due(&store, first_slot - 1).await.unwrap().is_empty());
    assert_eq!(due(&store, first_slot).await.unwrap(), [(SCOPE, first)]);
    let attempt = move |tx: &mut Transaction<'_>| claim(tx, SCOPE, &key(), first, first_slot);
    let (a, b) = tokio::join!(store.write(attempt), store.write(attempt));
    assert_ne!(a.unwrap().is_some(), b.unwrap().is_some());
    assert_eq!(due(&store, second_slot).await.unwrap(), [(SCOPE, second)]);

    drop(store);
    let store = Store::open(&db).await.unwrap();
    assert!(store.write(attempt).await.unwrap().is_none());
    assert_eq!(due(&store, first_slot + DAY).await.unwrap(), [(SCOPE, first)]);
}

#[tokio::test]
async fn domain_expiry_thresholds_are_queued_once_across_restarts() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("data");
    let mut store = Store::open(&db).await.unwrap();
    team_channel(&store).await;
    let id = add(&store, "Domain", None).await;
    let expiry = midnight() + 61 * DAY;
    for (count, threshold) in THRESHOLDS.into_iter().enumerate() {
        let day = expiry - i64::from(threshold) * DAY + DAY - 1;
        check(&store, id, day, registry(expiry, vec![])).await;
        drop(store);
        store = Store::open(&db).await.unwrap();
        let events = outbox(&store).await;
        assert_eq!(events.len(), count + 1);
        assert!(matches!(events[count].domain_alert, Alert::Expiry { days, .. } if days == threshold));
        if threshold > 1 {
            check(&store, id, day + DAY, registry(expiry, vec![])).await;
            assert_eq!(outbox(&store).await.len(), count + 1);
        }
    }
}

#[tokio::test]
async fn domain_renewal_cancels_pending_reminders_and_stale_manual_fallback() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(&data.path().join("data")).await.unwrap();
    team_channel(&store).await;
    let first = midnight() + DAY - 1;
    let old_expiry = midnight() + 14 * DAY;
    let renewed = midnight() + 380 * DAY;
    let id = add(&store, "Domain", Some(clock::date(old_expiry))).await;
    check(&store, id, first, None).await;
    let value = store
        .read(move |conn| observation_in(&SCOPE, conn, id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(value).unwrap(),
        json!({
            "checked_at": first, "expires_on": clock::date(old_expiry),
            "source": "manual", "registry_read": false, "statuses": []
        })
    );
    let queued = outbox(&store).await;
    assert_eq!(queued.len(), 1);
    assert!(matches!(queued[0].domain_alert, Alert::Expiry { days: 14, .. }));
    check(&store, id, first + DAY, registry(renewed, vec![])).await;
    assert!(outbox(&store).await.is_empty());
    check(&store, id, first + 2 * DAY, None).await;
    assert!(outbox(&store).await.is_empty());
    let value = store
        .read(move |conn| observation_in(&SCOPE, conn, id))
        .await
        .unwrap()
        .unwrap();
    assert!(!value.registry_read);
    assert!(value.expires_on.is_none());
}

#[tokio::test]
async fn domain_risks_alert_on_first_read_without_outages_and_retry_only_after_clearance() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(&data.path().join("data")).await.unwrap();
    team_channel(&store).await;
    let id = add(&store, "Domain", None).await;
    let first = midnight() + DAY - 1;
    let expiry = midnight() + 380 * DAY;
    let statuses = vec![
        DomainStatus::OnHold,
        DomainStatus::Redemption,
        DomainStatus::PendingDelete,
    ];
    check(&store, id, first, registry(expiry, statuses.clone())).await;
    let events = outbox(&store).await;
    assert_eq!(events.len(), 3);
    for (event, status) in events.iter().zip(&statuses) {
        assert_eq!(event.time, first);
        assert!(matches!(event.domain_alert, Alert::Status(value) if value == *status));
    }
    check(&store, id, first + DAY, None).await;
    check(&store, id, first + 2 * DAY, registry(expiry, statuses.clone())).await;
    assert_eq!(outbox(&store).await.len(), 3);
    check(&store, id, first + 3 * DAY, registry(expiry, vec![])).await;
    check(&store, id, first + 4 * DAY, registry(expiry, statuses)).await;
    assert_eq!(outbox(&store).await.len(), 6);
    store
        .read(move |conn| {
            let beats: i64 = conn.query_row("SELECT count(*) FROM heartbeat WHERE monitor_id = ?1", [id], |r| {
                r.get(0)
            })?;
            let drafts: i64 = conn.query_row("SELECT count(*) FROM incident", [], |r| r.get(0))?;
            assert_eq!((beats, drafts), (0, 0));
            assert!(observation_in(&OrgScope { org_id: 2 }, conn, id)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}
