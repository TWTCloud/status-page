use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Extension;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use twt_status::crypto::Key;
use twt_status::error::{Error, Result};
use twt_status::http::manage_pages::{self, PageActor};
use twt_status::monitor::{repo as monitors, Kind, Monitor, Timing};
use twt_status::store::pages::{AuditActor, PageAudit, PageAuditEvent, PageRepo, PublishedLayout};
use twt_status::store::{OrgScope, Store};

const PAGES: &str = "/api/v1/pages";

struct FixtureAudit(AtomicBool);

impl PageAudit for FixtureAudit {
    fn record(&self, scope: &OrgScope, tx: &Transaction<'_>, _actor: AuditActor, event: PageAuditEvent) -> Result<()> {
        tx.execute(
            "INSERT INTO test_audit (org_id, page_id, action) VALUES (?1, ?2, ?3)",
            params![scope.org_id, event.page_id, event.action],
        )?;
        if self.0.load(Ordering::Relaxed) {
            return Err(Error::Code("audit unavailable"));
        }
        Ok(())
    }
}

struct Fixture {
    _directory: TempDir,
    store: Store,
    repo: PageRepo,
    key: Key,
    audit: Arc<FixtureAudit>,
    first: OrgScope,
    second: OrgScope,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO organization (slug, name, created_at) VALUES ('other', 'Other', unixepoch());
                     CREATE TABLE test_audit (org_id INTEGER NOT NULL, page_id INTEGER NOT NULL, action TEXT NOT NULL);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let first = store.organization("default").await.unwrap();
        let second = store.organization("other").await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let audit = Arc::new(FixtureAudit(AtomicBool::new(false)));
        let repo = PageRepo::new(store.clone(), key.clone(), audit.clone());
        Self {
            _directory: directory,
            store,
            repo,
            key,
            audit,
            first,
            second,
        }
    }

    async fn monitor(&self, scope: OrgScope, name: &str, kind: Kind, parent: Option<i64>) -> i64 {
        monitors::create(
            &scope,
            &self.store,
            &self.key,
            Monitor {
                id: 0,
                org_id: scope.org_id,
                name: name.into(),
                description: Some("Private monitor description".into()),
                kind,
                active: true,
                location_id: 1,
                timing: Timing::default(),
                parent,
                upside_down: false,
                expiry_notification: false,
                notifications: vec![],
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn request(&self, actor: Option<PageActor>, method: Method, path: &str, input: Value) -> (StatusCode, Value) {
        let mut router = manage_pages::router(self.repo.clone());
        if let Some(actor) = actor {
            // This extension represents the lookup, permission and CSRF result from Phase 2.
            router = router.layer(Extension(actor));
        }
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(input.to_string()))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        if status.is_client_error() || status.is_server_error() {
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/problem+json");
        }
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (
            status,
            if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            },
        )
    }

    async fn call(&self, scope: OrgScope, method: Method, path: &str, input: Value, expected: StatusCode) -> Value {
        let actor = PageActor::writer(scope, AuditActor::Account(1));
        let (status, body) = self.request(Some(actor), method.clone(), path, input).await;
        assert_eq!(status, expected, "{method} {path}: {body}");
        body
    }

    async fn page(&self, scope: OrgScope, slug: &str) -> Value {
        self.call(
            scope,
            Method::POST,
            PAGES,
            json!({"slug": slug, "title": "Service status"}),
            StatusCode::CREATED,
        )
        .await
    }

    async fn group(&self, scope: OrgScope, page: &str, name: &str) -> Value {
        self.call(
            scope,
            Method::POST,
            &format!("{page}/groups"),
            json!({"name": name}),
            StatusCode::CREATED,
        )
        .await
    }

    async fn component(&self, scope: OrgScope, page: &str, fields: Value) -> Value {
        self.call(
            scope,
            Method::POST,
            &format!("{page}/components"),
            fields,
            StatusCode::CREATED,
        )
        .await
    }

    async fn layout(&self, scope: OrgScope, page: i64) -> Result<PublishedLayout> {
        self.store
            .read(move |conn| PageRepo::published_layout_in(&scope, &conn.unchecked_transaction()?, page))
            .await
    }

    async fn audit_count(&self) -> i64 {
        self.store
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM test_audit", [], |row| row.get(0))?))
            .await
            .unwrap()
    }
}

