use rusqlite::Connection;
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::error::Error;
use status_page::import::{export, kuma};
use status_page::store::Store;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const PRIVATE: [&str; 7] = [
    "fixture-password",
    "fixture-header",
    "fixture-query",
    "fixture-token",
    "fixture-community",
    "FixturePushTokenFixturePushToken",
    "alerts@example.org",
];

const SCHEMA: &str = r#"
    CREATE TABLE monitor (
        id INTEGER PRIMARY KEY, name TEXT, active BOOLEAN DEFAULT 1, interval INTEGER DEFAULT 60, url TEXT, type TEXT,
        hostname TEXT, port INTEGER, keyword TEXT, maxretries INTEGER DEFAULT 0, ignore_tls BOOLEAN DEFAULT 0,
        upside_down BOOLEAN DEFAULT 0, maxredirects INTEGER DEFAULT 10,
        accepted_statuscodes_json TEXT DEFAULT '["200-299"]', dns_resolve_type TEXT, dns_resolve_server TEXT,
        retry_interval INTEGER DEFAULT 0, push_token TEXT, method TEXT DEFAULT 'GET', body TEXT, headers TEXT,
        basic_auth_user TEXT, basic_auth_pass TEXT, auth_method TEXT, proxy_id INTEGER,
        expiry_notification BOOLEAN DEFAULT 1, database_connection_string TEXT, database_query TEXT,
        resend_interval INTEGER DEFAULT 0, parent INTEGER, invert_keyword BOOLEAN DEFAULT 0, json_path TEXT,
        json_path_operator TEXT, expected_value TEXT, timeout DOUBLE DEFAULT 0, description TEXT,
        radius_password TEXT, snmp_oid TEXT, snmp_version TEXT, conditions TEXT DEFAULT '[]',
        docker_host INTEGER, docker_container TEXT, game TEXT,
        subtype TEXT, location TEXT
    );
    CREATE TABLE docker_host (id INTEGER PRIMARY KEY, docker_daemon TEXT, docker_type TEXT, name TEXT);
    CREATE TABLE notification (
        id INTEGER PRIMARY KEY, name TEXT, config TEXT, active BOOLEAN DEFAULT 1, is_default BOOLEAN DEFAULT 0
    );
    CREATE TABLE monitor_notification (id INTEGER PRIMARY KEY, monitor_id INTEGER, notification_id INTEGER);
    CREATE TABLE proxy (
        id INTEGER PRIMARY KEY, protocol TEXT, host TEXT, port INTEGER, auth BOOLEAN, username TEXT, password TEXT,
        active BOOLEAN DEFAULT 1
    );
"#;

