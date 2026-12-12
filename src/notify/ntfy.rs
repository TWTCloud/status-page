use super::channel::{Credentials, Field};
use super::{destination, Outcome};
use reqwest::{Client, RequestBuilder};
use serde_json::json;

pub(super) fn request(client: &Client, credentials: &Credentials, text: &str) -> Result<RequestBuilder, Outcome> {
    let url = destination(credentials, Field::Server)?;
    let topic = credentials
        .get(Field::Topic)
        .ok_or(Outcome::Dropped("invalid_channel"))?;
    let payload = json!({"topic": topic.expose(), "title": "Status notification", "message": text});
    let mut request = client.post(url).body(payload.to_string());
    if let Some(token) = credentials.get(Field::Token) {
        request = request.bearer_auth(token.expose());
    }
    Ok(request)
}
