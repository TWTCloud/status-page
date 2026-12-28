use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::extract::{Path, Request, State};
use axum::http::{header, request::Parts, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use public_extras::port::{Document, EmbedState, FeedPage, Projection, ProjectionError, PublishedUpdate};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;
use twt_status::public_extras;
use twt_status::store::pages::{ComponentStatus, Locale, Visibility};
use url::Url;

const PATH_HOST: &str = "status.example.com";
const BOUND_HOST: &str = "status.example.org";
const PAGE_URL: &str = "https://status.example.com/p/services";
const DISPLAY_AT: i64 = 1_797_000_000;
const CACHE: &str = "public, max-age=0, s-maxage=60";
const CDN_CACHE: &str = "cdn-cache-control";
const ROBOTS: &str = "x-robots-tag";
const SVG: &str = "http://www.w3.org/2000/svg";
const ATOM: &str = "http://www.w3.org/2005/Atom";

struct FakeProjection(RwLock<Fixture>);

#[derive(Clone, Copy)]
struct PublishedPage {
    revision: u32,
    visibility: Visibility,
    locale: Locale,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Published,
    Draft,
    Suspended,
}

struct SourceUpdate {
    tenant: &'static str,
    slug: &'static str,
    published: bool,
    update: PublishedUpdate,
}

struct Fixture {
    page: FeedPage,
    embeds: Vec<EmbedState>,
    updates: Vec<SourceUpdate>,
    publication: Publication,
    visibility: Visibility,
    revision: u32,
}

impl Fixture {
    fn projection() -> Arc<FakeProjection> {
        let component = EmbedState {
            id: "api".into(),
            name: "API publique".into(),
            status: ComponentStatus::DegradedPerformance,
            label: "Performances dégradées".into(),
            color: "#a76013".into(),
            uptime_percent: Some(99.99),
            response_time_ms: Some(428),
            data_delayed: false,
        };
        let group = EmbedState {
            id: "produit".into(),
            name: "Services en ligne".into(),
            uptime_percent: None,
            response_time_ms: None,
            ..component.clone()
        };
        Arc::new(FakeProjection(RwLock::new(Self {
            page: FeedPage {
                url: Url::parse(PAGE_URL).unwrap(),
                data_url: Url::parse(PAGE_URL).unwrap(),
                name: "Exemple SAS".into(),
                description: "Disponibilité des services".into(),
                locale: Locale::Fr,
                updated_at: DISPLAY_AT,
            },
            embeds: vec![component, group],
            updates: vec![
                update("incident", "Incident publié", DISPLAY_AT),
                update("maintenance", "Maintenance publiée", DISPLAY_AT - 1),
            ],
            publication: Publication::Published,
            visibility: Visibility::Public,
            revision: 1,
        })))
    }

    fn check(&self, page: &PublishedPage) -> Result<(), ProjectionError> {
        if self.publication != Publication::Published || self.revision != page.revision {
            return Err(ProjectionError::NotFound);
        }
        Ok(())
    }
}

fn update(id: &str, name: &str, display_at: i64) -> SourceUpdate {
    SourceUpdate {
        tenant: "example",
        slug: "services",
        published: true,
        update: PublishedUpdate {
            event_id: id.into(),
            event_name: name.into(),
            body: format!("{name} · mise à jour"),
            display_at,
            automatic: false,
        },
    }
}

#[async_trait]
impl Projection for FakeProjection {
    type Page = PublishedPage;
    type Updates = std::vec::IntoIter<PublishedUpdate>;

    async fn resolve_page(&self, request: &Parts, slug: Option<&str>) -> Result<Self::Page, ProjectionError> {
        let host = request.headers.get(header::HOST).and_then(|host| host.to_str().ok());
        let bound = matches!(
            (host, slug),
            (Some(PATH_HOST), Some("services")) | (Some(BOUND_HOST), None | Some("services"))
        );
        let fixture = self.0.read().unwrap();
        if !bound || fixture.publication != Publication::Published {
            return Err(ProjectionError::NotFound);
        }
        Ok(PublishedPage {
            revision: fixture.revision,
            visibility: fixture.visibility,
            locale: fixture.page.locale,
        })
    }

    async fn embed_state(&self, page: &Self::Page, id: &str) -> Result<EmbedState, ProjectionError> {
        let fixture = self.0.read().unwrap();
        fixture.check(page)?;
        fixture
            .embeds
            .iter()
            .find(|embed| embed.id == id)
            .cloned()
            .ok_or(ProjectionError::NotFound)
    }

    fn locale(&self, page: &Self::Page) -> Locale {
        page.locale
    }

    async fn published_updates(
        &self,
        page: &Self::Page,
        limit: u16,
    ) -> Result<(FeedPage, Self::Updates), ProjectionError> {
        assert_eq!(limit, 50);
        let fixture = self.0.read().unwrap();
        fixture.check(page)?;
        let mut updates: Vec<_> = fixture
            .updates
            .iter()
            .filter(|row| row.published && row.tenant == "example" && row.slug == "services")
            .map(|row| row.update.clone())
            .collect();
        updates.sort_by(|a, b| {
            b.display_at
                .cmp(&a.display_at)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        updates.truncate(usize::from(limit));
        Ok((fixture.page.clone(), updates.into_iter()))
    }

    fn respond(
        &self,
        request: &Parts,
        page: Option<&Self::Page>,
        document: Result<Document, ProjectionError>,
    ) -> Response {
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                assert!(page.is_none());
                let status = match error {
                    ProjectionError::NotFound => StatusCode::NOT_FOUND,
                    ProjectionError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                    ProjectionError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
                };
                return (status, [(header::CACHE_CONTROL, "no-store")]).into_response();
            }
        };
        let page = page.expect("a public response must have a resolved page");
        let mut hash = DefaultHasher::new();
        document.bytes.hash(&mut hash);
        let etag = format!("\"{:x}\"", hash.finish());
        let mut response = if request
            .headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|tag| tag == &etag)
        {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            ([(header::CONTENT_TYPE, document.content_type)], document.bytes).into_response()
        };
        let headers = response.headers_mut();
        headers.insert(header::ETAG, etag.parse().unwrap());
        headers.insert(header::CACHE_CONTROL, CACHE.parse().unwrap());
        headers.insert(CDN_CACHE, "max-age=60".parse().unwrap());
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
        if page.visibility == Visibility::Unlisted {
            headers.insert(ROBOTS, "noindex, nofollow".parse().unwrap());
        }
        response
    }
}

