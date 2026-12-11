//! `serve`: a small read-only HTTP/1.1 server for the public JSON files and,
//! optionally, the static page. It never touches the database. TLS and
//! public exposure belong to the reverse proxy or tunnel in front of it.
//!
//! Plain std networking keeps it bounded and dependency-free: a fixed pool
//! of workers, socket timeouts, an 8 KiB request limit, no request body,
//! `Connection: close` on every response.

use crate::clock;
use crate::config::{valid_host, Config};
use crate::error::{fail, Context, Result};
use crate::files;
use crate::publish::{current_name, history_name};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const REQUEST_LIMIT: usize = 8192;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const PAGE_FILES_LIMIT: usize = 256;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
pub const PAGE_CURRENT: &str = "/api/v1/status.json";
pub const PAGE_HISTORY: &str = "/api/v1/history.json";

const CURRENT_CACHE: &str = "public, max-age=0, must-revalidate";
const CURRENT_CDN_CACHE: &str = "public, max-age=60, stale-if-error=300";
const HISTORY_CACHE: &str = "public, max-age=300, must-revalidate";
const HISTORY_CDN_CACHE: &str = "public, max-age=300, stale-if-error=600";
const PAGE_CSP: &str = "default-src 'self'; connect-src 'self' https:; img-src 'self' data:; \
                        style-src 'self'; font-src 'self'; script-src 'self'; base-uri 'none'; \
                        form-action 'none'; frame-ancestors 'none'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Current,
    History,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        _ => "Service Unavailable",
    }
}

fn error(status: u16) -> Response {
    let code = match status {
        404 => "not_found",
        405 => "method_not_allowed",
        400 | 431 => "bad_request",
        _ => "status_temporarily_unavailable",
    };
    let mut headers = vec![
        ("Content-Type", "application/json; charset=utf-8".to_owned()),
        ("Cache-Control", "no-store".to_owned()),
        ("X-Content-Type-Options", "nosniff".to_owned()),
    ];
    if status == 405 {
        headers.push(("Allow", "GET, HEAD".to_owned()));
    }
    Response {
        status,
        headers,
        body: format!("{{\"error\":\"{code}\"}}").into_bytes(),
    }
}

struct PageFile {
    path: PathBuf,
    content_type: &'static str,
}

struct Page {
    hosts: HashMap<String, String>,
    files: HashMap<String, PageFile>,
}

pub struct Routes {
    public_dir: PathBuf,
    stale_after: i64,
    origins: HashMap<String, Option<String>>,
    page: Option<Page>,
}

fn content_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

/// Index of the page directory, built once at start: only regular files
/// with a known type and plain names; links and dot files are skipped, so
/// a request can never name anything outside this list.
fn index_page(root: &Path) -> Result<HashMap<String, PageFile>> {
    let info = fs::symlink_metadata(root).or_code("missing page directory")?;
    if !info.is_dir() || info.mode() & 0o022 != 0 {
        return fail("unsafe page directory");
    }
    let mut files = HashMap::new();
    let mut pending = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = pending.pop() {
        for item in fs::read_dir(&dir).or_code("unreadable page directory")? {
            let item = item.or_code("unreadable page directory")?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)) {
                continue;
            }
            let meta = fs::symlink_metadata(item.path()).or_code("unreadable page directory")?;
            let url = format!("{prefix}/{name}");
            if meta.is_dir() && depth < 4 {
                pending.push((item.path(), url, depth + 1));
            } else if meta.is_file() && meta.len() <= FILE_LIMIT {
                if let Some(content_type) = content_type(&name) {
                    files.insert(
                        url,
                        PageFile {
                            path: item.path(),
                            content_type,
                        },
                    );
                }
            }
            if files.len() > PAGE_FILES_LIMIT {
                return fail("too many page files");
            }
        }
    }
    if !files.contains_key("/index.html") {
        return fail("page index.html missing");
    }
    Ok(files)
}

fn host_name(header: Option<&str>) -> Option<String> {
    let value = header?.trim().to_ascii_lowercase();
    let host = match value.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|c| c.is_ascii_digit()) => host.to_owned(),
        _ => value,
    };
    valid_host(&host).then_some(host)
}

impl Routes {
    pub fn new(config: &Config) -> Result<Routes> {
        let page = match &config.serve.page {
            Some(page) => Some(Page {
                hosts: page.hosts.clone().into_iter().collect(),
                files: index_page(&page.dir)?,
            }),
            None => None,
        };
        Ok(Routes {
            public_dir: config.public_dir.clone(),
            stale_after: config.stale_after_seconds,
            origins: config
                .tenants
                .iter()
                .map(|t| (t.slug.clone(), t.origin.clone()))
                .collect(),
            page,
        })
    }

