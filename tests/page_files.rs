use std::process::Command;
use twt_status::page_files::{export, index_html};

const API: &str = "https://api.status.example.com";

#[test]
fn export_writes_page_files_that_read_from_the_data_origin() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("dist");
    export(API, Some("example"), &out).unwrap();

    let index = std::fs::read_to_string(out.join("index.html")).unwrap();
    assert!(index.contains(r#"<meta name="status-api" content="https://api.status.example.com">"#));
    assert!(index.contains(r#"<meta name="status-page" content="example">"#));
    assert!(index.contains("connect-src https://api.status.example.com;"));
    assert!(index.contains("img-src 'self' https://api.status.example.com;"));
    assert!(!index.contains("connect-src 'self'"));

    let headers = std::fs::read_to_string(out.join("_headers")).unwrap();
    assert!(headers.starts_with("/*\n"));
    assert!(headers.contains("connect-src https://api.status.example.com;"));
    assert!(headers.contains("img-src 'self' https://api.status.example.com;"));
    assert!(headers.contains("frame-ancestors 'none'"));
    assert!(headers.contains("Referrer-Policy: no-referrer"));
    assert!(headers.contains("X-Content-Type-Options: nosniff"));

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/public-status");
    for name in [
        "ui-tokens.css",
        "dist/status.css",
        "dist/status.js",
        "push-worker.js",
        "push-icon.png",
        "widget.js",
        "theme.js",
    ] {
        assert_eq!(
            std::fs::read(out.join("public-status").join(name.trim_start_matches("dist/"))).unwrap(),
            std::fs::read(source.join(name)).unwrap(),
            "{name}"
        );
    }
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/fonts");
    for name in ["hanken-grotesk-latin.woff2", "OFL-hankengrotesk.txt"] {
        assert_eq!(
            std::fs::read(out.join("public-status").join(name)).unwrap(),
            std::fs::read(fonts.join(name)).unwrap(),
            "{name}"
        );
    }
    let script = index.find("/public-status/theme.js").unwrap();
    assert!(
        index.find("status-page\" content").unwrap() < script,
        "the script reads the page name"
    );
    assert!(index.contains("font-src 'self'") && headers.contains("font-src 'self'"));
    let mut written: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    written.sort();
    assert_eq!(
        written,
        ["_headers", "index.html", "manifest.webmanifest", "p", "public-status"]
    );
    assert_eq!(
        std::fs::read(out.join("manifest.webmanifest")).unwrap(),
        std::fs::read(out.join("p/example/manifest.webmanifest")).unwrap()
    );
}

#[test]
fn a_page_without_a_root_page_names_only_the_data_origin() {
    let index = index_html("http://127.0.0.1:8787/", None).unwrap();
    assert!(index.contains(r#"<meta name="status-api" content="http://127.0.0.1:8787">"#));
    assert!(index.contains("img-src 'self' http://127.0.0.1:8787;"));
    assert!(!index.contains("status-page\" content"));
}

#[test]
fn export_refuses_unsafe_input_and_used_directories() {
    for api in [
        "http://api.status.example.com",
        "https://api.status.example.com/v1",
        "https://api.status.example.com/?page=example",
        "https://reader@api.status.example.com",
        "api.status.example.com",
        "javascript:alert(1)",
        "https://a\"b.example",
        "https://x.example,y.example",
        "https://a&quot.example",
    ] {
        assert!(index_html(api, None).is_err(), "{api}");
    }
    for page in ["", "Example", "-example", "example/history", &"a".repeat(64)] {
        assert!(index_html(API, Some(page)).is_err(), "{page}");
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "kept").unwrap();
    assert!(export(API, None, dir.path()).is_err());
    assert_eq!(std::fs::read_to_string(dir.path().join("keep.txt")).unwrap(), "kept");
    assert!(!dir.path().join("index.html").exists());
}

#[test]
fn the_command_needs_no_settings() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_twt-status"))
        .args(["export-shell", "--api", API, "--page", "example", "--out"])
        .arg(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(dir.path().join("index.html").exists());

    let usage = Command::new(env!("CARGO_BIN_EXE_twt-status"))
        .args(["export-shell", "--api", API])
        .output()
        .unwrap();
    assert_eq!(usage.status.code(), Some(2));
}
