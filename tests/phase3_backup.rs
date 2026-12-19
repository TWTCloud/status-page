use aws_lc_rs::{digest, hmac};
use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::Router;
use http::{Method, StatusCode};
use rusqlite::Connection;
use status_page::backup::{lock_database, restore, BackupJob, BackupSettings, RestoreSource, S3Storage};
use status_page::crypto::{Key, Secret};
use status_page::http::admin::mail::SmtpTls;
use status_page::platform_settings::{
    complete_setup_in, setup_available, PlatformOidc, PlatformSettings, PlatformSmtp,
};
use status_page::{import, store::Store};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::{NamedTempFile, TempDir};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use url::Url;

const BUCKET: &str = "example-private-backups";
const REGION: &str = "example-1";
const PREFIX: &str = "database-backups/example-instance/";
const ACCESS: &str = "EXAMPLE-ACCESS";
const SECRET: &str = "synthetic-signing-secret";
const TOKEN: &str = "synthetic-session-token";
const CAPTURE: i64 = 360_123;
const SLOT: i64 = 360_000;

fn object_key(slot: i64) -> String {
    format!("{PREFIX}{slot:020}.sqlite3.gz")
}

fn marker(key: &str) -> String {
    format!("{key}.verified")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Object {
    bytes: Vec<u8>,
    checksum: String,
}

impl Object {
    fn new(bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        let checksum = sha256(&bytes);
        Self { bytes, checksum }
    }
}

#[derive(Default)]
struct FakeBucket {
    objects: BTreeMap<String, Object>,
    fail_put: bool,
    corrupt_download: bool,
    pause_download: Option<(Arc<Notify>, Arc<Notify>)>,
    archive_puts: usize,
    deletes: Vec<String>,
}

impl FakeBucket {
    fn seed_verified(&mut self, key: &str) {
        let archive = Object::new(b"previous archive");
        self.objects
            .insert(marker(key), Object::new(archive.checksum.as_bytes()));
        self.objects.insert(key.to_owned(), archive);
    }
}

struct FakeS3 {
    endpoint: Url,
    bucket: Arc<Mutex<FakeBucket>>,
    task: JoinHandle<()>,
    credentials: NamedTempFile,
}

impl FakeS3 {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
        let bucket = Arc::new(Mutex::new(FakeBucket::default()));
        let app = Router::new().fallback(s3).with_state(bucket.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut credentials = NamedTempFile::new().unwrap();
        serde_json::to_writer(
            &mut credentials,
            &serde_json::json!({"access_key_id": ACCESS, "secret_access_key": SECRET, "session_token": TOKEN}),
        )
        .unwrap();
        Self {
            endpoint,
            bucket,
            task,
            credentials,
        }
    }

    fn settings(&self) -> BackupSettings {
        serde_json::from_value(serde_json::json!({
            "s3": {
                "endpoint": self.endpoint,
                "bucket": BUCKET,
                "region": REGION,
                "instance": "example-instance",
                "credentials_file": self.credentials.path(),
            }
        }))
        .unwrap()
    }
}

impl Drop for FakeS3 {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn verified_headers<'a>(request: &'a Request, query: &HashMap<String, String>) -> Option<&'a str> {
    let get = |name| request.headers().get(name).and_then(|value| value.to_str().ok());
    if query.keys().any(|key| key.to_ascii_lowercase().starts_with("x-amz-"))
        || get("x-amz-security-token") != Some(TOKEN)
    {
        return None;
    }
    let authorization = get("authorization")?.strip_prefix("AWS4-HMAC-SHA256 Credential=")?;
    let (credential, fields) = authorization.split_once(",SignedHeaders=")?;
    let (signed, signature) = fields.split_once(",Signature=")?;
    let date = get("x-amz-date")?;
    let checksum = get("x-amz-content-sha256")?;
    let day = date.get(..8)?;
    let scope = format!("{day}/{REGION}/s3/aws4_request");
    if credential != format!("{ACCESS}/{scope}") {
        return None;
    }
    let mut headers = String::new();
    for name in signed.split(';') {
        let value = get(name)?;
        headers.push_str(&format!("{name}:{value}\n"));
    }
    let mut query: Vec<_> = request.uri().query().unwrap_or_default().split('&').collect();
    query.sort_unstable();
    let canonical = format!(
        "{}\n{}\n{}\n{headers}\n{signed}\n{checksum}",
        request.method(),
        request.uri().path(),
        query.join("&"),
    );
    let to_sign = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", sha256(canonical.as_bytes()));
    let sign = |key: &[u8], data: &str| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes());
    let day_key = sign(format!("AWS4{SECRET}").as_bytes(), day);
    let region_key = sign(day_key.as_ref(), REGION);
    let service_key = sign(region_key.as_ref(), "s3");
    let signing_key = sign(service_key.as_ref(), "aws4_request");
    (signature == hex(sign(signing_key.as_ref(), &to_sign).as_ref())).then_some(signed)
}

