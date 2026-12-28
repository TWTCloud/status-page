use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const FEATURES: &[&str] = &[
    "identity",
    "access",
    "monitors",
    "maintenance",
    "mail",
    "channels",
    "collectors",
    "pages",
    "page_layout",
    "incidents",
    "maintenance_announcements",
    "platform",
    "updates",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/admin");
    println!("cargo:rerun-if-changed=src/http/setup/i18n");

    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let admin = root.join("src/admin");
    let mut modules = String::new();
    let mut catalogues = String::from("const FEATURE_CATALOGUES: &[(&str, &str)] = &[\n");
    let mut registered = Vec::new();
    let mut assembly = String::from(
        "pub(super) fn registered_features() -> (axum::Router<AdminState>, Vec<super::OpenApiOperation>) {\n\
         let router = axum::Router::new();\n\
         let operations = Vec::new();\n",
    );
    for feature in FEATURES {
        let entry = admin.join(feature).join("mod.rs");
        if entry.is_file() {
            registered.push(feature);
            writeln!(modules, "#[path = {entry:?}]\npub mod {feature};").unwrap();
            writeln!(
                assembly,
                "let router = router.merge({feature}::routes());\n\
                 let operations = operations.into_iter().chain({feature}::openapi()).collect::<Vec<_>>();",
            )
            .unwrap();
            let en = admin.join(feature).join("i18n/en.json");
            let fr = admin.join(feature).join("i18n/fr.json");
            if en.is_file() || fr.is_file() {
                assert!(en.is_file() && fr.is_file(), "{feature} needs both locale catalogues");
                writeln!(catalogues, "(include_str!({en:?}), include_str!({fr:?})),").unwrap();
            }
        }
    }
    let setup = root.join("src/http/setup/i18n");
    let en = setup.join("en.json");
    let fr = setup.join("fr.json");
    writeln!(catalogues, "(include_str!({en:?}), include_str!({fr:?})),").unwrap();
    modules.push_str(&assembly);
    modules.push_str("(router, operations)\n}\n");
    modules.push_str(&catalogues);
    modules.push_str("];\n");
    writeln!(modules, "pub const REGISTERED_FEATURES: &[&str] = &{registered:?};").unwrap();
    let output = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    write_if_changed(&output.join("admin_features.rs"), &modules);
    write_if_changed(
        &output.join("console_files.rs"),
        &console_files(&root.join("console/dist")),
    );
    write_if_changed(
        &output.join("page_files.rs"),
        &page_files(&root.join("web/public-status")),
    );
}

/// An unchanged file keeps its date, so that running again does not rebuild the crate.
fn write_if_changed(path: &Path, content: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content).expect("write a generated source file");
    }
}

/// The built console, or nothing when it has not been built: the server then answers 404 there.
fn console_files(dist: &Path) -> String {
    println!("cargo:rerun-if-changed={}", dist.display());
    let mut names = Vec::new();
    if dist.join("index.html").is_file() {
        names.push("index.html".to_owned());
        for entry in std::fs::read_dir(dist.join("assets")).expect("read the console assets") {
            let name = entry.expect("read a console asset").file_name();
            names.push(format!("assets/{}", name.to_str().expect("an asset name in UTF-8")));
        }
    }
    names.sort();
    let mut code = String::from("pub const FILES: &[(&str, &[u8])] = &[\n");
    for name in names {
        writeln!(code, "({name:?}, include_bytes!({:?})),", dist.join(&name)).unwrap();
    }
    code.push_str("];\n");
    code
}

/// The built public page. Without a build, its template, which says how to build it.
fn page_files(source: &Path) -> String {
    let dist = source.join("dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", source.join("index.html").display());
    if !dist.join("index.html").is_file() {
        println!("cargo:warning=the public page is not built: see web/public-status/README.md");
        return format!(
            "pub const INDEX: &str = include_str!({:?});\npub const SCRIPT: &[u8] = b\"\";\npub const STYLE: &[u8] = b\"\";\n",
            source.join("index.html"),
        );
    }
    format!(
        "pub const INDEX: &str = include_str!({:?});\npub const SCRIPT: &[u8] = include_bytes!({:?});\npub const STYLE: &[u8] = include_bytes!({:?});\n",
        dist.join("index.html"),
        dist.join("status.js"),
        dist.join("status.css"),
    )
}
