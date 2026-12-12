#[path = "../src/public_snapshot/mod.rs"]
pub mod public_snapshot;

use async_trait::async_trait;
use axum::body::{to_bytes, Body, Bytes};
use axum::response::Response;
use axum::Router;
use http::{header, Method, Request, StatusCode};
use jsonschema::draft202012;
use public_snapshot::{
    OriginOutcome, PageKey, Projection, PublicDocuments, Publication, PublicationGate, SnapshotJob, SnapshotProjection,
    SnapshotStorage, TrustedHost, MAX_AGE_SECONDS,
};
use serde_json::{json, Value};
use status_page::error::{Error, Result};
use status_page::store::OrgScope;
use status_page::{clock, error, store};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, Notify};
use tower::ServiceExt;
use uuid::Uuid;

const HOST: &str = "status.example.com";
const SLUG: &str = "example";
const PAGE: &str = "exemple";
const BASE: &str = "/p/example/snapshot";
const CAPTURE: &str = "2026-12-11T09:42:00Z";
const MAX_BODY: usize = 8 * 1024 * 1024;
const KEY: PageKey = PageKey {
    scope: OrgScope { org_id: 7 },
    page_id: 12,
};
const ARCHIVE: &str = "incidents.json?month=2026-12&cursor=next%2Bpage%2F%3D";