async fn s3(State(bucket): State<Arc<Mutex<FakeBucket>>>, request: Request) -> Response {
    let uri = request.uri();
    let query: HashMap<_, _> = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect();
    let Some(signed) = verified_headers(&request, &query) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let bucket_path = format!("/{BUCKET}");
    if request.method() == Method::GET && uri.path().trim_end_matches('/') == bucket_path {
        if query.get("prefix").map(String::as_str) != Some(PREFIX)
            || query.get("list-type").map(String::as_str) != Some("2")
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        // Force pagination and deliberately include unrelated keys to exercise client-side prefix checks.
        let offset = query.get("continuation-token").map_or(0, |token| {
            token.strip_prefix("page:+/").unwrap().parse::<usize>().unwrap()
        });
        let bucket = bucket.lock().unwrap();
        let mut xml = String::from("<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
        for key in bucket.objects.keys().skip(offset).take(16) {
            xml.push_str(&format!("<Contents><Key>{key}</Key></Contents>"));
        }
        if offset + 16 < bucket.objects.len() {
            xml.push_str(&format!(
                "<IsTruncated>true</IsTruncated><NextContinuationToken>page:+/{}</NextContinuationToken>",
                offset + 16,
            ));
        } else {
            xml.push_str("<IsTruncated>false</IsTruncated>");
        }
        xml.push_str("</ListBucketResult>");
        return xml.into_response();
    }
    let Some(key) = uri.path().strip_prefix(&format!("{bucket_path}/")).map(str::to_owned) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match *request.method() {
        Method::PUT => {
            let is_archive = !key.ends_with(".verified");
            let conditional = request.headers().get("if-none-match").is_some_and(|value| value == "*");
            let checksum = request.headers().get("x-amz-meta-sha256").cloned();
            let has_signed_checksum = signed.split(';').any(|name| name == "x-amz-meta-sha256");
            let payload_hash = request.headers().get("x-amz-content-sha256").cloned();
            if !conditional || !signed.split(';').any(|name| name == "if-none-match") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let bytes = to_bytes(request.into_body(), 2_000_000).await.unwrap();
            let object = Object::new(bytes);
            if payload_hash.as_ref().and_then(|value| value.to_str().ok()) != Some(&object.checksum) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let mut bucket = bucket.lock().unwrap();
            if is_archive {
                bucket.archive_puts += 1;
                if bucket.fail_put {
                    return (StatusCode::SERVICE_UNAVAILABLE, format!("{ACCESS} {SECRET} {TOKEN}")).into_response();
                }
                if checksum.as_ref().and_then(|value| value.to_str().ok()) != Some(&object.checksum)
                    || !has_signed_checksum
                {
                    return StatusCode::BAD_REQUEST.into_response();
                }
            }
            if bucket.objects.contains_key(&key) {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            bucket.objects.insert(key, object);
            StatusCode::OK.into_response()
        }
        Method::GET => {
            let pause = bucket.lock().unwrap().pause_download.take();
            if let Some((entered, resume)) = pause {
                entered.notify_one();
                resume.notified().await;
            }
            let bucket = bucket.lock().unwrap();
            let Some(object) = bucket.objects.get(&key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut bytes = object.bytes.clone();
            if bucket.corrupt_download && !key.ends_with(".verified") {
                bytes[0] ^= 0xff;
            }
            Response::builder()
                .header("x-amz-meta-sha256", &object.checksum)
                .body(Body::from(bytes))
                .unwrap()
        }
        Method::DELETE => {
            let mut bucket = bucket.lock().unwrap();
            bucket.objects.remove(&key);
            bucket.deletes.push(key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn instance_key(byte: u8) -> NamedTempFile {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&[byte; 32]).unwrap();
    file
}

async fn set_value(store: &Store, value: &str) {
    let value = value.to_owned();
    store
        .write(move |tx| {
            tx.execute("INSERT OR REPLACE INTO setting VALUES ('fixture', ?1)", [value])?;
            Ok(())
        })
        .await
        .unwrap();
}

fn value(db: &Path) -> String {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT value FROM setting WHERE key = 'fixture'", [], |row| row.get(0))
        .unwrap()
}

#[tokio::test]
async fn online_backup_contains_committed_wal_data() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("source");
    let target = tmp.path().join("target");
    let store = Store::open(&data).await.unwrap();
    let reader = Connection::open(data.join("status-page.sqlite3")).unwrap();
    reader.execute_batch("BEGIN; SELECT count(*) FROM setting;").unwrap();
    set_value(&store, "committed in WAL").await;
    assert!(data.join("status-page.sqlite3-wal").metadata().unwrap().len() > 32);
    store
        .write(|tx| {
            tx.execute_batch(
                "CREATE TABLE fixture_pair (id INTEGER PRIMARY KEY, value INTEGER);\
            INSERT INTO fixture_pair VALUES (1, 0), (2, 0);\
            CREATE TABLE fixture_padding (data BLOB);\
            INSERT INTO fixture_padding VALUES (zeroblob(2097152));",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let fake = FakeS3::start().await;
    let settings = fake.settings();
    let key_file = instance_key(21);
    let key = Key::load(key_file.path()).unwrap();
    let (ready, writing) = tokio::sync::oneshot::channel();
    let writer_store = store.clone();
    let writer = tokio::spawn(async move {
        let mut ready = Some(ready);
        loop {
            writer_store
                .write(|tx| {
                    tx.execute("UPDATE fixture_pair SET value = value + 1 WHERE id = 1", [])?;
                    tx.execute("UPDATE fixture_pair SET value = value + 1 WHERE id = 2", [])?;
                    Ok(())
                })
                .await
                .unwrap();
            if let Some(ready) = ready.take() {
                let _ = ready.send(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    });
    writing.await.unwrap();
    let job = BackupJob::new(&settings, &data, None).unwrap();
    job.run_once(&store, &key, CAPTURE).await.unwrap();
    writer.abort();
    drop(reader);

    let storage = S3Storage::new(&settings.s3, None).unwrap();
    let key_name = object_key(SLOT);
    restore(
        &target,
        key_file.path(),
        Store::SCHEMA_VERSION,
        RestoreSource::Object {
            storage: &storage,
            key: &key_name,
        },
    )
    .await
    .unwrap();
    let db = target.join("status-page.sqlite3");
    assert_eq!(value(&db), "committed in WAL");
    let restored = Connection::open(&db).unwrap();
    let (count, min, max): (u32, u32, u32) = restored
        .query_row("SELECT count(*), min(value), max(value) FROM fixture_pair", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(count, 2);
    assert!(min >= 1);
    assert_eq!(min, max);
    assert_eq!(
        restored
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn hourly_copy_defaults_to_48() {
    let fake = FakeS3::start().await;
    let settings = fake.settings();
    assert_eq!(settings.interval_seconds, 3600);
    assert_eq!(settings.retain, 48);
    {
        let mut bucket = fake.bucket.lock().unwrap();
        for slot in 0..48 {
            bucket.seed_verified(&object_key(slot * 3600));
        }
        bucket.objects.insert(object_key(180_000), Object::new(b"unverified"));
        bucket
            .objects
            .insert(marker(&object_key(183_600)), Object::new(b"orphan marker"));
    }
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let job = BackupJob::new(&settings, &data, None).unwrap();
    job.run_once(&store, &Key::from_bytes(&[21; 32]), CAPTURE)
        .await
        .unwrap();
    let bucket = fake.bucket.lock().unwrap();
    assert_eq!(bucket.deletes, [object_key(0), marker(&object_key(0))]);
    assert!(bucket.objects.contains_key(&object_key(180_000)));
    assert!(bucket.objects.contains_key(&marker(&object_key(183_600))));
    assert_eq!(bucket.objects.len(), 48 * 2 + 2);
    assert!(bucket.objects.contains_key(&marker(&object_key(SLOT))));
    assert!(job.report().last_success_at.is_some());
}

#[tokio::test]
async fn failed_upload_keeps_verified_copies() {
    let fake = FakeS3::start().await;
    let settings = fake.settings();
    let original = {
        let mut bucket = fake.bucket.lock().unwrap();
        for slot in 0..48 {
            bucket.seed_verified(&object_key(slot * 3600));
        }
        bucket.fail_put = true;
        bucket.objects.clone()
    };
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&[21; 32]);
    let job = BackupJob::new(&settings, &data, None).unwrap();
    assert!(job.run_once(&store, &key, CAPTURE).await.is_err());
    let health = serde_json::to_string(&job.report()).unwrap();
    assert!(job.report().last_error.is_some());
    let settings_debug = format!("{settings:?}");
    for private in [ACCESS, SECRET, TOKEN, fake.endpoint.as_str(), BUCKET, PREFIX] {
        assert!(!health.contains(private));
        assert!(!settings_debug.contains(private));
    }
    {
        let mut bucket = fake.bucket.lock().unwrap();
        assert_eq!(bucket.archive_puts, 3);
        assert_eq!(bucket.objects, original);
        assert!(bucket.deletes.is_empty());
        bucket.fail_put = false;
        bucket.corrupt_download = true;
    }
    assert!(job.run_once(&store, &key, CAPTURE).await.is_err());
    {
        let mut bucket = fake.bucket.lock().unwrap();
        assert!(bucket.deletes.is_empty());
        assert_eq!(bucket.archive_puts, 4);
        assert!(bucket.objects.contains_key(&object_key(SLOT)));
        assert!(!bucket.objects.contains_key(&marker(&object_key(SLOT))));
        bucket.corrupt_download = false;
    }
    let restarted = BackupJob::new(&settings, &data, None).unwrap();
    restarted.run_once(&store, &key, CAPTURE + 1).await.unwrap();
    let bucket = fake.bucket.lock().unwrap();
    assert_eq!(bucket.archive_puts, 4);
    assert_eq!(bucket.objects.len(), 48 * 2);
    assert!(bucket.objects.contains_key(&marker(&object_key(SLOT))));
    assert!(restarted.report().last_error.is_none());
}

async fn import_secret(store: &Store, key: &Key) {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(br#"{"organization":"default","notifications":[{"name":"Example hook","type":"webhook","url":"https://example.com/webhook"}]}"#).unwrap();
    import::import(store, key, file.path()).await.unwrap();
}

#[tokio::test]
async fn overlapping_backup_jobs_do_not_upload_twice() {
    let fake = FakeS3::start().await;
    let settings = fake.settings();
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let first = BackupJob::new(&settings, &data, None).unwrap();
    let second = BackupJob::new(&settings, &data, None).unwrap();
    let key = Key::from_bytes(&[21; 32]);
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    fake.bucket.lock().unwrap().pause_download = Some((entered.clone(), resume.clone()));
    let (success, refused) = tokio::join!(first.run_once(&store, &key, CAPTURE), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let result = second.run_once(&store, &key, CAPTURE).await;
        resume.notify_one();
        result
    });
    success.unwrap();
    assert!(refused.unwrap_err().to_string().contains("already running"));
    assert_eq!(fake.bucket.lock().unwrap().archive_puts, 1);
}

#[tokio::test]
async fn restore_failure_preserves_database() {
    let tmp = TempDir::new().unwrap();
    let original_key = instance_key(21);
    let wrong_key = instance_key(22);
    let source = tmp.path().join("source");
    let data = tmp.path().join("data");
    let db = data.join("status-page.sqlite3");
    let original = Store::open(&source).await.unwrap();
    import_secret(&original, &Key::load(original_key.path()).unwrap()).await;
    let copy = tmp.path().join("valid.sqlite3");
    let future = tmp.path().join("future.sqlite3");
    original.backup(&copy).await.unwrap();
    original.backup(&future).await.unwrap();
    Connection::open(&future)
        .unwrap()
        .execute_batch("PRAGMA user_version=999")
        .unwrap();
    let checksum = sha256(&fs::read(&copy).unwrap());
    let future_checksum = sha256(&fs::read(&future).unwrap());
    let invalid = NamedTempFile::new().unwrap();
    fs::write(invalid.path(), b"invalid database").unwrap();
    let invalid_checksum = sha256(b"invalid database");
    let setup = lock_database(&data).unwrap();
    fs::copy(&copy, &db).unwrap();
    let cold = Connection::open(&db).unwrap();
    cold.execute("INSERT INTO setting VALUES ('fixture', 'preserve me')", [])
        .unwrap();
    drop(cold);
    drop(setup);
    let before = fs::read(&db).unwrap();
    let missing_key = tmp.path().join("missing.key");
    for (file, hash, key, error) in [
        (copy.as_path(), "0".repeat(64), original_key.path(), "checksum"),
        (future.as_path(), future_checksum, original_key.path(), "schema"),
        (copy.as_path(), checksum.clone(), wrong_key.path(), "instance key"),
        (
            copy.as_path(),
            checksum.clone(),
            missing_key.as_path(),
            "cannot open private file",
        ),
        (invalid.path(), invalid_checksum, original_key.path(), "SQLite"),
    ] {
        let source = RestoreSource::File {
            path: file,
            sha256: &hash,
        };
        let failure = restore(&data, key, Store::SCHEMA_VERSION, source).await.unwrap_err();
        assert!(failure.to_string().contains(error), "{failure}");
        assert_eq!(fs::read(&db).unwrap(), before);
    }
    let valid_source = || RestoreSource::File {
        path: &copy,
        sha256: &checksum,
    };
    let server = lock_database(&data).unwrap();
    assert!(
        restore(&data, original_key.path(), Store::SCHEMA_VERSION, valid_source())
            .await
            .unwrap_err()
            .to_string()
            .contains("in use")
    );
    drop(server);
    let writer = Connection::open(&db).unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE; INSERT INTO setting VALUES ('held', 'uncommitted');")
        .unwrap();
    assert!(
        restore(&data, original_key.path(), Store::SCHEMA_VERSION, valid_source())
            .await
            .unwrap_err()
            .to_string()
            .contains("in use")
    );
    drop(writer);
    assert_eq!(value(&db), "preserve me");
    assert!(!fs::read_dir(&data).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("before-restore-")));
}

#[tokio::test]
async fn restored_secrets_open_with_original_key() {
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("source");
    let data = tmp.path().join("data");
    let key_file = instance_key(21);
    let key = Key::load(key_file.path()).unwrap();
    let store = Store::open(&source).await.unwrap();
    import_secret(&store, &key).await;
    set_value(&store, "restored from S3").await;
    let fake = FakeS3::start().await;
    let settings = fake.settings();
    let job = BackupJob::new(&settings, &source, None).unwrap();
    job.run_once(&store, &key, CAPTURE).await.unwrap();

    // Copy a main file and a committed WAL while retaining the writer on the original files.
    let live_path = source.join("status-page.sqlite3");
    let writer = Connection::open(&live_path).unwrap();
    writer.execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE); UPDATE setting SET value='safety copy' WHERE key='fixture';").unwrap();
    let db = data.join("status-page.sqlite3");
    let guard = lock_database(&data).unwrap();
    fs::copy(&live_path, &db).unwrap();
    fs::copy(
        source.join("status-page.sqlite3-wal"),
        data.join("status-page.sqlite3-wal"),
    )
    .unwrap();
    drop(guard);
    let storage = S3Storage::new(&settings.s3, None).unwrap();
    let key_name = object_key(SLOT);
    let report = restore(
        &data,
        key_file.path(),
        Store::SCHEMA_VERSION,
        RestoreSource::Object {
            storage: &storage,
            key: &key_name,
        },
    )
    .await
    .unwrap();
    assert!(report.directory_synced);
    let previous = report.safety_copy.unwrap();
    assert_eq!(value(&previous), "safety copy");
    assert_eq!(value(&db), "restored from S3");
    assert!(!data.join("status-page.sqlite3-wal").exists());
    assert!(!data.join("status-page.sqlite3-shm").exists());

    let safety_checksum = sha256(&fs::read(&previous).unwrap());
    let rollback = restore(
        &data,
        key_file.path(),
        Store::SCHEMA_VERSION,
        RestoreSource::File {
            path: &previous,
            sha256: &safety_checksum,
        },
    )
    .await
    .unwrap();
    assert!(rollback.directory_synced);
    assert_eq!(value(&db), "safety copy");
    assert_eq!(value(&rollback.safety_copy.unwrap()), "restored from S3");
    restore(
        &data,
        key_file.path(),
        Store::SCHEMA_VERSION,
        RestoreSource::Object {
            storage: &storage,
            key: &key_name,
        },
    )
    .await
    .unwrap();

    let reopened = Store::open(&data).await.unwrap();
    let update = NamedTempFile::new().unwrap();
    fs::write(
        update.path(),
        br#"{"organization":"default","notifications":[{"name":"Example hook","type":"webhook","url":{"set":true}}]}"#,
    )
    .unwrap();
    // Retaining the saved URL uses the normal import path and decrypts it with the original key.
    import::import(&reopened, &key, update.path()).await.unwrap();
    assert!(import::import(&reopened, &Key::from_bytes(&[22; 32]), update.path())
        .await
        .is_err());
}

#[tokio::test]
async fn platform_secrets_and_completed_setup_survive_backup_and_restore() {
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("source");
    let target = tmp.path().join("target");
    let key_file = instance_key(21);
    let other_key = instance_key(22);
    let key = Key::load(key_file.path()).unwrap();
    let store = Store::open(&source).await.unwrap();
    assert!(setup_available(&store).await.unwrap());
    assert!(!store.has_encrypted_configuration().await.unwrap());
    let settings = PlatformSettings {
        public_url: Some("https://status.example.com".parse().unwrap()),
        smtp: Some(PlatformSmtp {
            host: "mail.example.com".into(),
            port: None,
            tls: SmtpTls::StartTls,
            from: "status@example.com".into(),
            username: Some("example-smtp-user".into()),
            password: Some(Secret::new("example-smtp-secret")),
        }),
        oidc: Some(PlatformOidc {
            name: "example".into(),
            issuer: "https://auth.example.com".parse().unwrap(),
            client_id: "status-page".into(),
            label: None,
            client_secret: Secret::new("example-client-secret"),
        }),
        ..PlatformSettings::default()
    };
    let staged = settings.clone();
    let staged_key = key.clone();
    store
        .write(move |tx| {
            staged.save_in(tx, &staged_key)?;
            complete_setup_in(tx)
        })
        .await
        .unwrap();
    assert!(store.has_encrypted_configuration().await.unwrap());
    assert!(!setup_available(&store).await.unwrap());
    let failure = settings.save(&store, &key).await.unwrap_err();
    assert!(matches!(failure, status_page::error::Error::Validation(fields) if fields[0].code == "stale"));

    let copy = tmp.path().join("platform.sqlite3");
    store.backup(&copy).await.unwrap();
    let bytes = fs::read(&copy).unwrap();
    for plaintext in ["example-smtp-user", "example-smtp-secret", "example-client-secret"] {
        assert!(!bytes
            .windows(plaintext.len())
            .any(|window| window == plaintext.as_bytes()));
    }
    let checksum = sha256(&bytes);
    let backup = || RestoreSource::File {
        path: &copy,
        sha256: &checksum,
    };
    let failure = restore(&target, other_key.path(), Store::SCHEMA_VERSION, backup())
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("instance key"));
    restore(&target, key_file.path(), Store::SCHEMA_VERSION, backup())
        .await
        .unwrap();
    let restored = Store::open(&target).await.unwrap();
    assert_eq!(
        PlatformSettings::load(&restored, &key).await.unwrap(),
        PlatformSettings {
            revision: 1,
            ..settings
        }
    );
    assert!(!setup_available(&restored).await.unwrap());
}

#[tokio::test]
async fn backups_and_public_snapshots_have_separate_storage() {
    let fake = FakeS3::start().await;
    let settings = fake.settings();
    assert!(S3Storage::new(&settings.s3, Some(BUCKET)).is_err());
    let mut foreign = BTreeMap::new();
    for key in [
        "public-snapshots/example-instance/00000000000000000000.sqlite3.gz",
        "database-backups/example-instance-other/00000000000000000000.sqlite3.gz",
    ] {
        foreign.insert(key.to_owned(), Object::new(b"outside the instance prefix"));
        foreign.insert(marker(key), Object::new(b"in another namespace"));
    }
    fake.bucket.lock().unwrap().objects.extend(foreign.clone());
    let mut settings = settings;
    settings.retain = 1;
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let job = BackupJob::new(&settings, &data, Some("example-public-snapshots")).unwrap();
    let key = Key::from_bytes(&[21; 32]);
    job.run_once(&store, &key, CAPTURE).await.unwrap();
    job.run_once(&store, &key, CAPTURE + 3600).await.unwrap();
    let bucket = fake.bucket.lock().unwrap();
    assert_eq!(bucket.deletes, [object_key(SLOT), marker(&object_key(SLOT))]);
    for (name, object) in foreign {
        assert_eq!(bucket.objects.get(&name), Some(&object));
    }
}
