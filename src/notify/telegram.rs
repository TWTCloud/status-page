use super::channel::{Credentials, Field};
use super::Outcome;
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;
use url::Url;

pub(super) fn request(
    client: &Client,
    base: Option<&Url>,
    credentials: &Credentials,
    text: &str,
) -> Result<RequestBuilder, Outcome> {
    let mut url = base.cloned().ok_or(Outcome::Transport("telegram_unavailable"))?;
    let token = credentials
        .get(Field::BotToken)
        .ok_or(Outcome::Dropped("invalid_channel"))?;
    let chat = credentials
        .get(Field::ChatId)
        .ok_or(Outcome::Dropped("invalid_channel"))?;
    url.path_segments_mut()
        .map_err(|_| Outcome::Dropped("invalid_channel"))?
        .pop_if_empty()
        .push(&format!("bot{}", token.expose()))
        .push("sendMessage");
    let chat = chat.expose();
    let chat_id = chat.parse::<i64>().map_or_else(|_| json!(chat), |id| json!(id));
    let payload = json!({
        "chat_id": chat_id,
        "text": text,
        "link_preview_options": {"is_disabled": true}
    });
    Ok(client.post(url).body(payload.to_string()))
}

pub(super) async fn retry_delay(mut response: Response) -> Option<i64> {
    #[derive(Deserialize)]
    struct Reply {
        parameters: Parameters,
    }

    #[derive(Deserialize)]
    struct Parameters {
        retry_after: u32,
    }

    const MAX_REPLY: usize = 4096;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_REPLY - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let reply: Reply = serde_json::from_slice(&body).ok()?;
    Some(i64::from(reply.parameters.retry_after))
}
