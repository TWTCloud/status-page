use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use tempfile::{NamedTempFile, TempDir};
use twt_status::crypto::{open, seal, Key, Secret};
use twt_status::error::Error;
use twt_status::import::{export, import};
use twt_status::monitor::{repo, validate, HttpSpec, JsonOperator, JsonSpec, Kind, Monitor, Timing};
use twt_status::store::{OrgScope, Store};

struct Fixture {
    _dir: TempDir,
    store: Store,
    key: Key,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        Self {
            _dir: dir,
            store,
            key: Key::from_bytes(&[7; 32]),
        }
    }

    async fn apply(&self, document: Value) -> twt_status::error::Result<twt_status::import::ImportCounts> {
        let file = input(document);
        import(&self.store, &self.key, file.path()).await
    }

    async fn scope(&self, slug: &str) -> OrgScope {
        self.store.organization(slug).await.unwrap()
    }
}

fn input(document: Value) -> NamedTempFile {
    let mut file = NamedTempFile::new().unwrap();
    write!(file, "{document}").unwrap();
    file
}

fn monitor(org_id: i64, name: &str, kind: Kind) -> Monitor {
    Monitor {
        id: 0,
        org_id,
        name: name.into(),
        description: None,
        active: true,
        location_id: 1,
        kind,
        timing: Timing::default(),
        parent: None,
        upside_down: false,
        expiry_notification: false,
        notifications: vec![],
    }
}

#[test]
fn timing_bounds() {
    let mut candidate = monitor(1, "Group", Kind::Group);
    candidate.timing = Timing {
        interval: 19,
        retry_interval: 86401,
        timeout: 16,
        max_retries: 11,
        resend_interval: 1001,
    };
    let errors = validate(&candidate).unwrap_err();
    for field in [
        "interval",
        "retry_interval",
        "timeout",
        "max_retries",
        "resend_interval",
    ] {
        assert!(errors.iter().any(|error| error.field == field), "{field}");
    }
    candidate.timing = Timing {
        interval: 20,
        retry_interval: 86400,
        timeout: 16,
        max_retries: 10,
        resend_interval: 1000,
    };
    assert!(validate(&candidate).is_ok());
}

#[test]
fn http_method_is_one_that_checks_a_service() {
    let mut http = HttpSpec::new("https://example.com".parse().unwrap());
    for (method, accepted) in [
        ("HEAD", true),
        ("PROPFIND", true),
        ("TRACE", false),
        ("trace", false),
        ("GET /", false),
    ] {
        http.method = method.into();
        let result = validate(&monitor(1, "Website", Kind::Http(http.clone())));
        assert_eq!(result.is_ok(), accepted, "{method}");
        if let Err(errors) = result {
            assert_eq!(errors[0].field, "method");
        }
    }
}

#[test]
fn accepted_status_codes_syntax() {
    let mut http = HttpSpec::new("https://example.com".parse().unwrap());
    http.accepted_status_codes = vec!["200-299".into(), "418".into()];
    assert!(http.accepts_status(207));
    assert!(http.accepts_status(418));
    assert!(!http.accepts_status(300));
    assert!(validate(&monitor(1, "Website", Kind::Http(http.clone()))).is_ok());
    for invalid in ["99", "300-200"] {
        http.accepted_status_codes = vec![invalid.into()];
        let errors = validate(&monitor(1, "Website", Kind::Http(http.clone()))).unwrap_err();
        assert_eq!(errors[0].field, "accepted_status_codes");
    }
}

#[test]
fn json_path_must_parse() {
    let http = HttpSpec::new("https://example.com".parse().unwrap());
    let mut check = JsonSpec {
        path: "$.components[?@.id=='x'].status".into(),
        operator: JsonOperator::Eq,
        expected: json!("operational"),
    };
    assert!(validate(&monitor(1, "JSON", Kind::JsonQuery(http.clone(), check.clone()))).is_ok());
    for path in ["$[?".to_owned(), format!("$[?{}@.id", "(".repeat(10_000))] {
        check.path = path;
        let errors = validate(&monitor(1, "JSON", Kind::JsonQuery(http.clone(), check.clone()))).unwrap_err();
        assert_eq!(errors[0].field, "json_path");
    }
}

#[test]
fn secret_debug_is_masked() {
    let secret = Secret::new("private fixture");
    assert_eq!(format!("{secret:?}"), "***");
    assert_eq!(format!("{secret}"), "***");
}

