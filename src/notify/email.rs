use super::channel::{Credentials, Field};
use super::Outcome;
use crate::http::admin::mail::SmtpTransport;
use url::Host;

pub(super) async fn send(
    smtp: Option<&SmtpTransport>,
    credentials: &Credentials,
    text: &str,
    restricted: bool,
) -> Outcome {
    let Some(smtp) = smtp else {
        return Outcome::Transport("smtp_unavailable");
    };
    let Some(recipient) = credentials.get(Field::Recipient) else {
        return Outcome::Dropped("invalid_channel");
    };
    let names_a_domain = |(_, host): (&str, &str)| matches!(Host::parse(host.trim_end()), Ok(Host::Domain(_)));
    // `someone@[10.0.0.1]` makes the relay connect to that address.
    if restricted && !recipient.expose().rsplit_once('@').is_some_and(names_a_domain) {
        return Outcome::Dropped("target_refused");
    }
    match smtp.send(recipient, "Status notification", text).await {
        Ok(()) => Outcome::Sent,
        Err(error) if error.is_retryable() => Outcome::Transport(error.code()),
        Err(error) => Outcome::Dropped(error.code()),
    }
}
