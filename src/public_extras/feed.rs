use super::port::{Document, FeedPage, ProjectionError, PublishedUpdate};
use super::{is_public_id, xml::escape};
use crate::store::pages::Locale;
use jiff::civil::{datetime, DateTime};
use jiff::SignedDuration;
use std::collections::HashSet;
use std::fmt::Write;
use url::Url;

pub(super) const UPDATE_LIMIT: u16 = 50;

#[derive(Clone, Copy)]
pub(super) enum Feed {
    Rss,
    Atom,
}

struct Entry {
    link: String,
    display_at: DateTime,
    name: String,
    body: String,
}

impl Feed {
    pub(super) fn document(
        self,
        page: FeedPage,
        updates: impl IntoIterator<Item = PublishedUpdate>,
    ) -> Result<Document, ProjectionError> {
        let usable = |url: &Url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        };
        if !usable(&page.url) || !usable(&page.data_url) {
            return Err(ProjectionError::Unavailable);
        }
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for update in updates.into_iter().take(usize::from(UPDATE_LIMIT)) {
            if !is_public_id(&update.event_id) {
                return Err(ProjectionError::Unavailable);
            }
            let link = child_url(&page.url, &["incidents", &update.event_id]);
            // Both formats key entries by the canonical event URL. Newer
            // updates replace the displayed copy and date under that same ID.
            if seen.insert(update.event_id) {
                entries.push(Entry {
                    link: escape(link.as_str()),
                    display_at: timestamp(update.display_at)?,
                    name: escape(&update.event_name),
                    body: escape(&if update.automatic {
                        format!("{}\n\n{}", update.body, automatic_mark(page.locale))
                    } else {
                        update.body
                    }),
                });
            }
        }
        let (content_type, xml) = match self {
            Self::Rss => ("application/rss+xml; charset=utf-8", rss(&page, &entries)),
            Self::Atom => ("application/atom+xml; charset=utf-8", atom(&page, &entries)?),
        };
        Ok(Document {
            content_type,
            bytes: xml.into_bytes(),
        })
    }
}

fn child_url(page: &Url, segments: &[&str]) -> Url {
    let mut url = page.clone();
    url.path_segments_mut()
        .expect("validated HTTP(S) page URL")
        .pop_if_empty()
        .extend(segments);
    url
}

fn timestamp(seconds: i64) -> Result<DateTime, ProjectionError> {
    // The feed accepts the entire four-digit UTC year range, including the
    // last day of year 9999 where a zoned Jiff timestamp has narrower bounds.
    datetime(1970, 1, 1, 0, 0, 0, 0)
        .checked_add(SignedDuration::from_secs(seconds))
        .ok()
        .filter(|date| date.year() >= 0)
        .ok_or(ProjectionError::Unavailable)
}

pub(crate) fn automatic_mark(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "Automatic message",
        Locale::Fr => "Message automatique",
    }
}

fn language(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "en",
        Locale::Fr => "fr",
    }
}

const DECLARATION: &str = r#"<?xml version="1.0" encoding="utf-8"?>"#;

fn rss(page: &FeedPage, entries: &[Entry]) -> String {
    let title = escape(&page.name);
    let link = escape(page.url.as_str());
    let description = escape(&page.description);
    let language = language(page.locale);
    let mut xml = format!(
        r#"{DECLARATION}
<rss version="2.0"><channel>
<title>{title}</title><link>{link}</link><description>{description}</description><language>{language}</language>
"#
    );
    for entry in entries {
        let Entry {
            link,
            name,
            body,
            display_at,
        } = entry;
        let date = display_at.strftime("%a, %d %b %Y %H:%M:%S GMT");
        // RSS readers can interpret item descriptions as HTML after XML decoding.
        let description = escape(body);
        writeln!(
            xml,
            r#"<item><title>{name}</title><link>{link}</link><guid isPermaLink="true">{link}</guid><pubDate>{date}</pubDate><description>{description}</description></item>"#
        ).expect("write to string");
    }
    xml.push_str("</channel></rss>");
    xml
}

fn atom(page: &FeedPage, entries: &[Entry]) -> Result<String, ProjectionError> {
    let title = escape(&page.name);
    let page_link = escape(page.url.as_str());
    let feed_link = escape(child_url(&page.data_url, &["atom.xml"]).as_str());
    let subtitle = escape(&page.description);
    let language = language(page.locale);
    let updated = match entries.first() {
        Some(entry) => entry.display_at,
        None => timestamp(page.updated_at)?,
    }
    .strftime("%Y-%m-%dT%H:%M:%SZ");
    let mut xml = format!(
        r#"{DECLARATION}
<feed xmlns="http://www.w3.org/2005/Atom" xml:lang="{language}">
<title type="text">{title}</title><subtitle type="text">{subtitle}</subtitle><id>{feed_link}</id>
<link href="{page_link}"/><link href="{feed_link}" rel="self"/><updated>{updated}</updated><author><name>{title}</name></author>
"#
    );
    for entry in entries {
        let Entry {
            link,
            name,
            body,
            display_at,
        } = entry;
        let updated = display_at.strftime("%Y-%m-%dT%H:%M:%SZ");
        writeln!(
            xml,
            r#"<entry><title type="text">{name}</title><id>{link}</id><link href="{link}"/><updated>{updated}</updated><summary type="text">{body}</summary></entry>"#
        ).expect("write to string");
    }
    xml.push_str("</feed>");
    Ok(xml)
}
