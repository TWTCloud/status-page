//! The overview with services of a supplier, one of them without a reading.

use super::page_copies::copy;
use super::{Fixture, Screen, NOW_ISO};
use serde_json::{json, Value};

const PAGE: &str = "/p/supplied-services";

pub(super) async fn prepare(fixture: &mut Fixture) {
    copy(
        fixture,
        PAGE,
        &["", "summary.json", "history.json"],
        |file, document| {
            if file != "summary.json" {
                return;
            }
            let components = document["components"].as_array_mut().unwrap();
            let shown = components.iter().find(|component| component["group"] == false).unwrap();
            let supplied = |id: &str, name: &str, status: &str, supplier: &str, read_at: Value| {
                let mut component = shown.clone();
                component["id"] = id.into();
                component["name"] = name.into();
                component["description"] = "".into();
                component["status"] = status.into();
                component["supplier"] = json!({"name": supplier, "read_at": read_at});
                component
            };
            // Without a reading, the host of the address stands for the name.
            let added = [
                supplied(
                    "c-payments",
                    "Card payments",
                    "operational",
                    "Example Payments",
                    NOW_ISO.into(),
                ),
                supplied(
                    "c-messages",
                    "Text messages",
                    "unknown",
                    "status.messages.example",
                    Value::Null,
                ),
            ];
            components.extend(added);
        },
    )
    .await;
    fixture
        .screens
        .push(Screen::new("public-suppliers", format!("{PAGE}/")).ready("[data-component=c-messages]"));
}
