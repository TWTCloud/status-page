use super::channel::{Credentials, Field};
use super::{destination, endpoint, Outcome};
use reqwest::{Client, RequestBuilder};
use serde_json::json;

/// Above 7 the Android client makes a sound and shows the message on screen.
const PRIORITY: u8 = 8;

pub(super) fn request(client: &Client, credentials: &Credentials, text: &str) -> Result<RequestBuilder, Outcome> {
    let url = endpoint(destination(credentials, Field::Server)?, &["message"])?;
    let token = credentials
        .get(Field::AppToken)
        .ok_or(Outcome::Dropped("invalid_channel"))?;
    let payload = json!({"title": "Status notification", "message": text, "priority": PRIORITY});
    // The header keeps the token out of the access logs of the server and its proxies.
    Ok(client
        .post(url)
        .header("x-gotify-key", token.expose())
        .body(payload.to_string()))
}