async fn summary(State(port): State<Arc<FakeProjection>>, Path(slug): Path<String>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let page = match port.resolve_page(&parts, Some(&slug)).await {
        Ok(page) => page,
        Err(error) => return port.respond(&parts, None, Err(error)),
    };
    let fixture = port.0.read().unwrap();
    let components: Vec<_> = fixture
        .embeds
        .iter()
        .map(|state| json!({"id": state.id, "name": state.name, "status": state.status, "data_delayed": state.data_delayed}))
        .collect();
    let document = Document {
        content_type: "application/json",
        bytes: serde_json::to_vec(&json!({"components": components})).unwrap(),
    };
    port.respond(&parts, Some(&page), Ok(document))
}

fn application(port: &Arc<FakeProjection>) -> Router {
    Router::new()
        .route("/p/{slug}/summary.json", get(summary))
        .with_state(port.clone())
        .merge(public_extras::router(port.clone()))
}

#[derive(Debug, PartialEq, Eq)]
struct Received {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Received {
    fn json(&self) -> Value {
        assert_eq!(self.status, StatusCode::OK);
        assert_eq!(self.headers[header::CONTENT_TYPE], "application/json");
        serde_json::from_slice(&self.body).unwrap()
    }

    fn xml(&self, content_type: &str) -> Element {
        assert_eq!(self.status, StatusCode::OK);
        assert_eq!(
            self.headers[header::CONTENT_TYPE].to_str().unwrap().split(';').next(),
            Some(content_type)
        );
        parse_xml(&self.body)
    }
}

async fn request(app: &Router, method: Method, host: &str, path: &str, etag: Option<&str>) -> Received {
    let mut request = Request::builder()
        .uri(path)
        .method(method)
        .header(header::HOST, host)
        .header("x-forwarded-host", BOUND_HOST);
    if let Some(tag) = etag {
        request = request.header(header::IF_NONE_MATCH, tag);
    }
    let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let (parts, body) = response.into_parts();
    Received {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, 1024 * 1024).await.unwrap().to_vec(),
    }
}

async fn get_path(app: &Router, path: &str) -> Received {
    request(app, Method::GET, PATH_HOST, path, None).await
}

#[derive(Debug, Deserialize)]
struct Element {
    tag: String,
    attrs: BTreeMap<String, String>,
    text: String,
    children: Vec<Element>,
}

