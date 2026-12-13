use super::{
    Fixture, ACCOUNTS, ADMIN, COMPONENTS, EDITOR_EN, EDITOR_FR, END, NOW, PAGE_TITLE, PRIVATE, PUBLIC, START, VIEWER,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use tokio::net::TcpListener;

#[path = "../phase3_skeleton/browser.rs"]
mod webdriver;

use webdriver::Browser;

const INCIDENT: &str = "Perturbation de la messagerie";
const TIMELINE: [(&str, &str); 4] = [
    ("resolved", "Le service est rétabli."),
    ("monitoring", "La reprise est surveillée."),
    ("identified", "La cause est identifiée."),
    ("investigating", "Les réponses sont ralenties."),
];
const ANNOUNCEMENT: &str = "Mise à jour planifiée";
const HISTORY: &str = "/p/example-services/history?from=2026-12-14&to=2026-12-14";
const ARCHIVE: &str = "/p/example-services/incidents.json?month=2026-12";
const SUMMARY: &str = "/p/example-services/summary.json";

struct Server(tokio::task::JoinHandle<()>);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn viewport(browser: &Browser, width: u32, height: u32) {
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width":width, "height":height, "deviceScaleFactor":1, "mobile":false,
            }),
        )
        .await;
}

async fn capture(browser: &Browser, name: &str) {
    let output = std::env::var_os("STATUS_PAGE_SCREENSHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/pages-admin-captures"));
    std::fs::create_dir_all(&output).unwrap();
    browser
        .cdp(
            "Emulation.setEmulatedMedia",
            json!({
                "features":[{"name":"prefers-color-scheme","value":"light"}],
            }),
        )
        .await;
    for (width, height) in [(1280, 920), (390, 844)] {
        viewport(browser, width, height).await;
        browser
            .until(&format!("innerWidth === {width} && document.fonts.status === 'loaded'"))
            .await;
        assert_eq!(
            browser
                .eval("return document.documentElement.scrollWidth <= innerWidth;")
                .await,
            true,
            "horizontal overflow on {name} at {width}px"
        );
        browser.eval("window.scrollTo(0, 0);").await;
        let result = browser
            .cdp("Page.captureScreenshot", json!({"format":"png","fromSurface":true}))
            .await;
        std::fs::write(
            output.join(format!("{name}-{width}.png")),
            STANDARD.decode(result["data"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
    }
    viewport(browser, 1280, 920).await;
}

async fn enter(browser: &Browser) {
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type":"keyDown", "key":"Enter", "code":"Enter", "windowsVirtualKeyCode":13,
                "text":"\r", "unmodifiedText":"\r",
            }),
        )
        .await;
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type":"keyUp", "key":"Enter", "code":"Enter", "windowsVirtualKeyCode":13,
            }),
        )
        .await;
}

async fn focus(browser: &Browser, selector: &str) {
    let target = json!(selector);
    browser
        .until(&format!(
            "document.readyState === 'complete' && document.querySelector({target})"
        ))
        .await;
    browser
        .eval(&format!("document.querySelector({target}).focus();"))
        .await;
    browser
        .until(&format!("document.activeElement.matches({target})"))
        .await;
}

async fn activate(browser: &Browser, selector: &str) {
    focus(browser, selector).await;
    enter(browser).await;
}

async fn set(browser: &Browser, selector: &str, value: &str) {
    assert_eq!(
        browser.eval(&format!(
            "const el = document.querySelector({}); if (!el.labels?.length || el.disabled) return false; el.value = {}; return el.value === {};",
            json!(selector), json!(value), json!(value)
        )).await,
        true,
        "enabled field, label and value for {selector}"
    );
}

async fn href(browser: &Browser, selector: &str) -> String {
    browser
        .eval(&format!("return document.querySelector({}).href;", json!(selector)))
        .await
        .as_str()
        .unwrap()
        .to_owned()
}

async fn pathname(browser: &Browser) -> String {
    browser
        .eval("return location.pathname;")
        .await
        .as_str()
        .unwrap()
        .to_owned()
}