fn with_secrets(push_value: &str) -> Value {
    json!({
        "notifications": [{"name": "Alerts", "type": "webhook", "url": "https://example.org/hook/fixture-endpoint"}],
        "monitors": [
            {
                "name": "Website", "interval": 20, "notifications": ["Alerts"],
                "kind": {"type": "http", "spec": {
                    "url": "https://example.com/?key=fixture-query",
                    "headers": {"X-Private": "fixture-header"},
                    "body": "fixture-body",
                    "basic_auth": {"username": "fixture-user", "password": "fixture-password"}
                }}
            },
            {"name": "Push", "kind": {"type": "push"}, "token": push_value}
        ]
    })
}

#[tokio::test]
async fn secrets_are_sealed_at_rest() {
    let f = Fixture::new().await;
    let push_value = format!("sp_{}", "z".repeat(43));
    f.apply(with_secrets(&push_value)).await.unwrap();
    let scope = f.scope("default").await;
    let (spec, config, hash, binding) = f
        .store
        .read(move |conn| {
            let spec = conn.query_row(
                "SELECT spec FROM monitor WHERE org_id = ?1 AND name = 'Website'",
                [scope.org_id],
                |r| r.get::<_, Vec<u8>>(0),
            )?;
            let config = conn.query_row(
                "SELECT config FROM notification WHERE org_id = ?1",
                [scope.org_id],
                |r| r.get::<_, Vec<u8>>(0),
            )?;
            let (hash, org_id, token_scope, monitor_name) = conn.query_row(
                "SELECT api_token.hash, api_token.org_id, api_token.scope, monitor.name
             FROM api_token JOIN monitor ON monitor.id = api_token.monitor_id AND monitor.org_id = api_token.org_id
             WHERE api_token.org_id = ?1",
                [scope.org_id],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )?;
            Ok((spec, config, hash, (org_id, token_scope, monitor_name)))
        })
        .await
        .unwrap();
    for (column, plain) in [
        (&spec, "fixture-password"),
        (&spec, "fixture-header"),
        (&config, "fixture-endpoint"),
    ] {
        assert!(!column.windows(plain.len()).any(|bytes| bytes == plain.as_bytes()));
    }
    assert_eq!(
        hash,
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, push_value.as_bytes()).as_ref()
    );
    assert_eq!(binding, (scope.org_id, "push".into(), "Push".into()));
    let mut conflicting = with_secrets(&push_value);
    conflicting["organization"] = json!("team-b");
    assert!(matches!(f.apply(conflicting).await, Err(Error::Validation(fields)) if fields[0].field == "token"));
    assert_eq!(f.store.organization("team-b").await, Err(Error::NotFound));
    let first = seal(&f.key, "fixture plaintext");
    let mut second = seal(&f.key, "fixture plaintext");
    assert_ne!(first, second);
    assert_eq!(open(&f.key, &first).unwrap().expose(), "fixture plaintext");
    second[0] ^= 1;
    assert!(open(&f.key, &second).is_err());
    assert!(open(&Key::from_bytes(&[8; 32]), &first).is_err());
}

#[tokio::test]
async fn import_twice_updates_instead_of_duplicating() {
    let f = Fixture::new().await;
    let mut document = json!({
        "organization": "team-a",
        "notifications": [{"name": "Alerts", "type": "discord", "url": "https://example.org/hook/first"}],
        "monitors": [
            {"name": "Website", "kind": {"type": "http", "spec": {"url": "https://example.com"}}, "parent": "Web", "notifications": ["Alerts"], "interval": 20},
            {"name": "Web", "kind": {"type": "group"}}
        ]
    });
    let first = f.apply(document.clone()).await.unwrap();
    assert_eq!((first.monitors_created, first.notifications_created), (2, 1));
    let scope = f.scope("team-a").await;
    let before = repo::list(&scope, &f.store, &f.key).await.unwrap();
    document["monitors"][0]["active"] = json!(false);
    document["notifications"][0]["url"] = json!("https://example.org/hook/second");
    let second = f.apply(document).await.unwrap();
    assert_eq!((second.monitors_created, second.notifications_created), (0, 0));
    assert_eq!((second.monitors_updated, second.notifications_updated), (2, 1));
    let after = repo::list(&scope, &f.store, &f.key).await.unwrap();
    let before_site = before.iter().find(|row| row.name == "Website").unwrap();
    let site = after.iter().find(|row| row.name == "Website").unwrap();
    let parent = after.iter().find(|row| row.name == "Web").unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(site.id, before_site.id);
    assert_eq!(site.parent, Some(parent.id));
    assert_eq!(site.notifications, before_site.notifications);
    assert_eq!(
        (site.timing.interval, site.timing.retry_interval, site.timing.timeout),
        (20, 20, 16)
    );
    assert!(!site.active);
}

