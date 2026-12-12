use super::channel::{Credentials, Field};
use super::Outcome;
use crate::http::admin::mail::SmtpTransport;

pub(super) async fn send(smtp: Option<&SmtpTransport>, credentials: &Credentials, text: &str) -> Outcome {
    let Some(smtp) = smtp else {
        return Outcome::Transport("smtp_unavailable");
    };
    let Some(recipient) = credentials.get(Field::Recipient) else {
        return Outcome::Dropped("invalid_channel");
    };
    match smtp.send(recipient, "Status notification", text).await {
        Ok(()) => Outcome::Sent,
        Err(error) if error.is_retryable() => Outcome::Transport(error.code()),
        Err(error) => Outcome::Dropped(error.code()),
    }
}
