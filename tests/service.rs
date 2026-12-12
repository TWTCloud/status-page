use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use rusqlite::Connection;
use serde_json::{json, Value};
use status_page::http::{router, AppState};
use status_page::settings::load_settings;
use status_page::store::Store;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn settings(dir: &Path) -> Value {
    json!({
        "listen": "127.0.0.1:8787",
        "data_dir": dir,
        "public_url": "https://status.example.com",
        "secret_key_file": dir.join("key"),
        "trusted_proxies": [],
        "log_level": "info"
    })
}

#[test]
fn settings_refuse_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let mut document = settings(&dir.path().join("data"));
    std::fs::write(&path, document.to_string()).unwrap();
    assert!(load_settings(&path).is_ok());
    document["unexpected"] = json!(true);
    std::fs::write(&path, document.to_string()).unwrap();
    assert!(load_settings(&path).is_err());
}

#[tokio::test]
async fn migrations_apply_on_empty_db_and_twice_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .read(|conn| {
                let mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
                let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
                let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
                let organizations: i64 =
                    conn.query_row("SELECT count(*) FROM organization WHERE slug = 'default'", [], |row| {
                        row.get(0)
                    })?;
                let locations: i64 = conn.query_row(
                    "SELECT count(*) FROM location WHERE org_id IS NULL AND kind = 'local' AND name = 'local'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(
                    (mode.as_str(), foreign_keys, version, organizations, locations),
                    ("wal", 1, 3, 1, 1)
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn snapshot_written_before_a_migration() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().mode(0o700).create(&data).unwrap();
    let database = data.join("status-page.sqlite3");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&database)
        .unwrap();
    let original = Connection::open(database).unwrap();
    original
        .execute_batch("CREATE TABLE marker(value INTEGER); INSERT INTO marker VALUES(42);")
        .unwrap();
    drop(original);

    let _store = Store::open(&dir.path().join("data")).await.unwrap();
    let snapshot = Connection::open_with_flags(
        data.join("before-0001.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let version: i64 = snapshot.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    let marker: i64 = snapshot
        .query_row("SELECT value FROM marker", [], |row| row.get(0))
        .unwrap();
    assert_eq!((version, marker), (0, 42));
    assert!(snapshot.prepare("SELECT id FROM organization").is_err());
}

#[tokio::test]
async fn healthz_reports_database_ok() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let response = router(AppState { store })
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["database"], "ok");
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn sigterm_stops_within_ten_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let path = dir.path().join("settings.json");
    let mut document = settings(&dir.path().join("data"));
    document["listen"] = json!(address);
    std::fs::write(&path, document.to_string()).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_status-page"))
            .arg("server")
            .arg("--settings")
            .arg(path)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let start = Instant::now();
    loop {
        assert!(server.0.try_wait().unwrap().is_none(), "server exited during startup");
        if let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(100)) {
            stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            stream
                .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"));
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "server did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    assert!(Command::new("kill")
        .args(["-TERM", &server.0.id().to_string()])
        .status()
        .unwrap()
        .success());
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            assert!(start.elapsed() < Duration::from_secs(10));
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "server did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn backup_produces_a_readable_copy() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    store
        .write(|tx| {
            tx.execute("INSERT INTO setting(key, value) VALUES ('backup-test', 'ready')", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let destination = dir.path().join("backup.sqlite3");
    store.backup(&destination).await.unwrap();
    let backup = Connection::open_with_flags(destination, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let value: String = backup
        .query_row("SELECT value FROM setting WHERE key = 'backup-test'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(value, "ready");
}
