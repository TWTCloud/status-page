//! Real PostgreSQL test, ignored by default. It needs:
//!
//!   STATUS_TEST_DB_URI_FILE     path of a private file (mode 0600) holding
//!                               a `postgresql://` URI of a disposable database
//!   STATUS_TEST_DB_CERT_SHA256  SHA-256 of that server's TLS certificate
//!
//!   cargo test --test postgres -- --ignored
//!
//! It creates a uniquely named schema and drops it at the end, even when an
//! assertion fails. It opens at most two connections at a time.

use status_page::config::Config;
use status_page::db::{self, Pg, Store};
use status_page::error::Result;
use status_page::probe::{Observation, Observations, State};
use status_page::run::{self, Deps};
use status_page::{clock, files, spool};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

struct Fixture {
    client: postgres::Client,
    schema: String,
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self
            .client
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn count(&mut self, sql: &str) -> i64 {
        let query = sql.replace("S.", &format!("\"{}\".", self.schema));
        self.client.query_one(&query, &[]).expect("count query").get(0)
    }

    fn exec(&mut self, sql: &str) {
        let statement = sql.replace("S.", &format!("\"{}\".", self.schema));
        self.client.batch_execute(&statement).expect("fixture statement");
    }
}

fn environment() -> Option<(PathBuf, String)> {
    let uri = std::env::var_os("STATUS_TEST_DB_URI_FILE")?;
    let pin = std::env::var("STATUS_TEST_DB_CERT_SHA256").ok()?;
    Some((PathBuf::from(uri), pin.to_ascii_lowercase().replace(':', "")))
}

fn config(root: &Path, schema: &str, pin: &str) -> Config {
    let mut config: Config = serde_json::from_str(include_str!("../examples/config.example.json")).unwrap();
    config.enabled = true;
    config.schema = schema.to_owned();
    config.database_cert_sha256 = pin.to_owned();
    config.state_dir = root.join("state");
    config.public_dir = root.join("public");
    config.validate().unwrap();
    config
}

fn schema_sql(schema: &str) -> String {
    let source = include_str!("../sql/schema.sql");
    let mut out = source.to_owned();
    for (from, to) in [
        ("CREATE SCHEMA status;", format!("CREATE SCHEMA {schema};")),
        ("COMMENT ON SCHEMA status IS", format!("COMMENT ON SCHEMA {schema} IS")),
        (
            "SET LOCAL search_path TO status,",
            format!("SET LOCAL search_path TO {schema},"),
        ),
    ] {
        assert!(out.contains(from), "schema.sql changed: {from}");
        out = out.replace(from, &to);
    }
    out
}

fn observe(website: State) -> impl Fn(&Config, i64) -> Observations {
    move |config: &Config, now: i64| {
        config
            .tenants
            .iter()
            .map(|t| {
                let list = t
                    .services()
                    .iter()
                    .map(|s| Observation {
                        id: s.id.to_owned(),
                        state: if t.slug == "acme" && s.id == "website" {
                            website
                        } else {
                            State::Up
                        },
                        checked_at: Some(now),
                    })
                    .collect();
                (t.slug.clone(), list)
            })
            .collect()
    }
}

fn unavailable(_: &Config) -> Result<Box<dyn Store>> {
    status_page::error::fail("database")
}