const ROWS: &str = r#"
    INSERT INTO proxy VALUES (1, 'http', 'proxy.example.org', 3128, 1, 'user', 'fixture-password', 1);
    INSERT INTO notification (id, name, config, is_default) VALUES
        (1, 'Phone', '{"type":"gotify","gotifyserverurl":"https://push.example.org","gotifyapplicationToken":"fixture-token"}', 1),
        (2, 'Mail', '{"type":"smtp","smtpTo":"alerts@example.org, second@example.org"}', 0),
        (3, 'Pager', '{"type":"PagerDuty"}', 0),
        (4, 'Broken', '{"type":"discord","discordWebhookUrl":"fixture-token"}', 0);
    INSERT INTO monitor_notification (monitor_id, notification_id) VALUES (2, 1), (2, 2), (2, 3), (2, 4);

    INSERT INTO monitor (id, name, type, active) VALUES (1, 'Paused group', 'group', 0), (20, 'Web', 'group', 1);
    INSERT INTO monitor (id, name, type, url, headers, body, auth_method, basic_auth_user, basic_auth_pass, parent,
                         proxy_id, interval, maxretries, keyword, invert_keyword) VALUES
        (2, 'Site', 'keyword', 'https://example.org/health?key=fixture-query#top', '{"X-Key":"fixture-header","X-Number":3}',
         '{"a":1}', 'basic', 'user', 'fixture-password', 20, 1, 5, 40, 'maintenance', 1);
    INSERT INTO monitor (id, name, type, url, parent) VALUES
        (3, 'Site', 'http', 'https://example.org/', 1);
    INSERT INTO monitor (id, name, type, url, auth_method) VALUES (4, 'Intranet', 'http', 'https://example.org/', 'ntlm');
    INSERT INTO monitor (id, name, type, url, json_path, json_path_operator, expected_value) VALUES
        (5, 'API', 'json-query', 'https://example.org/api', 'services[0].healthy', '==', 'true'),
        (6, 'API sum', 'json-query', 'https://example.org/api', '$sum(items)', '>', '3');
    INSERT INTO monitor (id, name, type, push_token) VALUES (7, 'Backup job', 'push', 'FixturePushTokenFixturePushToken');
    INSERT INTO monitor (id, name, type, hostname, port) VALUES
        (8, 'SSH', 'port', 'host.example.org', 22),
        (9, 'No port', 'port', 'host.example.org', 0),
        (10, 'Mail server', 'smtp', 'mail.example.org', 25),
        (11, 'Gateway', 'ping', '192.0.2.1', NULL);
    INSERT INTO monitor (id, name, type, hostname, dns_resolve_type, dns_resolve_server, conditions) VALUES
        (12, 'Zone', 'dns', 'example.org', 'MX', '192.0.2.53', '[{"type":"expression"}]');
    INSERT INTO monitor (id, name, type, hostname, radius_password, snmp_oid, snmp_version, json_path,
                         json_path_operator, expected_value) VALUES
        (13, 'Switch', 'snmp', '192.0.2.2', 'fixture-community', '1.3.6.1.2.1.1.3.0', '2c', '$', '>', '10');
    INSERT INTO monitor (id, name, type, database_connection_string, database_query) VALUES
        (14, 'Shop', 'postgres', 'postgres://user:fixture-password@db.example.org:5433/shop', 'SELECT count(*) FROM orders'),
        (15, 'Cache', 'redis', 'redis://cache.example.org:6379', NULL);
    INSERT INTO docker_host VALUES (1, '/var/run/docker.sock', 'socket', 'Local'), (2, 'tcp://docker.example.org:2375', 'tcp', 'Remote');
    INSERT INTO monitor (id, name, type, docker_host, docker_container) VALUES
        (17, 'Container', 'docker', 1, 'web-1'), (18, 'Remote container', 'docker', 2, 'web-2');
    INSERT INTO monitor (id, name, type, hostname, port, game) VALUES
        (19, 'Blocks', 'gamedig', 'mc.example.org', 25565, 'minecraft'), (21, 'Island', 'gamedig', 'ark.example.org', 7777, 'ase'),
        (22, 'Arena', 'steam', '192.0.2.9', 27015, NULL);
    INSERT INTO monitor (id, name, type, hostname) VALUES (23, 'Laptop', 'tailscale-ping', '100.100.10.20');
    INSERT INTO monitor (id, name, type, subtype, location, url) VALUES
        (24, 'Abroad', 'globalping', 'http', 'Japan', 'https://www.example.org/?key=fixture-key');
    INSERT INTO monitor (id, name, type) VALUES (16, 'Browser', 'real-browser');
"#;

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    key: Key,
    database: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The path goes through a SQLite URI.
        let database = dir.path().join("kuma #1?.db");
        let kuma = Connection::open(&database).unwrap();
        kuma.execute_batch(&format!("PRAGMA journal_mode = WAL; {SCHEMA} {ROWS}"))
            .unwrap();
        kuma.close().unwrap();
        std::fs::set_permissions(&database, Permissions::from_mode(0o600)).unwrap();
        Self {
            store: Store::open(&dir.path().join("data")).await.unwrap(),
            key: Key::from_bytes(&[7; 32]),
            database,
            _dir: dir,
        }
    }

    async fn import(&self, path: &Path) -> status_page::error::Result<Value> {
        kuma::import(&self.store, &self.key, path, "default".into())
            .await
            .map(|report| serde_json::to_value(report).unwrap())
    }

    async fn export(&self) -> Value {
        let scope = self.store.organization("default").await.unwrap();
        export(&scope, &self.store, &self.key).await.unwrap()
    }
}

fn named<'a>(rows: &'a Value, name: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("{name} is missing"))
}

