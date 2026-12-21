use std::fmt::Write as _;
use std::path::PathBuf;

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
    let output = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("admin_features.rs");
    std::fs::write(output, modules).expect("write administration feature registrations");
}
