mod browser;
mod fixture;

use browser::{Browser, BROWSER_SLOT};
use fixture::{Fixture, Site, COPY, LOGO, SECOND_PAGE};
use serde_json::json;
use std::time::Duration;

// Pages read the time and schedule work through `Date.now` and `setTimeout`,
// so the tests move a manual clock instead of waiting for real minutes.
// Visibility is driven the same way because headless tabs never hide.
const MANUAL_CLOCK: &str = r#"(() => {
    window.fixtureNow = Date.parse('2026-12-12T08:45:00Z');
    Date.now = () => window.fixtureNow;
    const nativeSetTimeout = window.setTimeout.bind(window);
    const timers = new Map();
    let nextTimer = 1;
    window.setTimeout = (callback, delay = 0) => {
        const id = nextTimer++;
        timers.set(id, { due: window.fixtureNow + Math.max(0, delay), callback });
        if (!(delay > 0)) nativeSetTimeout(() => window.fixtureAdvance(0));
        return id;
    };
    window.clearTimeout = (id) => { timers.delete(id); };
    window.fixtureAdvance = (milliseconds) => {
        window.fixtureNow += milliseconds;
        for (const [id, timer] of [...timers]) {
            if (timer.due <= window.fixtureNow && timers.delete(id)) timer.callback();
        }
    };
    window.fixtureHidden = false;
    Object.defineProperty(document, 'hidden', { get: () => window.fixtureHidden });
    Object.defineProperty(document, 'visibilityState', {
        get: () => window.fixtureHidden ? 'hidden' : 'visible',
    });
    window.fixtureVisible = (visible) => {
        window.fixtureHidden = !visible;
        document.dispatchEvent(new Event('visibilitychange'));
    };
})();"#;

const ANNOUNCEMENT: &str = "document.querySelector('#status-announcement')";

async fn check(test: impl AsyncFnOnce(&Browser)) {
    let _slot = BROWSER_SLOT.lock().await;
    if let Some(browser) = Browser::start().await {
        test(&browser).await;
        browser.close().await;
    }
}

fn reads(site: &Site, path: &str) -> usize {
    site.fixture.paths().iter().filter(|request| *request == path).count()
}

