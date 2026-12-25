use super::escape_markdown;
use serde_json::{json, Value};

pub(super) fn payload(text: &str) -> Value {
    json!({"text": escape_markdown(text)})
}