type WireDocuments = BTreeMap<String, (&'static str, Bytes)>;

#[derive(Clone)]
struct OriginPage {
    revision: i64,
    published: bool,
    suspended: bool,
    unlisted: bool,
    public: WireDocuments,
    private: [&'static str; 6],
}

impl OriginPage {
    fn new() -> Self {
        Self {
            revision: 1,
            published: true,
            suspended: false,
            unlisted: true,
            public: wire_documents(),
            private: [
                "https://probe.example.net/private-target",
                "private-monitor-canary",
                "private-beat-canary",
                "private-tag-canary",
                "private-account-canary",
                "private-draft-canary",
            ],
        }
    }

    fn active(&self) -> bool {
        self.published && !self.suspended
    }

    fn publication(&self) -> Publication {
        Publication::new(PAGE, self.revision, self.unlisted).unwrap()
    }

    fn serialize(&self) -> PublicDocuments {
        let mut documents = PublicDocuments::default();
        for (route, (_, bytes)) in &self.public {
            documents.insert(route, bytes.clone()).unwrap();
        }
        documents
    }

    fn incident_update(&mut self, title: &str) {
        self.revision += 1;
        for path in ["summary.json", "incidents/lenteurs-api.json"] {
            let bytes = &mut self.public.get_mut(path).unwrap().1;
            let mut value: Value = serde_json::from_slice(bytes).unwrap();
            if path == "summary.json" {
                value["incidents"][0]["name"] = json!(title);
            } else {
                value["incident"]["name"] = json!(title);
            }
            *bytes = serde_json::to_vec(&value).unwrap().into();
        }
    }
}

fn wire_documents() -> WireDocuments {
    let example: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/example.json")).unwrap();
    let mut documents = BTreeMap::new();
    for (path, schema, document) in [
        ("summary.json", "summary", &example["summary"]),
        ("history.json", "history", &example["history"]),
        ("incidents.json", "incident_list", &example["incidents"]),
        (ARCHIVE, "incident_list", &example["incidents"]),
    ] {
        // Preserve the serializer's exact bytes, including formatting.
        documents.insert(
            path.to_owned(),
            (schema, serde_json::to_vec_pretty(document).unwrap().into()),
        );
    }
    for source in [&example["summary"], &example["incidents"]] {
        for events in ["incidents", "scheduled_maintenances"] {
            for event in source[events].as_array().unwrap() {
                let path = format!("incidents/{}.json", event["id"].as_str().unwrap());
                let detail = json!({"page": source["page"], "incident": event});
                documents.insert(path, ("incident_detail", serde_json::to_vec(&detail).unwrap().into()));
            }
        }
    }
    for component in example["summary"]["components"].as_array().unwrap() {
        let id = component["id"].as_str().unwrap();
        let mut embed: Value = serde_json::from_str(match component["group"].as_bool().unwrap() {
            true => include_str!("../docs/mockups/status/data/group.json"),
            false => include_str!("../docs/mockups/status/data/component.json"),
        })
        .unwrap();
        for field in ["id", "name", "status", "data_delayed"] {
            embed[field] = component[field].clone();
        }
        documents.insert(
            format!("components/{id}.json"),
            ("embed_state", serde_json::to_vec(&embed).unwrap().into()),
        );
    }
    documents
}

struct FakeProjection(Mutex<OriginPage>);

#[async_trait]
impl PublicationGate for FakeProjection {
    async fn resolve_page(&self, host: &str, slug: &str) -> Result<Option<Publication>> {
        let page = self.0.lock().unwrap();
        Ok((host == HOST && slug == SLUG && page.active()).then(|| page.publication()))
    }
}

#[async_trait]
impl SnapshotProjection for FakeProjection {
    async fn published_pages(&self) -> Result<Vec<PageKey>> {
        Ok(self.0.lock().unwrap().active().then_some(KEY).into_iter().collect())
    }

    async fn capture(&self, key: PageKey, _generated_at: i64) -> Result<Option<Projection>> {
        // A single read of the committed state plays the part of P3-D's scoped transaction.
        let page = self.0.lock().unwrap();
        Ok((key == KEY && page.active()).then(|| Projection {
            publication: page.publication(),
            documents: page.serialize(),
        }))
    }
}

type RevisionKey = (String, i64);
type GenerationKey = (RevisionKey, Uuid);

fn key(publication: &Publication) -> RevisionKey {
    (publication.page_id().to_owned(), publication.revision())
}

#[derive(Default)]
struct Objects {
    manifests: HashMap<RevisionKey, Bytes>,
    generations: HashMap<GenerationKey, Bytes>,
    fail_generation: bool,
    fail_manifest: bool,
    reads: usize,
    commits: usize,
    pause_read: Option<(Arc<Notify>, Arc<Notify>)>,
}

#[derive(Default)]
struct LocalStorage {
    objects: Mutex<Objects>,
    committed: Notify,
}

#[async_trait]
impl SnapshotStorage for LocalStorage {
    async fn manifest(&self, publication: &Publication) -> Result<Option<Bytes>> {
        let mut objects = self.objects.lock().unwrap();
        objects.reads += 1;
        Ok(objects.manifests.get(&key(publication)).cloned())
    }

    async fn generation_range(
        &self,
        publication: &Publication,
        generation: Uuid,
        range: Range<usize>,
    ) -> Result<Option<Bytes>> {
        let (body, pause) = {
            let mut objects = self.objects.lock().unwrap();
            let body = objects
                .generations
                .get(&(key(publication), generation))
                .map(|bytes| bytes.slice(range));
            (body, objects.pause_read.take())
        };
        if let Some((started, resume)) = pause {
            started.notify_one();
            resume.notified().await;
        }
        Ok(body)
    }

    async fn stage_generation(&self, publication: &Publication, generation: Uuid, bytes: Bytes) -> Result<()> {
        let mut objects = self.objects.lock().unwrap();
        let key = (key(publication), generation);
        assert!(!objects.generations.contains_key(&key));
        if objects.fail_generation {
            // A failed attempt can leave staging data behind, but it has no manifest.
            objects.generations.insert(key, bytes.slice(..1));
            return Err(Error::Code("synthetic upload fault"));
        }
        objects.generations.insert(key, bytes);
        Ok(())
    }

    async fn commit_manifest(&self, publication: &Publication, bytes: Bytes) -> Result<()> {
        let mut objects = self.objects.lock().unwrap();
        if objects.fail_manifest {
            return Err(Error::Code("synthetic manifest fault"));
        }
        objects.manifests.insert(key(publication), bytes);
        objects.commits += 1;
        self.committed.notify_one();
        Ok(())
    }
}

struct Harness {
    clock: Arc<AtomicI64>,
    source: Arc<FakeProjection>,
    storage: Arc<LocalStorage>,
    job: Arc<SnapshotJob>,
    app: Router,
}

impl Harness {
    fn new() -> Self {
        let clock = Arc::new(AtomicI64::new(clock::parse_stamp(CAPTURE).unwrap()));
        let source = Arc::new(FakeProjection(Mutex::new(OriginPage::new())));
        let storage = Arc::new(LocalStorage::default());
        let time = Arc::clone(&clock);
        let job = Arc::new(SnapshotJob::new(
            source.clone(),
            storage.clone(),
            Arc::new(move || time.load(Ordering::SeqCst)),
        ));
        let app = job.reader().router();
        Self {
            clock,
            source,
            storage,
            job,
            app,
        }
    }

    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }

    async fn publish(&self) -> Result<()> {
        let page = self.source.0.lock().unwrap().clone();
        self.job
            .publish_revision(&page.publication(), page.serialize(), self.now())
            .await
    }

    async fn manifest(&self) -> Response {
        self.request(Method::GET, HOST, "manifest.json", false).await
    }

    async fn request(&self, method: Method, host: &str, endpoint: &str, conditional: bool) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{BASE}/{endpoint}"))
            .body(Body::empty())
            .unwrap();
        request.headers_mut().insert(header::HOST, HOST.parse().unwrap());
        request.headers_mut().insert("x-forwarded-host", HOST.parse().unwrap());
        if !host.is_empty() {
            request.extensions_mut().insert(TrustedHost::new(host));
        }
        if conditional {
            request
                .headers_mut()
                .insert(header::IF_NONE_MATCH, "*".parse().unwrap());
        }
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn document(&self, manifest: &Value, path: &str) -> Response {
        self.request(Method::GET, HOST, &pinned(manifest, path), false).await
    }
}

async fn body(response: Response) -> Bytes {
    to_bytes(response.into_body(), MAX_BODY).await.unwrap()
}

async fn ok_manifest(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&body(response).await).unwrap()
}

