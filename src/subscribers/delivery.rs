//! The queue of the messages to subscribers, apart from the one of the team's alerts.

use super::browser::{Address, Notice, Push};
use super::maintenance;
use super::message::{self, Message, News};
use super::sms::{Sent, Sms};
use super::{Pending, Subscribers};
use crate::crypto::{open_with_aad, Secret};
use crate::error::{Context, Error, Result};
use crate::http::admin::identity::purge_limits;
use crate::http::admin::mail::{SmtpError, SmtpTransport};
use crate::probe::{restricted_client, tls};
use crate::public_json::PagePublication;
use crate::store::incidents::{IncidentStatus, ReportFields};
use crate::store::pages::{email_aad, email_enabled_in, subscription_enabled_in};
use crate::store::public_status::PublishedPage;
use crate::store::quotas::{admit_page_email, page_email_allowance, return_page_email, PageEmail};
use crate::store::OrgScope;
use crate::target_policy::Targets;
use aws_lc_rs::signature::EcdsaKeyPair;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::future::join_all;
use rusqlite::{params, OptionalExtension, Transaction};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::watch;
use url::Url;

#[cfg(test)]
#[path = "sms_tests.rs"]
mod sms_tests;

/// The relay may limit its connections, and the alerts of the team need some.
const BATCH: i64 = 4;
/// Longer than one attempt: a claim that outlives it was interrupted.
const LEASE: i64 = 60;
/// News older than this would mislead more than it would inform.
pub(crate) const KEEP_FOR: i64 = 6 * 60 * 60;
const MAX_RETRY_DELAY: i64 = 15 * 60;
/// How many times one person may receive the same message, when the relay takes it without saying
/// so, and how many confirmations a stranger may cause.
const MAX_COPIES: u32 = 5;
/// Before another attempt on a relay that takes no message at all.
const RELAY_PAUSE: Duration = Duration::from_secs(30);
/// How many incidents one round queues. The next round takes the others.
const INCIDENTS_AT_ONCE: usize = 100;

pub struct Deliveries {
    subscribers: Subscribers,
    smtp: Option<SmtpTransport>,
    targets: Targets,
    sms_client: OnceLock<Result<reqwest::Client>>,
    /// The last organisation served: the next batch starts after it.
    turn: AtomicI64,
}

#[derive(Clone)]
pub(super) struct Job {
    pub(super) id: i64,
    scope: OrgScope,
    page_id: i64,
    pub(super) subscriber_id: Option<i64>,
    pub(super) update_id: Option<i64>,
    report: bool,
    announcement_id: Option<i64>,
    maintenance_message: Option<String>,
    pub(super) request: Option<Vec<u8>>,
    expires_at: i64,
    attempts: u32,
}

pub(super) struct Envelope {
    pub recipient: Secret,
    pub message: Message,
    pub leave: Option<Url>,
}

enum Outcome {
    Sent,
    /// Refused for good, or no longer wanted.
    Dropped,
    Failed(SmtpError),
    RetryPush,
    RetrySms,
    Gone(Vec<u8>),
}

enum Delivery {
    Email(Envelope),
    Sms(Sms),
    Browser {
        address: Address,
        sealed: Vec<u8>,
        notice: Notice,
        key: EcdsaKeyPair,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    More,
    Idle,
    RelayDown,
}

impl Deliveries {
    pub(crate) fn new(subscribers: Subscribers, smtp: Option<SmtpTransport>, targets: Targets) -> Self {
        Self {
            subscribers,
            smtp,
            targets,
            sms_client: OnceLock::new(),
            turn: AtomicI64::new(0),
        }
    }

