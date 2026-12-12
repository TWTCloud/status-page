use serde_json::json;
use status_page::clock::DAY;
use status_page::crypto::Key;
use status_page::engine::{Beat, Notify, Sink, Status};
use status_page::import::import;
use status_page::monitor::repo;
use status_page::probe::TlsInfo;
use status_page::store::{OrgScope, OutboxEvent, Store, StoreSink};
use std::io::Write;
use uuid::Uuid;

const NOW: i64 = 1_767_268_800;

async fn record(store: &Store, scope: OrgScope, id: i64, not_after: i64, fingerprint: &str, time: i64) {
    StoreSink::new(store.clone())
        .record_with_tls(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: scope.org_id,
                monitor_id: id,
                time,
                status: Status::Up,
                msg: "HTTP 200".into(),
                ping_ms: Some(12),
                important: false,
                duration_s: 0,
                retries: 0,
            },
            None,
            Some(TlsInfo {
                not_after,
                fingerprint_sha256: fingerprint.into(),
                issuer: "Example issuer".into(),
                subject: "Example subject".into(),
            }),
        )
        .await
        .unwrap();
}

async fn notices(store: &Store, scope: OrgScope, id: i64) -> (Vec<(String, u16)>, Vec<Notify>) {
    store
        .read(move |conn| {
            let notices = conn
                .prepare("SELECT fingerprint, days FROM cert_notice WHERE org_id = ?1 AND monitor_id = ?2 ORDER BY fingerprint, days DESC")?
                .query_map([scope.org_id, id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let payloads = conn
                .prepare("SELECT payload FROM notification_outbox WHERE org_id = ?1 AND monitor_id = ?2 ORDER BY id")?
                .query_map([scope.org_id, id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let events = payloads
                .iter()
                .map(|payload| serde_json::from_str::<OutboxEvent>(payload).unwrap().notify)
                .collect();
            Ok((notices, events))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn certificate_once_per_threshold_reset_on_new_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let mut document = tempfile::NamedTempFile::new().unwrap();
    let settings = json!({
        "notifications": [{"name": "Alerts", "type": "webhook", "url": "https://example.org/hook"}],
        "monitors": [
            {
                "name": "TLS",
                "kind": {"type": "http", "spec": {"url": "https://example.com"}},
                "expiry_notification": true,
                "notifications": ["Alerts"]
            },
            {
                "name": "Opted Out",
                "kind": {"type": "http", "spec": {"url": "https://example.net"}},
                "notifications": ["Alerts"]
            }
        ]
    });
    write!(document, "{settings}").unwrap();
    import(&store, &key, document.path()).await.unwrap();
    let scope = store.organization("default").await.unwrap();
    let monitors = repo::list(&scope, &store, &key).await.unwrap();
    let opted_out = monitors[0].id;
    let enabled = monitors[1].id;
    let expires = NOW + 21 * DAY;
    record(&store, scope, enabled, expires, "first", NOW - 1).await;
    assert_eq!(notices(&store, scope, enabled).await, (vec![], vec![]));
    record(&store, scope, enabled, expires, "first", NOW).await;
    drop(store);

    let store = Store::open(&data).await.unwrap();
    record(&store, scope, enabled, expires, "first", NOW + 1).await;
    record(&store, scope, enabled, expires, "first", NOW + 7 * DAY).await;
    record(&store, scope, enabled, expires, "first", NOW + 14 * DAY).await;
    record(&store, scope, enabled, expires, "first", NOW + 15 * DAY).await;
    record(&store, scope, opted_out, expires, "first", NOW + 14 * DAY).await;
    assert_eq!(notices(&store, scope, opted_out).await, (vec![], vec![]));

    let renewed = NOW + 40 * DAY;
    record(&store, scope, enabled, renewed, "second", renewed - 21 * DAY).await;

    // A settings change applies to subsequent checks without forgetting notices.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE setting SET value = '[3, 10, 10]' WHERE key = 'tls_expiry_notify_days'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    record(&store, scope, enabled, renewed, "second", renewed - 10 * DAY).await;
    record(&store, scope, enabled, renewed, "second", renewed - 3 * DAY).await;

    let (keys, events) = notices(&store, scope, enabled).await;
    assert_eq!(
        keys,
        [
            ("first".into(), 21),
            ("first".into(), 14),
            ("first".into(), 7),
            ("second".into(), 21),
            ("second".into(), 10),
            ("second".into(), 3),
        ]
    );
    let expected = [expires, expires, expires, renewed, renewed, renewed]
        .into_iter()
        .map(|not_after| Notify::Certificate { not_after })
        .collect::<Vec<_>>();
    assert_eq!(events, expected);
}