/// Gives a request the page did not send time to reach the fixture.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn skeleton_renders_contract_fixture_without_third_parties() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        browser.visit(&site.url("/seed")).await;
        browser.eval("document.cookie = 'fixture=present; Path=/';").await;
        browser.requests().await;
        browser.visit(&site.url("/p/exemple")).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        assert_eq!(browser.eval("return document.documentElement.lang;").await, "fr");
        assert_eq!(
            browser
                .eval(
                    "return [...document.querySelectorAll('.status-banner, .page-section, .system-panel')]
                        .map(el => el.className);"
                )
                .await,
            json!(["status-banner", "page-section", "page-section", "system-panel"])
        );
        assert_eq!(
            reads(&site, "/p/exemple/response-times.json"),
            0,
            "a page without charts asks for none"
        );
        assert_eq!(
            browser
                .eval(
                    "return [...document.querySelectorAll('.component-group')]
                        .map(group => [group.open, group.querySelector('summary').innerText.includes('Notifications')]);"
                )
                .await,
            json!([[true, false], [false, true]]),
            "during an incident, a healthy group folds and names its services"
        );
        assert_eq!(
            browser
                .eval(
                    "return [...document.querySelectorAll('link[rel=alternate]')].map(el => el.getAttribute('href'));"
                )
                .await,
            json!(["/p/exemple/rss.xml", "/p/exemple/atom.xml"])
        );
        assert!(
            site.fixture.has_credentials("/p/exemple"),
            "fixture cookies must be active"
        );
        assert!(!site.fixture.has_credentials("/p/exemple/summary.json"));
        assert!(!site.fixture.has_credentials("/p/exemple/history.json"));
        let requests = browser.requests().await;
        for path in ["/p/exemple/summary.json", "/p/exemple/history.json"] {
            assert!(requests.contains(&site.url(path)), "{requests:?}");
        }
        let prefix = format!("{}/", site.origin);
        assert!(requests.iter().all(|url| url.starts_with(&prefix)), "{requests:?}");

        // A dedicated host uses the same shell and requests root-relative JSON.
        browser.visit(&site.url("/")).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        for path in ["/summary.json", "/history.json"] {
            assert!(site.fixture.paths().contains(&path.to_owned()));
        }
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn supplier_source_and_read_time_are_visible_as_plain_text() {
    check(async |browser| {
        let mut fixture = Fixture::default();
        fixture.data["summary"]["page"]["layout"] = json!("list");
        let source = format!("<strong data-supplier-canary>{}</strong>", "Supplier".repeat(14));
        let read_at = "2026-12-11T09:45:00Z";
        let components = fixture.data["summary"]["components"].as_array_mut().unwrap();
        let component = components.iter_mut().find(|component| component["id"] == "api").unwrap();
        component["status"] = json!("unknown");
        component["supplier"] = json!({"name": source, "read_at": read_at});
        fixture.data["history"]["components"].as_array_mut().unwrap().retain(|component| component["id"] != "api");
        let site = Site::start(fixture).await;
        browser.cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width": 390, "height": 850, "deviceScaleFactor": 1, "mobile": true}),
        ).await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('[data-component=api] time')").await;
        assert_eq!(browser.eval("return document.querySelector('[data-component=api] time').dateTime;").await, read_at);
        assert_eq!(browser.eval("return document.querySelector('[data-component=api] .component-state').textContent;").await, "Inconnu");
        assert!(browser.eval("return document.querySelector('[data-component=api] p.meta').textContent.includes('<strong data-supplier-canary>') && !document.querySelector('[data-supplier-canary]');").await.as_bool().unwrap());
        let no_overflow = "return innerWidth === 390 && document.documentElement.scrollWidth <= document.documentElement.clientWidth;";
        for theme in ["light", "dark"] {
            browser.cdp("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": theme}]})).await;
            assert_eq!(browser.eval(no_overflow).await, true);
        }
    }).await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn response_charts_offer_measurements_and_use_the_current_copy() {
    check(async |browser| {
        let mut fixture = Fixture::with_snapshot("2026-12-11T09:45:00Z");
        let mut hourly = vec![None; 168];
        hourly[165] = Some(17);
        hourly[167] = Some(24);
        let mut daily = vec![None; 90];
        daily[89] = Some(29);
        let day = |date: &str| date.parse::<jiff::Timestamp>().unwrap().as_second();
        let mut charts = json!({
            "page_id": "exemple",
            "hourly_start": day("2026-12-05T09:00:00Z"),
            "daily_start": day("2026-09-14T00:00:00Z"),
            "components": { "api": { "hourly": hourly, "daily": daily } },
        });
        fixture.data["summary"]["page"]["response_times"] = json!(true);
        fixture.data["response_times"] = charts.clone();
        charts["hourly_start"] = json!(day("2026-12-04T10:00:00Z"));
        charts["daily_start"] = json!(day("2026-09-13T00:00:00Z"));
        charts["components"]["api"]["daily"][89] = json!(49);
        fixture.data["frozen_response_times"] = charts;
        let site = Site::start(fixture).await;
        browser
            .cdp("Page.addScriptToEvaluateOnNewDocument", json!({"source": MANUAL_CLOCK}))
            .await;
        browser
            .cdp(
                "Emulation.setDeviceMetricsOverride",
                json!({"width": 390, "height": 850, "deviceScaleFactor": 1, "mobile": true}),
            )
            .await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('[data-component=api] .response-time')").await;
        assert_eq!(browser.eval("return document.querySelectorAll('.response-time').length;").await, 1);
        assert!(!site.fixture.has_credentials("/p/exemple/response-times.json"));
        browser.eval("document.querySelector('.response-time > summary').focus();").await;
        browser.key("Enter", 13).await;
        browser.until("document.querySelector('.response-time[open] input')").await;
        browser.key("Tab", 9).await;
        assert_eq!(
            browser.eval("return document.activeElement.matches('.response-time input[value=\"24h\"]:focus-visible');").await,
            true
        );
        browser.key("Tab", 9).await;
        assert_eq!(
            browser.eval("return document.activeElement.matches('.response-time-chart .day-input:focus-visible');").await,
            true
        );
        browser.key("Tab", 9).await;
        browser.key("Enter", 13).await;
        browser.until("document.querySelectorAll('.response-time-measurements li').length === 24").await;
        assert_eq!(
            browser.eval("return [...document.querySelectorAll('.response-time-measurements li span')].slice(-3).map(el => el.textContent.replace(/\\s/g, ' '));").await,
            json!(["17 ms", "Aucune mesure", "24 ms"])
        );
        assert_eq!(
            browser.eval("return document.querySelector('.response-time-chart .line').getAttribute('d').match(/M/g).length;").await,
            2
        );
        browser.eval("document.querySelector('.response-time input[value=\"7d\"]').click();").await;
        browser.until("document.querySelectorAll('.response-time-measurements li').length === 168").await;
        browser.eval("const period = document.querySelector('.response-time input[value=\"90d\"]'); period.click(); period.focus();").await;
        browser.until("document.querySelectorAll('.response-time-measurements li').length === 90").await;

        let no_overflow = "return innerWidth === 390 && document.documentElement.scrollWidth <= document.documentElement.clientWidth;";
        assert_eq!(browser.eval(no_overflow).await, true);
        browser
            .cdp("Emulation.setEmulatedMedia", json!({"features": [{"name": "prefers-color-scheme", "value": "dark"}]}))
            .await;
        assert_eq!(browser.eval(no_overflow).await, true);

        let mut summary = site.fixture.data["summary"].clone();
        summary["status"]["description"] = json!("Status changed");
        site.fixture.publish_summary(summary);
        browser.eval("window.fixtureAdvance(60_000);").await;
        browser.until("document.querySelector('.status-banner').innerText.includes('Status changed')").await;
        assert_eq!(browser.eval("return document.activeElement.value;").await, "90d");

        site.fixture.summary_fails(503);
        browser.eval("window.fixtureAdvance(60_000);").await;
        browser.until("document.querySelector('.frozen') && document.querySelector('.response-time-measurements li:last-child span')?.textContent.startsWith('49')").await;
        assert_eq!(browser.eval("return document.querySelector('.response-time input:checked').value;").await, "90d");
        assert!(site.fixture.paths().contains(&"/p/exemple/snapshot/00000000-0000-4000-8000-000000000001/response-times.json".to_owned()));

        site.fixture.summary_fails(200);
        let chart_requests = reads(&site, "/p/exemple/response-times.json");
        browser.cdp("Emulation.setScriptExecutionDisabled", json!({"value": true})).await;
        browser.visit(&site.url("/p/exemple/?without-script")).await;
        let document = browser.cdp("DOM.getDocument", json!({})).await;
        let noscript = browser
            .cdp("DOM.querySelector", json!({"nodeId": document["root"]["nodeId"], "selector": "main noscript p"}))
            .await;
        assert!(noscript["nodeId"].as_i64().is_some_and(|id| id > 0));
        assert_eq!(reads(&site, "/p/exemple/response-times.json"), chart_requests);
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn daily_tooltip_is_available_by_pointer_and_keyboard() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.day-input')").await;
        let tooltip = "document.querySelector('.day-tooltip:not([hidden])')";
        let point = browser
            .eval(
                "const el = document.querySelector('[data-component=api] .day-bar:nth-child(90)');
             el.scrollIntoView({block: 'center'});
             const rect = el.getBoundingClientRect();
             return {x: rect.x + rect.width / 2, y: rect.y + rect.height / 2};",
            )
            .await;
        let mut pointer = point.clone();
        pointer["type"] = json!("mouseMoved");
        browser.cdp("Input.dispatchMouseEvent", pointer).await;
        browser.until(tooltip).await;
        let text = browser.eval(&format!("return {tooltip}.innerText;")).await;
        let text = text.as_str().unwrap();
        for expected in [
            "11 décembre 2026",
            "Performances dégradées",
            "Disponibilité",
            "Temps de réponse élevés sur l’API",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("Panne"), "no check failed that day: {text}");
        browser
            .eval("document.querySelector('[data-component=api] .day-input').focus();")
            .await;
        browser.key("Home", 36).await;
        browser
            .until(&format!("{tooltip}?.textContent.includes('13 septembre 2026')"))
            .await;
        browser.key("ArrowRight", 39).await;
        browser
            .until(&format!("{tooltip}?.textContent.includes('14 septembre 2026')"))
            .await;
        let accessible = browser
            .eval("return document.activeElement.getAttribute('aria-valuetext');")
            .await;
        assert!(accessible.as_str().unwrap().contains("Opérationnel"));
        browser
            .eval(
                "const days = document.activeElement;
                 days.value = '75';
                 days.dispatchEvent(new Event('input'));",
            )
            .await;
        browser
            .until("document.activeElement.getAttribute('aria-valuetext').includes('Panne · 8 min')")
            .await;
        browser.key("Escape", 27).await;
        browser.until(&format!("!{tooltip}")).await;

        browser
            .cdp("Emulation.setTouchEmulationEnabled", json!({"enabled": true}))
            .await;
        browser
            .cdp(
                "Input.dispatchTouchEvent",
                json!({"type": "touchStart", "touchPoints": [point]}),
            )
            .await;
        browser
            .cdp(
                "Input.dispatchTouchEvent",
                json!({"type": "touchEnd", "touchPoints": []}),
            )
            .await;
        browser
            .until(&format!("{tooltip}?.textContent.includes('11 décembre 2026')"))
            .await;
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn timeline_deep_link_and_archive_paging() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        browser
            .cdp(
                "Emulation.setTimezoneOverride",
                json!({"timezoneId": "America/New_York"}),
            )
            .await;
        browser.visit(&site.url("/p/exemple/incidents/lenteurs-api")).await;
        browser
            .until("document.querySelectorAll('.timeline-step').length === 3")
            .await;
        assert_eq!(
            browser
                .eval("return [...document.querySelectorAll('.timeline-step time')].map(el => el.dateTime);")
                .await,
            json!(["2026-12-11T09:35:00Z", "2026-12-11T09:18:00Z", "2026-12-11T09:02:00Z"])
        );
        let paths = site.fixture.paths();
        assert!(paths.contains(&"/p/exemple/incidents/lenteurs-api.json".to_owned()));
        assert!(!paths.contains(&"/p/exemple/summary.json".to_owned()));

        browser.visit(&site.url("/p/exemple/history")).await;
        browser
            .until("document.querySelectorAll('.day-heading').length === 3")
            .await;
        browser.eval("document.querySelector('#subscribe-link').click();").await;
        browser.until("document.querySelector('.status-banner')").await;
        browser
            .until(
                "scrollY > 0 && document.querySelector('#subscriptions').getBoundingClientRect().bottom <= innerHeight",
            )
            .await;
        browser.visit(&site.url("/p/exemple/history")).await;
        browser
            .until("document.querySelectorAll('.day-heading').length === 3")
            .await;
        assert_eq!(
            browser
                .eval("return document.querySelector('.page-section .event-card a').getAttribute('href');")
                .await,
            "/p/exemple/incidents/lenteurs-api",
            "an ongoing incident stays reachable from the history"
        );
        browser
            .eval(
                "document.querySelector('[name=from]').value = '2026-11-18';
             document.querySelector('[name=to]').value = '2026-11-30';
             document.querySelector('.history-filter button').click();",
            )
            .await;
        browser
            .until("document.querySelector('.archive-next') && location.search.includes('month=2026-11')")
            .await;
        assert_eq!(
            browser
                .eval("return [...document.querySelectorAll('.day-heading time')].map(el => el.dateTime);")
                .await,
            json!(["2026-11-25"])
        );
        browser.eval("document.querySelector('.archive-next').click();").await;
        browser
            .until("document.querySelector('.day-heading time')?.dateTime === '2026-11-19'")
            .await;
        let requests = site.fixture.paths();
        assert!(
            requests.iter().any(|request| {
                let Some(query) = request.strip_prefix("/p/exemple/incidents.json?") else {
                    return false;
                };
                let params: std::collections::HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
                params.get("month").is_some_and(|month| month == "2026-11")
                    && params.get("cursor").is_some_and(|cursor| cursor == SECOND_PAGE)
            }),
            "{requests:?}"
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('.archive-next') === null;")
                .await,
            true
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn public_copy_renders_as_text() {
    check(async |browser| {
        let mut fixture = Fixture::default();
        fixture.data["summary"]["page"]["name"] = json!(COPY);
        fixture.data["summary"]["page"]["description"] = json!(COPY);
        fixture.data["summary"]["status"]["description"] = json!(COPY);
        fixture.data["summary"]["incidents"][0]["incident_updates"][0]["body"] = json!(COPY);
        fixture.data["summary"]["components"][2]["description"] = json!(COPY);
        fixture.data["summary"]["page"]["logo_url"] = json!("//example.org/logo.svg");
        fixture.data["summary"]["page"]["favicon_url"] = json!("https://example.org/icon.png");
        fixture.data["summary"]["page"]["footer_links"] = json!([
            {"label": COPY, "url": "https://example.org/help"},
            {"label": "Unsafe link", "url": "javascript:void(0)"},
            {"label": "Ambiguous link", "url": "https://example.org@example.net/"}
        ]);
        let site = Site::start(fixture).await;
        browser.requests().await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.event-excerpt')").await;
        for selector in [
            "[data-brand]",
            ".status-line span",
            ".event-excerpt",
            ".footer-links a",
            "[data-component=api] .component-popover p",
        ] {
            let script = format!("return document.querySelector({}).textContent;", json!(selector));
            assert_eq!(browser.eval(&script).await, COPY, "{selector}");
        }
        assert_eq!(
            browser
                .eval("return document.querySelector('[data-public-canary]');")
                .await,
            json!(null)
        );
        assert_eq!(
            browser
                .eval("return [...document.querySelectorAll('.footer-links a')].map(a => a.href);")
                .await,
            json!(["https://example.org/help"])
        );
        assert!(browser
            .requests()
            .await
            .iter()
            .all(|url| !url.starts_with("https://example.org/")));
        browser.visit(&site.url("/p/exemple/incidents/lenteurs-api")).await;
        browser.until("document.querySelector('.timeline-step p')").await;
        assert_eq!(
            browser
                .eval("return document.querySelector('.timeline-step p').textContent;")
                .await,
            COPY
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('[data-public-canary]');")
                .await,
            json!(null)
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn summary_survives_history_failure() {
    check(async |browser| {
        let mut fixture = Fixture::with_history_status(503);
        fixture.data["summary"]["page"]["locale"] = json!("en");
        fixture.data["summary"]["status"]["description"] = json!("Degraded performance");
        let site = Site::start(fixture).await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.history-unavailable')").await;
        assert_eq!(
            browser
                .eval("return document.querySelector('.status-line').textContent;")
                .await,
            "Degraded performance"
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('#system-title').textContent;")
                .await,
            "System status"
        );
        assert_eq!(browser.eval("return document.documentElement.lang;").await, "en");
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.day-bar, .frozen, .unavailable').length;")
                .await,
            0
        );
        assert!(site.fixture.paths().iter().all(|path| !path.contains("/snapshot/")));
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn page_files_read_their_data_from_another_origin() {
    const ROBOTS: &str = "return document.querySelector('meta[name=\"robots\"]')?.content ?? null;";
    check(async |browser| {
        let frozen_at = "2026-12-11T09:45:00Z";
        let mut data = Fixture::with_snapshot(frozen_at);
        data.cross_origin = true;
        let data = Site::start(data).await;
        let mut summary = data.fixture.data["summary"].clone();
        summary["page"]["logo_url"] = json!(data.url(LOGO));
        data.fixture.publish_summary(summary);
        let files = Site::start(Fixture::page_files_for(&data.origin, Some("exemple"))).await;
        browser
            .cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": "Date.now = () => Date.parse('2026-12-12T08:45:00Z');" }),
            )
            .await;

        browser.visit(&files.url("/")).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        assert!(reads(&data, "/p/exemple/summary.json") > 0);
        assert!(reads(&data, "/p/exemple/history.json") > 0);
        browser
            .until("document.querySelector('.brand-mark img')?.naturalWidth === 1")
            .await;
        assert!(reads(&data, LOGO) > 0);
        assert!(!data.fixture.has_credentials("/p/exemple/summary.json"));
        assert_eq!(browser.eval(ROBOTS).await, json!(null), "a listed page stays indexable");
        assert_eq!(
            browser
                .eval("return document.querySelector('a[data-feed=\"rss\"]').href;")
                .await,
            data.url("/p/exemple/rss.xml")
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('#screen-link').getAttribute('href');")
                .await,
            "/history"
        );

        browser.visit(&files.url("/p/missing/")).await;
        browser.until("document.querySelector('.unavailable')").await;
        assert_eq!(browser.eval(ROBOTS).await, "noindex, nofollow");

        data.fixture.unlist();
        browser.visit(&files.url("/p/exemple/history?month=2026-11")).await;
        browser.until("document.querySelector('.archive-next')").await;
        assert!(reads(&data, "/p/exemple/incidents.json?month=2026-11") > 0);
        assert_eq!(browser.eval(ROBOTS).await, "noindex, nofollow");

        data.fixture.summary_fails(503);
        browser.visit(&files.url("/")).await;
        browser
            .until("document.querySelector('.frozen time') && document.querySelector('.status-banner')")
            .await;
        assert_eq!(
            browser
                .eval("return document.querySelector('.frozen time').dateTime;")
                .await,
            frozen_at
        );

        browser.visit(&files.url("/p/exemple/nowhere/else")).await;
        browser.until("document.querySelector('.unavailable')").await;
        assert_eq!(browser.eval(ROBOTS).await, "noindex, nofollow");

        let paths = files.fixture.paths();
        assert!(paths.iter().all(|path| !path.contains(".json")), "{paths:?}");
    })
    .await;
}

const LOOK: &str = "return (() => {
    const panel = document.querySelector('.system-panel');
    return {
        bars: panel.dataset.bars, layout: panel.dataset.layout,
        scheme: getComputedStyle(document.documentElement).colorScheme,
        canvas: getComputedStyle(document.body).backgroundColor,
        choice: document.querySelector('#theme-toggle') !== null,
        mention: document.querySelector('#powered-by') !== null,
        source: document.querySelector('#github-link') !== null,
    };
})();";

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn an_exported_page_follows_the_settings_of_the_server() {
    check(async |browser| {
        let mut data = Fixture::default();
        data.cross_origin = true;
        let data = Site::start(data).await;
        // The files are written once, before any of the settings below exist.
        let files = Site::start(Fixture::page_files_for(&data.origin, Some("exemple"))).await;
        browser
            .cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": MANUAL_CLOCK }),
            )
            .await;
        browser
            .cdp(
                "Emulation.setEmulatedMedia",
                json!({"features": [{"name": "prefers-color-scheme", "value": "light"}]}),
            )
            .await;
        browser.visit(&files.url("/")).await;
        browser.until("document.querySelector('.day-bar')").await;
        let default = json!({"bars": "solid", "layout": "legend", "scheme": "light", "canvas": "oklch(0.9875 0 0)", "choice": true, "mention": true, "source": true});
        assert_eq!(browser.eval(LOOK).await, default);
        let navigation = browser.eval("return performance.timeOrigin;").await;

        let summary = data.fixture.data["summary"].clone();
        let publish = |settings: serde_json::Value| {
            let mut summary = summary.clone();
            let page = summary["page"].as_object_mut().unwrap();
            page.extend(settings.as_object().unwrap().clone());
            data.fixture.publish_summary(summary);
        };
        for (settings, expected) in [
            (
                json!({"theme": "dark", "bar_style": "rounded", "layout": "cards", "powered_by": false, "github_link": false}),
                json!({"bars": "rounded", "layout": "cards", "scheme": "dark", "canvas": "oklch(0.1 0 0)", "choice": false, "mention": false, "source": false}),
            ),
            (
                json!({"theme": "light", "bar_style": "markers", "layout": "list"}),
                json!({"bars": "markers", "layout": "list", "scheme": "light", "canvas": "oklch(0.9875 0 0)", "choice": false, "mention": true, "source": true}),
            ),
            // A newer server: a setting and values that these page files do not know.
            (
                json!({"theme": "sepia", "bar_style": "hexagons", "layout": "grid", "future_setting": {"on": true}}),
                default,
            ),
        ] {
            publish(settings.clone());
            browser.eval("window.fixtureAdvance(60_000);").await;
            browser
                .until(&format!(
                    "document.querySelector('.system-panel')?.dataset.layout === {} &&
                     (document.querySelector('#theme-toggle') === null) === {}",
                    expected["layout"],
                    expected["choice"] == false
                ))
                .await;
            assert_eq!(browser.eval(LOOK).await, expected, "{settings}");
        }
        assert_eq!(browser.eval("return performance.timeOrigin;").await, navigation);
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn a_forced_theme_is_painted_before_the_data_on_the_next_visit() {
    check(async |browser| {
        let mut data = Fixture::with_held_summary();
        data.cross_origin = true;
        data.data["summary"]["page"]["theme"] = json!("dark");
        let data = Site::start(data).await;
        let files = Site::start(Fixture::page_files_for(&data.origin, None)).await;
        browser
            .cdp(
                "Emulation.setEmulatedMedia",
                json!({"features": [{"name": "prefers-color-scheme", "value": "light"}]}),
            )
            .await;
        let scheme = "return getComputedStyle(document.documentElement).colorScheme;";
        let waiting = "document.querySelector('.loading-card:not([hidden])')";

        browser.visit(&files.url("/p/exemple/")).await;
        browser.until(waiting).await;
        assert_eq!(
            browser.eval(scheme).await,
            "light",
            "the first visit knows no setting yet"
        );
        data.fixture.summary_gate.notify_one();
        browser.until("document.querySelector('.day-bar')").await;
        assert_eq!(browser.eval(scheme).await, "dark");

        browser.visit(&files.url("/p/exemple/?again")).await;
        browser.until(waiting).await;
        assert_eq!(browser.eval(scheme).await, "dark");
        assert_eq!(
            browser
                .eval("return document.querySelector('#theme-toggle') === null;")
                .await,
            true
        );
        data.fixture.summary_gate.notify_one();

        // Another page of the same host does not inherit the theme.
        browser.visit(&files.url("/p/other/")).await;
        browser.until("document.querySelector('.unavailable')").await;
        assert_eq!(browser.eval(scheme).await, "light");
        assert_eq!(
            browser
                .eval("return document.querySelector('#powered-by') === null;")
                .await,
            true,
            "no mention before the settings are known"
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn the_visitor_switches_an_automatic_theme() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        browser
            .cdp(
                "Emulation.setEmulatedMedia",
                json!({"features": [{"name": "prefers-color-scheme", "value": "dark"}]}),
            )
            .await;
        let toggle = "document.querySelector('#theme-toggle')";
        let state =
            format!("return [getComputedStyle(document.body).backgroundColor, {toggle}.getAttribute('aria-label')];");
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until(toggle).await;
        assert_eq!(
            browser.eval(&state).await,
            json!(["oklch(0.1 0 0)", "Passer au thème clair"])
        );
        browser.eval(&format!("{toggle}.click();")).await;
        assert_eq!(
            browser.eval(&state).await,
            json!(["oklch(0.9875 0 0)", "Passer au thème sombre"])
        );
        browser.visit(&site.url("/p/exemple/history")).await;
        browser.until(toggle).await;
        assert_eq!(
            browser.eval(&state).await,
            json!(["oklch(0.9875 0 0)", "Passer au thème sombre"])
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn a_narrow_window_shows_the_last_45_days_and_keeps_the_selected_day() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        let resize = async |width: u32| {
            browser
                .cdp(
                    "Emulation.setDeviceMetricsOverride",
                    json!({"width": width, "height": 850, "deviceScaleFactor": 1, "mobile": false}),
                )
                .await;
        };
        resize(1280).await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        let footer = "return document.querySelector('[data-component=api] .chart-footer').innerText;";
        assert!(browser.eval(footer).await.as_str().unwrap().contains("90 jours"));
        browser
            .eval(
                "const input = document.querySelector('[data-component=api] .day-input');
                 input.focus();
                 input.value = '75';
                 input.dispatchEvent(new Event('input'));",
            )
            .await;
        let selected = "return document.activeElement.getAttribute('aria-valuetext');";
        let day = browser.eval(selected).await;

        resize(390).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 180")
            .await;
        assert!(browser.eval(footer).await.as_str().unwrap().contains("45 jours"));
        assert_eq!(
            browser
                .eval("return [document.activeElement.max, document.activeElement.value];")
                .await,
            json!(["44", "30"])
        );
        assert_eq!(browser.eval(selected).await, day);
        browser.key("Home", 36).await;
        browser
            .until("document.querySelector('.day-tooltip:not([hidden])')?.textContent.includes('28 octobre 2026')")
            .await;

        resize(1280).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        assert_eq!(browser.eval("return document.activeElement.value;").await, "45");
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn loading_failure_and_frozen_copy_are_distinct() {
    check(async |browser| {
        let waiting = Site::start(Fixture::with_held_summary()).await;
        waiting.fixture.summary_fails(503);
        browser.visit(&waiting.url("/p/exemple/")).await;
        browser
            .until(
                "document.querySelector('.loading-card:not([hidden])') &&
             performance.getEntriesByName(location.origin + '/p/exemple/history.json').length === 1",
            )
            .await;
        let paths = waiting.fixture.paths();
        assert!(paths.contains(&"/p/exemple/history.json".to_owned()), "{paths:?}");
        waiting.fixture.summary_gate.notify_one();
        browser.until("document.querySelector('.unavailable button')").await;
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.frozen, .status-banner, .loading-card:not([hidden])').length;")
                .await,
            0
        );
        waiting.fixture.summary_fails(200);
        waiting.fixture.summary_gate.notify_one();
        browser
            .eval("document.querySelector('.unavailable button').click();")
            .await;
        browser.until("document.querySelector('.status-banner')").await;

        let frozen_at = "2026-12-11T09:45:00Z";
        let frozen = Site::start(Fixture::with_snapshot(frozen_at)).await;
        frozen.fixture.summary_fails(503);
        browser
            .cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": "Date.now = () => Date.parse('2026-12-12T08:45:00Z');"
                }),
            )
            .await;
        browser.visit(&frozen.url("/")).await;
        browser
            .until("document.querySelector('.frozen time') && document.querySelector('.status-banner')")
            .await;
        assert_eq!(
            browser
                .eval("return document.querySelector('.frozen time').dateTime;")
                .await,
            frozen_at
        );
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.unavailable, .loading-card:not([hidden]), .status-banner time').length;")
                .await,
            0
        );

        frozen.fixture.summary_fails(404);
        let before = frozen
            .fixture
            .paths()
            .iter()
            .filter(|path| path.contains("/snapshot/"))
            .count();
        browser.visit(&frozen.url("/?missing")).await;
        browser.until("document.querySelector('.unavailable')").await;
        let after = frozen
            .fixture
            .paths()
            .iter()
            .filter(|path| path.contains("/snapshot/"))
            .count();
        assert_eq!(before, after, "a 404 must never request the frozen copy");
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.frozen, .status-banner').length;")
                .await,
            0
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn frozen_copy_switches_to_unavailable_at_24_hours() {
    check(async |browser| {
        let site = Site::start(Fixture::with_snapshot("2026-12-11T09:45:00Z")).await;
        site.fixture.summary_fails(503);
        let clock_script = browser.cdp("Page.addScriptToEvaluateOnNewDocument", json!({
            "source": "window.fixtureNow = Date.parse('2026-12-12T09:44:59.600Z'); Date.now = () => window.fixtureNow;"
        })).await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.frozen')").await;
        let navigation = browser.eval("return performance.timeOrigin;").await;
        browser.eval("window.fixtureNow += 400;").await;
        browser.until("document.querySelector('.unavailable')").await;
        assert_eq!(browser.eval("return performance.timeOrigin;").await, navigation);
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.frozen, .status-banner, .system-panel').length;")
                .await,
            0
        );

        // A fresh visit at the exact boundary must also refuse the copy.
        browser
            .cdp(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({
                    "identifier": clock_script["identifier"],
                }),
            )
            .await;
        browser
            .cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": "Date.now = () => Date.parse('2026-12-12T09:45:00Z');"
                }),
            )
            .await;
        browser.visit(&site.url("/p/exemple/?expired")).await;
        browser.until("document.querySelector('.unavailable')").await;
        assert_eq!(
            browser.eval("return document.querySelector('.frozen') === null;").await,
            true
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn open_overview_follows_the_origin_without_reloading() {
    check(async |browser| {
        let frozen_at = "2026-12-11T09:45:00Z";
        let site = Site::start(Fixture::with_snapshot(frozen_at)).await;
        browser
            .cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": MANUAL_CLOCK }),
            )
            .await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser
            .until("document.querySelectorAll('.day-bar').length === 360")
            .await;
        let navigation = browser.eval("return performance.timeOrigin;").await;
        assert_eq!(browser.eval(&format!("return {ANNOUNCEMENT}.textContent;")).await, "");

        // The reader opened a component note, moved the keyboard onto a chart
        // and scrolled down to the components. The healthy group is folded.
        let anchor = browser
            .eval(
                "document.querySelector('[data-component=api] .component-info').open = true;
             const input = document.querySelector('[data-component=api] .day-input');
             input.focus();
             input.value = '42';
             input.dispatchEvent(new Event('input'));
             const row = document.querySelector('[data-component=application]');
             row.scrollIntoView({block: 'start'});
             scrollBy(0, -40);
             return row.getBoundingClientRect().top;",
            )
            .await;
        let anchor = anchor.as_f64().unwrap();

        let live = "/p/exemple/summary.json";
        let before = reads(&site, live);
        browser.eval("window.fixtureAdvance(59_999);").await;
        settle().await;
        assert_eq!(reads(&site, live), before, "no read before the CDN interval");

        let mut summary = site.fixture.data["summary"].clone();
        summary["components"][0]["updated_at"] = json!("2026-12-12T08:45:30Z");
        summary["status"] = json!({"indicator": "major", "description": "Panne partielle"});
        summary["incidents"].as_array_mut().unwrap().insert(
            0,
            json!({
                "id": "coupure-connexion",
                "name": "Connexions impossibles",
                "status": "investigating",
                "impact": "major",
                "created_at": "2026-12-12T08:44:00Z",
                "updated_at": "2026-12-12T08:44:00Z",
                "components": [{"id": "connexion", "name": "Connexion", "status": "major_outage"}],
                "incident_updates": [{
                    "id": "analyse-connexion",
                    "body": "Les connexions échouent. Nous analysons la cause.",
                    "status": "investigating",
                    "display_at": "2026-12-12T08:44:00Z",
                }],
            }),
        );
        site.fixture.publish_summary(summary);
        browser.eval("window.fixtureAdvance(1);").await;
        let new_incident = "document.querySelector('.event-card a[href=\"/p/exemple/incidents/coupure-connexion\"]')";
        browser.until(new_incident).await;
        assert_eq!(reads(&site, live), before + 1);
        assert_eq!(browser.eval("return performance.timeOrigin;").await, navigation);
        assert_eq!(
            browser
                .eval("return document.querySelector('.status-line').textContent;")
                .await,
            "Panne partielle"
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('.status-banner time').dateTime;")
                .await,
            "2026-12-12T08:45:30Z"
        );
        assert_eq!(
            browser
                .eval("return [...document.querySelectorAll('.component-group')].map(group => group.open);")
                .await,
            json!([true, false])
        );
        assert_eq!(
            browser
                .eval("return document.querySelector('[data-component=api] .component-info').open;")
                .await,
            true
        );
        assert_eq!(
            browser
                .eval(
                    "const active = document.activeElement;
                 return active.matches('[data-component=api] .day-input') && active.value;"
                )
                .await,
            "42"
        );
        let moved = browser
            .eval("return document.querySelector('[data-component=application]').getBoundingClientRect().top;")
            .await;
        assert!(
            (moved.as_f64().unwrap() - anchor).abs() < 2.0,
            "reading position moved from {anchor} to {moved}"
        );
        let announced = browser.eval(&format!("return {ANNOUNCEMENT}.textContent;")).await;
        assert!(announced.as_str().unwrap().contains("Panne partielle"), "{announced}");

        // An identical cycle neither rebuilds the view nor repeats the news.
        browser
            .eval(&format!(
                "window.fixtureMutations = 0;
             const observer = new MutationObserver((records) => {{ window.fixtureMutations += records.length; }});
             observer.observe(document.querySelector('#view'), {{childList: true, subtree: true}});
             observer.observe({ANNOUNCEMENT}, {{childList: true, characterData: true, subtree: true}});
             window.fixtureAdvance(60_000);"
            ))
            .await;
        browser
            .until("performance.getEntriesByName(location.origin + '/p/exemple/summary.json').length === 3")
            .await;
        settle().await;
        assert_eq!(browser.eval("return window.fixtureMutations;").await, 0);

        // A failing origin falls back to the pinned frozen copy and says so.
        site.fixture.summary_fails(503);
        browser.eval("window.fixtureAdvance(60_000);").await;
        browser
            .until("document.querySelector('.frozen time') && document.querySelector('.status-banner')")
            .await;
        assert!(site
            .fixture
            .paths()
            .contains(&"/p/exemple/snapshot/00000000-0000-4000-8000-000000000001/summary.json".to_owned()));
        assert_eq!(
            browser
                .eval("return document.querySelector('.frozen time').dateTime;")
                .await,
            frozen_at
        );
        assert_eq!(browser.eval(&format!("return Boolean({new_incident});")).await, false);
        let announced = browser.eval(&format!("return {ANNOUNCEMENT}.textContent;")).await;
        assert!(announced.as_str().unwrap().contains("Copie de secours"), "{announced}");

        // The origin answers again: live data returns and the mention goes.
        site.fixture.summary_fails(200);
        browser.eval("window.fixtureAdvance(60_000);").await;
        browser
            .until(&format!("{new_incident} && !document.querySelector('.frozen')"))
            .await;
        let announced = browser.eval(&format!("return {ANNOUNCEMENT}.textContent;")).await;
        let announced = announced.as_str().unwrap();
        assert!(
            announced.contains("Panne partielle") && !announced.contains("Copie de secours"),
            "{announced}"
        );

        // Missing pages and rate limits pass through without the frozen copy.
        for status in [404, 429] {
            let snapshots = || {
                site.fixture
                    .paths()
                    .iter()
                    .filter(|path| path.contains("/snapshot/"))
                    .count()
            };
            let before = snapshots();
            site.fixture.summary_fails(status);
            browser.eval("window.fixtureAdvance(60_000);").await;
            browser.until("document.querySelector('.unavailable')").await;
            assert_eq!(snapshots(), before, "HTTP {status} must not request the frozen copy");
            assert_eq!(
                browser
                    .eval("return document.querySelectorAll('.frozen, .status-banner').length;")
                    .await,
                0
            );
            site.fixture.summary_fails(200);
            browser.eval("window.fixtureAdvance(60_000);").await;
            browser
                .until(&format!("{new_incident} && !document.querySelector('.unavailable')"))
                .await;
        }
        assert_eq!(browser.eval("return performance.timeOrigin;").await, navigation);
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn hidden_tabs_do_not_refresh() {
    check(async |browser| {
        let site = Site::start(Fixture::default()).await;
        browser
            .cdp("Page.addScriptToEvaluateOnNewDocument", json!({ "source": MANUAL_CLOCK }))
            .await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.status-banner')").await;
        let live = "/p/exemple/summary.json";
        let reads_of = |count: usize| {
            format!("performance.getEntriesByName(location.origin + '{live}').length === {count}")
        };
        browser.until(&reads_of(1)).await;

        browser.eval("window.fixtureVisible(false); window.fixtureAdvance(180_000);").await;
        settle().await;
        assert_eq!(reads(&site, live), 1, "a hidden tab must not refresh");

        // Back in view after more than a minute: read at once.
        browser.eval("window.fixtureVisible(true);").await;
        browser.until(&reads_of(2)).await;

        // Back in view sooner: wait for the rest of the minute.
        browser
            .eval("window.fixtureVisible(false); window.fixtureAdvance(30_000); window.fixtureVisible(true);")
            .await;
        settle().await;
        assert_eq!(reads(&site, live), 2, "the last read is less than a minute old");
        browser.eval("window.fixtureAdvance(30_000);").await;
        browser.until(&reads_of(3)).await;

        // An event timeline refreshes its own document only.
        browser.visit(&site.url("/p/exemple/incidents/lenteurs-api")).await;
        browser.until("document.querySelector('.timeline-step')").await;
        browser.eval("window.fixtureAdvance(60_000);").await;
        browser
            .until("performance.getEntriesByName(location.origin + '/p/exemple/incidents/lenteurs-api.json').length === 2")
            .await;
        assert_eq!(
            browser
                .eval("return performance.getEntriesByType('resource').filter(entry => entry.name.endsWith('/summary.json')).length;")
                .await,
            0
        );
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn mobile_dark_and_zoom_have_no_horizontal_overflow() {
    check(async |browser| {
        let mut fixture = Fixture::default();
        let long_name = "UnbrokenPublicName".repeat(12);
        fixture.data["summary"]["incidents"][0]["name"] = json!(long_name);
        fixture.data["summary"]["page"]["name"] = json!(long_name);
        fixture.data["summary"]["components"][1]["name"] = json!(long_name);
        let site = Site::start(fixture).await;
        let no_overflow = "return document.documentElement.scrollWidth <= document.documentElement.clientWidth;";
        browser
            .cdp(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": 390, "height": 850, "deviceScaleFactor": 1, "mobile": true
                }),
            )
            .await;
        browser.visit(&site.url("/p/exemple/")).await;
        browser.until("document.querySelector('.day-input')").await;
        assert_eq!(browser.eval("return innerWidth;").await, 390);
        assert_eq!(browser.eval(no_overflow).await, true);

        browser
            .cdp(
                "Emulation.setEmulatedMedia",
                json!({
                    "features": [{"name": "prefers-color-scheme", "value": "dark"}]
                }),
            )
            .await;
        browser
            .cdp(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": 320, "height": 850, "deviceScaleFactor": 4, "mobile": false
                }),
            )
            .await;
        browser.eval("document.documentElement.style.fontSize = '200%';").await;
        browser.eval("document.querySelector('.day-input').focus();").await;
        browser
            .until("document.querySelector('.day-tooltip:not([hidden])')")
            .await;
        assert_eq!(
            browser
                .eval("return getComputedStyle(document.documentElement).colorScheme;")
                .await,
            "dark"
        );
        assert_eq!(
            browser.eval(no_overflow).await,
            true,
            "summary at a reflow viewport with enlarged text"
        );
        browser
            .eval("document.querySelector('.component-info').open = true;")
            .await;
        assert_eq!(browser.eval(no_overflow).await, true, "open component information");
        for path in ["/history", "/incidents/lenteurs-api"] {
            browser.visit(&site.url(&format!("/p/exemple{path}"))).await;
            browser.until("document.querySelector('.timeline-step')").await;
            browser.eval("document.documentElement.style.fontSize = '200%';").await;
            assert_eq!(browser.eval(no_overflow).await, true, "overflow on {path}");
        }
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn widget_fetches_only_small_state() {
    check(async |browser| {
        for (id, payload) in [
            ("produit", include_str!("../../docs/mockups/status/data/group.json")),
            ("api", include_str!("../../docs/mockups/status/data/component.json")),
        ] {
            let label = json!(COPY);
            let mut embed: serde_json::Value = serde_json::from_str(payload).unwrap();
            embed["label"] = label.clone();
            let site = Site::start(Fixture::with_embed(id, embed)).await;
            browser.visit(&site.url("/seed")).await;
            browser.eval("document.cookie = 'fixture=present; Path=/';").await;
            browser.requests().await;
            browser.visit(&site.url("/embed")).await;
            browser
                .until(&format!(
                    "document.querySelector('[data-widget-label]')?.textContent === {label}"
                ))
                .await;
            let json_url = site.url(&format!("/p/exemple/components/{id}.json"));
            let requests = browser.requests().await;
            let allowed = [
                site.url("/embed"),
                site.url("/public-status/widget.js"),
                site.url("/favicon.ico"),
                json_url.clone(),
            ];
            assert!(requests.iter().all(|url| allowed.contains(url)), "{requests:?}");
            assert_eq!(requests.iter().filter(|url| **url == json_url).count(), 1);
            assert!(site.fixture.has_credentials("/embed"));
            assert!(!site
                .fixture
                .has_credentials(&format!("/p/exemple/components/{id}.json")));
            assert_eq!(
                browser
                    .eval("return document.querySelector('[data-status-widget]').href;")
                    .await,
                site.url("/p/exemple/")
            );
            assert_eq!(
                browser
                    .eval("return document.querySelector('[data-public-canary]');")
                    .await,
                json!(null)
            );
        }
    })
    .await;
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn binary_serves_the_rendered_status_page() {
    check(async |browser| {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use std::fs;
        use std::io::Write;
        use std::net::{Ipv4Addr, TcpListener};
        use std::os::unix::fs::OpenOptionsExt;
        use std::process::{Child, Command};
        use std::time::{Duration, Instant};
        use twt_status::{clock, store::Store};

        struct Binary(Child);
        impl Drop for Binary {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let store = Store::open(&data).await.unwrap();
        store.write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (1, 1, 'example', 'published', 'public', 'Example Services',
                         'Live availability for our services.', 'en', '[]');
                 INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval,
                    retry_interval, max_retries, timeout, resend_interval, upside_down, expiry_notification)
                 VALUES (1, 1, 'Synthetic probe A', 0, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0),
                        (2, 1, 'Synthetic probe B', 0, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0),
                        (3, 1, 'Synthetic probe C', 0, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0);
                 INSERT INTO page_group (id, org_id, page_id, name, description, position)
                 VALUES (1, 1, 1, 'Core services', '', 0);
                 INSERT INTO page_component (id, org_id, page_id, monitor_id, group_id, name, position, published, operator_override)
                 VALUES (1, 1, 1, 1, 1, 'Public API', 0, 1, 'degraded_performance'),
                        (2, 1, 1, 2, 1, 'Dashboard', 1, 1, 'operational'),
                        (3, 1, 1, 3, NULL, 'Documentation', 1, 1, 'operational');
                 INSERT INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
                 VALUES (1, 1, 1, 'Elevated API latency', 'minor', 'investigating', 0, unixepoch()-900, unixepoch()-900, unixepoch()-900);
                 INSERT INTO incident_component (org_id, page_id, incident_id, component_id) VALUES (1, 1, 1, 1);
                 INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, 1, 'investigating', 'We are investigating slower API responses.',
                         'We are investigating slower API responses.', unixepoch()-900);",
            )?;
            let today = clock::day_start(clock::now());
            for monitor in 1..=3 {
                for day in 0..90 {
                    let down = i64::from(monitor == 1 && day % 17 == 0) * 4;
                    tx.execute(
                        "INSERT INTO stat_daily (org_id, monitor_id, timestamp, up, down) VALUES (1, ?1, ?2, ?3, ?4)",
                        rusqlite::params![monitor, today - day * clock::DAY, 1440 - down, down],
                    )?;
                }
            }
            Ok(())
        }).await.unwrap();
        drop(store);

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let origin = format!("http://{address}");
        let key = dir.path().join("key");
        fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&key).unwrap()
            .write_all(&[7; 32]).unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, json!({
            "listen": address, "data_dir": data, "public_url": "https://status.example.com",
            "public_origin": origin, "secret_key_file": key,
        }).to_string()).unwrap();
        let mut process = Binary(Command::new(env!("CARGO_BIN_EXE_twt-status"))
            .args(["server", "--settings"]).arg(&settings).spawn().unwrap());
        let tls = twt_status::probe::tls::verified_client_config(None).unwrap();
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .build()
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let health = format!("{origin}/healthz");
        while !client.get(&health).send().await.is_ok_and(|response| response.status().is_success()) {
            assert!(process.0.try_wait().unwrap().is_none(), "twt-status exited at startup");
            assert!(Instant::now() < deadline, "twt-status did not start");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let captures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/phase3-captures");
        fs::create_dir_all(&captures).unwrap();
        // Three components, with the last 45 days on a narrow window.
        for (width, height, bars) in [(390, 844, 135), (1280, 960, 270)] {
            browser.cdp("Emulation.setDeviceMetricsOverride", json!({
                "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false,
            })).await;
            browser.visit(&format!("{origin}/p/example/")).await;
            browser.until(&format!(
                "document.title.includes('Example Services') && document.querySelectorAll('.day-bar').length === {bars}"
            )).await;
            browser.until("document.fonts.check('16px \"Hanken Grotesk\"') && document.fonts.size > 0").await;
            assert_eq!(browser.eval("return document.querySelector('#powered-by').innerText;").await, "TWT Status · Powered by TWT Cloud");
            assert_eq!(browser.eval("return document.documentElement.scrollWidth <= innerWidth;").await, true);
            let capture = browser.cdp("Page.captureScreenshot", json!({"format":"png","fromSurface":true})).await;
            let bytes = STANDARD.decode(capture["data"].as_str().unwrap()).unwrap();
            fs::write(captures.join(format!("public-status-{width}.png")), bytes).unwrap();
        }
    }).await;
}
