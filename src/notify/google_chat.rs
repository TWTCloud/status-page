use serde_json::{json, Value};

pub(super) fn payload(text: &str) -> Value {
    // Google Chat reads markup after this character, without a way to escape it. An invisible space
    // shows the text as it was written.
    json!({"text": text.replace('<', "<\u{200b}")})
}
