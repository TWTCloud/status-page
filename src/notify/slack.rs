use serde_json::{json, Value};

pub(super) fn payload(text: &str) -> Value {
    // Slack treats these characters as markup even in otherwise plain text.
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    json!({"text": text, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false})
}