    pub fn respond(&self, method: &str, target: &str, host: Option<&str>, now: i64) -> Response {
        if method != "GET" && method != "HEAD" {
            return error(405);
        }
        if target.contains('?') {
            return error(400);
        }
        let page_tenant = self
            .page
            .as_ref()
            .and_then(|page| page.hosts.get(&host_name(host)?).map(|slug| (page, slug)));
        if let Some((page, slug)) = page_tenant {
            return match target {
                PAGE_CURRENT => self.json(slug, Kind::Current, None, now),
                PAGE_HISTORY => self.json(slug, Kind::History, None, now),
                "/" => static_file(&page.files["/index.html"]),
                _ => page.files.get(target).map_or_else(|| error(404), static_file),
            };
        }
        let Some(name) = target.strip_prefix('/') else {
            return error(404);
        };
        let (slug, kind) = match (name.strip_suffix("-history.json"), name.strip_suffix(".json")) {
            (Some(slug), _) => (slug, Kind::History),
            (None, Some(slug)) => (slug, Kind::Current),
            _ => return error(404),
        };
        match self.origins.get(slug) {
            Some(origin) => self.json(slug, kind, origin.as_deref(), now),
            None => error(404),
        }
    }

    fn json(&self, slug: &str, kind: Kind, origin: Option<&str>, now: i64) -> Response {
        let name = match kind {
            Kind::Current => current_name(slug),
            Kind::History => history_name(slug),
        };
        let Ok(body) = files::read_public(&self.public_dir.join(name), FILE_LIMIT) else {
            return error(503);
        };
        let Ok(document) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return error(503);
        };
        if document.get("tenant").and_then(|t| t.as_str()) != Some(slug) {
            return error(503);
        }
        if kind == Kind::Current {
            let collected = document
                .get("collectedAt")
                .and_then(|v| v.as_str())
                .and_then(clock::parse_stamp);
            // A stale document is an error: the CDN then serves its own copy
            // under stale-if-error instead of caching an old state as new.
            if !collected.is_some_and(|t| (-30..=self.stale_after).contains(&(now - t))) {
                return error(503);
            }
        }
        let (browser, cdn) = match kind {
            Kind::Current => (CURRENT_CACHE, CURRENT_CDN_CACHE),
            Kind::History => (HISTORY_CACHE, HISTORY_CDN_CACHE),
        };
        let mut headers = vec![
            ("Content-Type", "application/json; charset=utf-8".to_owned()),
            ("Cache-Control", browser.to_owned()),
            ("Cloudflare-CDN-Cache-Control", cdn.to_owned()),
            ("X-Content-Type-Options", "nosniff".to_owned()),
        ];
        if let Some(origin) = origin {
            headers.push(("Access-Control-Allow-Origin", origin.to_owned()));
            headers.push(("Vary", "Origin".to_owned()));
        }
        Response {
            status: 200,
            headers,
            body,
        }
    }
}

fn static_file(file: &PageFile) -> Response {
    let Ok(body) = files::read_public(&file.path, FILE_LIMIT) else {
        return error(503);
    };
    let revalidate = file.content_type.starts_with("text/html") || file.path.ends_with("status-config.js");
    let mut headers = vec![
        ("Content-Type", file.content_type.to_owned()),
        (
            "Cache-Control",
            if revalidate {
                CURRENT_CACHE
            } else {
                "public, max-age=3600"
            }
            .to_owned(),
        ),
        ("X-Content-Type-Options", "nosniff".to_owned()),
        ("Referrer-Policy", "no-referrer".to_owned()),
    ];
    if file.content_type.starts_with("text/html") {
        headers.push(("Content-Security-Policy", PAGE_CSP.to_owned()));
    }
    Response {
        status: 200,
        headers,
        body,
    }
}

struct Request {
    method: String,
    target: String,
    host: Option<String>,
}

fn read_request(stream: &mut TcpStream) -> std::result::Result<Request, u16> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if buffer.len() >= REQUEST_LIMIT {
            return Err(431);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let text = std::str::from_utf8(&buffer[..end]).map_err(|_| 400u16)?;
    let mut lines = text.split("\r\n");
    let mut parts = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(400);
    }
    let mut host = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "host" if host.is_some() => return Err(400),
            "host" => host = Some(value.to_owned()),
            "transfer-encoding" => return Err(400),
            "content-length" if value != "0" => return Err(400),
            _ => {}
        }
    }
    Ok(Request {
        method: method.to_owned(),
        target: target.to_owned(),
        host,
    })
}

