use serde_json::{json, Value};

pub(super) fn payload(text: &str) -> Value {
    // Adaptive Card text supports Markdown. Escape user-controlled monitor names.
    let mut plain_text = String::new();
    for letter in text.chars() {
        if matches!(letter, '\\' | '*' | '_' | '[' | ']' | '`' | '<' | '>' | '~') {
            plain_text.push('\\');
        }
        plain_text.push(letter);
    }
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
