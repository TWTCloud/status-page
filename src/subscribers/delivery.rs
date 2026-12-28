//! The queue of the messages to subscribers, apart from the one of the team's alerts.

use super::message::{self, Message, News};
use super::{Pending, Subscribers};
use crate::crypto::{open_with_aad, Secret};
use crate::error::{Error, Result};
use crate::http::admin::identity::purge_limits;
use crate::http::admin::mail::{SmtpError, SmtpTransport};
use crate::public_json::PagePublication;
use crate::store::incidents::{IncidentStatus, ReportFields};
use crate::store::pages::{email_aad, email_enabled_in};
use crate::store::public_status::PublishedPage;
use crate::store::quotas::{admit_page_email, return_page_email, PageEmail};
use crate::store::OrgScope;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::future::join_all;
use rusqlite::{params, OptionalExtension, Transaction};
use std::time::Duration;
use tokio::sync::watch;
use url::Url;

/// The relay may limit its connections, and the alerts of the team need some.
const BATCH: i64 = 4;
/// Longer than one attempt: a claim that outlives it was interrupted.
const LEASE: i64 = 60;
/// News older than this would mislead more than it would inform.
const KEEP_FOR: i64 = 6 * 60 * 60;
const MAX_RETRY_DELAY: i64 = 15 * 60;
/// How many times one person may receive the same message, when the relay takes it without saying
/// so, and how many confirmations a stranger may cause.
const MAX_COPIES: u32 = 5;
/// Before another attempt on a relay that takes no message at all.
const RELAY_PAUSE: Duration = Duration::from_secs(30);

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
    report: bool,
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
    Sent,
    /// Refused for good, or no longer wanted.
    Dropped,
    Failed(SmtpError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    More,
    Idle,
    RelayDown,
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
                    let pause = match self.run_once().await {
                        Ok(Next::More) => continue,
                        Ok(Next::RelayDown) => RELAY_PAUSE,
                        Ok(Next::Idle) => Duration::from_secs(1),
                        Err(error) => {
                            tracing::warn!(%error, "cannot send the messages to subscribers");
                            Duration::from_secs(1)
                        }
                    };
                    tokio::time::sleep(pause).await;
                }
            } => {}
        }
    }

    /// Sends one batch.
    pub(crate) async fn run_once(&self) -> Result<Next> {
        let now = (self.subscribers.clock)();
        let jobs = self.claim(now).await?;
        let more = jobs.len() as i64 == BATCH;
        let mut failure = None;
        let mut works = false;
        for outcome in join_all(jobs.into_iter().map(|job| self.process(job, now))).await {
            match outcome? {
                Outcome::Failed(error) if error.is_relay_failure() => failure = Some(error),
                _ => works = true,
            }
        }
        match failure {
            Some(error) if !works => {
                tracing::warn!(outcome = error.code(), "the relay takes no message to subscribers");
                Ok(Next::RelayDown)
            }
            _ if more => Ok(Next::More),
            _ => Ok(Next::Idle),
        }
    }

    async fn claim(&self, now: i64) -> Result<Vec<Job>> {
        self.subscribers
            .store
            .write(move |tx| {
                // Somebody waits in front of the screen for a confirmation: it goes first.
                let mut query = tx.prepare(
                    "UPDATE page_delivery SET attempts = attempts + 1, next_attempt_at = ?2
                     WHERE id IN (
                         SELECT d.id FROM page_delivery AS d
                         JOIN organization AS o ON o.id = d.org_id AND o.suspended_at IS NULL
                         WHERE d.next_attempt_at <= ?1
                         ORDER BY d.request IS NULL, d.next_attempt_at, d.id LIMIT ?3
                     ) RETURNING id, org_id, page_id, subscriber_id, update_id, report, request, expires_at, attempts",
                )?;
                let jobs = query.query_map(params![now, now + LEASE, BATCH], |row| {
                    Ok(Job {
                        id: row.get(0)?,
                        scope: OrgScope { org_id: row.get(1)? },
                        page_id: row.get(2)?,
                        subscriber_id: row.get(3)?,
                        update_id: row.get(4)?,
                        report: row.get(5)?,
                        request: row.get(6)?,
                        expires_at: row.get(7)?,
                        attempts: row.get(8)?,
                    })
                })?;
                Ok(jobs.collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    async fn process(&self, job: Job, now: i64) -> Result<Outcome> {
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
                    Ok(()) => Outcome::Sent,
                    Err(error) => {
                        tracing::debug!(outcome = error.code(), page = job.page_id, "message to a subscriber");
                        Outcome::Failed(error)
                    }
                }
            }
            Ok(None) | Err(Error::NotFound) => Outcome::Dropped,
            Err(error) => return Err(error),
        };
        let retry = match outcome {
            Outcome::Failed(error) if error.is_retryable() || error.is_relay_failure() => {
                let copies = job.request.is_some() || error == SmtpError::Timeout;
                !copies || job.attempts < MAX_COPIES
            }
            _ => false,
        };
        let failed = matches!(outcome, Outcome::Failed(_));
        self.subscribers
            .store
            .write(move |tx| {
                if failed {
                    return_page_email(tx, job.scope, job.kind(), now)?;
                }
                if retry {
                    let delay = (30_i64 << job.attempts.saturating_sub(1).min(5)).min(MAX_RETRY_DELAY);
                    tx.execute(
                        "UPDATE page_delivery SET next_attempt_at = min(?3, expires_at) WHERE id = ?1 AND attempts = ?2",
                        params![job.id, job.attempts, now + delay],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM page_delivery WHERE id = ?1 AND attempts = ?2",
                        params![job.id, job.attempts],
                    )?;
                }
                Ok(())
            })
            .await?;
        Ok(outcome)
    }
}

