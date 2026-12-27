use super::channel::{Credentials, Field};
use super::{endpoint, Outcome};
use reqwest::{Client, RequestBuilder};
use serde_json::json;
use url::Url;

pub(super) const API: &str = "https://api.pushover.net/";
const MAX_MESSAGE_CHARS: usize = 1024;

pub(super) fn request(
    client: &Client,
    base: &Url,
    credentials: &Credentials,
    text: &str,
) -> Result<RequestBuilder, Outcome> {
    let url = endpoint(base.clone(), &["1", "messages.json"])?;
    let field = |field| credentials.get(field).ok_or(Outcome::Dropped("invalid_channel"));
    let payload = json!({
        "token": field(Field::AppToken)?.expose(),
        "user": field(Field::UserKey)?.expose(),
        "title": "Status notification",
        "message": text.chars().take(MAX_MESSAGE_CHARS).collect::<String>(),
    });
    Ok(client.post(url).body(payload.to_string()))
}
