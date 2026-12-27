use super::escape_markdown;
use serde_json::{json, Value};

pub(super) fn payload(text: &str) -> Value {
    // Adaptive Card text supports Markdown.
    let plain_text = escape_markdown(text);
    json!({
        "type": "message",
        "attachments": [{
            "contentType": "application/vnd.microsoft.card.adaptive",
            "contentUrl": null,
            "content": {
                "type": "AdaptiveCard",
                "version": "1.2",
                "body": [{"type": "TextBlock", "text": plain_text, "wrap": true}]
            }
        }]
    })
}