fn pinned(manifest: &Value, path: &str) -> String {
    format!("{}/{path}", manifest["generation"].as_str().unwrap())
}

async fn not_found(response: Response) -> Bytes {
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()["cdn-cache-control"], "no-store");
    assert!(!response.headers().contains_key("x-snapshot-generated-at"));
    body(response).await
}

#[tokio::test]
async fn snapshot_contains_only_public_bytes() {
    let h = Harness::new();
    h.publish().await.unwrap();
    let manifest = ok_manifest(h.manifest().await).await;
    assert_eq!(manifest.as_object().unwrap().len(), 3);
    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    let page = h.source.0.lock().unwrap().clone();
    for (path, (definition, live_bytes)) in page.public {
        let response = h.document(&manifest, &path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert!(!response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        assert_eq!(response.headers()["x-robots-tag"], "noindex, nofollow");
        let bytes = body(response).await;
        assert_eq!(bytes, live_bytes, "{path}");
        let document = serde_json::from_slice::<Value>(&bytes).unwrap();
        let validator = draft202012::options()
            .should_validate_formats(true)
            .build(&json!({"$ref": format!("#/$defs/{definition}"), "$defs": schema["$defs"]}))
            .unwrap();
        assert!(validator.is_valid(&document), "{path} violates {definition}");
        for canary in page.private {
            assert!(
                !String::from_utf8_lossy(&bytes).contains(canary),
                "{path} leaked a private field"
            );
        }
    }
    let archive = h
        .document(&manifest, "incidents.json?cursor=next%2Bpage%2F%3D&month=2026-12")
        .await;
    assert_eq!(archive.status(), StatusCode::OK);
    for path in [
        "manifest.json",
        "components/private-monitor-canary.json",
        "incidents.json?private=1",
    ] {
        not_found(h.document(&manifest, path).await).await;
    }
    let get = h.document(&manifest, "summary.json").await;
    let head = h
        .request(Method::HEAD, HOST, &pinned(&manifest, "summary.json"), false)
        .await;
    assert_eq!(head.status(), get.status());
    assert_eq!(head.headers(), get.headers());
    assert!(body(head).await.is_empty());
    not_found(h.request(Method::POST, HOST, "manifest.json", false).await).await;
    not_found(h.request(Method::GET, HOST, "summary.json", false).await).await;
}

#[tokio::test]
async fn failed_upload_keeps_complete_previous_generation() {
    let h = Harness::new();
    h.publish().await.unwrap();
    let previous = ok_manifest(h.manifest().await).await;
    let paths = h.source.0.lock().unwrap().public.clone();
    let first_success = h.job.report().last_success_at;
    h.clock.fetch_add(60, Ordering::SeqCst);
    for fail_generation in [true, false] {
        {
            let mut objects = h.storage.objects.lock().unwrap();
            objects.fail_generation = fail_generation;
            objects.fail_manifest = !fail_generation;
        }
        assert!(h.publish().await.is_err());
        assert_eq!(h.job.report().last_success_at, first_success);
        assert!(h.job.report().last_publish_error.is_some());
        assert_eq!(ok_manifest(h.manifest().await).await, previous);
        for (path, (_, expected)) in &paths {
            let response = h.document(&previous, path).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(&body(response).await, expected);
        }
    }
    h.storage.objects.lock().unwrap().fail_manifest = false;
    h.publish().await.unwrap();
    assert_eq!(h.job.report().last_success_at, Some(h.now()));
    let current = ok_manifest(h.manifest().await).await;
    assert_ne!(current["generation"], previous["generation"]);
    not_found(h.document(&previous, "summary.json").await).await;
}

#[tokio::test]
async fn fallback_only_on_origin_failure() {
    assert!(OriginOutcome::NetworkFailure.allows_snapshot());
    for code in 100..600 {
        let status = StatusCode::from_u16(code).unwrap();
        assert_eq!(OriginOutcome::Response(status).allows_snapshot(), code >= 500, "{code}");
    }
    let h = Harness::new();
    not_found(h.manifest().await).await;
    h.publish().await.unwrap();
    let manifest = ok_manifest(h.manifest().await).await;
    assert_eq!(manifest["generated_at"], CAPTURE);
    assert_eq!(manifest["expires_at"], "2026-12-12T09:42:00Z");
    assert_eq!(
        h.document(&manifest, "history.json").await.headers()["x-snapshot-generated-at"],
        CAPTURE
    );
}

#[tokio::test]
async fn snapshot_expires_at_24_hours() {
    let h = Harness::new();
    h.publish().await.unwrap();
    let manifest = ok_manifest(h.manifest().await).await;
    h.clock.fetch_add(MAX_AGE_SECONDS - 1, Ordering::SeqCst);
    let response = h.document(&manifest, "summary.json").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()["x-snapshot-expires-at"], "2026-12-12T09:42:00Z");
    // A read already in flight must also expire at equality.
    let started = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    h.storage.objects.lock().unwrap().pause_read = Some((started.clone(), resume.clone()));
    let (in_flight, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(h.document(&manifest, "summary.json"), async {
            started.notified().await;
            h.clock.fetch_add(1, Ordering::SeqCst);
            resume.notify_one();
        })
    })
    .await
    .unwrap();
    let manifest_miss = not_found(h.manifest().await).await;
    assert_eq!(not_found(in_flight).await, manifest_miss);
    let expired = h
        .request(Method::GET, HOST, &pinned(&manifest, "summary.json"), true)
        .await;
    assert_eq!(not_found(expired).await, manifest_miss);
}

