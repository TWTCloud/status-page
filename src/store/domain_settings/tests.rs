use super::*;
use std::future::ready;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const HOST: &str = "example.test";

fn snapshot(ns: &str) -> Snapshot {
    Snapshot::from([("NS".into(), vec![format!("{ns}.{HOST}.")])])
}

fn config() -> Config {
    Config {
        selectors: Vec::new(),
        include_addresses: false,
    }
}

async fn setup(store: &Store) {
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO monitor (id, org_id, name, kind, spec, location_id, active, interval,
                    retry_interval, max_retries, timeout, resend_interval, upside_down, expiry_notification)
             VALUES (1, 1, 'Domain', 'domain', X'00', 1, 1, 86400, 86400, 0, 10, 0, 0, 0);
             INSERT INTO notification (id, org_id, name, kind, config, enabled)
             VALUES (1, 1, 'Team', 'webhook', X'00', 1);
             INSERT INTO monitor_notification (org_id, monitor_id, notification_id) VALUES (1, 1, 1);",
            )?;
            assert!(settings_in(&SCOPE, tx, 1)?.is_none());
            assert!(configure_in(&SCOPE, tx, 1, Some(config()))?);
            assert!(!configure_in(&SCOPE, tx, 1, Some(config()))?);
            Ok(())
        })
        .await
        .unwrap();
}

async fn claim(store: &Store, now: i64) -> Watch {
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO monitor_domain_check (org_id, monitor_id, attempted_at) VALUES (1, 1, ?1)
             ON CONFLICT (org_id, monitor_id) DO UPDATE SET attempted_at = excluded.attempted_at",
                [now],
            )?;
            Ok(watch_in(&SCOPE, tx, 1)?.unwrap())
        })
        .await
        .unwrap()
}

async fn read(store: &Store, now: i64, first: Option<Snapshot>, second: Option<Snapshot>, secondary_expected: bool) {
    let watch = claim(store, now).await;
    let mut used_secondary = false;
    let result = confirm(&watch, |secondary| {
        used_secondary |= secondary;
        ready(if secondary { second.clone() } else { first.clone() })
    })
    .await;
    assert_eq!(used_secondary, secondary_expected);
    store
        .write(move |tx| record(tx, SCOPE, 1, HOST, now, watch, result))
        .await
        .unwrap();
}

#[tokio::test]
async fn two_matching_reads_alert_once_even_across_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    setup(&store).await;
    let old = Some(snapshot("ns1"));
    let new = Some(snapshot("ns2"));

    read(&store, 1, old.clone(), old.clone(), true).await;
    read(&store, 2, old.clone(), None, false).await;
    read(&store, 3, new.clone(), old, true).await;
    read(&store, 4, new.clone(), None, true).await;
    read(&store, 5, None, new.clone(), false).await;
    store
        .read(|conn| {
            let settings = settings_in(&SCOPE, conn, 1)?.unwrap();
            assert_eq!(settings.dns_read, Some(false));
            assert_eq!(settings.reference, Some(snapshot("ns1")));
            assert!(settings.change.is_none());
            assert_eq!(
                conn.query_row("SELECT count(*) FROM notification_outbox", [], |row| row
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();

    read(&store, 6, new.clone(), new.clone(), true).await;
    drop(store);
    let store = Store::open(&data).await.unwrap();
    read(&store, 7, None, None, false).await;
    read(&store, 8, new.clone(), new, true).await;
    store
        .read(|conn| {
            let settings = settings_in(&SCOPE, conn, 1)?.unwrap();
            assert_eq!(settings.last_checked_at, Some(8));
            let change = settings.change.unwrap();
            assert_eq!(
                (change.id, change.before, change.after),
                (6, snapshot("ns1"), snapshot("ns2"))
            );
            let payload: String = conn.query_row("SELECT payload FROM notification_outbox", [], |row| row.get(0))?;
            let event: domain::Event = serde_json::from_str(&payload).unwrap();
            assert!(matches!(event.domain_alert, domain::Alert::SettingsChanged(change) if change.id == 6));
            for (table, expected) in [("notification_outbox", 1), ("incident", 0), ("heartbeat", 0)] {
                assert_eq!(
                    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get::<_, i64>(0))?,
                    expected
                );
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn correction_and_acceptance_retire_old_changes_and_in_flight_reads() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(&temp.path().join("data")).await.unwrap();
    setup(&store).await;
    let old = Some(snapshot("ns1"));
    let new = Some(snapshot("ns2"));
    read(&store, 1, old.clone(), old.clone(), true).await;
    read(&store, 2, new.clone(), new.clone(), true).await;
    read(&store, 3, old.clone(), old, true).await;
    store
        .write(|tx| {
            assert!(settings_in(&SCOPE, tx, 1)?.unwrap().change.is_none());
            assert!(!accept_in(&SCOPE, tx, 1, 2)?);
            Ok(())
        })
        .await
        .unwrap();

    read(&store, 4, new.clone(), new, true).await;
    let stale = claim(&store, 5).await;
    store
        .write(move |tx| {
            assert!(!accept_in(&SCOPE, tx, 1, 2)?);
            assert!(accept_in(&SCOPE, tx, 1, 4)?);
            assert!(!accept_in(&SCOPE, tx, 1, 4)?);
            record(tx, SCOPE, 1, HOST, 5, stale, Some(snapshot("ns3")))?;
            let settings = settings_in(&SCOPE, tx, 1)?.unwrap();
            assert_eq!(settings.reference, Some(snapshot("ns2")));
            assert_eq!(settings.last_checked_at, Some(4));
            assert!(settings.change.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

#[test]
fn dns_differences_hide_mail_destinations_and_keep_policy() {
    let dmarc = |policy: &str, destination: &str| {
        Snapshot::from([(
            "DMARC".into(),
            vec![format!(
                "v=DMARC1; p={policy}; rua=mailto:{destination}; ruf=mailto:{destination}"
            )],
        )])
    };
    let before = dmarc("none", "first@example.test");
    let after = dmarc("reject", "second@example.test");
    let change = Change::new(1, &before, &after);
    assert_eq!(change.before["DMARC"], ["v=DMARC1; p=none; rua=[…]; ruf=[…]"]);
    assert_eq!(change.after["DMARC"], ["v=DMARC1; p=reject; rua=[…]; ruf=[…]"]);
    assert_eq!(visible_snapshot(before), change.before);
}
