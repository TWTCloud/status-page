use super::{eventually, TcpListener, EMAIL, PASSWORD};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};

#[path = "../phase3_skeleton/browser.rs"]
mod webdriver;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn screenshot(browser: &webdriver::Browser, name: &str) {
    let Some(directory) = std::env::var_os("STATUS_PAGE_SCREENSHOTS") else {
        return;
    };
    let directory = Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    let result = browser.cdp("Page.captureScreenshot", json!({"format":"png"})).await;
    std::fs::write(
        directory.join(name),
        STANDARD.decode(result["data"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
#[cfg_attr(not(target_os = "linux"), ignore = "browser acceptance runs on the Linux runner")]
async fn browser_acceptance_en_fr() {
    let _slot = webdriver::BROWSER_SLOT.lock().await;
    let Some(browser) = webdriver::Browser::start().await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let address = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let origin = format!("http://{address}");
    std::fs::write(
        &settings,
        json!({
            "listen":address, "public_url":origin, "data_dir":dir.path().join("data"),
            "secret_key_file":dir.path().join("data").join("instance.key"),
        })
        .to_string(),
    )
    .unwrap();
    let mut password_file = tempfile::NamedTempFile::new_in(&dir).unwrap();
    writeln!(password_file, "{PASSWORD}").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_status-page"))
        .args(["create-admin", "--email", EMAIL, "--password-file"])
        .arg(password_file.path())
        .arg("--settings")
        .arg(&settings)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "create-admin failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut import_file = tempfile::NamedTempFile::new_in(&dir).unwrap();
    write!(
        import_file,
        "{}",
        json!({"monitors":[
            {"name":"Example heartbeat","kind":{"type":"push"},"token":format!("sp_{}", "z".repeat(43))}
        ]})
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_status-page"))
        .arg("import")
        .arg(import_file.path())
        .arg("--settings")
        .arg(&settings)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success());
    let _server = Server(
        Command::new(env!("CARGO_BIN_EXE_status-page"))
            .arg("server")
            .arg("--settings")
            .arg(&settings)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let tls = status_page::probe::tls::verified_client_config(None).unwrap();
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .build()
        .unwrap();
    eventually(async || {
        client
            .get(format!("{origin}/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
    })
    .await;

    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":1280,"height":920,"deviceScaleFactor":1,"mobile":false}),
        )
        .await;
    browser
        .cdp(
            "Emulation.setEmulatedMedia",
            json!({"features":[{"name":"prefers-color-scheme","value":"light"}]}),
        )
        .await;
    browser.visit(&format!("{origin}/app/sign-in")).await;
    browser
        .until("document.documentElement.lang === 'en' && Boolean(document.querySelector('#email'))")
        .await;
    screenshot(&browser, "connexion-1280.png").await;

    let script = format!(
        "document.querySelector('#email').value = {}; document.querySelector('#password').value = {}; document.querySelector('#email').focus();",
        json!(EMAIL), json!(PASSWORD)
    );
    browser.eval(&script).await;
    browser.key("Tab", 9).await;
    browser.until("document.activeElement.id === 'password'").await;
    let button = browser
        .eval("const rect = document.querySelector('form button[type=submit]').getBoundingClientRect(); return {x:rect.x + rect.width/2,y:rect.y + rect.height/2};")
        .await;
    browser
        .cdp("Emulation.setScriptExecutionDisabled", json!({"value":true}))
        .await;
    for event in ["mousePressed", "mouseReleased"] {
        browser
            .cdp(
                "Input.dispatchMouseEvent",
                json!({"type":event,"x":button["x"],"y":button["y"],"button":"left","clickCount":1}),
            )
            .await;
    }
    let chooser = format!("{origin}/app/organisations");
    eventually(async || {
        let history = browser.cdp("Page.getNavigationHistory", json!({})).await;
        let current = history["currentIndex"].as_u64().unwrap() as usize;
        history["entries"][current]["url"] == chooser
    })
    .await;
    browser
        .cdp("Emulation.setScriptExecutionDisabled", json!({"value":false}))
        .await;
    browser.visit(&format!("{origin}/app/o/default/monitors")).await;
    browser.until("document.documentElement.lang === 'en' && document.querySelector('#monitor-dashboard')?.textContent.includes('Example heartbeat')").await;
    screenshot(&browser, "sondes-1280.png").await;
    browser.visit(&format!("{origin}/app/account")).await;
    browser.eval("document.querySelector('#language').value = 'fr'; document.querySelector('#language').form.requestSubmit();").await;
    browser.until("document.documentElement.lang === 'fr'").await;
    browser.visit(&format!("{origin}/app/o/default/settings")).await;
    browser.eval("const name = document.querySelector('#content [name=name]'); name.value = 'Atelier'; name.form.requestSubmit();").await;
    browser
        .until("document.querySelector('.org-link strong')?.textContent === 'Atelier'")
        .await;
    browser
        .eval("htmx.ajax('GET', '/app/o/default/monitors/999999', {swap: 'none'});")
        .await;
    browser
        .until("document.querySelector('[data-request-problem]')?.textContent.startsWith('La demande a échoué')")
        .await;

    browser
        .cdp(
            "Emulation.setEmulatedMedia",
            json!({"features":[{"name":"prefers-color-scheme","value":"dark"}]}),
        )
        .await;
    browser
        .cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":390,"height":844,"deviceScaleFactor":1,"mobile":false}),
        )
        .await;
    browser.visit(&format!("{origin}/app/o/default/monitors")).await;
    browser
        .until("document.documentElement.lang === 'fr' && Boolean(document.querySelector('#monitor-dashboard'))")
        .await;
    assert_eq!(
        browser
            .eval("return getComputedStyle(document.documentElement).colorScheme;")
            .await,
        Value::String("dark".into())
    );
    assert_eq!(
        browser
            .eval("return document.documentElement.scrollWidth <= innerWidth;")
            .await,
        true
    );
    for url in browser.requests().await {
        assert!(
            url.starts_with(&origin) || url.starts_with("data:"),
            "unexpected external browser request"
        );
    }
    browser.close().await;
}
