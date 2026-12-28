use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tower::ServiceExt;
use twt_status::crypto::Key;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::{
    credential_digest, csrf_token, AdminState, Locale, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::phase3::Phase3;
use twt_status::store::pages::{
    AuditActor, BarStyle, Lifecycle, Locale as PageLocale, Page, PageFields, PageLayout, PageRepo, Theme, Visibility,
};
use twt_status::store::{OrgScope, Store};

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.org";
const PUBLIC: &str = "https://example.com";
const ROOT: &str = "/app/o/default/pages";
const NEW: &str = "/app/o/default/pages/new";
const LOCAL: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const ROLES: [(i64, &str); 4] = [(1, "owner"), (2, "admin"), (3, "editor"), (4, "viewer")];

fn session(account: i64) -> String {
    format!("fixture-pages-session-{account}")
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    pages: PageRepo,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        Self::at_origin(ORIGIN).await
    }

    async fn at_origin(origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store.write(|tx| {
            tx.execute("INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)", [])?;
            for (id, role) in ROLES {
                let (locale, zone) = if id == 3 { ("fr", "Europe/Paris") } else { ("en", "UTC") };
                tx.execute(
                    "INSERT INTO account (id, email, password_hash, created_at, locale, time_zone) VALUES (?1, ?2, '', 1, ?3, ?4)",
                    params![id, format!("{role}@example.org"), locale, zone],
                )?;
                tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![id, role])?;
                tx.execute(
                    "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?3, ?3)",
                    params![id, credential_digest(&session(id)).as_slice(), NOW],
                )?;
            }
            tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
            Ok(())
        }).await.unwrap();
        let key = Key::from_bytes(&[8; 32]);
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            PUBLIC.parse().unwrap(),
            vec![],
            None,
            Arc::new(|| NOW),
        )
        .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), origin.parse().unwrap())
            .with_clock(|| NOW)
            .with_status_admin(&phase3);
        state.access = Arc::new(Access::new(store.clone()));
        state.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        let pages = state.status_admin().unwrap().pages.clone();
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        Self {
            _dir: dir,
            store,
            pages,
            app,
        }
    }

    async fn page(&self, scope: &OrgScope, slug: &str, title: &str, published: bool) -> Page {
        let repo = &self.pages;
        let page = repo
            .create(
                scope,
                AuditActor::Account(1),
                PageFields {
                    slug: slug.into(),
                    title: title.into(),
                    description: String::new(),
                    visibility: Visibility::Unlisted,
                    locale: PageLocale::En,
                    logo_url: None,
                    favicon_url: None,
                    accent_color: None,
                    footer_links: vec![],
                    bar_style: BarStyle::Solid,
                    layout: PageLayout::Legend,
                    theme: Theme::Auto,
                    powered_by: true,
                    github_link: true,
                },
            )
            .await
            .unwrap();
        if published {
            repo.publish(scope, AuditActor::Account(1), page.id).await.unwrap()
        } else {
            page
        }
    }

    async fn incident(&self, page: i64, name: &str, published: bool) {
        let created = self
            .api(
                "/api/v1/incidents",
                json!({
                    "page_id":page, "name": name, "impact":"minor", "body_markdown":"Fixture message."
                }),
            )
            .await;
        if published {
            self.api(&format!("/api/v1/incidents/{}/publish", created["id"]), Value::Null)
                .await;
        }
    }

    async fn api(&self, path: &str, data: Value) -> Value {
        let response = self
            .send(
                browser_request(1, path)
                    .method(Method::POST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(CSRF_HEADER, csrf_token(&session(1)).expose())
                    .header(ORGANISATION_HEADER, "default")
                    .body(Body::from(data.to_string()))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        let body = body(response).await;
        assert!(status.is_success(), "{status}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn get(&self, role: i64, path: &str) -> Response {
        self.send(browser_request(role, path).body(Body::empty()).unwrap())
            .await
    }

    async fn public(&self, path: &str) -> Response {
        self.send(
            Request::builder()
                .uri(path)
                .header(header::HOST, "example.com")
                .extension(axum::extract::ConnectInfo(SocketAddr::from((
                    Ipv4Addr::LOCALHOST,
                    1234,
                ))))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn post(&self, role: i64, path: &str, form: &[(&str, &str)]) -> Response {
        let proof = csrf_token(&session(role));
        self.post_with_proof(role, path, form, Some(ORIGIN), Some(proof.expose()))
            .await
    }

    async fn upload(&self, role: i64, path: &str, proof: &str, image: &[u8]) -> Response {
        let boundary = "branding-fixture";
        let mut payload = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\n{proof}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"example.png\"\r\n\
             Content-Type: image/png\r\n\r\n",
        )
        .into_bytes();
        payload.extend_from_slice(image);
        payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        self.send(
            browser_request(role, path)
                .method(Method::POST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::ACCEPT, "text/html")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(payload))
                .unwrap(),
        )
        .await
    }

    async fn post_with_proof(
        &self,
        role: i64,
        path: &str,
        form: &[(&str, &str)],
        origin: Option<&str>,
        proof: Option<&str>,
    ) -> Response {
        let mut request = browser_request(role, path)
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        let mut form = form.to_vec();
        if let Some(proof) = proof {
            form.push(("csrf_token", proof));
        }
        self.send(
            request
                .body(Body::from(serde_urlencoded::to_string(form).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn state(&self) -> (Vec<Page>, Vec<Page>, i64) {
        let pages = &self.pages;
        let audit = self
            .store
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM audit_event", [], |row| row.get::<_, i64>(0))?))
            .await
            .unwrap();
        (
            pages.list(&LOCAL).await.unwrap(),
            pages.list(&OTHER).await.unwrap(),
            audit,
        )
    }
}

fn browser_request(account: i64, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)))
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 262_144).await.unwrap().to_vec()).unwrap()
}

async fn expect_html(response: Response, status: StatusCode) -> String {
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let actual = response.status();
    let text = body(response).await;
    assert_eq!(actual, status, "{text}");
    assert!(text.contains("<!doctype html>"));
    text
}

fn redirect(response: Response) -> String {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()[header::LOCATION].to_str().unwrap().into()
}

fn edit(id: i64) -> String {
    format!("{ROOT}/{id}/edit")
}

fn action(id: i64, action: &str) -> String {
    format!("{ROOT}/{id}/{action}")
}

fn valid(slug: &str) -> [(&str, &str); 4] {
    [
        ("slug", slug),
        ("title", "Example page"),
        ("locale", "en"),
        ("visibility", "public"),
    ]
}

#[tokio::test]
async fn list_empty_populated_and_read_only() {
    let f = Fixture::new().await;
    let empty = expect_html(f.get(1, ROOT).await, StatusCode::OK).await;
    assert!(empty.contains("No status pages") && empty.contains("Create the first page"));
    let read_only = expect_html(f.get(4, ROOT).await, StatusCode::OK).await;
    assert!(read_only.contains("Viewer role") && !read_only.contains(NEW));

    let live = f.page(&LOCAL, "live", "Published documentation", true).await;
    let draft = f.page(&LOCAL, "future", "Private draft page", false).await;
    f.page(&OTHER, "remote", "Other workspace page", true).await;
    f.incident(live.id, "Published incident", true).await;
    f.incident(live.id, "Private incident", false).await;
    for (role, _) in ROLES {
        let html = expect_html(f.get(role, ROOT).await, StatusCode::OK).await;
        assert!(html.contains(&format!("href=\"{PUBLIC}/p/live/\"")));
        assert!(
            html.contains("/p/future/")
                && !html.contains("href=\"/p/future/")
                && !html.contains("example.com/p/future")
        );
        assert!(html.contains("Published incident") && !html.contains("Private incident"));
        assert!(html.contains("Published documentation") && !html.contains("Other workspace page"));
        assert_eq!(html.contains(NEW), role != 4);
        let detail = expect_html(f.get(role, &edit(draft.id)).await, StatusCode::OK).await;
        assert_eq!(detail.contains("data-page-fields"), role != 4);
        assert_eq!(detail.contains(&action(draft.id, "publish")), role != 4);
        assert_eq!(detail.contains(&action(draft.id, "delete")), role != 4);
        assert!(detail.contains("/p/future/") && !detail.contains("example.com/p/future"));
        if role == 3 {
            assert!(html.contains("Non répertoriée") && html.contains("+01:00"));
        }
    }
    let reader = expect_html(f.get(4, &edit(live.id)).await, StatusCode::OK).await;
    assert!(reader.contains("Page settings") && reader.contains("Viewer role") && reader.contains("Unlisted"));
    assert!(!reader.contains(&action(live.id, "unpublish")));
    assert_eq!(f.get(4, NEW).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        f.send(Request::builder().uri(ROOT).body(Body::empty()).unwrap())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        Locale::En.messages().keys().collect::<Vec<_>>(),
        Locale::Fr.messages().keys().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn settings_round_trip_and_footer_controls_without_javascript() {
    let f = Fixture::new().await;
    let form = [
        ("slug", "sample"),
        ("title", "Services & <tools>"),
        ("description", "First line\nSecond line"),
        ("visibility", "unlisted"),
        ("locale", "fr"),
        ("accent_color", "#314ca1"),
        ("footer_label_12", "Community"),
        ("footer_url_12", "https://example.net/community"),
        ("footer_label_2", "Help"),
        ("footer_url_2", "https://example.org/help"),
    ];
    let before = f.state().await;
    let mut add = form.to_vec();
    add.push(("footer_add", "add"));
    let html = expect_html(f.post(3, NEW, &add).await, StatusCode::OK).await;
    assert!(html.contains("name=\"footer_label_2\" value=\"\" autofocus"));
    assert!(html.find("Help").unwrap() < html.find("Community").unwrap());
    let mut remove = form.to_vec();
    remove.push(("footer_remove", "0"));
    let html = expect_html(f.post(3, NEW, &remove).await, StatusCode::OK).await;
    assert!(!html.contains("https://example.org/help") && html.contains("https://example.net/community"));
    assert_eq!(before, f.state().await);

    let location = redirect(f.post(3, NEW, &form).await);
    let (pages, _, _) = f.state().await;
    let page = &pages[0];
    assert_eq!(location, format!("{}?notice=created", edit(page.id)));
    let fields = &page.fields;
    assert_eq!(page.lifecycle, Lifecycle::Draft);
    assert_eq!(fields.slug, "sample");
    assert_eq!(fields.title, "Services & <tools>");
    assert_eq!(fields.description, "First line\nSecond line");
    assert_eq!(fields.locale, PageLocale::Fr);
    assert_eq!(fields.visibility, Visibility::Unlisted);
    assert!(fields.logo_url.is_none());
    assert!(fields.favicon_url.is_none());
    assert_eq!(fields.accent_color.as_deref(), Some("#314ca1"));
    assert_eq!(
        fields
            .footer_links
            .iter()
            .map(|link| (link.label.as_str(), link.url.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("Help", "https://example.org/help"),
            ("Community", "https://example.net/community")
        ]
    );
    let html = expect_html(f.get(3, &location).await, StatusCode::OK).await;
    for value in [
        "Brouillon créé.",
        "First line\nSecond line",
        "name=\"slug\" value=\"sample\"",
        "value=\"unlisted\" selected",
        "value=\"fr\" selected",
        "value=\"#314ca1\"",
        "Importer un logo",
        "Importer un favicon",
        "https://example.net/community",
    ] {
        assert!(html.contains(value), "missing {value}");
    }
    assert!(!html.contains("<tools>"));
    let changed = [
        ("slug", "renamed"),
        ("title", "New title"),
        ("description", "A replacement description"),
        ("locale", "en"),
        ("visibility", "public"),
        ("accent_color", "#fefefe"),
        ("footer_label_0", "New link"),
        ("footer_url_0", "http://example.org/new"),
    ];
    assert_eq!(
        redirect(f.post(3, &edit(page.id), &changed).await),
        format!("{}?notice=saved", edit(page.id))
    );
    let updated = f.pages.get(&LOCAL, page.id).await.unwrap();
    let fields = updated.fields;
    assert_eq!(updated.lifecycle, Lifecycle::Draft);
    assert_eq!(fields.slug, "renamed");
    assert_eq!(fields.title, "New title");
    assert_eq!(fields.description, "A replacement description");
    assert_eq!(fields.locale, PageLocale::En);
    assert_eq!(fields.visibility, Visibility::Public);
    assert!(fields.logo_url.is_none());
    assert!(fields.favicon_url.is_none());
    assert_eq!(fields.accent_color.as_deref(), Some("#fefefe"));
    assert_eq!(fields.footer_links[0].label, "New link");
    assert_eq!(fields.footer_links[0].url, "http://example.org/new");
    assert_eq!(fields.footer_links.len(), 1);
}

#[tokio::test]
async fn appearance_settings_round_trip_through_the_form_and_the_reader_view() {
    let f = Fixture::new().await;
    let html = expect_html(f.get(3, NEW).await, StatusCode::OK).await;
    assert!(html.contains("name=\"powered_by\" value=\"true\" checked"));
    assert!(html.contains("name=\"github_link\" value=\"true\" checked"));
    assert!(html.contains("Propulsé par <a href=\"https://www.twtcloud.com\""));
    assert!(html.contains("<a href=\"https://github.com/TWTCloud/twt-status\" target=\"_blank\" rel=\"noopener noreferrer\">Code source</a>"));
    for label in [
        "Pleins",
        "Arrondis",
        "Avec repères",
        "Légende dessous",
        "Cartes",
        "Sombre",
    ] {
        assert!(html.contains(label), "missing {label}");
    }

    let page = f.page(&LOCAL, "example", "Example services", true).await;
    let editor = edit(page.id);
    let mut form = valid("example").to_vec();
    form.extend([("bar_style", "rounded"), ("layout", "cards"), ("theme", "dark")]);
    assert_eq!(f.post(3, &editor, &form).await.status(), StatusCode::SEE_OTHER);
    let saved = f.pages.get(&LOCAL, page.id).await.unwrap();
    assert!(saved.revision > page.revision, "a frozen copy must be replaced");
    assert_eq!(saved.fields.bar_style, BarStyle::Rounded);
    assert_eq!(saved.fields.layout, PageLayout::Cards);
    assert_eq!(saved.fields.theme, Theme::Dark);
    assert!(!saved.fields.powered_by, "an unchecked box hides the mention");
    assert!(!saved.fields.github_link, "an unchecked box hides the button");
    let html = expect_html(f.get(3, &editor).await, StatusCode::OK).await;
    for value in ["rounded", "cards", "dark"] {
        assert!(html.contains(&format!("value=\"{value}\" selected")), "{value}");
    }
    let reader = expect_html(f.get(4, &editor).await, StatusCode::OK).await;
    for value in ["<dd>Rounded</dd>", "<dd>Cards</dd>", "<dd>Dark</dd>", "<dd>No</dd>"] {
        assert!(reader.contains(value), "missing {value}");
    }

    for field in ["bar_style", "layout", "theme"] {
        let mut form = valid("example").to_vec();
        form.push((field, "unsupported"));
        let html = expect_html(f.post(3, &editor, &form).await, StatusCode::UNPROCESSABLE_ENTITY).await;
        assert!(html.contains(&format!("href=\"#{field}\"")));
    }
    assert_eq!(f.pages.get(&LOCAL, page.id).await.unwrap(), saved);
}

#[tokio::test]
async fn branding_formats_size_and_write_permissions_are_enforced() {
    let f = Fixture::new().await;
    let page = f.page(&LOCAL, "branding", "Example services", false).await;
    let foreign = f.page(&OTHER, "foreign-branding", "Other page", false).await;
    let logo = format!("{ROOT}/{}/branding/logo", page.id);
    let favicon = format!("{ROOT}/{}/branding/favicon", page.id);
    let foreign_logo = format!("{ROOT}/{}/branding/logo", foreign.id);
    let proof = csrf_token(&session(3));
    let baseline = f.state().await;
    for file in [
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".as_slice(),
        b"Plain text renamed as PNG",
        b"\x89PNG\r\n\x1a\n",
    ] {
        let response = f.upload(3, &logo, proof.expose(), file).await;
        let html = expect_html(response, StatusCode::UNPROCESSABLE_ENTITY).await;
        assert!(html.contains("Choisissez une image PNG, JPEG ou WebP valide."));
        assert!(html.contains("href=\"#logo\""));
    }
    for (action, cap, message) in [(&logo, 512 * 1024, "512 Kio"), (&favicon, 128 * 1024, "128 Kio")] {
        let response = f.upload(3, action, proof.expose(), &vec![0; cap + 1]).await;
        assert!(expect_html(response, StatusCode::UNPROCESSABLE_ENTITY)
            .await
            .contains(message));
    }
    let response = f.upload(3, &logo, proof.expose(), &vec![0; 1024 * 1024]).await;
    assert!(expect_html(response, StatusCode::PAYLOAD_TOO_LARGE)
        .await
        .contains("L’image est trop volumineuse"));
    let wide = fixture_image(image::ImageFormat::Png, [125, 12, 42], 2049);
    let response = f.upload(3, &logo, proof.expose(), &wide).await;
    assert!(expect_html(response, StatusCode::UNPROCESSABLE_ENTITY)
        .await
        .contains("2 048 pixels"));

    let valid = fixture_image(image::ImageFormat::Png, [0, 0, 0], 24);
    assert_eq!(
        f.upload(3, &logo, "invalid", &valid).await.status(),
        StatusCode::FORBIDDEN
    );
    let viewer = csrf_token(&session(4));
    assert_eq!(
        f.upload(4, &logo, viewer.expose(), &valid).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.post(4, &format!("{logo}/remove"), &[]).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.upload(3, &foreign_logo, proof.expose(), &valid).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(f.state().await, baseline);
}

fn fixture_image(format: image::ImageFormat, color: [u8; 3], width: u32) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let pixels = image::RgbImage::from_pixel(width, 10, image::Rgb(color));
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[tokio::test]
async fn branding_preserves_legacy_paths_replaces_images_and_follows_page_publication() {
    let f = Fixture::new().await;
    let mut page = f.page(&LOCAL, "branding", "Example services", false).await;
    page.fields.logo_url = Some("/images/legacy.png".to_owned());
    page.fields.favicon_url = Some("/images/legacy-icon.png".to_owned());
    let page = f
        .pages
        .update(&LOCAL, AuditActor::Account(1), page.id, page.fields)
        .await
        .unwrap();
    let editor = edit(page.id);
    let logo = format!("{ROOT}/{}/branding/logo", page.id);
    let favicon = format!("{ROOT}/{}/branding/favicon", page.id);
    let html = expect_html(f.get(3, &editor).await, StatusCode::OK).await;
    assert!(html.contains("src=\"/images/legacy.png\"") && html.contains("src=\"/images/legacy-icon.png\""));
    assert!(!html.contains("name=\"logo_url\"") && !html.contains("name=\"favicon_url\""));

    let fields = [
        ("slug", "branding"),
        ("title", "Example services"),
        ("locale", "en"),
        ("visibility", "unlisted"),
    ];
    assert_eq!(f.post(3, &editor, &fields).await.status(), StatusCode::SEE_OTHER);
    let saved = f.pages.get(&LOCAL, page.id).await.unwrap();
    assert_eq!(saved.fields.logo_url, page.fields.logo_url);
    assert_eq!(saved.fields.favicon_url, page.fields.favicon_url);

    let proof = csrf_token(&session(3));
    let png = fixture_image(image::ImageFormat::Png, [65, 89, 142], 24);
    assert!(redirect(f.upload(3, &logo, proof.expose(), &png).await).ends_with("?notice=image_saved#page-appearance"));
    let uploaded = f.pages.get(&LOCAL, page.id).await.unwrap();
    assert!(uploaded.revision > saved.revision);
    assert!(uploaded.fields.logo_url.is_none());
    assert_eq!(uploaded.fields.favicon_url, saved.fields.favicon_url);
    let digest = uploaded.branding.logo.unwrap();
    let admin_path = format!("{logo}/{digest}");
    let public_path = format!("/p/branding/branding/logo/{digest}");
    assert_eq!(f.public(&public_path).await.status(), StatusCode::NOT_FOUND);
    let preview = f.get(4, &admin_path).await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert_eq!(preview.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(preview.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(to_bytes(preview.into_body(), 1024).await.unwrap().as_ref(), png);

    f.pages.publish(&LOCAL, AuditActor::Account(1), page.id).await.unwrap();
    let public_image = f.public(&public_path).await;
    assert_eq!(public_image.status(), StatusCode::OK);
    assert_eq!(public_image.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(public_image.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(public_image.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(public_image.headers()["x-robots-tag"], "noindex, nofollow");
    assert_eq!(to_bytes(public_image.into_body(), 1024).await.unwrap().as_ref(), png);
    assert_eq!(
        f.public(&format!("/p/other/branding/logo/{digest}")).await.status(),
        StatusCode::NOT_FOUND
    );

    let jpeg = fixture_image(image::ImageFormat::Jpeg, [65, 89, 142], 24);
    let webp = fixture_image(image::ImageFormat::WebP, [12, 55, 75], 24);
    assert_eq!(
        f.upload(3, &logo, proof.expose(), &jpeg).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        f.upload(3, &favicon, proof.expose(), &webp).await.status(),
        StatusCode::SEE_OTHER
    );
    let replaced = f.pages.get(&LOCAL, page.id).await.unwrap();
    assert!(replaced.fields.favicon_url.is_none());
    let replacement = replaced.branding.logo.as_deref().unwrap();
    assert_ne!(replacement, digest);
    assert_eq!(f.public(&public_path).await.status(), StatusCode::NOT_FOUND);
    let new_path = format!("/p/branding/branding/logo/{replacement}");
    assert_eq!(f.public(&new_path).await.headers()[header::CONTENT_TYPE], "image/jpeg");
    let favicon_hash = replaced.branding.favicon.unwrap();
    let webp_path = format!("/p/branding/branding/favicon/{favicon_hash}");
    assert_eq!(f.public(&webp_path).await.headers()[header::CONTENT_TYPE], "image/webp");

    assert!(
        redirect(f.post(3, &format!("{logo}/remove"), &[]).await).ends_with("?notice=image_removed#page-appearance")
    );
    assert_eq!(f.public(&new_path).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(f.public(&webp_path).await.status(), StatusCode::OK);
    f.pages
        .unpublish(&LOCAL, AuditActor::Account(1), page.id)
        .await
        .unwrap();
    assert_eq!(f.public(&webp_path).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invalid_input_and_duplicate_slug_keep_the_form_and_roll_back() {
    let f = Fixture::new().await;
    let occupied = f.page(&LOCAL, "occupied", "Published page", true).await;
    let draft = f.page(&LOCAL, "occupied", "Duplicate draft", false).await;
    let before = f.state().await;
    for (key, bad, error) in [
        ("slug", "Bad Slug", "minuscules"),
        ("accent_color", "green", "#28664d"),
        ("footer_url_0", "javascript:void(0)", "HTTPS"),
    ] {
        let mut entries = vec![
            ("slug", "corrected"),
            ("title", "Keep this title"),
            ("description", "Keep this description"),
            ("locale", "fr"),
            ("visibility", "unlisted"),
            ("footer_label_0", "Keep this label"),
            ("footer_url_0", "https://example.org/help"),
        ];
        entries.retain(|(field, _)| *field != key);
        entries.push((key, bad));
        let html = expect_html(
            f.post(3, &edit(draft.id), &entries).await,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
        assert!(html.contains("tabindex=\"-1\" data-error-summary autofocus") && html.contains(error));
        for value in [bad, "Keep this title", "Keep this description", "Keep this label"] {
            assert!(html.contains(value));
        }
        assert!(!html.contains("src=\"//example.net"));
        assert_eq!(before, f.state().await);
        if key == "footer_url_0" {
            *entries.last_mut().unwrap() = (key, "https://example.org/help");
            assert!(redirect(f.post(3, &edit(draft.id), &entries).await).ends_with("?notice=saved"));
        }
    }
    let corrected = f.pages.get(&LOCAL, draft.id).await.unwrap();
    assert_eq!(corrected.fields.title, "Keep this title");
    assert_eq!(corrected.fields.description, "Keep this description");
    assert_eq!(corrected.fields.footer_links[0].label, "Keep this label");
    let duplicate = f.page(&LOCAL, "occupied", "Another draft", false).await;
    let with_duplicate = f.state().await;
    let html = expect_html(
        f.post(1, &action(duplicate.id, "publish"), &[]).await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert!(html.contains("A published page already uses this address") && html.contains("Another draft"));
    assert_eq!(with_duplicate, f.state().await);
    let second_published = f.page(&LOCAL, "other-public", "Another published page", true).await;
    let before_rename = f.state().await;
    let html = expect_html(
        f.post(1, &edit(second_published.id), &valid("occupied")).await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert!(html.contains("A published page already uses this address"));
    assert_eq!(before_rename, f.state().await);
    assert_eq!(occupied, f.pages.get(&LOCAL, occupied.id).await.unwrap());
}

#[tokio::test]
async fn role_scope_and_form_proof_on_every_mutation() {
    let f = Fixture::new().await;
    let foreign = f.page(&OTHER, "remote", "Other workspace page", true).await;
    let missing = foreign.id + 1000;
    let other_proof = csrf_token(&session(2));
    let invalid_proof = "unverified";
    for (role, _) in ROLES {
        let local = f.page(&LOCAL, &format!("local-{role}"), "Local page", false).await;
        let before = f.state().await;
        let known = f.get(role, &edit(local.id)).await;
        assert_eq!(known.status(), StatusCode::OK);
        let no_page = f.get(role, &edit(missing)).await;
        let wrong_org = f.get(role, &edit(foreign.id)).await;
        assert_eq!(no_page.status(), StatusCode::NOT_FOUND);
        assert_eq!(wrong_org.status(), StatusCode::NOT_FOUND);
        let generic = body(no_page).await;
        assert_eq!(body(wrong_org).await, generic);

        let proof = csrf_token(&session(role));
        let cross_session = if role == 2 {
            csrf_token(&session(1))
        } else {
            other_proof.clone()
        };
        let slug = format!("new-{role}");
        let fields = valid(&slug);
        for (path, form) in [
            (NEW.to_owned(), fields.as_slice()),
            (edit(local.id), fields.as_slice()),
            (action(local.id, "publish"), &[]),
            (action(local.id, "unpublish"), &[]),
            (action(local.id, "delete"), &[]),
        ] {
            for (origin, token) in [
                (Some(ORIGIN), None),
                (Some(ORIGIN), Some(invalid_proof)),
                (Some(ORIGIN), Some(cross_session.expose())),
                (Some("https://example.net"), Some(proof.expose())),
                (None, Some(proof.expose())),
            ] {
                let invalid = f.post_with_proof(role, &path, form, origin, token).await;
                assert_eq!(invalid.status(), StatusCode::FORBIDDEN, "{path}");
                assert!(body(invalid).await.contains("invalid_csrf"));
            }
            if role == 4 {
                let denied = f.post(role, &path, form).await;
                assert_eq!(denied.status(), StatusCode::FORBIDDEN);
                assert!(!body(denied).await.contains("invalid_csrf"));
            }
        }
        for (suffix, form) in [
            ("edit", fields.as_slice()),
            ("publish", &[]),
            ("unpublish", &[]),
            ("delete", &[]),
        ] {
            for id in [missing, foreign.id] {
                let path = action(id, suffix);
                let rejected = f.post(role, &path, form).await;
                assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
                assert_eq!(body(rejected).await, generic);
                let no_proof = f.post_with_proof(role, &path, form, Some(ORIGIN), None).await;
                assert_eq!(no_proof.status(), StatusCode::FORBIDDEN);
                assert!(body(no_proof).await.contains("invalid_csrf"));
            }
        }
        assert_eq!(before, f.state().await);
        if role != 4 {
            assert!(redirect(f.post(role, NEW, &fields).await).ends_with("?notice=created"));
            assert!(
                redirect(f.post(role, &edit(local.id), &valid(&local.fields.slug)).await).ends_with("?notice=saved")
            );
            assert!(redirect(f.post(role, &action(local.id, "publish"), &[]).await).ends_with("?notice=published"));
            let saved = f.pages.get(&LOCAL, local.id).await.unwrap();
            assert_eq!(saved.lifecycle, Lifecycle::Published);
            assert!(saved.revision > local.revision);
            assert!(redirect(f.post(role, &action(local.id, "unpublish"), &[]).await).ends_with("?notice=unpublished"));
            assert!(redirect(f.post(role, &action(local.id, "delete"), &[]).await).ends_with("?notice=deleted"));
            assert!(f.pages.get(&LOCAL, local.id).await.is_err());
            assert_eq!(f.state().await.2, before.2 + 5);
        }
    }
}

#[tokio::test]
async fn publish_unlisted_withdraw_and_delete_use_the_public_projection() {
    let f = Fixture::new().await;
    let page = f.page(&LOCAL, "sample", "Unlisted page", false).await;
    let missing = f.public("/p/missing/").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(missing.headers()[header::CACHE_CONTROL], "no-store");
    let missing_html = body(missing).await;
    assert!(missing_html.contains("Page not found") && missing_html.contains("Page introuvable"));
    for path in ["/", "/history", "/p/missing/incidents/unknown"] {
        let missing = f.public(path).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body(missing).await, missing_html, "{path}");
    }
    let before = f.public("/p/sample/").await;
    assert_eq!(before.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(before).await, missing_html);
    let html = expect_html(f.get(1, &edit(page.id)).await, StatusCode::OK).await;
    assert!(!html.contains("https://example.com/p/sample/"));
    assert!(html.contains("Confirm publication") && html.contains("incidents and their updates"));

    let path = redirect(f.post(1, &action(page.id, "publish"), &[]).await);
    let html = expect_html(f.get(1, &path).await, StatusCode::OK).await;
    assert!(html.contains("href=\"https://example.com/p/sample/\"") && !html.contains("example.org/p/sample"));
    assert!(html.contains("Unlisted") && html.contains("Confirm unpublishing"));
    let public = f.public("/p/sample/").await;
    assert_eq!(public.status(), StatusCode::OK);
    assert_eq!(public.headers()["x-robots-tag"], "noindex, nofollow");
    let unknown_incident = f.public("/p/sample/incidents/unknown").await;
    assert_eq!(unknown_incident.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(unknown_incident).await, missing_html);
    let public_html = body(public).await;
    assert!(!public_html.contains("csrf-token") && !public_html.contains(ROOT));
    let summary = f.public("/p/sample/summary.json").await;
    assert_eq!(summary.status(), StatusCode::OK);
    let summary: Value = serde_json::from_str(&body(summary).await).unwrap();
    assert_eq!(summary["page"]["name"], "Unlisted page");
    assert_eq!(summary["page"]["id"], page.public_id);
    let missing_summary = f.public("/p/missing/summary.json").await;
    assert_eq!(missing_summary.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing_summary.headers()[header::CONTENT_TYPE], "application/json");
    let missing_json = body(missing_summary).await;

    f.incident(page.id, "Cascading incident", true).await;
    let path = redirect(f.post(1, &action(page.id, "unpublish"), &[]).await);
    let html = expect_html(f.get(1, &path).await, StatusCode::OK).await;
    assert!(!html.contains("https://example.com/p/sample/"));
    let withdrawn = f.public("/p/sample/").await;
    assert_eq!(withdrawn.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(withdrawn).await, missing_html);
    let withdrawn = f.public("/p/sample/summary.json").await;
    assert_eq!(withdrawn.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(withdrawn).await, missing_json);

    assert_eq!(
        redirect(f.post(1, &action(page.id, "delete"), &[]).await),
        format!("{ROOT}?notice=deleted")
    );
    let incidents = f
        .store
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM incident", [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap();
    assert_eq!(incidents, 0);
}

#[path = "phase3_skeleton/browser.rs"]
mod webdriver;

async fn press_enter(browser: &webdriver::Browser) {
    // Chrome activates the focused control on a keyDown with Enter's text.
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13,
                "text": "\r", "unmodifiedText": "\r"
            }),
        )
        .await;
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13
            }),
        )
        .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn browser_focus_preview_and_narrow_form() {
    let _slot = webdriver::BROWSER_SLOT.lock().await;
    let Some(browser) = webdriver::Browser::start().await else {
        return;
    };
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let f = Fixture::at_origin(&origin).await;
    let app = f.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    browser.cdp("Network.enable", json!({})).await;
    assert_eq!(browser.cdp("Network.setCookie", json!({
        "name": SESSION_COOKIE, "value": session(3), "url": origin, "secure": true, "httpOnly": true, "path": "/"
    })).await["success"], true);
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":1280, "height":920, "deviceScaleFactor":1, "mobile":false}),
        )
        .await;
    browser.visit(&format!("{origin}{NEW}")).await;
    browser
        .until("document.readyState === 'complete' && document.documentElement.lang === 'fr' && document.querySelector('[data-page-fields]')")
        .await;
    browser.eval("document.querySelector('[data-add-link]').focus();").await;
    press_enter(&browser).await;
    browser.until("document.activeElement.id === 'footer-label-1'").await;
    browser
        .eval(
            r##"
        const form = document.querySelector('[data-page-fields]');
        form.elements.title.value = 'Services de test';
        form.elements.description.value = 'Texte aperçu';
        form.elements.accent_color.value = '#41598e';
        form.elements.accent_color.dispatchEvent(new Event('input', { bubbles: true }));
        form.elements.slug.removeAttribute('pattern');
        form.elements.slug.value = 'Services';
    "##,
        )
        .await;
    browser.until(r##"document.querySelector('[data-preview-title]').textContent === 'Services de test' && document.querySelector('[data-preview-logo]').hidden && getComputedStyle(document.querySelector('[data-appearance]')).borderTopColor === 'rgb(65, 89, 142)'"##).await;
    assert!(!browser
        .requests()
        .await
        .iter()
        .any(|url| url::Url::parse(url).is_ok_and(|parsed| parsed.host_str() == Some("example.net"))));
    assert_eq!(
        browser
            .eval("return document.querySelector('[data-page-fields]').checkValidity();")
            .await,
        true
    );
    browser
        .eval("document.querySelector('[data-page-fields]').requestSubmit();")
        .await;
    browser.until("document.readyState === 'complete' && (document.querySelector('[data-error-summary]') || performance.getEntriesByType('navigation')[0]?.responseStatus >= 400)").await;
    assert_eq!(
        browser
            .eval("return performance.getEntriesByType('navigation')[0]?.responseStatus;")
            .await,
        422
    );
    browser
        .until("document.activeElement === document.querySelector('[data-error-summary]')")
        .await;
    browser.key("Tab", 9).await;
    browser
        .until("document.activeElement.getAttribute('href') === '#slug'")
        .await;
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":390, "height":844, "deviceScaleFactor":1, "mobile":false}),
        )
        .await;
    browser
        .until("document.documentElement.scrollWidth <= innerWidth")
        .await;
    browser
        .eval("const slug = document.querySelector('#slug'); slug.value = 'services'; slug.focus();")
        .await;
    press_enter(&browser).await;
    browser
        .until(
            "location.search === '?notice=created' && document.querySelector('h1').textContent === 'Services de test'",
        )
        .await;
    let detail = browser.eval("return location.href;").await;
    assert_eq!(browser.cdp("Network.setCookie", json!({
        "name": SESSION_COOKIE, "value": session(4), "url": origin, "secure": true, "httpOnly": true, "path": "/"
    })).await["success"], true);
    browser.visit(detail.as_str().unwrap()).await;
    browser.until("document.documentElement.lang === 'en' && !document.querySelector('[data-page-fields]') && getComputedStyle(document.querySelector('[data-appearance]')).borderTopColor === 'rgb(65, 89, 142)'").await;
    browser.close().await;
    server.abort();
}
