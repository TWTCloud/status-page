use super::escape_markdown;
use serde_json::{json, Value};

/// Discord refuses a longer message.
const MAX_CHARACTERS: usize = 2000;
const SUPPRESS_EMBEDS: u32 = 1 << 2;

pub(super) fn payload(text: &str) -> Value {
    let content: String = escape_markdown(text).chars().take(MAX_CHARACTERS).collect();
    json!({"content": content, "allowed_mentions": {"parse": []}, "flags": SUPPRESS_EMBEDS})
}
