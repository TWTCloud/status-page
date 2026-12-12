use status_page::crypto::Key;
use status_page::engine::{Beat, Sink, Status};
use status_page::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
use status_page::probe::TlsInfo;
use status_page::store::{OrgScope, Store, StoreSink};
use uuid::Uuid;

const DEFAULT: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const NOW: i64 = 1_767_268_800;

fn key() -> Key {
    Key::from_bytes(&[7; 32])
}

async fn create_monitor(store: &Store, scope: OrgScope, name: &str, kind: Kind) -> Monitor {
    repo::create(
        &scope,
        store,
        &key(),
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: name.into(),
            description: None,
            active: true,
            location_id: 1,
            kind,
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap()
}

fn http_kind() -> Kind {
    Kind::Http(HttpSpec::new("https://example.com/".parse().unwrap()))
}

fn certificate(domain: &str, digit: &str) -> TlsInfo {
    TlsInfo {
        subject: format!("CN={domain}"),
        issuer: "CN=Example CA".into(),
        not_after: NOW + 86_400,
        fingerprint_sha256: digit.repeat(64),
    }
}

async fn record_beat(store: &Store, monitor: &Monitor, time: i64, tls: Option<TlsInfo>) {
    StoreSink::new(store.clone())
        .record_with_tls(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: monitor.org_id,
                monitor_id: monitor.id,
                time,
                status: Status::Up,
                msg: "HTTP 200".into(),
                ping_ms: Some(12),
                important: true,
                duration_s: 0,
                retries: 0,
            },
            None,
            tls,
        )
        .await
        .unwrap();
}

async fn read_certificate(store: &Store, scope: OrgScope, id: i64) -> Option<(TlsInfo, i64)> {
    store
        .latest_certificate(&scope, id)
        .await
        .unwrap()
        .map(|certificate| (certificate.info, certificate.observed_at))
}

#[tokio::test]
async fn latest_certificate_is_kept_per_monitor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let other = create_monitor(&store, DEFAULT, "Secondary website", http_kind()).await;
    let previous = certificate("example.com", "a");
    let latest = certificate("www.example.com", "b");

    record_beat(&store, &monitor, NOW, Some(previous.clone())).await;
    record_beat(&store, &other, NOW, Some(previous.clone())).await;
    record_beat(&store, &monitor, NOW + 1, Some(latest.clone())).await;

    assert_eq!(
        read_certificate(&store, DEFAULT, monitor.id).await,
        Some((latest, NOW + 1))
    );
    assert_eq!(read_certificate(&store, DEFAULT, other.id).await, Some((previous, NOW)));
    let id = monitor.id;
    let count: i64 = store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM monitor_tls WHERE org_id = ?1 AND monitor_id = ?2",
                [DEFAULT.org_id, id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn certificate_survives_a_beat_without_tls() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let tls = certificate("example.com", "c");

    record_beat(&store, &monitor, NOW, Some(tls.clone())).await;
    record_beat(&store, &monitor, NOW + 1, None).await;

    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, Some((tls, NOW)));
}

#[tokio::test]
async fn certificate_is_scoped_to_the_organisation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (?1, 'other', 'Other', ?2)",
                [OTHER.org_id, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let tls = certificate("example.com", "d");

    record_beat(&store, &monitor, NOW, Some(tls.clone())).await;

    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, Some((tls, NOW)));
    assert_eq!(
        read_certificate(&store, OTHER, monitor.id).await,
        read_certificate(&store, OTHER, monitor.id + 1).await
    );
    assert_eq!(read_certificate(&store, OTHER, monitor.id).await, None);
}

#[tokio::test]
async fn certificate_is_deleted_with_its_monitor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    record_beat(&store, &monitor, NOW, Some(certificate("example.com", "e"))).await;
    assert!(read_certificate(&store, DEFAULT, monitor.id).await.is_some());

    repo::delete(&DEFAULT, &store, monitor.id).await.unwrap();

    let id = monitor.id;
    let count: i64 = store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM monitor_tls WHERE org_id = ?1 AND monitor_id = ?2",
                [DEFAULT.org_id, id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, None);
}