impl Element {
    fn name(&self) -> &str {
        self.tag.rsplit('}').next().unwrap()
    }

    fn child(&self, name: &str) -> &Self {
        self.children
            .iter()
            .find(|node| node.name() == name)
            .unwrap_or_else(|| panic!("missing {name} in {}", self.tag))
    }

    fn assert_inert(&self, namespace: &str, nodes: &[&str], attrs: &[&str]) {
        assert_eq!(self.tag, format!("{namespace}{}", self.name()));
        assert!(nodes.contains(&self.name()), "unexpected markup: {}", self.tag);
        assert!(
            self.attrs.keys().all(|key| attrs.contains(&key.as_str())),
            "{:?}",
            self.attrs
        );
        for node in &self.children {
            node.assert_inert(namespace, nodes, attrs);
        }
    }
}

fn parse_xml(body: &[u8]) -> Element {
    // Expat parses namespaces, attributes and entities. Reject DTDs and PIs before
    // returning the tree so an unexpected declaration cannot be resolved.
    let parser = r#"
import json
import sys
from xml.etree.ElementTree import TreeBuilder
from xml.parsers import expat

tree = TreeBuilder()
parser = expat.ParserCreate(namespace_separator="}")

def element(node):
    return dict(tag=node.tag, attrs=node.attrib, text=node.text or "",
                children=[element(child) for child in node])

def reject(*args):
    raise ValueError("unexpected XML declaration, reference or instruction")

parser.StartElementHandler = tree.start
parser.EndElementHandler = tree.end
parser.CharacterDataHandler = tree.data
parser.StartDoctypeDeclHandler = reject
parser.ExternalEntityRefHandler = reject
parser.ProcessingInstructionHandler = reject
parser.Parse(sys.stdin.buffer.read(), True)
print(json.dumps(element(tree.close())))
"#;
    let mut child = Command::new("python3")
        .args(["-I", "-c", parser])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run the XML parser from the Python 3 standard library");
    child.stdin.take().unwrap().write_all(body).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn embed_matches_summary_for_components_and_groups() {
    let projection = Fixture::projection();
    let app = application(&projection);
    let summary = get_path(&app, "/p/services/summary.json").await.json();
    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    let validator = jsonschema::draft202012::new(&json!({
        "$ref": "#/$defs/embed_state", "$defs": schema["$defs"]
    }))
    .unwrap();
    for (id, fixture) in [
        ("api", include_str!("../docs/mockups/status/data/component.json")),
        ("produit", include_str!("../docs/mockups/status/data/group.json")),
    ] {
        let prefix = format!("/p/services/components/{id}");
        let state = get_path(&app, &format!("{prefix}.json")).await.json();
        validator.validate(&state).unwrap();
        assert_eq!(state, serde_json::from_str::<Value>(fixture).unwrap());
        let component = summary["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        for field in ["id", "name", "status", "data_delayed"] {
            assert_eq!(state[field], component[field]);
        }

        for (badge, expected) in [
            ("status", "Performances dégradées"),
            ("uptime", if id == "api" { "99,99 %" } else { "Indisponible" }),
            ("response-time", if id == "api" { "428 ms" } else { "Indisponible" }),
        ] {
            let svg = get_path(&app, &format!("{prefix}/badge/{badge}.svg"))
                .await
                .xml("image/svg+xml");
            let value = svg
                .child("g")
                .children
                .iter()
                .find(|node| node.attrs.get("class").is_some_and(|class| class == "value"))
                .unwrap();
            assert_eq!(value.text, expected);
        }
    }
    {
        let mut fixture = projection.0.write().unwrap();
        fixture.page.locale = Locale::En;
        fixture.embeds[0].uptime_percent = None;
        fixture.embeds[0].response_time_ms = None;
    }
    for badge in ["uptime", "response-time"] {
        let svg = get_path(&app, &format!("/p/services/components/api/badge/{badge}.svg"))
            .await
            .xml("image/svg+xml");
        assert!(svg.child("title").text.ends_with("Unavailable"));
    }
}

#[tokio::test]
async fn embed_and_feed_escape_public_copy() {
    let port = Fixture::projection();
    let copy = "é <script>alert('example')</script> <image href=\"https://example.net/image\"/> \
                &entity; \" & ' ]]>\r\u{0}";
    let expected = copy.replace('\0', "\u{fffd}");
    {
        let mut fixture = port.0.write().unwrap();
        fixture.embeds[0].name = copy.into();
        fixture.embeds[0].label = copy.into();
        fixture.embeds[0].color = "#111111\" onload=\"example()".into();
        fixture.page.name = copy.into();
        fixture.page.description = copy.into();
        fixture.updates[0].update.event_name = copy.into();
        fixture.updates[0].update.body = copy.into();
    }
    let app = application(&port);
    let svg = get_path(&app, "/p/services/components/api/badge/status.svg")
        .await
        .xml("image/svg+xml");
    svg.assert_inert(
        &format!("{SVG}}}"),
        &["svg", "title", "style", "rect", "path", "g", "text", "circle"],
        &[
            "width",
            "height",
            "viewBox",
            "role",
            "aria-labelledby",
            "id",
            "class",
            "x",
            "y",
            "rx",
            "d",
            "font-family",
            "font-size",
            "cx",
            "cy",
            "r",
            "fill",
        ],
    );
    assert_eq!(svg.child("title").text, format!("{expected}: {expected}"));
    let visible_text: Vec<_> = svg
        .child("g")
        .children
        .iter()
        .filter(|node| node.name() == "text")
        .map(|node| node.text.as_str())
        .collect();
    assert_eq!(visible_text, [expected.as_str(); 2]);
    let fill = svg.child("g").child("circle").attrs["fill"].strip_prefix('#').unwrap();
    assert_eq!(fill.len(), 6);
    assert!(fill.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let rss = get_path(&app, "/p/services/rss.xml").await.xml("application/rss+xml");
    rss.assert_inert(
        "",
        &[
            "rss",
            "channel",
            "title",
            "link",
            "description",
            "language",
            "item",
            "guid",
            "pubDate",
        ],
        &["version", "isPermaLink"],
    );
    let channel = rss.child("channel");
    assert_eq!(channel.child("title").text, expected);
    assert_eq!(channel.child("description").text, expected);
    let item = channel.child("item");
    assert_eq!(item.child("title").text, expected);
    let description = parse_xml(format!("<description>{}</description>", item.child("description").text).as_bytes());
    assert_eq!(description.text, expected);
    assert!(description.children.is_empty());
    let atom = get_path(&app, "/p/services/atom.xml").await.xml("application/atom+xml");
    atom.assert_inert(
        &format!("{ATOM}}}"),
        &[
            "feed", "title", "id", "link", "updated", "author", "name", "entry", "summary", "subtitle",
        ],
        &["http://www.w3.org/XML/1998/namespace}lang", "href", "rel", "type"],
    );
    assert_eq!(atom.child("title").text, expected);
    assert_eq!(atom.child("subtitle").text, expected);
    assert_eq!(atom.child("author").child("name").text, expected);
    assert_eq!(atom.child("entry").child("title").text, expected);
    assert_eq!(atom.child("entry").child("summary").text, expected);
}

fn entries(feed: &Element) -> Vec<(&str, &str, &str)> {
    let (container, entry, id, date) = if feed.name() == "rss" {
        (feed.child("channel"), "item", "guid", "pubDate")
    } else {
        (feed, "entry", "id", "updated")
    };
    container
        .children
        .iter()
        .filter(|node| node.name() == entry)
        .map(|node| {
            let link = node.child("link");
            (
                node.child(id).text.as_str(),
                link.attrs.get("href").unwrap_or(&link.text).as_str(),
                node.child(date).text.as_str(),
            )
        })
        .collect()
}

#[tokio::test]
async fn feed_timestamps_keep_their_exact_wire_formats() {
    let port = Fixture::projection();
    let app = application(&port);
    let rss = get_path(&app, "/p/services/rss.xml").await;
    assert_eq!(rss.status, StatusCode::OK);
    let rss = std::str::from_utf8(&rss.body).unwrap();
    assert!(rss.contains("<pubDate>Fri, 11 Dec 2026 14:40:00 GMT</pubDate>"));
    assert!(rss.contains("<pubDate>Fri, 11 Dec 2026 14:39:59 GMT</pubDate>"));
    let atom = get_path(&app, "/p/services/atom.xml").await;
    assert_eq!(atom.status, StatusCode::OK);
    let atom = std::str::from_utf8(&atom.body).unwrap();
    assert_eq!(atom.matches("<updated>2026-12-11T14:40:00Z</updated>").count(), 2);
    assert!(atom.contains("<updated>2026-12-11T14:39:59Z</updated>"));
}

#[tokio::test]
async fn rss_and_atom_have_stable_entry_ids() {
    let port = Fixture::projection();
    let app = application(&port);
    let urls = ["/p/services/rss.xml", "/p/services/atom.xml"];
    let types = ["application/rss+xml", "application/atom+xml"];
    let mut originals = Vec::new();
    for (path, content_type) in urls.into_iter().zip(types) {
        originals.push(get_path(&app, path).await.xml(content_type));
    }
    port.0.write().unwrap().updates.extend([
        update("incident", "Incident renommé", DISPLAY_AT + 1),
        update("nouveau", "Nouvel incident", DISPLAY_AT + 2),
    ]);

    for (i, (path, content_type)) in urls.into_iter().zip(types).enumerate() {
        let new = get_path(&app, path).await.xml(content_type);
        let new_entries = entries(&new);
        assert_eq!(new_entries.len(), 3);
        assert_eq!(new_entries[0].0, format!("{PAGE_URL}/incidents/nouveau"));
        for (id, link, _) in entries(&originals[i]) {
            assert_eq!(id, link);
            assert_eq!(
                new_entries
                    .iter()
                    .filter(|entry| entry.0 == id && entry.1 == link)
                    .count(),
                1
            );
        }
        let (id, link, timestamp) = new_entries[1];
        assert_eq!(id, format!("{PAGE_URL}/incidents/incident"));
        assert_eq!(id, link);
        let date = if i == 0 {
            assert!(timestamp.ends_with(" GMT"));
            jiff::fmt::rfc2822::parse(timestamp).unwrap().timestamp()
        } else {
            assert!(timestamp.ends_with('Z'));
            timestamp.parse::<jiff::Timestamp>().unwrap()
        };
        assert_eq!(date.as_second(), DISPLAY_AT + 1);
        let alias = path.strip_prefix("/p/services").unwrap();
        assert_eq!(
            get_path(&app, path).await.body,
            request(&app, Method::GET, BOUND_HOST, alias, None).await.body
        );
    }
}

#[tokio::test]
async fn feeds_include_published_incidents_and_maintenance_only() {
    let port = Fixture::projection();
    let app = application(&port);
    {
        let mut fixture = port.0.write().unwrap();
        fixture.updates.extend([
            SourceUpdate {
                published: false,
                ..update("draft", "Draft incident", DISPLAY_AT + 1)
            },
            SourceUpdate {
                published: false,
                ..update("draft-maintenance", "Draft maintenance", DISPLAY_AT + 2)
            },
            SourceUpdate {
                slug: "other",
                ..update("other-page", "Other page", DISPLAY_AT + 3)
            },
            SourceUpdate {
                tenant: "other",
                ..update("other-tenant", "Other tenant", DISPLAY_AT + 4)
            },
        ]);
    }
    for (path, mime) in [("rss.xml", "application/rss+xml"), ("atom.xml", "application/atom+xml")] {
        let feed = get_path(&app, &format!("/p/services/{path}")).await.xml(mime);
        let found: Vec<_> = entries(&feed).into_iter().map(|(_, link, _)| link).collect();
        assert_eq!(
            found,
            [
                format!("{PAGE_URL}/incidents/incident"),
                format!("{PAGE_URL}/incidents/maintenance")
            ]
        );
    }
    {
        let mut fixture = port.0.write().unwrap();
        fixture.updates.clear();
        fixture.page.url = Url::parse("https://status.example.org/").unwrap();
        fixture.page.data_url = fixture.page.url.clone();
    }
    let empty = request(&app, Method::GET, BOUND_HOST, "/atom.xml", None)
        .await
        .xml("application/atom+xml");
    assert_eq!(empty.child("id").text, "https://status.example.org/atom.xml");
    assert_eq!(
        empty
            .child("updated")
            .text
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
        DISPLAY_AT
    );
    assert!(entries(&empty).is_empty());
    port.0
        .write()
        .unwrap()
        .updates
        .push(update("incident", "Incident", DISPLAY_AT));
    let custom = request(&app, Method::GET, BOUND_HOST, "/rss.xml", None)
        .await
        .xml("application/rss+xml");
    assert_eq!(entries(&custom)[0].1, "https://status.example.org/incidents/incident");

    port.0
        .write()
        .unwrap()
        .updates
        .extend((1..=55).map(|i| update(&format!("event-{i}"), "Published event", DISPLAY_AT + i)));
    let bounded = get_path(&app, "/p/services/atom.xml").await.xml("application/atom+xml");
    let bounded = entries(&bounded);
    assert_eq!(bounded.len(), 50);
    assert!(bounded[0].1.ends_with("/incidents/event-55"));
    assert!(bounded[49].1.ends_with("/incidents/event-6"));

    port.0
        .write()
        .unwrap()
        .updates
        .push(update("../other-page", "Invalid event ID", DISPLAY_AT + 56));
    let invalid = get_path(&app, "/p/services/atom.xml").await;
    assert_eq!(invalid.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(invalid.headers[header::CACHE_CONTROL], "no-store");

    {
        let mut fixture = port.0.write().unwrap();
        fixture.updates.clear();
        fixture.page.data_url = Url::parse("data:text/plain,feed").unwrap();
    }
    let unusable = get_path(&app, "/p/services/atom.xml").await;
    assert_eq!(unusable.status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn embed_has_same_gate_and_cache_as_summary() {
    let port = Fixture::projection();
    let app = application(&port);
    port.0.write().unwrap().visibility = Visibility::Unlisted;
    let base = "/p/services/summary.json";
    let paths = [
        base,
        "/p/services/components/api.json",
        "/p/services/components/produit.json",
        "/p/services/components/api/badge/status.svg",
        "/p/services/rss.xml",
        "/p/services/atom.xml",
    ];
    let reference = get_path(&app, base).await;
    let cache_headers = [
        header::CACHE_CONTROL.as_str(),
        CDN_CACHE,
        ROBOTS,
        header::ACCESS_CONTROL_ALLOW_ORIGIN.as_str(),
    ];
    assert_eq!(
        cache_headers.map(|name| reference.headers[name].to_str().unwrap()),
        [CACHE, "max-age=60", "noindex, nofollow", "*"]
    );
    let missing = get_path(&app, "/p/other/summary.json").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.headers[header::CACHE_CONTROL], "no-store");
    let mut tags = BTreeMap::new();
    for path in paths {
        let get = get_path(&app, path).await;
        let head = request(&app, Method::HEAD, PATH_HOST, path, None).await;
        assert_eq!(get.status, StatusCode::OK);
        assert_eq!(head.status, get.status);
        assert_eq!(head.headers, get.headers);
        assert!(head.body.is_empty());
        for name in cache_headers {
            assert_eq!(get.headers[name], reference.headers[name]);
        }
        for forbidden in [header::SET_COOKIE, header::ACCESS_CONTROL_ALLOW_CREDENTIALS] {
            assert!(!get.headers.contains_key(forbidden));
        }
        let tag = get.headers[header::ETAG].to_str().unwrap();
        assert_eq!(
            request(&app, Method::GET, PATH_HOST, path, Some(tag)).await.status,
            StatusCode::NOT_MODIFIED
        );
        assert_eq!(
            request(&app, Method::GET, "other.example.net", path, Some(tag)).await,
            missing
        );
        tags.insert(path, tag.to_string());
        if path != base {
            for method in [
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
            ] {
                let error = request(&app, method, PATH_HOST, path, None).await;
                assert_eq!(error.status, StatusCode::METHOD_NOT_ALLOWED);
                assert_eq!(error.headers[header::CACHE_CONTROL], "no-store");
                assert_eq!(
                    error.headers[header::ALLOW]
                        .to_str()
                        .unwrap()
                        .split(',')
                        .map(str::trim)
                        .collect::<BTreeSet<_>>(),
                    BTreeSet::from(["GET", "HEAD"])
                );
            }
        }
    }
    for path in [
        "/p/services/components/private.json",
        "/p/services/components/%FF.json",
        "/p/services/components/api/badge/unknown.svg",
        "/p/other/components/api.json",
        "/p/other/rss.xml",
    ] {
        assert_eq!(request(&app, Method::GET, BOUND_HOST, path, None).await, missing);
    }
    for publication in [Publication::Draft, Publication::Suspended] {
        port.0.write().unwrap().publication = publication;
        for (path, tag) in &tags {
            assert_eq!(request(&app, Method::GET, PATH_HOST, path, Some(tag)).await, missing);
            let head = request(&app, Method::HEAD, PATH_HOST, path, Some(tag)).await;
            assert_eq!(head.status, missing.status);
            assert_eq!(head.headers, missing.headers);
            assert!(head.body.is_empty());
        }
    }
}