fn id(resource: &Value) -> i64 {
    resource["id"].as_i64().unwrap()
}

#[tokio::test]
async fn foreign_page_references_are_404() {
    let f = Fixture::new().await;
    let own_page = f.page(f.first, "first").await;
    let foreign_page = f.page(f.second, "second").await;
    let own = format!("{PAGES}/{}", id(&own_page));
    let foreign = format!("{PAGES}/{}", id(&foreign_page));
    let missing = format!("{PAGES}/9999");
    let own_monitor = f.monitor(f.first, "First monitor", Kind::Push, None).await;
    let foreign_monitor = f.monitor(f.second, "Other monitor", Kind::Push, None).await;
    let foreign_group = f.group(f.second, &foreign, "Other group").await;
    let foreign_component = f
        .component(f.second, &foreign, json!({"monitor_id": foreign_monitor}))
        .await;
    let own_other = format!("{PAGES}/{}", id(&f.page(f.first, "third").await));
    let other_page_group = f.group(f.first, &own_other, "Other page group").await;
    let foreign_before = f
        .call(f.second, Method::GET, &foreign, Value::Null, StatusCode::OK)
        .await;
    let before = f.audit_count().await;

    for (method, suffix, body) in [
        (Method::GET, "", Value::Null),
        (Method::PUT, "", json!({"slug": "edited", "title": "Edited"})),
        (Method::POST, "/publish", Value::Null),
        (Method::POST, "/unpublish", Value::Null),
        (Method::GET, "/components", Value::Null),
        (Method::POST, "/groups", json!({"name": "New group"})),
        (Method::DELETE, "", Value::Null),
    ] {
        let other = f
            .call(
                f.first,
                method.clone(),
                &format!("{foreign}{suffix}"),
                body.clone(),
                StatusCode::NOT_FOUND,
            )
            .await;
        let absent = f
            .call(
                f.first,
                method,
                &format!("{missing}{suffix}"),
                body,
                StatusCode::NOT_FOUND,
            )
            .await;
        assert_eq!(other, absent);
    }

    let absent = f
        .call(
            f.first,
            Method::POST,
            &format!("{own}/components"),
            json!({"monitor_id": 9999}),
            StatusCode::NOT_FOUND,
        )
        .await;
    for input in [
        json!({"monitor_id": foreign_monitor}),
        json!({"monitor_id": own_monitor, "group_id": id(&foreign_group)}),
        json!({"monitor_id": own_monitor, "group_id": id(&other_page_group)}),
    ] {
        assert_eq!(
            f.call(
                f.first,
                Method::POST,
                &format!("{own}/components"),
                input,
                StatusCode::NOT_FOUND
            )
            .await,
            absent
        );
    }
    for (collection, foreign_id) in [("groups", id(&foreign_group)), ("components", id(&foreign_component))] {
        for method in [Method::GET, Method::PUT, Method::DELETE] {
            let input = if collection == "groups" {
                json!({"name": "Changed"})
            } else {
                json!({"monitor_id": own_monitor})
            };
            let other = f
                .call(
                    f.first,
                    method.clone(),
                    &format!("{own}/{collection}/{foreign_id}"),
                    input.clone(),
                    StatusCode::NOT_FOUND,
                )
                .await;
            let absent = f
                .call(
                    f.first,
                    method,
                    &format!("{own}/{collection}/9999"),
                    input,
                    StatusCode::NOT_FOUND,
                )
                .await;
            assert_eq!(other, absent);
        }
    }
    for (operation, foreign_body, absent_body) in [
        (
            "groups/reorder",
            json!({"ids": [id(&foreign_group)]}),
            json!({"ids": [9999]}),
        ),
        (
            "components/reorder",
            json!({"ids": [id(&foreign_component)]}),
            json!({"ids": [9999]}),
        ),
        (
            "components/overrides",
            json!({"overrides": [{"component_id": id(&foreign_component), "status": "major_outage"}]}),
            json!({"overrides": [{"component_id": 9999, "status": "major_outage"}]}),
        ),
    ] {
        let path = format!("{own}/{operation}");
        let other = f
            .call(f.first, Method::PUT, &path, foreign_body, StatusCode::NOT_FOUND)
            .await;
        let absent = f
            .call(f.first, Method::PUT, &path, absent_body, StatusCode::NOT_FOUND)
            .await;
        assert_eq!(other, absent);
    }

    assert_eq!(f.repo.get(&f.first, id(&foreign_page)).await, Err(Error::NotFound));
    assert_eq!(
        f.call(f.second, Method::GET, &foreign, Value::Null, StatusCode::OK)
            .await,
        foreign_before
    );
    assert_eq!(
        f.call(f.first, Method::GET, &own, Value::Null, StatusCode::OK).await,
        own_page
    );
    assert_eq!(
        f.call(
            f.first,
            Method::GET,
            &format!("{own}/components"),
            Value::Null,
            StatusCode::OK
        )
        .await,
        json!([])
    );
    assert_eq!(f.audit_count().await, before);

    // Repository checks translate references to 404. SQLite also rejects them on its own.
    let (page, group, scope) = (id(&own_page), id(&other_page_group), f.first);
    f.store.write(move |tx| {
        let insert = "INSERT INTO page_component (org_id, page_id, monitor_id, group_id) VALUES (?1, ?2, ?3, ?4)";
        for (monitor, group) in [(foreign_monitor, None), (own_monitor, Some(group))] {
            let error = tx.execute(insert, params![scope.org_id, page, monitor, group]).unwrap_err();
            assert!(matches!(error, rusqlite::Error::SqliteFailure(code, _) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY));
        }
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn draft_visibility_is_independent_of_unlisted() {
    let f = Fixture::new().await;
    let draft = f
        .call(
            f.first,
            Method::POST,
            PAGES,
            json!({
                "slug": "status", "title": "Service", "visibility": "unlisted", "locale": "fr",
                "logo_url": "/assets/logo.svg", "favicon_url": "/assets/icon.png", "accent_color": "#0080ff",
                "footer_links": [{"label": "Help", "url": "https://example.com/help"}]
            }),
            StatusCode::CREATED,
        )
        .await;
    let page = format!("{PAGES}/{}", id(&draft));
    assert_eq!(draft["lifecycle"], "draft");
    assert_eq!(draft["visibility"], "unlisted");
    assert_eq!(draft["locale"], "fr");
    assert_eq!(draft["logo_url"], "/assets/logo.svg");
    assert_eq!(draft["footer_links"][0]["url"], "https://example.com/help");
    assert!(matches!(f.layout(f.first, id(&draft)).await, Err(Error::NotFound)));

    let published = f
        .call(
            f.first,
            Method::POST,
            &format!("{page}/publish"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(published["lifecycle"], "published");
    assert_eq!(published["visibility"], "unlisted");
    assert_eq!(published["public_id"], draft["public_id"]);
    let view = f.layout(f.first, id(&draft)).await.unwrap();
    assert_eq!(serde_json::to_value(view.page).unwrap(), published);
    assert!(matches!(f.layout(f.second, id(&draft)).await, Err(Error::NotFound)));

    let other = f.page(f.second, "status").await;
    let other_page = format!("{PAGES}/{}", id(&other));
    f.call(
        f.second,
        Method::POST,
        &format!("{other_page}/publish"),
        Value::Null,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(
        f.call(f.second, Method::GET, &other_page, Value::Null, StatusCode::OK)
            .await,
        other
    );
    let unpublished = f
        .call(
            f.first,
            Method::POST,
            &format!("{page}/unpublish"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
    assert_eq!(unpublished["visibility"], "unlisted");
    assert_eq!(unpublished["public_id"], draft["public_id"]);
    assert!(unpublished["revision"].as_i64() > published["revision"].as_i64());
    assert!(matches!(f.layout(f.first, id(&draft)).await, Err(Error::NotFound)));
    f.call(
        f.second,
        Method::POST,
        &format!("{other_page}/publish"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn page_publish_requires_public_names() {
    let f = Fixture::new().await;
    let draft = f
        .call(
            f.first,
            Method::POST,
            PAGES,
            json!({"slug": "status", "title": "  "}),
            StatusCode::CREATED,
        )
        .await;
    let page = format!("{PAGES}/{}", id(&draft));
    let monitor = f.monitor(f.first, "Private monitor name", Kind::Push, None).await;
    let group = f.group(f.first, &page, "\u{a0}").await;
    let component = f
        .component(
            f.first,
            &page,
            json!({"monitor_id": monitor, "group_id": id(&group), "published": true}),
        )
        .await;
    let publish = format!("{page}/publish");

    for (field, path, body) in [
        ("title", page.clone(), json!({"slug": "status", "title": "Services"})),
        (
            "component.name",
            format!("{page}/components/{}", id(&component)),
            json!({
                "monitor_id": monitor, "group_id": id(&group), "published": true, "name": "Public service"
            }),
        ),
        (
            "group.name",
            format!("{page}/groups/{}", id(&group)),
            json!({"name": "Public services"}),
        ),
    ] {
        let count = f.audit_count().await;
        let error = f
            .call(
                f.first,
                Method::POST,
                &publish,
                Value::Null,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        assert_eq!(error["errors"][0]["field"], field);
        assert_eq!(f.audit_count().await, count);
        assert!(matches!(f.layout(f.first, id(&draft)).await, Err(Error::NotFound)));
        f.call(f.first, Method::PUT, &path, body, StatusCode::OK).await;
    }

    let published = f
        .call(f.first, Method::POST, &publish, Value::Null, StatusCode::OK)
        .await;
    assert_eq!(published["lifecycle"], "published");
    let path = format!("{page}/components/{}", id(&component));
    for name in [String::new(), "a".repeat(201)] {
        f.call(
            f.first,
            Method::PUT,
            &path,
            json!({"monitor_id": monitor, "published": true, "name": name}),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let view = f.layout(f.first, id(&draft)).await.unwrap();
    assert_eq!(view.components[0].component.fields.name, "Public service");
    assert_eq!(
        view.components[0].component.public_id,
        component["public_id"].as_str().unwrap()
    );
    assert_eq!(view.page.revision, published["revision"].as_i64().unwrap());
}

#[tokio::test]
async fn component_reorder_and_override_are_atomic() {
    let f = Fixture::new().await;
    let row = f.page(f.first, "status").await;
    let page = format!("{PAGES}/{}", id(&row));
    let components = format!("{page}/components");
    let monitor = f.monitor(f.first, "Monitor", Kind::Push, None).await;
    let a = id(&f
        .component(
            f.first,
            &page,
            json!({"monitor_id": monitor, "name": "A", "position": 0}),
        )
        .await);
    let b = id(&f
        .component(
            f.first,
            &page,
            json!({"monitor_id": monitor, "name": "B", "position": 1}),
        )
        .await);
    let reorder = format!("{components}/reorder");
    let overrides = format!("{components}/overrides");
    let baseline = f
        .call(f.first, Method::GET, &components, Value::Null, StatusCode::OK)
        .await;
    let before = f.call(f.first, Method::GET, &page, Value::Null, StatusCode::OK).await;
    let count = f.audit_count().await;

    f.call(
        f.first,
        Method::PUT,
        &reorder,
        json!({"ids": [b, 9999]}),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.call(
        f.first,
        Method::PUT,
        &reorder,
        json!({"ids": [b, b]}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    f.call(
        f.first,
        Method::PUT,
        &overrides,
        json!({"overrides": [
            {"component_id": b, "status": "major_outage"}, {"component_id": 9999, "status": "operational"}
        ]}),
        StatusCode::NOT_FOUND,
    )
    .await;
    f.audit.0.store(true, Ordering::Relaxed);
    f.call(
        f.first,
        Method::PUT,
        &reorder,
        json!({"ids": [b, a]}),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    f.audit.0.store(false, Ordering::Relaxed);
    assert_eq!(
        f.call(f.first, Method::GET, &components, Value::Null, StatusCode::OK)
            .await,
        baseline
    );
    assert_eq!(
        f.call(f.first, Method::GET, &page, Value::Null, StatusCode::OK).await,
        before
    );
    assert_eq!(f.audit_count().await, count);

    f.call(
        f.first,
        Method::PUT,
        &reorder,
        json!({"ids": [b, a]}),
        StatusCode::NO_CONTENT,
    )
    .await;
    f.call(
        f.first,
        Method::PUT,
        &overrides,
        json!({"overrides": [
            {"component_id": a, "status": "operational"}, {"component_id": b, "status": "major_outage"}
        ]}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let updated = f
        .call(f.first, Method::GET, &components, Value::Null, StatusCode::OK)
        .await;
    assert_eq!((id(&updated[0]), id(&updated[1])), (b, a));
    assert_eq!(updated[0]["operator_override"], "major_outage");
    assert_eq!(updated[1]["operator_override"], "operational");
    f.call(
        f.first,
        Method::PUT,
        &overrides,
        json!({"overrides": [{"component_id": b, "status": null}]}),
        StatusCode::NO_CONTENT,
    )
    .await;
    let updated = f
        .call(f.first, Method::GET, &components, Value::Null, StatusCode::OK)
        .await;
    assert!(updated[0]["operator_override"].is_null());
    assert_eq!(updated[1]["operator_override"], "operational");
    assert_eq!(f.audit_count().await, count + 3);
}

#[tokio::test]
async fn hidden_members_are_absent_from_display_group() {
    let f = Fixture::new().await;
    let page = f.page(f.first, "status").await;
    let path = format!("{PAGES}/{}", id(&page));
    let display = f.group(f.first, &path, "Display group").await;
    let hidden = f.group(f.first, &path, "Hidden group").await;
    let monitor_group = f.monitor(f.first, "Private monitor group", Kind::Group, None).await;
    let child = f
        .monitor(f.first, "Private child", Kind::Push, Some(monitor_group))
        .await;
    let shown = f
        .component(
            f.first,
            &path,
            json!({
                "monitor_id": monitor_group, "group_id": id(&display), "name": "Service fleet", "published": true
            }),
        )
        .await;
    f.component(
        f.first,
        &path,
        json!({"monitor_id": child, "group_id": id(&display), "name": "Hidden member"}),
    )
    .await;
    f.component(f.first, &path, json!({"monitor_id": child, "group_id": id(&hidden)}))
        .await;
    f.call(
        f.first,
        Method::POST,
        &format!("{path}/publish"),
        Value::Null,
        StatusCode::OK,
    )
    .await;

    let view = f.layout(f.first, id(&page)).await.unwrap();
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].id, id(&display));
    assert_eq!(view.components.len(), 1);
    assert_eq!(
        view.components[0].component.public_id,
        shown["public_id"].as_str().unwrap()
    );
    assert!(view.components[0].monitor_is_group);

    let component = format!("{path}/components/{}", id(&shown));
    f.call(
        f.first,
        Method::PUT,
        &component,
        json!({
            "monitor_id": monitor_group, "group_id": id(&display), "name": "Service fleet", "published": false
        }),
        StatusCode::OK,
    )
    .await;
    let hidden_view = f.layout(f.first, id(&page)).await.unwrap();
    assert!(hidden_view.groups.is_empty());
    assert!(hidden_view.components.is_empty());
    assert!(hidden_view.page.revision > view.page.revision);

    f.call(
        f.first,
        Method::PUT,
        &component,
        json!({
            "monitor_id": monitor_group, "group_id": id(&display), "name": "Service fleet", "published": true
        }),
        StatusCode::OK,
    )
    .await;
    f.call(
        f.first,
        Method::DELETE,
        &format!("{path}/groups/{}", id(&display)),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;
    let ungrouped = f.layout(f.first, id(&page)).await.unwrap();
    assert!(ungrouped.groups.is_empty());
    assert_eq!(ungrouped.components[0].component.fields.group_id, None);

    monitors::delete(&f.first, &f.store, monitor_group).await.unwrap();
    let after_delete = f.layout(f.first, id(&page)).await.unwrap();
    assert!(after_delete.components.is_empty());
    assert!(after_delete.page.revision > ungrouped.page.revision);
    f.call(f.first, Method::DELETE, &path, Value::Null, StatusCode::NO_CONTENT)
        .await;
    assert!(matches!(f.layout(f.first, id(&page)).await, Err(Error::NotFound)));
}

#[tokio::test]
async fn management_requires_a_trusted_write_grant() {
    let f = Fixture::new().await;
    let input = json!({"slug": "status", "title": "Status"});
    assert_eq!(
        f.request(None, Method::POST, PAGES, input.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    let reader = Some(PageActor::reader(f.first));
    assert_eq!(
        f.request(reader, Method::POST, PAGES, input).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.request(reader, Method::GET, PAGES, Value::Null).await,
        (StatusCode::OK, json!([]))
    );
    assert_eq!(f.audit_count().await, 0);
}

#[tokio::test]
async fn appearance_defaults_and_refuses_unknown_values() {
    let f = Fixture::new().await;
    let input = json!({"slug": "status", "title": "Status"});
    let page = f
        .call(f.first, Method::POST, PAGES, input.clone(), StatusCode::CREATED)
        .await;
    for (field, value) in [
        ("bar_style", json!("solid")),
        ("layout", json!("legend")),
        ("theme", json!("auto")),
        ("powered_by", json!(true)),
        ("github_link", json!(true)),
    ] {
        assert_eq!(page[field], value);
    }
    let path = format!("{PAGES}/{}", id(&page));
    for (field, value) in [
        ("bar_style", "pills"),
        ("layout", "grid"),
        ("theme", "sepia"),
        ("powered_by", "yes"),
        ("github_link", "yes"),
    ] {
        let mut input = input.clone();
        input[field] = json!(value);
        f.call(f.first, Method::PUT, &path, input, StatusCode::UNPROCESSABLE_ENTITY)
            .await;
    }
    for (field, value) in [
        ("bar_style", json!("markers")),
        ("layout", json!("list")),
        ("theme", json!("light")),
        ("powered_by", json!(false)),
        ("github_link", json!(false)),
    ] {
        let before = f.call(f.first, Method::GET, &path, Value::Null, StatusCode::OK).await;
        let mut input = input.clone();
        input[field] = value.clone();
        let updated = f.call(f.first, Method::PUT, &path, input, StatusCode::OK).await;
        assert_eq!(updated[field], value);
        assert!(updated["revision"].as_i64() > before["revision"].as_i64());
    }
}

#[tokio::test]
async fn branding_uses_safe_asset_paths_and_footer_links() {
    let f = Fixture::new().await;
    for (field, value) in [
        ("logo_url", json!("//example.com/logo.svg")),
        ("logo_url", json!("/assets/../logo.svg")),
        ("favicon_url", json!("https://example.com/icon.png")),
        ("accent_color", json!("red")),
        ("footer_links", json!([{"label": "Help", "url": "javascript:void(0)"}])),
        (
            "footer_links",
            json!([{"label": "Help", "url": "https://fixture@example.com/"}]),
        ),
    ] {
        let mut input = json!({"slug": "status", "title": "Status"});
        input[field] = value;
        let error = f
            .call(f.first, Method::POST, PAGES, input, StatusCode::UNPROCESSABLE_ENTITY)
            .await;
        assert_eq!(error["errors"][0]["field"], field);
    }
    assert_eq!(f.audit_count().await, 0);
}