fn write_response(stream: &mut TcpStream, response: &Response, head: bool) {
    let mut out = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let mut bytes = out.into_bytes();
    if !head {
        bytes.extend_from_slice(&response.body);
    }
    let _ = stream.write_all(&bytes);
    let _ = stream.flush();
    // Half-close, then discard what the client may still send, so that
    // closing does not reset the connection before it reads the answer.
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = std::io::copy(&mut stream.take(65_536), &mut std::io::sink());
}

fn handle(mut stream: TcpStream, routes: &Routes) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    match read_request(&mut stream) {
        Ok(request) => {
            let response = routes.respond(&request.method, &request.target, request.host.as_deref(), clock::now());
            write_response(&mut stream, &response, request.method == "HEAD");
        }
        Err(status) => write_response(&mut stream, &error(status), false),
    }
}

/// Serves forever with `workers` threads and as many queued connections;
/// beyond that, a connection gets an immediate 503.
pub fn run(listener: TcpListener, routes: Arc<Routes>, workers: usize) -> Result<()> {
    let (sender, receiver) = sync_channel::<TcpStream>(workers);
    let receiver = Arc::new(Mutex::new(receiver));
    for _ in 0..workers {
        let receiver = Arc::clone(&receiver);
        let routes = Arc::clone(&routes);
        std::thread::Builder::new()
            .name("serve-worker".into())
            .spawn(move || loop {
                let next = receiver.lock().unwrap_or_else(|e| e.into_inner()).recv();
                match next {
                    Ok(stream) => handle(stream, &routes),
                    Err(_) => break,
                }
            })
            .or_code("cannot start worker")?;
    }
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if let Err(TrySendError::Full(mut busy)) = sender.try_send(stream) {
                    let _ = busy.set_write_timeout(Some(Duration::from_secs(1)));
                    write_response(&mut busy, &error(503), false);
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    Ok(())
}

pub fn serve(config: &Config) -> Result<()> {
    files::public_dir(&config.public_dir, false)?;
    let routes = Arc::new(Routes::new(config)?);
    let listener = TcpListener::bind(&config.serve.listen).or_code("cannot listen")?;
    run(listener, routes, config.serve.max_connections)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::page;
    use crate::testutil;
    use std::os::unix::fs::PermissionsExt;

    const NOW: i64 = 1_796_990_400;

    fn setup() -> (Config, PathBuf) {
        let root = testutil::temp_dir();
        let mut config = testutil::config(&root);
        fs::create_dir(&config.public_dir).unwrap();
        for (slug, age) in [("acme", 10), ("demo", 301)] {
            let current = serde_json::json!({"tenant": slug, "collectedAt": clock::stamp(NOW - age), "services": []});
            fs::write(config.public_dir.join(current_name(slug)), current.to_string()).unwrap();
            fs::write(
                config.public_dir.join(history_name(slug)),
                format!("{{\"tenant\":\"{slug}\"}}"),
            )
            .unwrap();
        }
        let web = root.join("web");
        fs::create_dir_all(web.join("fonts")).unwrap();
        fs::write(web.join("index.html"), "<!doctype html>").unwrap();
        fs::write(web.join("status-config.js"), "window.STATUS_CONFIG={}").unwrap();
        fs::write(web.join("fonts/a.woff2"), "font").unwrap();
        fs::write(web.join(".hidden.js"), "secret").unwrap();
        fs::write(root.join("outside.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(root.join("outside.txt"), web.join("link.txt")).unwrap();
        fs::set_permissions(&web, fs::Permissions::from_mode(0o755)).unwrap();
        config.serve.page = Some(page(web.to_str().unwrap(), "status.example.com", "acme"));
        (config, root)
    }

    #[test]
    fn json_routes_methods_and_queries() {
        let (config, _) = setup();
        let routes = Routes::new(&config).unwrap();
        let r = routes.respond("GET", "/acme.json", Some("data.example.net"), NOW);
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Cache-Control"), Some(CURRENT_CACHE));
        assert_eq!(r.header("Cloudflare-CDN-Cache-Control"), Some(CURRENT_CDN_CACHE));
        assert_eq!(
            r.header("Access-Control-Allow-Origin"),
            Some("https://status.example.com")
        );
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(r.header("Content-Type"), Some("application/json; charset=utf-8"));
        let h = routes.respond("HEAD", "/acme-history.json", None, NOW);
        assert_eq!(h.status, 200);
        assert_eq!(h.header("Cache-Control"), Some(HISTORY_CACHE));
        assert_eq!(h.header("Cloudflare-CDN-Cache-Control"), Some(HISTORY_CDN_CACHE));
        let demo = routes.respond("GET", "/demo-history.json", None, NOW);
        assert_eq!(
            demo.header("Access-Control-Allow-Origin"),
            Some("https://status.example.org")
        );
        assert_eq!(routes.respond("POST", "/acme.json", None, NOW).status, 405);
        assert_eq!(routes.respond("OPTIONS", "/acme.json", None, NOW).status, 405);
        assert_eq!(routes.respond("GET", "/acme.json?x=1", None, NOW).status, 400);
        assert_eq!(routes.respond("GET", "/acme.json?", None, NOW).status, 400);
        for target in [
            "/unknown.json",
            "/",
            "/acme",
            "/../acme.json",
            "/state.json",
            "//acme.json",
            "/x/acme.json",
            "acme.json",
        ] {
            assert_eq!(routes.respond("GET", target, None, NOW).status, 404, "{target}");
        }
    }

    #[test]
    fn stale_or_missing_current_is_503_no_store() {
        let (config, _) = setup();
        let routes = Routes::new(&config).unwrap();
        let stale = routes.respond("GET", "/demo.json", None, NOW);
        assert_eq!(stale.status, 503);
        assert_eq!(stale.header("Cache-Control"), Some("no-store"));
        assert_eq!(stale.header("Access-Control-Allow-Origin"), None);
        fs::remove_file(config.public_dir.join("acme.json")).unwrap();
        assert_eq!(routes.respond("GET", "/acme.json", None, NOW).status, 503);
        // History is served even if old: it only changes every few minutes.
        assert_eq!(routes.respond("GET", "/demo-history.json", None, NOW).status, 200);
    }

    #[test]
    fn page_mode_per_host() {
        let (config, _) = setup();
        let routes = Routes::new(&config).unwrap();
        let host = Some("Status.Example.com:443");
        let index = routes.respond("GET", "/", host, NOW);
        assert_eq!(
            (index.status, index.body.as_slice()),
            (200, b"<!doctype html>".as_slice())
        );
        assert_eq!(index.header("Cache-Control"), Some(CURRENT_CACHE));
        assert!(index
            .header("Content-Security-Policy")
            .unwrap()
            .contains("frame-ancestors 'none'"));
        assert_eq!(
            routes
                .respond("GET", "/status-config.js", host, NOW)
                .header("Cache-Control"),
            Some(CURRENT_CACHE)
        );
        let font = routes.respond("GET", "/fonts/a.woff2", host, NOW);
        assert_eq!(
            (font.status, font.header("Cache-Control")),
            (200, Some("public, max-age=3600"))
        );
        let data = routes.respond("GET", PAGE_CURRENT, host, NOW);
        assert_eq!(data.status, 200);
        assert_eq!(data.header("Access-Control-Allow-Origin"), None);
        assert_eq!(routes.respond("GET", PAGE_HISTORY, host, NOW).status, 200);
        for target in [
            "/.hidden.js",
            "/link.txt",
            "/../outside.txt",
            "/fonts/../index.html",
            "/acme.json",
            "/index.html/",
        ] {
            assert_eq!(routes.respond("GET", target, host, NOW).status, 404, "{target}");
        }
        assert_eq!(routes.respond("GET", "/", Some("other.example.com"), NOW).status, 404);
        assert_eq!(routes.respond("GET", "/", None, NOW).status, 404);
    }

    #[test]
    fn over_tcp_with_bounded_requests() {
        let (config, _) = setup();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let routes = Arc::new(Routes::new(&config).unwrap());
        std::thread::spawn(move || run(listener, routes, 2));
        let exchange = |request: &[u8]| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(request).unwrap();
            let mut out = String::new();
            stream.read_to_string(&mut out).unwrap();
            out
        };
        let head = exchange(b"HEAD /acme-history.json HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.ends_with("\r\n\r\n"));
        let big = format!("GET /acme.json HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(9000));
        assert!(exchange(big.as_bytes()).starts_with("HTTP/1.1 431"));
        assert!(exchange(b"GET /acme.json HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello").starts_with("HTTP/1.1 400"));
        assert!(exchange(b"GET /acme.json HTTP/2\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(exchange(b"PUT /acme.json HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405"));
    }
}
