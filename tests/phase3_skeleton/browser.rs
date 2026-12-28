use reqwest::{Client, Method};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::time::sleep;

pub static BROWSER_SLOT: Mutex<()> = Mutex::const_new(());

struct Driver(Child);

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Browser {
    client: Client,
    base: String,
    session: String,
    _driver: Driver,
}

impl Browser {
    pub async fn start() -> Option<Self> {
        let configured = std::env::var_os("CHROMEWEBDRIVER");
        if configured.is_none() && std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
            eprintln!("Browser checks run on the GitHub runner or with CHROMEWEBDRIVER set.");
            return None;
        }
        let executable = configured
            .map(|dir| PathBuf::from(dir).join("chromedriver"))
            .unwrap_or_else(|| PathBuf::from("chromedriver"));
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let mut driver = Driver(
            Command::new(executable)
                .arg(format!("--port={port}"))
                .stdout(Stdio::null())
                .spawn()
                .expect("start the runner's ChromeDriver"),
        );
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let client = Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(driver.0.try_wait().unwrap().is_none(), "ChromeDriver exited");
            if client
                .get(format!("{base}/status"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            assert!(Instant::now() < deadline, "ChromeDriver did not start");
            sleep(Duration::from_millis(25)).await;
        }

        let capabilities = json!({
            "capabilities": { "alwaysMatch": {
                "browserName": "chrome",
                "goog:loggingPrefs": { "performance": "ALL" },
                "goog:chromeOptions": { "args": [
                    "--headless", "--no-sandbox", "--disable-dev-shm-usage",
                    "--disable-background-networking", "--no-first-run",
                    "--window-size=1280,920", "--lang=en-US"
                ] }
            } }
        });
        // Opening a session waits for Chrome to start, which on a busy CI runner
        // can take longer than the 20 s allowed to later commands.
        let session = format!("{base}/session");
        let value = request(
            &client,
            Method::POST,
            &session,
            Some(capabilities),
            Some(Duration::from_secs(60)),
        )
        .await;
        let session = value["sessionId"].as_str().expect("WebDriver session id").to_owned();
        Some(Self {
            client,
            base,
            session,
            _driver: driver,
        })
    }

    async fn command(&self, method: Method, route: &str, body: Option<Value>) -> Value {
        let url = format!("{}/session/{}{}", self.base, self.session, route);
        request(&self.client, method, &url, body, None).await
    }

    pub async fn visit(&self, url: &str) {
        self.command(Method::POST, "/url", Some(json!({ "url": url }))).await;
    }

    pub async fn eval(&self, script: &str) -> Value {
        self.command(
            Method::POST,
            "/execute/sync",
            Some(json!({ "script": script, "args": [] })),
        )
        .await
    }

    pub async fn until(&self, condition: &str) {
        let script = format!("return Boolean({condition});");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if self.eval(&script).await == true {
                return;
            }
            assert!(Instant::now() < deadline, "Condition did not become true: {condition}");
            sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn cdp(&self, command: &str, params: Value) -> Value {
        self.command(
            Method::POST,
            "/goog/cdp/execute",
            Some(json!({ "cmd": command, "params": params })),
        )
        .await
    }

    pub async fn key(&self, key: &str, code: u16) {
        for phase in ["keyDown", "keyUp"] {
            let mut event = json!({ "type": phase, "key": key, "code": key, "windowsVirtualKeyCode": code });
            // Chrome activates the focused control only on a press that carries Enter's text.
            if key == "Enter" && phase == "keyDown" {
                event["text"] = json!("\r");
            }
            self.cdp("Input.dispatchKeyEvent", event).await;
        }
    }

    pub async fn requests(&self) -> Vec<String> {
        self.command(Method::POST, "/se/log", Some(json!({ "type": "performance" })))
            .await
            .as_array()
            .expect("performance log")
            .iter()
            .filter_map(|entry| {
                let message: Value = serde_json::from_str(entry["message"].as_str()?).ok()?;
                (message["message"]["method"] == "Network.requestWillBeSent")
                    .then(|| {
                        message["message"]["params"]["request"]["url"]
                            .as_str()
                            .map(str::to_owned)
                    })
                    .flatten()
            })
            .collect()
    }

    pub async fn close(self) {
        self.command(Method::DELETE, "", None).await;
    }
}

async fn request(client: &Client, method: Method, url: &str, body: Option<Value>, timeout: Option<Duration>) -> Value {
    let mut request = client.request(method.clone(), url);
    if let Some(timeout) = timeout {
        request = request.timeout(timeout);
    }
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.expect("WebDriver request");
    let status = response.status();
    let body = response.text().await.expect("WebDriver response body");
    assert!(status.is_success(), "{method} {url}: {status} {body}");
    serde_json::from_str::<Value>(&body).expect("WebDriver response JSON")["value"].clone()
}
