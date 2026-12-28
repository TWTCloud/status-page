//! The queue of the messages to subscribers, apart from the one of the team's alerts.

use super::message::{self, Message, News};
use super::{leave_token, Pending, Subscribers};
use crate::crypto::{open_with_aad, Secret};
use crate::error::{Error, Result};
use crate::http::admin::mail::SmtpTransport;
use crate::public_json::PagePublication;
use crate::store::pages::{email_aad, email_enabled_in};
use crate::store::public_status::PublishedPage;
use crate::store::quotas::admit_page_email;
use crate::store::OrgScope;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::future::join_all;
use rusqlite::{params, OptionalExtension, Transaction};
use std::time::Duration;
use tokio::sync::watch;
use url::Url;

const BATCH: i64 = 8;
/// Longer than one attempt: a claim that outlives it was interrupted.
const LEASE: i64 = 60;
/// News older than this would mislead more than it would inform.
const KEEP_FOR: i64 = 6 * 60 * 60;
const MAX_RETRY_DELAY: i64 = 15 * 60;

pub struct Deliveries {
    subscribers: Subscribers,
    smtp: SmtpTransport,
}

struct Job {
    id: i64,
    scope: OrgScope,
    page_id: i64,
    subscriber_id: Option<i64>,
    update_id: Option<i64>,
    request: Option<Vec<u8>>,
    expires_at: i64,
    attempts: u32,
}

struct Envelope {
    recipient: Secret,
    message: Message,
    leave: Option<Url>,
}

enum Outcome {
    /// Sent, refused for good, or no longer wanted.
    Done,
    Again,
}

impl Deliveries {
    pub(crate) fn new(subscribers: Subscribers, smtp: SmtpTransport) -> Self {
        Self { subscribers, smtp }
    }