impl Job {
    fn kind(&self) -> PageEmail {
        if self.request.is_some() {
            PageEmail::Confirmation
        } else {
            PageEmail::News
        }
    }
}

impl Subscribers {
    /// Queues what the pages have published since the last time, whoever wrote it. Of several messages
    /// of one incident, only the latest is still true. Also forgets what is too old to be sent.
    pub(crate) async fn announce(&self, now: i64) -> Result<()> {
        let mail = self.mail;
        self.store
            .write(move |tx| {
                tx.execute("DELETE FROM page_delivery WHERE expires_at <= ?1", [now])?;
                purge_limits(tx, now)?;
                let mut query = tx.prepare(
                    "SELECT max(u.id), u.org_id, i.page_id, i.id, u.status = 'resolved'
                     FROM incident_update AS u JOIN incident AS i ON i.org_id = u.org_id AND i.id = u.incident_id
                     WHERE u.announced = 0 AND i.published_at IS NOT NULL
                     GROUP BY i.id ORDER BY max(u.id) LIMIT 100",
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
                    tx.execute(
                        "UPDATE incident_update SET announced = 1
                         WHERE org_id = ?1 AND incident_id = ?2 AND id <= ?3 AND announced = 0",
                        params![update.scope.org_id, update.incident_id, update.id],
                    )?;
                }
                let mut query = tx.prepare(
                    "SELECT r.org_id, i.page_id, i.id
                     FROM incident_report AS r JOIN incident AS i ON i.org_id = r.org_id AND i.id = r.incident_id
                     WHERE r.to_announce = 1 LIMIT 100",
                )?;
                let reports = query
                    .query_map([], |row| {
                        Ok((OrgScope { org_id: row.get(0)? }, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<(_, i64, i64)>>>()?;
                for (scope, page, incident) in reports {
                    if mail && email_enabled_in(&scope, tx, page)? {
                        queue_report(tx, &scope, page, incident, now)?;
                    }
                    tx.execute(
                        "UPDATE incident_report SET to_announce = 0 WHERE org_id = ?1 AND incident_id = ?2",
                        params![scope.org_id, incident],
                    )?;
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
        let (kind, report) = (job.kind(), job.report);
        self.store
            .write(move |tx| {
                let page = repo.pages.page_at_its_address(tx, &scope, page_id)?;
                if now >= expires_at || !email_enabled_in(&scope, tx, page_id)? {
                    return Ok(None);
                }
                if !admit_page_email(tx, scope, kind, now)? {
                    tracing::warn!(
                        org_id = scope.org_id,
                        page = page_id,
                        "daily limit of messages to subscribers reached"
                    );
                    return Ok(None);
                }
                match (subscriber_id, update_id, request) {
                    (Some(subscriber), Some(update), _) => repo.news(tx, &page, subscriber, update, report).map(Some),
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

    fn news(
        &self,
        tx: &Transaction<'_>,
        page: &PublishedPage,
        subscriber: i64,
        update: i64,
        report: bool,
    ) -> Result<Envelope> {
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
        let (incident, public_id, name, mut status, mut text, mut at, mut automatic) = tx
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
                        row.get::<_, IncidentStatus>(3).map(Some)?,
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
        let mut components = query
            .query_map(params![scope.org_id, page.id(), incident], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        if report {
            // Withdrawn or reopened since it was queued: nothing to send any more.
            (text, at) = tx
                .query_row(
                    "SELECT r.what_happened, r.impact, r.cause, r.follow_up, i.created_at, i.resolved_at, r.updated_at
                     FROM incident_report AS r JOIN incident AS i ON i.org_id = r.org_id AND i.id = r.incident_id
                     WHERE r.org_id = ?1 AND r.incident_id = ?2 AND r.published_at IS NOT NULL
                       AND i.resolved_at IS NOT NULL",
                    params![scope.org_id, incident],
                    |row| {
                        let fields = ReportFields {
                            what_happened: row.get(0)?,
                            impact: row.get(1)?,
                            cause: row.get(2)?,
                            follow_up: row.get(3)?,
                        };
                        let services = std::mem::take(&mut components).join(", ");
                        let text = fields.text(page.locale(), row.get(4)?, row.get(5)?, &services);
                        Ok((text, row.get(6)?))
                    },
                )
                .optional()?
                .ok_or(Error::NotFound)?;
            (status, automatic) = (None, false);
        }
        let leave = self.leave_url(page, subscriber)?;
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
                leave: leave.as_str(),
            },
        );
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

/// The report goes to those the incident concerned and who followed the page before it was over.
fn queue_report(tx: &Transaction<'_>, scope: &OrgScope, page: i64, incident: i64, now: i64) -> Result<()> {
    // Published again before it left: once is enough.
    tx.execute(
        "DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3 AND report = 1",
        params![scope.org_id, page, incident],
    )?;
    tx.execute(
        "INSERT INTO page_delivery
             (org_id, page_id, subscriber_id, incident_id, update_id, report, expires_at, next_attempt_at)
         SELECT s.org_id, s.page_id, s.id, i.id, (
                 SELECT max(u.id) FROM incident_update AS u WHERE u.org_id = i.org_id AND u.incident_id = i.id
             ), 1, ?4 + ?5, ?4
         FROM page_subscriber AS s JOIN incident AS i ON i.org_id = s.org_id AND i.page_id = s.page_id
         WHERE i.org_id = ?1 AND i.page_id = ?2 AND i.id = ?3 AND s.created_at <= i.resolved_at
           AND (s.whole_page = 1 OR EXISTS (
               SELECT 1 FROM page_subscriber_component AS c
               JOIN incident_component AS x
                 ON (x.org_id, x.page_id, x.component_id) = (c.org_id, c.page_id, c.component_id)
               WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id) AND x.incident_id = i.id
           ))",
        params![scope.org_id, page, incident, now, KEEP_FOR],
    )?;
    Ok(())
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
    /// it is over, even if their service has left it since. The end is never sent to somebody who
    /// was not told about the start. A message that has not left yet gives way to this one.
    fn queue(&self, tx: &Transaction<'_>, now: i64) -> Result<()> {
        let (org, page, incident) = (self.scope.org_id, self.page_id, self.incident_id);
        tx.execute(
            "INSERT INTO page_delivery
                 (org_id, page_id, subscriber_id, incident_id, update_id, expires_at, next_attempt_at)
             SELECT s.org_id, s.page_id, s.id, ?3, ?4, ?6 + ?7, ?6
             FROM page_subscriber AS s LEFT JOIN page_subscriber_incident AS told
               ON (told.org_id, told.page_id, told.incident_id, told.subscriber_id) = (s.org_id, s.page_id, ?3, s.id)
             WHERE s.org_id = ?1 AND s.page_id = ?2 AND CASE
                 WHEN told.update_id = ?4 THEN 0
                 WHEN told.update_id IS NOT NULL THEN ?5 OR s.every_update OR EXISTS (
                     SELECT 1 FROM page_delivery AS d
                     WHERE (d.org_id, d.page_id, d.subscriber_id, d.incident_id) = (s.org_id, s.page_id, s.id, ?3)
                 )
                 ELSE NOT ?5 AND (s.whole_page = 1 OR EXISTS (
                     SELECT 1 FROM page_subscriber_component AS c
                     JOIN incident_component AS x
                       ON (x.org_id, x.page_id, x.component_id) = (c.org_id, c.page_id, c.component_id)
                     WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id) AND x.incident_id = ?3
                 ))
             END",
            params![org, page, incident, self.id, self.resolved, now, KEEP_FOR],
        )?;
        tx.execute(
            "DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3 AND update_id <> ?4
               AND subscriber_id IN (SELECT subscriber_id FROM page_delivery WHERE update_id = ?4)",
            params![org, page, incident, self.id],
        )?;
        if self.resolved {
            tx.execute(
                "DELETE FROM page_subscriber_incident WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3",
                params![org, page, incident],
            )?;
        } else {
            tx.execute(
                "INSERT INTO page_subscriber_incident (org_id, page_id, incident_id, subscriber_id, update_id)
                 SELECT org_id, page_id, incident_id, subscriber_id, update_id FROM page_delivery WHERE update_id = ?1
                 ON CONFLICT DO UPDATE SET update_id = excluded.update_id",
                [self.id],
            )?;
        }
        Ok(())
    }
}