    pub(crate) async fn run(&self, mut stop: watch::Receiver<bool>) {
        // Let an accepted SMTP message be recorded before stopping the worker.
        while !*stop.borrow() {
            let pause = match self.run_once().await {
                Ok(Next::More) => continue,
                Ok(Next::RelayDown) => RELAY_PAUSE,
                Ok(Next::Idle) => Duration::from_secs(1),
                Err(error) => {
                    tracing::warn!(%error, "cannot send the messages to subscribers");
                    Duration::from_secs(1)
                }
            };
            tokio::select! {
                _ = stop.wait_for(|requested| *requested) => break,
                _ = tokio::time::sleep(pause) => {}
            }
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

    /// The organisations take turns, so that a page with many subscribers does not hold back the
    /// messages of the others. Somebody waits in front of the screen for a confirmation: it goes first.
    async fn claim(&self, now: i64) -> Result<Vec<Job>> {
        let last = self.turn.load(Ordering::Relaxed);
        let mail = self.smtp.is_some();
        let jobs = self
            .subscribers
            .store
            .write(move |tx| {
                let mut due = tx.prepare(
                    "SELECT id FROM (
                         SELECT d.id, d.org_id, d.request IS NULL AS news, row_number() OVER (
                             PARTITION BY d.org_id, d.request IS NULL ORDER BY d.next_attempt_at, d.id
                         ) AS place
                         FROM organization AS o JOIN page_delivery AS d ON d.id IN (
                             SELECT queued.id FROM page_delivery AS queued WHERE queued.org_id = o.id AND queued.next_attempt_at <= ?1
                             AND (?4 OR EXISTS (SELECT 1 FROM page_subscriber AS s
                                               WHERE s.id = queued.subscriber_id AND s.kind IN ('browser', 'sms')))
                             ORDER BY request IS NULL, next_attempt_at, id LIMIT ?2
                         )
                         WHERE o.suspended_at IS NULL
                     ) ORDER BY news, place, org_id <= ?3, org_id LIMIT ?2",
                )?;
                let mut claim = tx.prepare(
                    "UPDATE page_delivery SET attempts = attempts + 1, next_attempt_at = ?2 WHERE id = ?1
                     RETURNING id, org_id, page_id, subscriber_id, update_id, report, request, expires_at, attempts,
                               announcement_id, maintenance_message",
                )?;
                let ids = due
                    .query_map(params![now, BATCH, last, mail], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                let jobs = ids.into_iter().map(|id| {
                    claim.query_row([id, now + LEASE], |row| {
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
                            announcement_id: row.get(9)?,
                            maintenance_message: row.get(10)?,
                        })
                    })
                });
                Ok(jobs.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        if let Some(job) = jobs.last() {
            self.turn.store(job.scope.org_id, Ordering::Relaxed);
        }
        Ok(jobs)
    }

    async fn process(&self, job: Job, now: i64) -> Result<Outcome> {
        let outcome = match self.subscribers.envelope(&job, now).await {
            Ok(Some(Delivery::Email(envelope))) => {
                let Envelope {
                    recipient,
                    message,
                    leave,
                } = envelope;
                let Some(smtp) = &self.smtp else {
                    return Err(Error::Code("missing mail relay"));
                };
                let sent = smtp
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
            Ok(Some(Delivery::Browser {
                address,
                sealed,
                notice,
                key,
            })) => {
                match address
                    .send(&notice, &key, &self.targets, now, job.expires_at - now)
                    .await?
                {
                    Push::Sent => Outcome::Sent,
                    Push::Gone => Outcome::Gone(sealed),
                    Push::Retry => Outcome::RetryPush,
                    Push::Drop => Outcome::Dropped,
                }
            }
            Ok(Some(Delivery::Sms(sms))) => {
                let client = self
                    .sms_client
                    .get_or_init(|| {
                        restricted_client(tls::client_config(false)).or_code("cannot initialize SMS client")
                    })
                    .as_ref()
                    .map_err(Clone::clone)?;
                match sms.send(&self.targets, client).await? {
                    Sent::Accepted => Outcome::Sent,
                    Sent::Refused => Outcome::Dropped,
                    Sent::Retry => Outcome::RetrySms,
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
            Outcome::RetryPush | Outcome::RetrySms => job.attempts < MAX_COPIES,
            _ => false,
        };
        let failed = matches!(outcome, Outcome::Failed(_));
        let accepted_at = matches!(outcome, Outcome::Sent).then(|| (self.subscribers.clock)());
        let gone = match &outcome {
            Outcome::Gone(sealed) => Some(sealed.clone()),
            _ => None,
        };
        self.subscribers
            .store
            .write(move |tx| {
                if let Some(sealed) = gone {
                    tx.execute(
                        "DELETE FROM page_subscriber WHERE id = ?1 AND kind = 'browser' AND address = ?2",
                        params![job.subscriber_id, sealed],
                    )?;
                }
                if failed {
                    return_page_email(tx, job.scope, job.kind(), now)?;
                }
                if let (Some(at), Some(id), Some(subscriber), Some(message)) =
                    (accepted_at, job.announcement_id, job.subscriber_id, job.maintenance_message.as_deref())
                {
                    maintenance::accepted(tx, job.scope, job.page_id, id, subscriber, message, at)?;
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
                    if let Some(subscriber) = job.subscriber_id.filter(|_| job.request.is_some()) {
                        tx.execute(
                            "DELETE FROM page_subscriber WHERE id = ?1 AND sms_purpose = 'test'
                             AND sms_code IS NULL AND NOT EXISTS (SELECT 1 FROM page_delivery
                                 WHERE org_id = ?2 AND page_id = ?3 AND subscriber_id = ?1)",
                            params![subscriber, job.scope.org_id, job.page_id],
                        )?;
                    }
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
    pub(crate) async fn announce(&self, now: i64, turn: &AtomicI64) -> Result<()> {
        self.maintenance_due(now).await?;
        // One incident at a time: the other writes of the instance pass in between.
        for _ in 0..INCIDENTS_AT_ONCE {
            match self.announce_next(now, turn.load(Ordering::Relaxed)).await? {
                Some(org) => turn.store(org, Ordering::Relaxed),
                None => break,
            }
        }
        Ok(())
    }

    /// Queue one incident of the organisation that comes after `last`, and name that organisation.
    /// Its reports wait for its updates: a report comes after the end of its incident.
    async fn announce_next(&self, now: i64, last: i64) -> Result<Option<i64>> {
        let mail = self.mail;
        self.store
            .write(move |tx| {
                tx.execute("DELETE FROM page_delivery WHERE expires_at <= ?1", [now])?;
                tx.execute(
                    "DELETE FROM page_subscriber WHERE kind = 'sms' AND (sms_until <= ?1 OR
                     (sms_purpose = 'test' AND sms_code IS NULL AND NOT EXISTS
                         (SELECT 1 FROM page_delivery AS d WHERE (d.org_id, d.page_id, d.subscriber_id) =
                             (page_subscriber.org_id, page_subscriber.page_id, page_subscriber.id))))",
                    [now],
                )?;
                purge_limits(tx, now)?;
                let next: Option<(_, i64, i64, Option<i64>, bool)> = tx
                    .query_row(
                        "SELECT org_id, page_id, incident_id, update_id, resolved FROM (
                             SELECT u.org_id, i.page_id, i.id AS incident_id, max(u.id) AS update_id,
                                    u.status = 'resolved' AS resolved
                             FROM incident_update AS u
                             JOIN incident AS i ON i.org_id = u.org_id AND i.id = u.incident_id
                             WHERE u.announced = 0 AND i.published_at IS NOT NULL
                             GROUP BY i.id
                             UNION ALL
                             SELECT r.org_id, i.page_id, i.id, NULL, 1
                             FROM incident_report AS r
                             JOIN incident AS i ON i.org_id = r.org_id AND i.id = r.incident_id
                             WHERE r.to_announce = 1
                         ) ORDER BY org_id <= ?1, org_id, update_id IS NULL, update_id, incident_id LIMIT 1",
                        [last],
                        |row| {
                            let scope = OrgScope { org_id: row.get(0)? };
                            Ok((scope, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
                        },
                    )
                    .optional()?;
                let Some((scope, page_id, incident_id, update_id, resolved)) = next else {
                    return Ok(None);
                };
                let mail = mail && email_enabled_in(&scope, tx, page_id)?;
                if let Some(id) = update_id {
                    let update = Update {
                        id,
                        scope,
                        page_id,
                        incident_id,
                        resolved,
                    };
                    if mail {
                        update.queue(tx, now, "email")?;
                    }
                    if subscription_enabled_in(&scope, tx, page_id, "browser")? {
                        update.queue(tx, now, "browser")?;
                    }
                    if subscription_enabled_in(&scope, tx, page_id, "sms")? {
                        update.queue(tx, now, "sms")?;
                    }
                    tx.execute(
                        "UPDATE incident_update SET announced = 1
                         WHERE org_id = ?1 AND incident_id = ?2 AND id <= ?3 AND announced = 0",
                        params![scope.org_id, incident_id, id],
                    )?;
                } else {
                    if mail {
                        queue_report(tx, scope, page_id, incident_id, now)?;
                    }
                    tx.execute(
                        "UPDATE incident_report SET to_announce = 0 WHERE org_id = ?1 AND incident_id = ?2",
                        params![scope.org_id, incident_id],
                    )?;
                }
                Ok(Some(scope.org_id))
            })
            .await
    }

    /// Nothing for a message that no longer concerns anybody.
    async fn envelope(&self, job: &Job, now: i64) -> Result<Option<Delivery>> {
        let repo = self.clone();
        let (scope, page_id, expires_at) = (job.scope, job.page_id, job.expires_at);
        let (subscriber_id, update_id, request) = (job.subscriber_id, job.update_id, job.request.clone());
        let (kind, report) = (job.kind(), job.report);
        let (announcement, message) = (job.announcement_id, job.maintenance_message.clone());
        let (id, attempts) = (job.id, job.attempts);
        let job = job.clone();
        self.store
            .write(move |tx| {
                let page = repo.pages.page_at_its_address(tx, &scope, page_id)?;
                if now >= expires_at
                    || !tx
                        .prepare("SELECT 1 FROM page_delivery WHERE id = ?1 AND attempts = ?2")?
                        .exists(params![id, attempts])?
                {
                    return Ok(None);
                }
                if let Some(subscriber) = subscriber_id {
                    if tx.prepare("SELECT 1 FROM page_subscriber WHERE id = ?1 AND kind = 'sms'")?.exists([subscriber])? {
                        return Ok(repo.sms_envelope(tx, &page, &job, now)?.map(Delivery::Sms));
                    }
                }
                if let (Some(subscriber), Some(update)) = (subscriber_id, update_id) {
                    let sealed: Option<Vec<u8>> = tx.query_row(
                        "SELECT address FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND id = ?3 AND kind = 'browser'",
                        params![scope.org_id, page_id, subscriber], |row| row.get(0),
                    ).optional()?;
                    if let Some(sealed) = sealed {
                        if !subscription_enabled_in(&scope, tx, page_id, "browser")? || report {
                            return Ok(None);
                        }
                        let address = repo.browser_address(&page, &sealed)?;
                        let url = Url::parse(&address.page_url).map_err(|_| Error::NotFound)?;
                        let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
                        let matching = if url.path() == "/" {
                            repo.pages.page_for_visitor(tx, host, None).ok()
                                .is_some_and(|served| served.id() == page_id && served.canonical_url() == address.page_url)
                        } else {
                            repo.pages.page_origin().join(&format!("p/{}/", page.slug())).ok().as_ref() == Some(&url)
                        };
                        if !matching {
                            tx.execute("DELETE FROM page_subscriber WHERE id = ?1", [subscriber])?;
                            return Ok(None);
                        }
                        let notice = tx.query_row(
                            "SELECT i.name, i.public_id, u.status, u.body_text, i.push_topic
                             FROM incident_update AS u JOIN incident AS i ON i.org_id = u.org_id AND i.id = u.incident_id
                             WHERE u.org_id = ?1 AND i.page_id = ?2 AND u.id = ?3 AND i.published_at IS NOT NULL",
                            params![scope.org_id, page_id, update],
                            |row| {
                                let name: String = row.get(0)?;
                                let public_id: String = row.get(1)?;
                                let status = message::status(page.locale(), row.get(2)?);
                                let body: String = row.get(3)?;
                                Ok(Notice {
                                    title: format!("{} · {status}", name.chars().take(120).collect::<String>()),
                                    body: body.chars().take(380).collect(),
                                    url: format!("{}incidents/{public_id}", address.page_url),
                                    tag: row.get(4)?,
                                })
                            },
                        ).optional()?.ok_or(Error::NotFound)?;
                        return Ok(Some(Delivery::Browser { address, sealed, notice, key: repo.vapid(tx)? }));
                    }
                }
                if !repo.mail || !email_enabled_in(&scope, tx, page_id)? {
                    return Ok(None);
                }
                let envelope = match (subscriber_id, update_id, request, announcement, message) {
                    (Some(subscriber), _, _, Some(announcement), Some(message)) => {
                        repo.maintenance_envelope(tx, &page, subscriber, announcement, &message, now)?
                    }
                    (Some(subscriber), Some(update), _, _, _) => {
                        Some(repo.news(tx, &page, subscriber, update, report)?)
                    }
                    (_, _, Some(request), _, _) => Some(repo.confirmation(tx, &page, &request)?),
                    _ => None,
                };
                if envelope.is_none() {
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
                Ok(envelope.map(Delivery::Email))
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
        let recipient = self.recipient(tx, page, subscriber)?;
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

    pub(super) fn recipient(&self, tx: &Transaction<'_>, page: &PublishedPage, subscriber: i64) -> Result<Secret> {
        let scope = page.scope();
        let address: Vec<u8> = tx
            .query_row(
                "SELECT address FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page.id(), subscriber],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        open_with_aad(&self.key, &address, email_aad(&scope, page.id()).as_bytes())
    }
}

pub(super) fn title(tx: &Transaction<'_>, page: &PublishedPage) -> Result<String> {
    Ok(tx.query_row(
        "SELECT title FROM status_page WHERE org_id = ?1 AND id = ?2",
        params![page.scope().org_id, page.id()],
        |row| row.get(0),
    )?)
}

/// The messages of one kind that wait for their turn, without those that `update` replaces.
pub(super) fn waiting(tx: &Transaction<'_>, scope: OrgScope, kind: PageEmail, update: Option<&Update>) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT count(*) FROM page_delivery AS d WHERE org_id = ?1 AND (request IS NULL) = ?2
           AND NOT coalesce(incident_id = ?3 AND update_id <> ?4, 0)
           AND (subscriber_id IS NULL OR EXISTS (SELECT 1 FROM page_subscriber AS s
                WHERE s.id = d.subscriber_id AND s.kind = 'email'))",
        params![
            scope.org_id,
            kind == PageEmail::News,
            update.map(|update| update.incident_id),
            update.map(|update| update.id)
        ],
        |row| row.get(0),
    )?)
}

/// How many messages of news may still be queued today, negative without a limit. One beyond it
/// would never leave, and every organisation shares the queue.
pub(super) fn room(tx: &Transaction<'_>, scope: OrgScope, update: Option<&Update>, now: i64) -> Result<i64> {
    match page_email_allowance(tx, scope, PageEmail::News, now)? {
        Some(allowance) => Ok((i64::from(allowance.left) - waiting(tx, scope, PageEmail::News, update)?).max(0)),
        None => Ok(-1),
    }
}

/// The report goes to those the incident concerned and who followed the page before it was over.
fn queue_report(tx: &Transaction<'_>, scope: OrgScope, page: i64, incident: i64, now: i64) -> Result<()> {
    let room = room(tx, scope, None, now)?;
    tx.execute(
        "INSERT INTO page_delivery
             (org_id, page_id, subscriber_id, incident_id, update_id, report, expires_at, next_attempt_at)
         SELECT s.org_id, s.page_id, s.id, i.id, (
                 SELECT max(u.id) FROM incident_update AS u WHERE u.org_id = i.org_id AND u.incident_id = i.id
             ), 1, ?4 + ?5, ?4
         FROM page_subscriber AS s JOIN incident AS i ON i.org_id = s.org_id AND i.page_id = s.page_id
         WHERE i.org_id = ?1 AND i.page_id = ?2 AND i.id = ?3 AND s.kind = 'email' AND s.created_at <= i.resolved_at
           AND (s.whole_page = 1 OR EXISTS (
               SELECT 1 FROM page_subscriber_component AS c
               JOIN incident_component AS x
                 ON (x.org_id, x.page_id, x.component_id) = (c.org_id, c.page_id, c.component_id)
               WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id) AND x.incident_id = i.id
           ))
         ORDER BY s.id LIMIT ?6",
        params![scope.org_id, page, incident, now, KEEP_FOR, room],
    )?;
    Ok(())
}

pub(super) struct Update {
    id: i64,
    scope: OrgScope,
    page_id: i64,
    incident_id: i64,
    resolved: bool,
}

impl Update {
    /// By default a subscriber hears about an incident once when it starts for them, and once when
    /// it is over, even if their service has left it since. The end is never sent to somebody who
    /// was not told about the start, even when the daily limit is the reason. A message that has
    /// not left yet gives way to this one.
    fn queue(&self, tx: &Transaction<'_>, now: i64, kind: &str) -> Result<()> {
        let (org, page, incident) = (self.scope.org_id, self.page_id, self.incident_id);
        let room = if kind == "email" {
            room(tx, self.scope, Some(self), now)?
        } else {
            -1
        };
        tx.execute(
            "INSERT INTO page_delivery
                 (org_id, page_id, subscriber_id, incident_id, update_id, expires_at, next_attempt_at)
             SELECT s.org_id, s.page_id, s.id, ?3, ?4, ?6 + ?7, ?6
             FROM page_subscriber AS s LEFT JOIN page_subscriber_incident AS told
               ON (told.org_id, told.page_id, told.incident_id, told.subscriber_id) = (s.org_id, s.page_id, ?3, s.id)
             WHERE s.org_id = ?1 AND s.page_id = ?2 AND s.kind = ?9
               AND (s.kind <> 'sms' OR (s.sms_purpose = 'incidents' AND s.sms_code IS NULL)) AND CASE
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
             END
             ORDER BY told.update_id IS NULL, s.id LIMIT ?8",
            params![org, page, incident, self.id, self.resolved, now, KEEP_FOR, room, kind],
        )?;
        if kind == "browser" {
            tx.execute(
                "UPDATE incident SET push_topic = lower(hex(randomblob(16))) WHERE org_id = ?1 AND id = ?2 AND push_topic IS NULL
                 AND EXISTS (SELECT 1 FROM page_delivery AS d WHERE d.update_id = ?3)",
                params![org, incident, self.id],
            )?;
        }
        tx.execute(
            "DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3 AND update_id <> ?4
               AND subscriber_id IN (SELECT subscriber_id FROM page_delivery WHERE update_id = ?4)",
            params![org, page, incident, self.id],
        )?;
        if self.resolved {
            tx.execute(
                "DELETE FROM page_subscriber_incident WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3
                   AND subscriber_id IN (SELECT id FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = ?4)",
                params![org, page, incident, kind],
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
