//! The words of the messages, in the language of the page.

use crate::clock;
use crate::store::incidents::{IncidentStatus, PublishedMaintenance, ReportFields};
use crate::store::pages::Locale;
use url::Url;

pub(super) struct Message {
    pub subject: String,
    pub body: String,
}

pub(super) struct News<'a> {
    pub page: &'a str,
    pub incident: &'a str,
    /// None for the report written once the incident is over.
    pub status: Option<IncidentStatus>,
    pub text: &'a str,
    pub at: i64,
    pub automatic: bool,
    pub components: &'a [String],
    pub link: &'a str,
    pub leave: &'a str,
}

fn words(locale: Locale, french: &'static str, english: &'static str) -> &'static str {
    match locale {
        Locale::Fr => french,
        Locale::En => english,
    }
}

pub(super) fn status(locale: Locale, status: IncidentStatus) -> &'static str {
    match status {
        IncidentStatus::Investigating => words(locale, "En cours d’analyse", "Investigating"),
        IncidentStatus::Identified => words(locale, "Cause identifiée", "Cause identified"),
        IncidentStatus::Monitoring => words(locale, "Sous surveillance", "Monitoring"),
        IncidentStatus::Resolved => words(locale, "Résolu", "Resolved"),
    }
}

/// A title is one line of a header.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control()).collect::<Vec<_>>().join(" ")
}

/// A confirmation reaches people who may not have asked for it. The name of a page must not carry
/// a message of its own.
fn short(name: &str) -> String {
    const MAX: usize = 60;
    match name.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

pub(super) fn news(locale: Locale, news: &News<'_>) -> Message {
    let status = news
        .status
        .map_or_else(|| ReportFields::title(locale), |known| status(locale, known));
    // A page has no time zone of its own: its documents carry UTC, and so does the message.
    let when = clock::utc_minute(news.at);
    let mut body = format!("{}\r\n{status}, {when}\r\n\r\n{}\r\n", news.incident, news.text);
    if news.automatic {
        body += &format!(
            "\r\n{}\r\n",
            words(locale, "Message automatique.", "Automatic message.")
        );
    }
    if !news.components.is_empty() {
        let label = words(locale, "Services touchés :", "Affected services:");
        body += &format!("\r\n{label} {}\r\n", news.components.join(", "));
    }
    body += &format!(
        "\r\n{}\r\n{}\r\n\r\n--\r\n{} {}\r\n{}\r\n{}\r\n",
        words(locale, "Suivre cet incident :", "Follow this incident:"),
        news.link,
        words(
            locale,
            "Vous recevez ce message car vous suivez la page",
            "You receive this message because you follow the page"
        ),
        news.page,
        words(locale, "Se désabonner :", "Unsubscribe:"),
        news.leave,
    );
    Message {
        subject: one_line(&format!("[{}] {} – {status}", news.page, news.incident)),
        body,
    }
}

pub(super) fn confirmation(locale: Locale, page: &str, link: &str) -> Message {
    let subject = format!(
        "{} {}",
        words(locale, "Confirmez votre abonnement à", "Confirm your subscription to"),
        short(page)
    );
    let body = format!(
        "{}\r\n\r\n{link}\r\n\r\n{}\r\n",
        words(
            locale,
            "Ouvrez ce lien, puis confirmez, pour recevoir les messages de cette page. Il est valable 24 heures.",
            "Open this link, then confirm, to receive the messages of this page. It is valid for 24 hours.",
        ),
        words(
            locale,
            "Si vous n’avez rien demandé, ignorez ce message : votre adresse n’est pas enregistrée.",
            "If you did not ask for this, ignore this message: your address is not stored.",
        ),
    );
    Message {
        subject: one_line(&subject),
        body,
    }
}

pub(super) fn maintenance(
    locale: Locale,
    page: &str,
    name: &str,
    kind: &str,
    event: Option<&PublishedMaintenance>,
    link: &str,
    leave: &Url,
) -> Message {
    let status = match kind {
        "reminder" => words(locale, "Rappel de maintenance", "Maintenance reminder"),
        "cancellation" => words(locale, "Maintenance annulée", "Maintenance cancelled"),
        _ => words(locale, "Maintenance annoncée", "Maintenance announcement"),
    };
    let mut body = format!("{name}\r\n{status}\r\n");
    if let Some(event) = event {
        body += &format!(
            "{} – {}\r\n\r\n{}\r\n",
            clock::utc_minute(event.window.starts_at),
            clock::utc_minute(event.window.ends_at),
            event.updates[0].body,
        );
    }
    body += &format!(
        "\r\n{}\r\n{link}\r\n\r\n--\r\n{} {page}\r\n{}\r\n{leave}\r\n",
        words(locale, "Voir la page de statut", "View the status page"),
        words(
            locale,
            "Vous recevez ce message car vous suivez la page",
            "You receive this message because you follow the page"
        ),
        words(locale, "Se désabonner", "Unsubscribe"),
    );
    Message {
        subject: one_line(&format!("[{page}] {name} – {status}")),
        body,
    }
}