#[tokio::test]
async fn a_kuma_database_becomes_monitors_and_channels() {
    let fixture = Fixture::new().await;
    let report = fixture.import(&fixture.database).await.unwrap();
    assert_eq!(report["monitors_created"], 19, "{report}");
    assert_eq!(report["notifications_created"], 3, "{report}");
    let document = fixture.export().await;
    let monitors = &document["monitors"];

    let site = named(monitors, "Site");
    assert_eq!(site["parent"], "Web");
    assert_eq!(site["active"], true);
    assert_eq!((&site["interval"], &site["max_retries"]), (&json!(20), &json!(10)));
    assert_eq!(site["timeout"], 16);
    assert_eq!(site["expiry_notification"], true);
    assert_eq!(site["notifications"], json!(["Phone", "Mail", "Mail (2)"]));
    let spec = &site["kind"]["spec"];
    assert_eq!(spec["check"], json!({"keyword": "maintenance", "inverted": true}));
    assert_eq!(spec["http"]["url"], "https://example.org/health");
    assert_eq!(spec["http"]["proxy"]["host"], "proxy.example.org");
    let headers = spec["http"]["headers"].as_object().unwrap();
    assert_eq!(
        headers.keys().collect::<Vec<_>>(),
        ["content-type", "x-key", "x-number"]
    );

    // Two Kuma monitors may share a name. A paused group pauses its children.
    let second = named(monitors, "Site (2)");
    assert_eq!(
        (&second["parent"], &second["active"]),
        (&json!("Paused group"), &json!(false))
    );
    assert_eq!(
        named(monitors, "API")["kind"]["spec"]["check"],
        json!({"path": "$.services[0].healthy", "operator": "==", "expected": true})
    );
    assert_eq!(named(monitors, "Backup job")["token"], json!({"set": true}));
    assert_eq!(named(monitors, "Gateway")["kind"]["spec"]["packet_count"], 3);
    assert_eq!(named(monitors, "Zone")["kind"]["spec"]["record_type"], "MX");
    assert_eq!(
        named(monitors, "Switch")["kind"]["spec"]["condition"],
        json!({"operator": "gt", "value": 10})
    );
    assert_eq!(
        named(monitors, "Container")["kind"]["spec"],
        json!({"container": "web-1"})
    );
    assert_eq!(
        named(monitors, "Remote container")["kind"]["spec"],
        json!({"container": "web-2", "url": "http://docker.example.org:2375/"})
    );
    for (name, protocol) in [("Blocks", "minecraft"), ("Arena", "source")] {
        assert_eq!(named(monitors, name)["kind"]["spec"]["protocol"], protocol);
    }
    assert_eq!(
        named(monitors, "Laptop")["kind"]["spec"],
        json!({"host": "100.100.10.20"})
    );
    assert_eq!(
        named(monitors, "Abroad")["kind"]["spec"],
        json!({"measurement": "http", "target": "https://www.example.org/", "location": "Japan"})
    );
    let shop = named(monitors, "Shop");
    assert_eq!(shop["active"], false);
    assert_eq!(shop["kind"]["spec"]["port"], 5433);
    assert_eq!(shop["kind"]["spec"]["tls"]["mode"], "verified");
    assert_eq!(named(monitors, "Cache")["active"], true);
    assert_eq!(
        named(&document["notifications"], "Phone")["secrets"],
        json!({"server": {"set": true}, "app_token": {"set": true}})
    );

    let skipped = &report["skipped"];
    for name in ["Pager", "Broken", "Intranet", "API sum", "No port", "Browser", "Island"] {
        named(skipped, name);
    }
    assert_eq!(skipped.as_array().unwrap().len(), 7);
    for name in ["Phone", "Mail", "Site", "Backup job", "Zone", "Shop", "API"] {
        named(&report["review"], name);
    }
    for private in PRIVATE {
        assert!(!report.to_string().contains(private), "{private} is printed");
    }
}

#[tokio::test]
async fn a_second_run_updates_the_same_rows_and_an_export_can_be_imported_again() {
    let fixture = Fixture::new().await;
    fixture.import(&fixture.database).await.unwrap();
    let before = fixture.export().await;
    let report = fixture.import(&fixture.database).await.unwrap();
    assert_eq!(
        (&report["monitors_created"], &report["monitors_updated"]),
        (&json!(0), &json!(19))
    );
    assert_eq!(fixture.export().await, before);

    let file = fixture.database.with_file_name("export.json");
    std::fs::write(&file, before.to_string()).unwrap();
    std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    status_page::import::import(&fixture.store, &fixture.key, &file)
        .await
        .unwrap();
    assert_eq!(fixture.export().await, before);
}

#[tokio::test]
async fn an_unusable_file_changes_nothing() {
    let fixture = Fixture::new().await;
    let mut wal = fixture.database.clone().into_os_string();
    wal.push("-wal");
    std::fs::write(&wal, b"pending").unwrap();
    let Err(Error::Code(message)) = fixture.import(&fixture.database).await else {
        panic!("pending changes must be refused");
    };
    assert!(message.contains("kuma.db-wal"));
    std::fs::remove_file(&wal).unwrap();

    let other = fixture.database.with_file_name("other.db");
    std::fs::write(&other, b"not a database").unwrap();
    std::fs::set_permissions(&other, Permissions::from_mode(0o600)).unwrap();
    assert!(fixture.import(&other).await.is_err());
    std::fs::set_permissions(&fixture.database, Permissions::from_mode(0o644)).unwrap();
    assert!(fixture.import(&fixture.database).await.is_err());
    assert_eq!(fixture.export().await["monitors"], json!([]));
}