async fn notice(browser: &Browser, name: &str) {
    browser
        .until(&format!(
            "new URL(location.href).searchParams.get('notice') === {}",
            json!(name)
        ))
        .await;
}

async fn sign_in(browser: &Browser, f: &Fixture, account: usize) {
    browser.visit(&format!("{}/app/sign-in", f.origin)).await;
    set(browser, "#email", ACCOUNTS[account].0).await;
    set(browser, "#password", f.password.expose()).await;
    activate(browser, "form button[type=submit]").await;
    browser
        .until(&format!(
            "location.pathname === '/app/organisations' && document.documentElement.lang === {}",
            json!(ACCOUNTS[account].2)
        ))
        .await;
    activate(browser, "#app-sidebar nav a[href='/app/o/default/pages']").await;
    browser.until("location.pathname.endsWith('/pages')").await;
}

async fn no_admin_scripts(browser: &Browser, origin: &str, blocked: bool) {
    browser.cdp("Network.enable", json!({})).await;
    let urls = if blocked {
        vec![format!("{origin}/assets/admin/*.js")]
    } else {
        vec![]
    };
    browser.cdp("Network.setBlockedURLs", json!({"urls": urls})).await;
}

async fn correct_page_form(browser: &Browser, locale: &str, slug: &str, save: &str) {
    assert_eq!(browser.eval("return document.documentElement.lang;").await, locale);
    set(browser, "#title", PAGE_TITLE).await;
    set(browser, "#slug", slug).await;
    set(browser, "#locale", "fr").await;
    set(browser, "#logo_url", "//example.net/invalid-logo.png").await;
    activate(browser, "[data-page-fields] .form-actions button").await;
    browser
        .until("document.activeElement.matches('[data-error-summary]')")
        .await;
    assert_eq!(
        browser
            .eval("return performance.getEntriesByType('navigation')[0].responseStatus;")
            .await,
        422
    );
    assert_eq!(
        browser.eval("return document.querySelector('#title').value;").await,
        PAGE_TITLE
    );
    browser.key("Tab", 9).await;
    browser
        .until(r##"document.activeElement.matches('[data-error-summary] a[href="#logo_url"]:focus-visible')"##)
        .await;
    enter(browser).await;
    browser.until("document.activeElement.id === 'logo_url'").await;
    browser
        .cdp(
            "Input.dispatchKeyEvent",
            json!({
                "type":"rawKeyDown", "key":"a", "code":"KeyA", "modifiers":2, "windowsVirtualKeyCode":65,
            }),
        )
        .await;
    browser.key("Backspace", 8).await;
    assert_eq!(browser.eval("return document.activeElement.value;").await, "");
    enter(browser).await;
    notice(browser, save).await;
}

async fn add_component(browser: &Browser, f: &Fixture, layout: &str, index: usize, published: bool) -> String {
    browser.visit(&format!("{}{layout}", f.origin)).await;
    set(browser, "#component-monitor", &f.monitors[index].to_string()).await;
    set(browser, "#component-name", COMPONENTS[index]).await;
    browser
        .eval(&format!(
            "document.querySelector('[name=published]').checked = {published};"
        ))
        .await;
    activate(browser, "#component-editor button[type=submit]").await;
    if published {
        browser
            .until("document.querySelector('button[name=confirm_publication]')")
            .await;
        activate(browser, "button[name=confirm_publication]").await;
    }
    notice(browser, "component_saved").await;
    browser.eval(&format!(
        "return [...document.querySelectorAll('tr[id^=component-]')].find(row => row.querySelector('strong').textContent === {}).id;",
        json!(COMPONENTS[index])
    )).await.as_str().unwrap().to_owned()
}

async fn move_component(browser: &Browser, id: &str, order: [&str; 3]) {
    focus(browser, &format!("#{id}")).await;
    browser.key("Tab", 9).await;
    browser
        .until(&format!(
            "document.activeElement.matches('#{id} button[value=up]:focus-visible')"
        ))
        .await;
    enter(browser).await;
    browser
        .until(&format!(
            "location.hash === '#{id}' && document.activeElement.id === {}",
            json!(id)
        ))
        .await;
    assert_eq!(
        browser
            .eval("return [...document.querySelectorAll('tr[id^=component-] strong')].map(e => e.textContent);")
            .await,
        json!(order)
    );
    assert_eq!(browser.eval(&format!(
        "return document.querySelector('#layout-feedback').getAttribute('role') === 'status' && document.querySelector('#{id}').getAttribute('aria-describedby') === 'layout-feedback';"
    )).await, true);
}

fn public_only(value: &str) {
    for private in PRIVATE.into_iter().chain([
        COMPONENTS[2],
        "Règle interne du calendrier",
        "monitor_id",
        "org_id",
        "csrf_token",
        "override_reason",
    ]) {
        assert!(!value.contains(private), "public response contains {private}");
    }
}

async fn public_json(browser: &Browser, f: &Fixture, path: &str) -> Value {
    browser.visit(&format!("{}{path}", f.origin)).await;
    let raw = browser.eval("return document.querySelector('pre').textContent;").await;
    let text = raw.as_str().unwrap();
    public_only(text);
    serde_json::from_str(text).unwrap()
}

async fn public_page(browser: &Browser, f: &Fixture) {
    browser.visit(&format!("{}{PUBLIC}/", f.origin)).await;
    browser
        .until("document.documentElement.lang === 'fr' && document.querySelectorAll('.component-row').length === 2")
        .await;
    assert_eq!(
        browser
            .eval("return [...document.querySelectorAll('.component-row h3')].map(e => e.firstChild.textContent);")
            .await,
        json!([COMPONENTS[1], COMPONENTS[0]])
    );
    assert_eq!(
        browser
            .eval("return document.title.includes('Services publics');")
            .await,
        true
    );
    let html = browser.eval("return document.documentElement.outerHTML;").await;
    public_only(html.as_str().unwrap());
}

async fn assert_timeline(browser: &Browser, selector: &str, expected: &[(&str, &str)]) {
    let bodies: Vec<_> = expected.iter().map(|(_, text)| text).collect();
    browser
        .until(&format!(
            "document.querySelectorAll({}).length === {}",
            json!(selector),
            bodies.len()
        ))
        .await;
    assert_eq!(
        browser
            .eval(&format!(
                "return [...document.querySelectorAll({})].map(e => e.textContent);",
                json!(selector)
            ))
            .await,
        json!(bodies)
    );
}

fn json_timeline(event: &Value, expected: &[(&str, &str)]) {
    let timeline: Vec<_> = event["incident_updates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|update| (update["status"].as_str().unwrap(), update["body"].as_str().unwrap()))
        .collect();
    assert_eq!(timeline, expected);
    assert!(event["incident_updates"]
        .as_array()
        .unwrap()
        .windows(2)
        .all(|pair| pair[0]["display_at"].as_str().unwrap() > pair[1]["display_at"].as_str().unwrap()));
}

async fn incident_flow(editor: &Browser, public: &Browser, f: &Fixture, page: &str, affected: &str) -> String {
    let id = affected.strip_prefix("component-").unwrap();
    editor
        .visit(&format!("{}{ADMIN}/incidents/new?page={page}", f.origin))
        .await;
    set(editor, "#incident-title", INCIDENT).await;
    set(editor, "#incident-message", TIMELINE[3].1).await;
    editor
        .eval(&format!("document.querySelector('[name=component_{id}]').click();"))
        .await;
    set(editor, &format!("#override-{id}"), "degraded_performance").await;
    activate(editor, "main form[method=post] .btn.primary").await;
    notice(editor, "created").await;
    let detail = pathname(editor).await;
    public_page(public, f).await;
    assert_eq!(
        public
            .eval("return document.querySelector('.event-card') === null;")
            .await,
        true
    );
    assert_eq!(public_json(public, f, SUMMARY).await["incidents"], json!([]));
    assert_eq!(public_json(public, f, ARCHIVE).await["incidents"], json!([]));

    activate(editor, "#incident-publish button").await;
    notice(editor, "published").await;
    for (offset, (state, message)) in [TIMELINE[2], TIMELINE[1]].into_iter().enumerate() {
        f.now.store(NOW + offset as i64 + 1, Ordering::Relaxed);
        set(editor, "#update-status", state).await;
        set(editor, "#update-message", message).await;
        activate(editor, "form[action$='/updates'] .btn.primary").await;
        editor
            .until(&format!(
                "document.querySelector('.status-timeline li p')?.textContent === {}",
                json!(message)
            ))
            .await;
    }
    capture(editor, "incident").await;

    public_page(public, f).await;
    assert_eq!(
        public
            .eval("return document.querySelector('.event-card h3').textContent;")
            .await,
        INCIDENT
    );
    assert_eq!(
        public
            .eval("return document.querySelector('.event-excerpt').textContent;")
            .await,
        TIMELINE[1].1
    );
    let public_detail = href(public, ".event-card h3 a").await;
    let summary = public_json(public, f, SUMMARY).await;
    assert_eq!(summary["incidents"][0]["status"], "monitoring");
    assert_eq!(summary["components"][0]["status"], "degraded_performance");
    json_timeline(&summary["incidents"][0], &TIMELINE[1..]);
    public.visit(&public_detail).await;
    assert_timeline(public, ".timeline-step p", &TIMELINE[1..]).await;

    f.now.store(NOW + 3, Ordering::Relaxed);
    editor
        .eval(r##"document.querySelector('form[action$="/resolve"]').closest('details').open = true;"##)
        .await;
    set(editor, "#resolution-message", TIMELINE[0].1).await;
    activate(editor, "form[action$='/resolve'] .btn.primary").await;
    notice(editor, "resolved").await;
    public_page(public, f).await;
    assert_eq!(
        public
            .eval("return document.querySelector('.event-card') === null;")
            .await,
        true
    );
    let summary = public_json(public, f, SUMMARY).await;
    assert_eq!(summary["incidents"], json!([]));
    assert_eq!(summary["components"][0]["status"], "operational");
    let archive = public_json(public, f, ARCHIVE).await;
    assert_eq!(archive["incidents"][0]["name"], INCIDENT);
    assert_eq!(archive["incidents"][0]["status"], "resolved");
    json_timeline(&archive["incidents"][0], &TIMELINE);
    public.visit(&format!("{}{HISTORY}", f.origin)).await;
    assert_timeline(public, ".timeline-step p", &TIMELINE).await;
    public.visit(&public_detail).await;
    assert_timeline(public, ".timeline-step p", &TIMELINE).await;
    detail
}

async fn announce(editor: &Browser, public: &Browser, f: &Fixture, page: &str) -> String {
    editor.visit(&format!("{}{ADMIN}/maintenances", f.origin)).await;
    let link = format!("main a[href='{ADMIN}/maintenances/{}/announcements']", f.rule);
    assert_eq!(
        editor
            .eval(&format!("return document.querySelector({}).textContent;", json!(link)))
            .await,
        "Annoncer"
    );
    activate(editor, &link).await;
    editor.until("document.querySelector('#announcement-selection')").await;
    set(editor, "#announcement-page", page).await;
    activate(editor, "button[form=announcement-selection]").await;
    editor
        .until(&format!(
            "new URL(location.href).searchParams.get('page_id') === {} && document.readyState === 'complete' && document.querySelector('#announcement-form input[name=component]')",
            json!(page)
        ))
        .await;
    editor
        .eval("document.querySelector('#announcement-form input[name=component]').click();")
        .await;
    set(editor, "#announcement-title", ANNOUNCEMENT).await;
    set(editor, "#announcement-message", "**Intervention prévue.**").await;
    activate(editor, "#announcement-form button[type=submit]").await;
    editor
        .until("location.pathname.endsWith('/preview') && document.readyState === 'complete'")
        .await;
    assert_eq!(
        editor
            .eval("return document.querySelector('.announcement-copy, .announcement-error')?.textContent.trim();")
            .await,
        "Intervention prévue."
    );
    capture(editor, "annonce").await;
    activate(editor, "button[form=announcement-form]").await;
    editor
        .until("new URL(location.href).searchParams.get('published') === 'true'")
        .await;
    public_page(public, f).await;
    public
        .until("document.querySelector('.event-card h3')?.textContent === 'Mise à jour planifiée'")
        .await;
    assert_eq!(
        public
            .eval("return [...document.querySelectorAll('.event-card .event-meta time')].map(e => e.dateTime);")
            .await,
        json!(["2026-12-14", START, END])
    );
    let summary = public_json(public, f, SUMMARY).await;
    let event = &summary["scheduled_maintenances"][0];
    assert_eq!(event["name"], ANNOUNCEMENT);
    assert_eq!(event["status"], "scheduled");
    assert_eq!(event["scheduled_for"], START);
    assert_eq!(event["scheduled_until"], END);
    pathname(editor).await
}

async fn viewer_reads(browser: &Browser, f: &Fixture, routes: [(&str, &str); 7]) {
    sign_in(browser, f, VIEWER).await;
    for (path, text) in routes {
        browser.visit(&format!("{}{path}", f.origin)).await;
        assert_eq!(browser.eval("return document.documentElement.lang;").await, "fr");
        let content = browser.eval(
            "const main = document.querySelector('main'); return main.textContent + [...main.querySelectorAll('[readonly]')].map(e => e.value).join(' ');"
        ).await;
        assert!(content.as_str().unwrap().contains(text), "{path} should show {text}");
        assert_eq!(
            browser.eval(r##"return document.querySelector('main form[method=post], main a[href$="/new"], main a[href$="/edit"][class*="btn"], main a[href*="panel=edit_component"]') === null;"##).await,
            true, "write control on {path}"
        );
    }
    browser.cdp("Network.clearBrowserCookies", json!({})).await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn editor_publishes_status_communications_and_viewer_can_read_them() {
    let _slot = webdriver::BROWSER_SLOT.lock().await;
    let Some(editor) = Browser::start().await else { return };
    let public = Browser::start().await.expect("independent signed-out browser");
    public.cdp("Network.enable", json!({})).await;
    public
        .cdp("Network.setCacheDisabled", json!({"cacheDisabled": true}))
        .await;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let f = Fixture::new(&format!("http://{}", listener.local_addr().unwrap())).await;
    let app = f.app.clone();
    let _server = Server(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    }));

    viewport(&editor, 1280, 920).await;
    sign_in(&editor, &f, EDITOR_FR).await;
    no_admin_scripts(&editor, &f.origin, true).await;
    editor.visit(&format!("{}{ADMIN}/pages/new", f.origin)).await;
    correct_page_form(&editor, "fr", "example-services", "created").await;
    let settings = pathname(&editor).await;
    let page = settings.split('/').nth(5).unwrap();
    let layout = format!("{ADMIN}/pages/{page}/components");
    assert_eq!(
        public.cdp("Network.getCookies", json!({"urls":[f.origin]})).await["cookies"],
        json!([])
    );
    public.visit(&format!("{}{PUBLIC}/", f.origin)).await;
    assert_eq!(
        public
            .eval("return performance.getEntriesByType('navigation')[0].responseStatus;")
            .await,
        404
    );

    let first = add_component(&editor, &f, &layout, 0, true).await;
    let hidden = add_component(&editor, &f, &layout, 2, false).await;
    let second = add_component(&editor, &f, &layout, 1, true).await;
    move_component(&editor, &second, [COMPONENTS[0], COMPONENTS[1], COMPONENTS[2]]).await;
    move_component(&editor, &second, [COMPONENTS[1], COMPONENTS[0], COMPONENTS[2]]).await;
    no_admin_scripts(&editor, &f.origin, false).await;
    editor
        .visit(&format!(
            "{}{layout}?panel=force&item={}",
            f.origin,
            first.strip_prefix("component-").unwrap()
        ))
        .await;
    set(&editor, "#override-status", "operational").await;
    set(&editor, "#override-reason", PRIVATE[5]).await;
    activate(&editor, "form[action$='/override'] button[type=submit]").await;
    notice(&editor, "override_saved").await;
    editor
        .until(&format!(
            "document.querySelector('#{first}').textContent.includes({})",
            json!(PRIVATE[5])
        ))
        .await;
    assert_eq!(
        editor
            .eval(&format!("return !!document.querySelector('#{hidden}');"))
            .await,
        true
    );
    capture(&editor, "composants").await;

    editor.visit(&format!("{}{settings}", f.origin)).await;
    activate(&editor, "details:has(> form[action$='/publish']) > summary").await;
    activate(&editor, "form[action$='/publish'] button").await;
    notice(&editor, "published").await;
    activate(&editor, "#app-sidebar nav a[href='/app/o/default/pages']").await;
    editor.until("location.pathname.endsWith('/pages')").await;
    capture(&editor, "pages").await;
    public_page(&public, &f).await;
    capture(&public, "page-publique").await;
    let summary = public_json(&public, &f, SUMMARY).await;
    assert_eq!(summary["page"]["name"], PAGE_TITLE);
    assert_eq!(summary["page"]["locale"], "fr");
    let names: Vec<_> = summary["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [COMPONENTS[1], COMPONENTS[0]]);
    for component in summary["components"].as_array().unwrap() {
        assert!(component["id"].as_str().unwrap().starts_with("c-"));
    }

    let incident = incident_flow(&editor, &public, &f, page, &second).await;
    let announcement = announce(&editor, &public, &f, page).await;
    viewer_reads(
        &public,
        &f,
        [
            (&format!("{ADMIN}/pages"), PAGE_TITLE),
            (&settings, PAGE_TITLE),
            (&layout, COMPONENTS[0]),
            (&format!("{ADMIN}/incidents?view=resolved"), INCIDENT),
            (&incident, TIMELINE[0].1),
            (&format!("{ADMIN}/maintenances"), "Règle interne du calendrier"),
            (&announcement, ANNOUNCEMENT),
        ],
    )
    .await;
    editor
        .eval(r##"document.querySelector('form[action$="/withdraw"]').closest('details').open = true;"##)
        .await;
    activate(&editor, "form[action$='/withdraw'] button").await;
    editor
        .until("new URL(location.href).searchParams.get('withdrawn') === 'true'")
        .await;
    public_page(&public, &f).await;
    assert_eq!(
        public
            .eval("return document.querySelector('.event-card') === null;")
            .await,
        true
    );
    assert_eq!(
        public_json(&public, &f, SUMMARY).await["scheduled_maintenances"],
        json!([])
    );
    editor.visit(&format!("{}{ADMIN}/maintenances", f.origin)).await;
    editor
        .until("document.querySelector('main').textContent.includes('Règle interne du calendrier')")
        .await;

    editor.cdp("Network.clearBrowserCookies", json!({})).await;
    sign_in(&editor, &f, EDITOR_EN).await;
    editor.visit(&format!("{}{settings}", f.origin)).await;
    correct_page_form(&editor, "en", "example-services", "saved").await;
    editor.visit(&format!("{}{layout}", f.origin)).await;
    move_component(&editor, &first, [COMPONENTS[0], COMPONENTS[1], COMPONENTS[2]]).await;
    move_component(&editor, &second, [COMPONENTS[1], COMPONENTS[0], COMPONENTS[2]]).await;
    public_page(&public, &f).await;

    assert!(!public
        .requests()
        .await
        .iter()
        .any(|url| url.starts_with("https://example.net/private-probe")));
    public.close().await;
    editor.close().await;
}