#[tokio::test]
async fn revoked_snapshot_is_unreachable() {
    let h = Harness::new();
    let unknown = not_found(h.manifest().await).await;
    h.publish().await.unwrap();
    let manifest = ok_manifest(h.manifest().await).await;
    let document = pinned(&manifest, "components/api.json");
    let reads = h.storage.objects.lock().unwrap().reads;
    for host in ["other.example.com", ""] {
        assert_eq!(
            not_found(h.request(Method::GET, host, &document, true).await).await,
            unknown
        );
    }
    assert_eq!(
        h.storage.objects.lock().unwrap().reads,
        reads,
        "storage was read before the binding gate"
    );

    let visible = h.source.0.lock().unwrap().clone();
    h.source.0.lock().unwrap().published = false;
    assert_eq!(not_found(h.manifest().await).await, unknown);
    assert_eq!(not_found(h.document(&manifest, "summary.json").await).await, unknown);
    *h.source.0.lock().unwrap() = visible.clone();
    h.source.0.lock().unwrap().suspended = true;
    assert_eq!(
        not_found(h.request(Method::GET, HOST, &document, true).await).await,
        unknown
    );
    *h.source.0.lock().unwrap() = visible;

    // Revoke a component while an already authorized read is waiting on storage.
    let started = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    h.storage.objects.lock().unwrap().pause_read = Some((started.clone(), resume.clone()));
    let read = h.request(Method::GET, HOST, &document, true);
    let revoke = async {
        started.notified().await;
        {
            let mut committed = h.source.0.lock().unwrap();
            committed.revision += 1;
            committed.public.remove("components/api.json");
        }
        resume.notify_one();
    };
    let (response, ()) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(read, revoke) })
        .await
        .unwrap();
    assert_eq!(not_found(response).await, unknown);
    assert!(not_found(h.request(Method::HEAD, HOST, &document, true).await)
        .await
        .is_empty());
    assert_eq!(not_found(h.manifest().await).await, unknown);
    assert_eq!(h.storage.objects.lock().unwrap().generations.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn incident_refresh_uses_committed_revision() {
    let h = Harness::new();
    let (stop, shutdown) = watch::channel(false);
    let job = h.job.clone();
    let worker = tokio::spawn(async move { job.run_scheduled(shutdown).await });
    h.storage.committed.notified().await;
    let first = ok_manifest(h.manifest().await).await;

    // A scheduled refresh during an uncommitted transaction sees the previous public data.
    let mut transaction = h.source.0.lock().unwrap().clone();
    transaction.incident_update("Intermediate public title");
    transaction.incident_update("Committed public title");
    h.clock.fetch_add(60, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(60)).await;
    h.storage.committed.notified().await;
    let scheduled = ok_manifest(h.manifest().await).await;
    assert_ne!(first["generation"], scheduled["generation"]);
    let previous = body(h.document(&scheduled, "summary.json").await).await;
    assert!(!String::from_utf8_lossy(&previous).contains("public title"));

    let latest = transaction.revision;
    *h.source.0.lock().unwrap() = transaction;
    not_found(h.document(&scheduled, "summary.json").await).await;
    let notified_at = tokio::time::Instant::now();
    h.job.refresh_after_commit(KEY.scope, KEY.page_id, latest);
    h.job.refresh_after_commit(KEY.scope, KEY.page_id, latest - 1);
    h.storage.committed.notified().await;
    assert_eq!(tokio::time::Instant::now(), notified_at, "refresh waited for the timer");
    let manifest = ok_manifest(h.manifest().await).await;
    for path in ["summary.json", "incidents/lenteurs-api.json"] {
        let current = body(h.document(&manifest, path).await).await;
        assert!(String::from_utf8_lossy(&current).contains("Committed public title"));
        assert!(!String::from_utf8_lossy(&current).contains("Intermediate public title"));
    }
    assert_eq!(h.storage.objects.lock().unwrap().commits, 3);
    stop.send(true).unwrap();
    worker.await.unwrap();
}