#[tokio::test]
async fn page_appearance_moves_between_instances_by_slug() {
    let source = Fixture::new().await;
    source.apply(json!({"organization": "team-a"})).await.unwrap();
    let scope = source.scope("team-a").await;
    let other = source.scope("default").await;
    let add = "INSERT INTO status_page (org_id, slug, lifecycle, visibility, title, description, locale, footer_links,
                                        bar_style, layout, theme, powered_by, github_link)
               VALUES (?1, ?2, ?3, 'public', 'Example', '', 'en', '[]', ?4, ?5, ?6, ?7, ?8)";
    source
        .store
        .write(move |tx| {
            for (org, slug, lifecycle, bars, layout, theme, mention, source) in [
                (
                    scope.org_id,
                    "plain",
                    "published",
                    "solid",
                    "legend",
                    "auto",
                    true,
                    true,
                ),
                (scope.org_id, "styled", "draft", "solid", "legend", "light", true, true),
                (
                    scope.org_id,
                    "styled",
                    "published",
                    "rounded",
                    "cards",
                    "dark",
                    false,
                    false,
                ),
                (
                    other.org_id,
                    "foreign",
                    "published",
                    "markers",
                    "list",
                    "dark",
                    true,
                    true,
                ),
            ] {
                tx.execute(
                    add,
                    rusqlite::params![org, slug, lifecycle, bars, layout, theme, mention, source],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut document = export(&scope, &source.store, &source.key).await.unwrap();
    let styled = json!({
        "slug": "styled", "bar_style": "rounded", "layout": "cards", "theme": "dark",
        "powered_by": false, "github_link": false
    });
    assert_eq!(document["pages"], json!([styled]));

    let target = Fixture::new().await;
    target.apply(json!({"organization": "team-a"})).await.unwrap();
    let scope = target.scope("team-a").await;
    let other = target.scope("default").await;
    let empty = export(&scope, &target.store, &target.key).await.unwrap();
    assert!(empty.get("pages").is_none(), "default exports stay unchanged");
    target
        .store
        .write(move |tx| {
            for org in [scope.org_id, other.org_id] {
                tx.execute(
                    add,
                    rusqlite::params![org, "styled", "draft", "solid", "legend", "auto", true, true],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    document["pages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"slug": "missing", "theme": "dark"}));
    let counts = target.apply(document.clone()).await.unwrap();
    assert_eq!(
        (counts.pages_updated, counts.pages_skipped),
        (1, vec!["missing".to_owned()])
    );
    let copied = export(&scope, &target.store, &target.key).await.unwrap();
    assert_eq!(copied["pages"], json!([styled]));
    let untouched = export(&other, &target.store, &target.key).await.unwrap();
    assert!(untouched.get("pages").is_none(), "another organisation keeps its page");

    for pages in [
        json!([{"slug": "styled", "theme": "sepia"}]),
        json!([{"slug": "styled", "title": "Other"}]),
        json!([{"slug": "styled"}, {"slug": "styled"}]),
    ] {
        document["pages"] = pages;
        assert!(target.apply(document.clone()).await.is_err());
    }
}

#[tokio::test]
async fn an_imported_channel_keeps_its_saved_values_on_the_same_server_only() {
    let f = Fixture::new().await;
    let channel = |server: &str, topic: Value| {
        json!({"organization": "default", "notifications": [
            {"name": "Phone", "type": "ntfy", "secrets": {"server": server, "topic": topic}},
        ]})
    };
    let first = "https://ntfy.example.com";
    let second = "https://other.example.com";
    f.apply(channel(first, json!("fixture-topic"))).await.unwrap();
    f.apply(channel(first, json!({"set": true}))).await.unwrap();
    assert!(f.apply(channel(second, json!({"set": true}))).await.is_err());
    f.apply(channel(second, json!("fixture-topic"))).await.unwrap();
}

#[tokio::test]
async fn export_never_contains_secrets() {
    let f = Fixture::new().await;
    let push_value = format!("sp_{}", "w".repeat(43));
    f.apply(with_secrets(&push_value)).await.unwrap();
    let scope = f.scope("default").await;
    let document = export(&scope, &f.store, &f.key).await.unwrap();
    let output = document.to_string();
    for secret in [
        "fixture-query",
        "fixture-header",
        "fixture-body",
        "fixture-user",
        "fixture-password",
        "fixture-endpoint",
        &push_value,
    ] {
        assert!(!output.contains(secret));
    }
    let push = &document["monitors"][0];
    let http = &document["monitors"][1]["kind"]["spec"];
    assert_eq!(push["token"], json!({"set": true}));
    for field in [
        &http["headers"]["x-private"],
        &http["basic_auth"]["password"],
        &http["query"],
        &document["notifications"][0]["url"],
    ] {
        assert_eq!(*field, json!({"set": true}));
    }
    f.apply(document).await.unwrap();
    assert_eq!(export(&scope, &f.store, &f.key).await.unwrap().to_string(), output);
}

#[tokio::test]
async fn import_refuses_a_world_readable_file() {
    let f = Fixture::new().await;
    let file = input(json!({"organization": "team-a", "monitors": [], "notifications": []}));
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .unwrap();
    assert!(import(&f.store, &f.key, file.path()).await.is_err());
    assert_eq!(f.store.organization("team-a").await, Err(Error::NotFound));
}

#[tokio::test]
async fn repo_is_scoped_to_one_organisation() {
    let f = Fixture::new().await;
    for slug in ["team-a", "team-b"] {
        f.apply(json!({"organization": slug})).await.unwrap();
    }
    let a = f.scope("team-a").await;
    let b = f.scope("team-b").await;
    repo::create(&a, &f.store, &f.key, monitor(a.org_id, "A", Kind::Group))
        .await
        .unwrap();
    let original = repo::create(&b, &f.store, &f.key, monitor(b.org_id, "B", Kind::Group))
        .await
        .unwrap();
    assert_eq!(
        repo::list(&a, &f.store, &f.key)
            .await
            .unwrap()
            .iter()
            .map(|m| m.org_id)
            .collect::<Vec<_>>(),
        vec![a.org_id]
    );
    let exported = export(&a, &f.store, &f.key).await.unwrap();
    assert_eq!(exported["monitors"].as_array().unwrap().len(), 1);
    assert_eq!(exported["monitors"][0]["name"], "A");
    for foreign_or_missing in [original.id, i64::MAX] {
        assert_eq!(
            repo::get(&a, &f.store, &f.key, foreign_or_missing).await,
            Err(Error::NotFound)
        );
        let mut candidate = original.clone();
        candidate.id = foreign_or_missing;
        candidate.org_id = a.org_id;
        candidate.name.clear();
        assert_eq!(
            repo::update(&a, &f.store, &f.key, candidate).await,
            Err(Error::NotFound)
        );
        assert_eq!(
            repo::set_active(&a, &f.store, foreign_or_missing, false).await,
            Err(Error::NotFound)
        );
        assert_eq!(
            repo::delete(&a, &f.store, foreign_or_missing).await,
            Err(Error::NotFound)
        );
    }
    assert_eq!(repo::get(&b, &f.store, &f.key, original.id).await.unwrap(), original);
}

#[tokio::test]
async fn default_only_attaches_to_new_monitors() {
    let f = Fixture::new().await;
    f.apply(json!({
        "monitors": [{"name": "Existing", "kind": {"type": "group"}}]
    }))
    .await
    .unwrap();
    f.apply(json!({
        "organization": "other",
        "notifications": [{
            "name": "Other", "type": "discord", "default": true, "url": "https://example.net/hook"
        }]
    }))
    .await
    .unwrap();
    f.apply(json!({
        "notifications": [
            {"name": "Default", "type": "webhook", "default": true, "url": "https://example.com/hook"},
            {"name": "Optional", "type": "discord", "url": "https://example.org/hook"}
        ],
        "monitors": [
            {"name": "Existing", "kind": {"type": "group"}},
            {"name": "Imported", "kind": {"type": "group"}, "notifications": ["Default", "Optional"]},
            {"name": "Implicit", "kind": {"type": "group"}}
        ]
    }))
    .await
    .unwrap();
    f.apply(json!({
        "monitors": [{"name": "Implicit", "kind": {"type": "group"}}]
    }))
    .await
    .unwrap();
    let scope = f.scope("default").await;
    let document = export(&scope, &f.store, &f.key).await.unwrap();
    let monitors = document["monitors"].as_array().unwrap();
    assert_eq!(monitors[0]["notifications"], json!([]));
    assert_eq!(monitors[1]["notifications"], json!(["Default"]));
    assert_eq!(monitors[2]["notifications"], json!(["Default", "Optional"]));

    let row = repo::create(&scope, &f.store, &f.key, monitor(scope.org_id, "New", Kind::Group))
        .await
        .unwrap();
    assert_eq!(row.notifications.len(), 1);
    let mut row = row;
    row.notifications.clear();
    let saved = repo::update(&scope, &f.store, &f.key, row).await.unwrap();
    assert!(saved.notifications.is_empty());
    assert_eq!(
        export(&scope, &f.store, &f.key).await.unwrap()["monitors"][3]["notifications"],
        json!([])
    );
}

#[tokio::test]
async fn references_stay_inside_the_organisation() {
    let f = Fixture::new().await;
    f.apply(json!({"organization": "team-a"})).await.unwrap();
    f.apply(json!({
        "organization": "team-b",
        "notifications": [{"name": "Alerts B", "type": "webhook", "url": "https://example.org/hook"}],
        "monitors": [{"name": "Group B", "kind": {"type": "group"}, "notifications": ["Alerts B"]}]
    }))
    .await
    .unwrap();
    let a = f.scope("team-a").await;
    let b = f.scope("team-b").await;
    let foreign = repo::list(&b, &f.store, &f.key).await.unwrap().remove(0);
    let mut candidate = monitor(a.org_id, "Monitor A", Kind::Group);
    candidate.parent = Some(foreign.id);
    candidate.notifications = foreign.notifications.clone();
    let errors = match repo::create(&a, &f.store, &f.key, candidate.clone()).await.unwrap_err() {
        Error::Validation(errors) => errors,
        error => panic!("unexpected error: {error}"),
    };
    assert!(errors.iter().any(|error| error.field == "parent"));
    assert!(errors.iter().any(|error| error.field == "notifications"));
    candidate.parent = Some(i64::MAX);
    candidate.notifications = vec![i64::MAX];
    assert_eq!(
        repo::create(&a, &f.store, &f.key, candidate).await,
        Err(Error::Validation(errors))
    );
    for fields in [json!({"parent": "Group B"}), json!({"notifications": ["Alerts B"]})] {
        let mut row = json!({"name": "Monitor A", "kind": {"type": "group"}});
        row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        assert!(matches!(
            f.apply(json!({"organization": "team-a", "monitors": [row]})).await,
            Err(Error::Validation(_))
        ));
    }
    assert!(repo::list(&a, &f.store, &f.key).await.unwrap().is_empty());
    assert_eq!(repo::get(&b, &f.store, &f.key, foreign.id).await.unwrap(), foreign);
}

#[tokio::test]
async fn same_name_allowed_in_two_organisations() {
    let f = Fixture::new().await;
    for slug in ["team-a", "team-b"] {
        f.apply(json!({
            "organization": slug,
            "notifications": [{"name": "Alerts", "type": "webhook", "url": "https://example.org/hook"}],
            "monitors": [{"name": "Website", "kind": {"type": "group"}, "notifications": ["Alerts"]}]
        }))
        .await
        .unwrap();
    }
    let a = repo::list(&f.scope("team-a").await, &f.store, &f.key)
        .await
        .unwrap()
        .remove(0);
    let b = repo::list(&f.scope("team-b").await, &f.store, &f.key)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(a.name, b.name);
    assert_ne!(a.id, b.id);
    assert_ne!(a.notifications, b.notifications);
}

#[tokio::test]
async fn delete_cascades_through_scoped_history() {
    let f = Fixture::new().await;
    let scope = f.scope("default").await;
    let row = repo::create(&scope, &f.store, &f.key, monitor(scope.org_id, "Group", Kind::Group))
        .await
        .unwrap();
    let mut child = monitor(scope.org_id, "Child", Kind::Group);
    child.parent = Some(row.id);
    let child = repo::create(&scope, &f.store, &f.key, child).await.unwrap();
    f.store
        .write(move |tx| {
            let values = [scope.org_id, row.id];
            tx.execute(
                "INSERT INTO heartbeat (org_id, monitor_id, uuid, time, status, msg, important, duration_s, retries)
             VALUES (?1, ?2, 'test-beat', 1, 1, 'ok', 1, 0, 0)",
                values,
            )?;
            tx.execute(
                "INSERT INTO stat_minutely (org_id, monitor_id, timestamp) VALUES (?1, ?2, 0)",
                values,
            )?;
            tx.execute(
                "INSERT INTO stat_hourly (org_id, monitor_id, timestamp) VALUES (?1, ?2, 0)",
                values,
            )?;
            tx.execute(
                "INSERT INTO stat_daily (org_id, monitor_id, timestamp) VALUES (?1, ?2, 0)",
                values,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    repo::delete(&scope, &f.store, row.id).await.unwrap();
    assert_eq!(
        repo::get(&scope, &f.store, &f.key, child.id).await.unwrap().parent,
        None
    );
    f.store
        .read(move |conn| {
            for table in ["heartbeat", "stat_minutely", "stat_hourly", "stat_daily"] {
                let count: u32 = conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE org_id = ?1"),
                    [scope.org_id],
                    |r| r.get(0),
                )?;
                assert_eq!(count, 0, "{table}");
            }
            Ok(())
        })
        .await
        .unwrap();
}
