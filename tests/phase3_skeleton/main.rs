mod browser;
mod fixture;

use browser::{Browser, BROWSER_SLOT};
use fixture::{Fixture, Site, COPY, SECOND_PAGE};
use serde_json::json;

async fn check(test: impl AsyncFnOnce(&Browser)) {
    let _slot = BROWSER_SLOT.lock().await;
    if let Some(browser) = Browser::start().await {
        test(&browser).await;
        browser.close().await;
    }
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
                    "return [...document.querySelector('#view').children].map(el => el.classList[1] ?? el.className);"
                )
                .await,
            json!(["status-banner", "page-section", "page-section", "system-panel"])
        );
        assert_eq!(
            browser
                .eval("return document.querySelectorAll('.component-group[open]').length;")
                .await,
            2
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
            "Panne",
            "Temps de réponse élevés sur l’API",
        ] {
            assert!(text.contains(expected), "{text}");
        }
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
        use status_page::{clock, store::Store};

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
        let mut process = Binary(Command::new(env!("CARGO_BIN_EXE_status-page"))
            .args(["server", "--settings"]).arg(&settings).spawn().unwrap());
        let tls = status_page::probe::tls::verified_client_config(None).unwrap();
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .build()
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let health = format!("{origin}/healthz");
        while !client.get(&health).send().await.is_ok_and(|response| response.status().is_success()) {
            assert!(process.0.try_wait().unwrap().is_none(), "status-page exited at startup");
            assert!(Instant::now() < deadline, "status-page did not start");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let captures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/phase3-captures");
        fs::create_dir_all(&captures).unwrap();
        for (width, height) in [(390, 844), (1280, 960)] {
            browser.cdp("Emulation.setDeviceMetricsOverride", json!({
                "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false,
            })).await;
            browser.visit(&format!("{origin}/p/example/")).await;
            browser.until("document.title.includes('Example Services') && document.querySelectorAll('.day-bar').length >= 270").await;
            assert_eq!(browser.eval("return document.documentElement.scrollWidth <= innerWidth;").await, true);
            let capture = browser.cdp("Page.captureScreenshot", json!({"format":"png","fromSurface":true})).await;
            let bytes = STANDARD.decode(capture["data"].as_str().unwrap()).unwrap();
            fs::write(captures.join(format!("public-status-{width}.png")), bytes).unwrap();
        }
    }).await;
}
