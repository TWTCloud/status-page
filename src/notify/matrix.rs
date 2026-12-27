use super::channel::{Credentials, Field};
use super::{destination, endpoint, Outcome};
use crate::store::PendingDelivery;
use reqwest::{Client, RequestBuilder};
use serde_json::json;

pub(super) fn request(
    client: &Client,
    credentials: &Credentials,
    job: &PendingDelivery,
    text: &str,
) -> Result<RequestBuilder, Outcome> {
    let field = |field| credentials.get(field).ok_or(Outcome::Dropped("invalid_channel"));
    // The homeserver drops a repeated transaction, so a retry after a lost reply is not shown twice.
    let transaction = format!("status-page-{}-{}", job.created_at, job.id);
    let url = endpoint(
        destination(credentials, Field::Server)?,
        &[
            "_matrix",
            "client",
            "v3",
            "rooms",
            field(Field::RoomId)?.expose(),
            "send",
            "m.room.message",
            &transaction,
        ],
    )?;
    Ok(client
        .put(url)
        .bearer_auth(field(Field::AccessToken)?.expose())
        .body(json!({"msgtype": "m.text", "body": text}).to_string()))
}