#[test]
#[ignore = "needs a disposable PostgreSQL database"]
fn collector_against_real_postgresql() {
    let Some((uri, pin)) = environment() else {
        eprintln!("STATUS_TEST_DB_URI_FILE / STATUS_TEST_DB_CERT_SHA256 not set: skipped");
        return;
    };
    let schema = format!("status_t{}", files::random_hex(6).unwrap());
    let root = std::env::temp_dir().join(format!("status-page-pg-{}", files::random_hex(6).unwrap()));
    std::fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let config = config(&root, &schema, &pin);

    // The approved certificate is accepted; any other digest is refused.
    let mut wrong = config.clone();
    let flipped = if pin.starts_with('0') { "1" } else { "0" };
    wrong.database_cert_sha256 = format!("{flipped}{}", &pin[1..]);
    assert_eq!(db::connect_client(&wrong, &uri).err().map(|e| e.code), Some("database"));
    let client = db::connect_client(&config, &uri).expect("connection with the pinned certificate");
    let mut fx = Fixture {
        client,
        schema: schema.clone(),
        root: root.clone(),
    };
    fx.client
        .batch_execute(&schema_sql(&schema))
        .expect("schema.sql applies");

    let uri_for_connect = uri.clone();
    let available = move |c: &Config| Pg::connect(c, &uri_for_connect).map(|pg| Box::new(pg) as Box<dyn Store>);
    let t0 = clock::now() - 900;
    let pass = |offset: i64, website: State, up: bool| {
        let probe = observe(website);
        let connect: &dyn Fn(&Config) -> Result<Box<dyn Store>> = if up { &available } else { &unavailable };
        run::collect_once(&config, t0 + offset, Deps { probe: &probe, connect })
    };

    pass(0, State::Up, true).expect("first pass");
    assert_eq!(fx.count("SELECT count(*) FROM S.status_tenants"), 2);
    assert_eq!(fx.count("SELECT count(*) FROM S.status_services"), 5);
    pass(60, State::Down, true).unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM S.status_outages WHERE ended_at IS NULL"),
        1
    );
    pass(120, State::Down, true).unwrap();
    pass(180, State::Up, true).unwrap();
    assert_eq!(
        fx.count("SELECT count(*) FROM S.status_outages WHERE ended_at IS NULL"),
        0
    );
    assert_eq!(fx.count("SELECT duration_seconds FROM S.status_outages"), 120);

    // Database unavailable: the opening waits in the spool, JSON is current.
    assert_eq!(pass(240, State::Down, false).unwrap_err().code, "database");
    assert!(!spool::inventory(&config.spool_dir(), &config, t0 + 240)
        .unwrap()
        .0
        .is_empty());
    let current: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config.public_dir.join("acme.json")).unwrap()).unwrap();
    assert_eq!(current["services"][0]["state"], "down");

    // Published events appear in the history; unpublished ones do not.
    fx.exec(
        "INSERT INTO S.status_events(event_id, tenant_slug, kind, title, state, published) VALUES \
         ('00000000-0000-4000-8000-000000000001', 'acme', 'incident', 'Published incident', 'resolved', true), \
         ('00000000-0000-4000-8000-000000000002', 'acme', 'incident', 'Draft incident', 'investigating', false), \
         ('00000000-0000-4000-8000-000000000003', 'demo', 'maintenance', 'Other tenant', 'scheduled', true); \
         INSERT INTO S.status_event_updates(update_id, event_id, state, message) VALUES \
         ('00000000-0000-4000-8000-000000000011', '00000000-0000-4000-8000-000000000001', 'resolved', 'Fixed.')",
    );

    // Back online: replay, close, history rebuilt (five minutes elapsed).
    pass(300, State::Up, true).expect("replay pass");
    assert!(spool::inventory(&config.spool_dir(), &config, t0 + 300)
        .unwrap()
        .0
        .is_empty());
    assert_eq!(fx.count("SELECT count(*) FROM S.status_outages"), 2);
    assert_eq!(
        fx.count("SELECT sum(duration_seconds)::bigint FROM S.status_outages"),
        180
    );
    let day = format!("'{}'", clock::date(t0 + 300));
    let same_day = clock::day_start(t0) == clock::day_start(t0 + 300);
    if same_day {
        let row = format!(
            "SELECT (checks * 1000000 + up_checks * 1000 + down_seconds)::bigint FROM S.status_daily \
             WHERE tenant_slug = 'acme' AND service_id = 'website' AND day = {day}"
        );
        assert_eq!(fx.count(&row), 6_003_180);
    }
    let history: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config.public_dir.join("acme-history.json")).unwrap()).unwrap();
    assert_eq!(history["tenant"], "acme");
    assert_eq!(history["events"].as_array().unwrap().len(), 1);
    assert_eq!(history["events"][0]["title"], "Published incident");
    assert_eq!(history["events"][0]["updates"][0]["message"], "Fixed.");
    if same_day {
        assert_eq!(history["services"][0]["days"][89]["uptime"], 50.0);
    }
    let demo: serde_json::Value =
        serde_json::from_slice(&std::fs::read(config.public_dir.join("demo-history.json")).unwrap()).unwrap();
    assert_eq!(demo["events"][0]["title"], "Other tenant");

    // Purge: old summaries and old closed outages of configured tenants
    // only; events are never deleted.
    fx.exec(
        "INSERT INTO S.status_tenants VALUES ('other', 'Other'); \
         INSERT INTO S.status_services VALUES ('other', 'web', 'Web', 0); \
         INSERT INTO S.status_daily VALUES ('acme', 'website', current_date - 120, 1, 1, 0, 0), \
                                           ('other', 'web', current_date - 120, 1, 1, 0, 0); \
         INSERT INTO S.status_outages(tenant_slug, service_id, started_at, ended_at) VALUES \
           ('acme', 'website', now() - interval '121 days', now() - interval '120 days'), \
           ('acme', 'api', now() - interval '121 days', NULL); \
         UPDATE S.status_events SET created_at = now() - interval '500 days', updated_at = now() - interval '500 days'",
    );
    let events_before = fx.count("SELECT count(*) FROM S.status_events");
    let mut store = Pg::connect(&config, &uri).expect("connection");
    let slugs = vec!["acme".to_owned(), "demo".to_owned()];
    assert_eq!(store.purge(&slugs, 90, 128).unwrap(), (1, 1));
    assert_eq!(store.purge(&slugs, 90, 128).unwrap(), (0, 0));
    drop(store);
    assert_eq!(fx.count("SELECT count(*) FROM S.status_events"), events_before);
    assert_eq!(fx.count("SELECT count(*) FROM S.status_event_updates"), 1);
    assert_eq!(
        fx.count("SELECT count(*) FROM S.status_daily WHERE tenant_slug = 'other'"),
        1
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM S.status_outages WHERE ended_at IS NULL"),
        1
    );

    // A schema without the expected marker is refused before any write.
    fx.exec(&format!("COMMENT ON SCHEMA \"{schema}\" IS 'someone-else'"));
    let mut store = Pg::connect(&config, &uri).expect("connection");
    let entry = spool::Entry::new("acme", t0, vec![]).unwrap();
    assert_eq!(store.apply(&entry).unwrap_err().code, "schema marker mismatch");
    drop(store);

    // The fixture drops its schema and files.
    drop(fx);
    let mut check = db::connect_client(&config, &uri).expect("connection");
    let left: i64 = check
        .query_one(
            "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = $1",
            &[&schema],
        )
        .expect("namespace query")
        .get(0);
    assert_eq!(left, 0);
    assert!(!root.exists());
}