    pub(crate) async fn run(&self, mut stop: watch::Receiver<bool>) {
        tokio::select! {
            biased;
            _ = stop.wait_for(|requested| *requested) => {}
            _ = async {
                loop {
                    match self.run_once().await {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(error) => tracing::warn!(%error, "cannot send the messages to subscribers"),
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            } => {}
        }
    }

    /// Sends one batch. True when there may be more.
    pub(crate) async fn run_once(&self) -> Result<bool> {
        let now = (self.subscribers.clock)();
        let jobs = self.claim(now).await?;
        let more = jobs.len() as i64 == BATCH;
        for result in join_all(jobs.into_iter().map(|job| self.process(job, now))).await {
            result?;
        }
        Ok(more)
    }

    async fn claim(&self, now: i64) -> Result<Vec<Job>> {
        self.subscribers
            .store
            .write(move |tx| {
                tx.execute("DELETE FROM page_delivery WHERE expires_at <= ?1", [now])?;
                // Somebody waits in front of the screen for a confirmation: it goes first.
                let mut query = tx.prepare(
                    "UPDATE page_delivery SET attempts = attempts + 1, next_attempt_at = ?2
                     WHERE id IN (
                         SELECT d.id FROM page_delivery AS d
                         JOIN organization AS o ON o.id = d.org_id AND o.suspended_at IS NULL
                         WHERE d.next_attempt_at <= ?1
                         ORDER BY d.request IS NULL, d.next_attempt_at, d.id LIMIT ?3
                     ) RETURNING id, org_id, page_id, subscriber_id, update_id, request, expires_at, attempts",
                )?;
                let jobs = query.query_map(params![now, now + LEASE, BATCH], |row| {
                    Ok(Job {
                        id: row.get(0)?,
                        scope: OrgScope { org_id: row.get(1)? },
                        page_id: row.get(2)?,
                        subscriber_id: row.get(3)?,
                        update_id: row.get(4)?,
                        request: row.get(5)?,
                        expires_at: row.get(6)?,
                        attempts: row.get(7)?,
                    })
                })?;
                Ok(jobs.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    async fn process(&self, job: Job, now: i64) -> Result<()> {
        let outcome = match self.subscribers.envelope(&job, now).await {
            Ok(Some(envelope)) => {
                let Envelope {
                    recipient,
                    message,
                    leave,
                } = envelope;
                let sent = self
                    .smtp
                    .send_to_subscriber(&recipient, &message.subject, &message.body, leave.as_ref())
                    .await;
                match sent {
                    Ok(()) => Outcome::Done,
                    Err(error) => {
                        tracing::debug!(outcome = error.code(), page = job.page_id, "message to a subscriber");
                        if error.is_retryable() {
                            Outcome::Again
                        } else {
                            Outcome::Done
                        }
                    }
                }
            }
            Ok(None) | Err(Error::NotFound) => Outcome::Done,
            Err(error) => return Err(error),
        };
        self.subscribers
            .store
            .write(move |tx| {
                match outcome {
                    Outcome::Done => tx.execute(
                        "DELETE FROM page_delivery WHERE id = ?1 AND attempts = ?2",
                        params![job.id, job.attempts],
                    )?,
                    Outcome::Again => {
                        let delay = (30_i64 << job.attempts.saturating_sub(1).min(5)).min(MAX_RETRY_DELAY);
                        tx.execute(
                            "UPDATE page_delivery SET next_attempt_at = min(?3, expires_at) WHERE id = ?1 AND attempts = ?2",
                            params![job.id, job.attempts, now + delay],
                        )?
                    }
                };
                Ok(())
            })
            .await
    }
}

impl Subscribers {
    /// Queues every message a page has published since the last time, whoever wrote it.
    pub(crate) async fn announce(&self, now: i64) -> Result<()> {
        let mail = self.mail;
        self.store
            .write(move |tx| {
                let mut query = tx.prepare(
                    "SELECT u.id, u.org_id, i.page_id, i.id, u.status = 'resolved'
                     FROM incident_update AS u JOIN incident AS i ON i.org_id = u.org_id AND i.id = u.incident_id
                     WHERE u.announced = 0 AND i.published_at IS NOT NULL ORDER BY u.id LIMIT 100",
                )?;
                let updates = query
                    .query_map([], |row| {
                        Ok(Update {
                            id: row.get(0)?,
                            scope: OrgScope { org_id: row.get(1)? },
                            page_id: row.get(2)?,
                            incident_id: row.get(3)?,
                            resolved: row.get(4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for update in updates {
                    if mail && email_enabled_in(&update.scope, tx, update.page_id)? {
                        update.queue(tx, now)?;
                    }
                    tx.execute("UPDATE incident_update SET announced = 1 WHERE id = ?1", [update.id])?;
                }
                Ok(())
            })
            .await
    }

    /// Nothing for a message that no longer concerns anybody.
    async fn envelope(&self, job: &Job, now: i64) -> Result<Option<Envelope>> {
        let repo = self.clone();
        let (scope, page_id, expires_at) = (job.scope, job.page_id, job.expires_at);
        let (subscriber_id, update_id, request) = (job.subscriber_id, job.update_id, job.request.clone());
        self.store
            .write(move |tx| {
                let page = repo.pages.page_at_its_address(tx, &scope, page_id)?;
                if now >= expires_at || !email_enabled_in(&scope, tx, page_id)? {
                    return Ok(None);
                }
                if !admit_page_email(tx, scope, now)? {
                    tracing::warn!(
                        org_id = scope.org_id,
                        page = page_id,
                        "daily limit of messages to subscribers reached"
                    );
                    return Ok(None);
                }
                match (subscriber_id, update_id, request) {
                    (Some(subscriber), Some(update), _) => repo.news(tx, &page, subscriber, update).map(Some),
                    (_, _, Some(request)) => repo.confirmation(tx, &page, &request).map(Some),
                    _ => Ok(None),
                }
            })
            .await
    }

    fn confirmation(&self, tx: &Transaction<'_>, page: &PublishedPage, sealed: &[u8]) -> Result<Envelope> {
        let Pending { email, .. } = self.open_pending(page, sealed)?;
        let link = format!("{}#subscribe={}", page.canonical_url(), URL_SAFE_NO_PAD.encode(sealed));
        Ok(Envelope {
            recipient: Secret::new(email),
            message: message::confirmation(page.locale(), &title(tx, page)?, &link),
            leave: None,
        })
    }

    fn news(&self, tx: &Transaction<'_>, page: &PublishedPage, subscriber: i64, update: i64) -> Result<Envelope> {
        let scope = page.scope();
        let address: Vec<u8> = tx
            .query_row(
                "SELECT address FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page.id(), subscriber],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let recipient = open_with_aad(&self.key, &address, email_aad(&scope, page.id()).as_bytes())?;
        let (incident, public_id, name, status, text, at, automatic) = tx
            .query_row(
                "SELECT i.id, i.public_id, i.name, u.status, u.body_text, u.display_at, u.automatic
                 FROM incident_update AS u JOIN incident AS i ON i.org_id = u.org_id AND i.id = u.incident_id
                 WHERE u.org_id = ?1 AND i.page_id = ?2 AND u.id = ?3",
                params![scope.org_id, page.id(), update],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get(3)?,
                        row.get::<_, String>(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let mut query = tx.prepare(
            "SELECT c.name FROM incident_component AS x
             JOIN page_component AS c ON c.org_id = x.org_id AND c.page_id = x.page_id AND c.id = x.component_id
             WHERE x.org_id = ?1 AND x.page_id = ?2 AND x.incident_id = ?3 AND c.published = 1 AND c.name <> ''
             ORDER BY c.position, c.id",
        )?;
        let components = query
            .query_map(params![scope.org_id, page.id(), incident], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let token = leave_token(&self.key, &scope, page.id(), subscriber)?;
        let token = token.expose();
        let message = message::news(
            page.locale(),
            &News {
                page: &title(tx, page)?,
                incident: &name,
                status,
                text: &text,
                at,
                automatic,
                components: &components,
                link: &format!("{}incidents/{public_id}", page.canonical_url()),
                leave: &format!("{}#unsubscribe={token}", page.canonical_url()),
            },
        );
        let leave = Url::parse(&format!("{}subscriptions/{token}/leave", page.data_url()))
            .map_err(|_| Error::Code("invalid page address"))?;
        Ok(Envelope {
            recipient,
            message,
            leave: Some(leave),
        })
    }
}

fn title(tx: &Transaction<'_>, page: &PublishedPage) -> Result<String> {
    Ok(tx.query_row(
        "SELECT title FROM status_page WHERE org_id = ?1 AND id = ?2",
        params![page.scope().org_id, page.id()],
        |row| row.get(0),
    )?)
}

struct Update {
    id: i64,
    scope: OrgScope,
    page_id: i64,
    incident_id: i64,
    resolved: bool,
}

impl Update {
    /// By default a subscriber hears about an incident once when it starts for them, and once when
    /// it is over. The end is never sent to somebody who was not told about the start.
    fn queue(&self, tx: &Transaction<'_>, now: i64) -> Result<()> {
        let (org, page, incident) = (self.scope.org_id, self.page_id, self.incident_id);
        tx.execute(
            "INSERT INTO page_delivery
                 (org_id, page_id, subscriber_id, incident_id, update_id, expires_at, next_attempt_at)
             SELECT s.org_id, s.page_id, s.id, ?3, ?4, ?6 + ?7, ?6
             FROM page_subscriber AS s
             WHERE s.org_id = ?1 AND s.page_id = ?2
               AND (s.whole_page = 1 OR EXISTS (
                   SELECT 1 FROM page_subscriber_component AS c
                   JOIN incident_component AS x ON (x.org_id, x.page_id, x.component_id) = (c.org_id, c.page_id, c.component_id)
                   WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id) AND x.incident_id = ?3
               ))
               AND CASE WHEN EXISTS (
                   SELECT 1 FROM page_subscriber_incident AS t
                   WHERE (t.org_id, t.page_id, t.incident_id, t.subscriber_id) = (s.org_id, s.page_id, ?3, s.id)
               ) THEN ?5 OR s.every_update ELSE NOT ?5 END",
            params![org, page, incident, self.id, self.resolved, now, KEEP_FOR],
        )?;
        // News that has not left yet is out of date, except for those who want every message.
        tx.execute(
            "DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3 AND update_id <> ?4
               AND subscriber_id IN (
                   SELECT d.subscriber_id FROM page_delivery AS d
                   JOIN page_subscriber AS s ON (s.org_id, s.page_id, s.id) = (d.org_id, d.page_id, d.subscriber_id)
                   WHERE d.update_id = ?4 AND s.every_update = 0
               )",
            params![org, page, incident, self.id],
        )?;
        if self.resolved {
            tx.execute(
                "DELETE FROM page_subscriber_incident WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3",
                params![org, page, incident],
            )?;
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO page_subscriber_incident (org_id, page_id, incident_id, subscriber_id)
                 SELECT org_id, page_id, incident_id, subscriber_id FROM page_delivery WHERE update_id = ?1",
                [self.id],
            )?;
        }
        Ok(())
    }
}
