pub(crate) mod channel;
mod discord;
mod email;
mod google_chat;
mod gotify;
mod matrix;
mod mattermost;
mod ntfy;
mod pushover;
mod slack;
mod teams;
mod telegram;
mod webhook;

#[cfg(test)]
mod tests;

use crate::clock;
use crate::crypto::Key;
use crate::engine::{cert, Beat, Notify, Status};
use crate::error::{Context, Error, Result};
use crate::http::admin::mail::SmtpTransport;
use crate::http::admin::status_admin::paths;
use crate::http::console;
use crate::monitor::valid_web_url;
use crate::probe::{restricted_client, tls};
use crate::store::collectors::CollectorEvent;
use crate::store::domain::{Alert as DomainAlert, Event as DomainEvent};
use crate::store::incidents::{self, IncidentNotice, NoticeState};
use crate::store::{quotas, OrgScope, OutboxEvent, PendingDelivery, Store};
use crate::target_policy::{is_refused, Targets};
use channel::{Credentials, Field, Kind};
use futures_util::stream::{FuturesUnordered, StreamExt};
use http::{header, HeaderMap, StatusCode};
use std::collections::BTreeSet;
use std::time::{Duration, UNIX_EPOCH};
use tokio::{sync::watch, time};
use tracing::instrument::WithSubscriber;
use url::Url;
use uuid::Uuid;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Organisations served at the same time, each with one delivery in progress.
const PARALLEL_TURNS: usize = 16;
/// After this time an organisation leaves its place to the next one.
const TURN: Duration = Duration::from_secs(10);
/// How long an outage alert waits for the incident it links to. The observer
/// reads new beats every 5 s: without it, the alert leaves without a link.
const INCIDENT_WAIT_S: i64 = 15;
const TEST_TEXT: &str = "This is a test notification.";
const TEST_NAME: &str = "Notification test";

/// A single consumer for the server's durable outbox. Each organisation has its
/// own turn, so that slow destinations only delay their owner. The writer is free
/// during network I/O. A cancelled send leaves its row ready for the next run.
pub struct Worker {
    store: Store,
    key: Key,
    client: reqwest::Client,
    smtp: Option<SmtpTransport>,
    telegram_api: Option<Url>,
    pushover_api: Url,
    targets: Targets,
    public_url: Option<Url>,
}

impl Worker {
    pub fn new(store: Store, key: Key) -> Result<Self> {
        let client = restricted_client(tls::client_config(false)).or_code("cannot initialize notification client")?;
        Ok(Self {
            store,
            key,
            client,
            smtp: None,
            telegram_api: None,
            pushover_api: Url::parse(pushover::API).or_code("invalid Pushover API base URL")?,
            targets: Targets::default(),
            public_url: None,
        })
    }

    /// Follow the target policy of the process, now and after each change.
    pub fn with_targets(mut self, targets: Targets) -> Self {
        self.targets = targets;
        self
    }

    /// Link the alerts to the incidents they announce.
    pub fn with_public_url(mut self, public_url: Url) -> Self {
        self.public_url = Some(public_url);
        self
    }

    pub fn with_smtp(mut self, smtp: SmtpTransport) -> Self {
        self.smtp = Some(smtp);
        self
    }

    /// The instance supplies the Bot API base URL.
    pub fn with_telegram_api(mut self, base: Url) -> Result<Self> {
        if !valid_web_url(&base) || base.query().is_some() {
            return Err(Error::Code("invalid Telegram API base URL"));
        }
        self.telegram_api = Some(base);
        Ok(self)
    }

    /// Point the fixed Pushover service at a synthetic peer.
    #[doc(hidden)]
    pub fn with_pushover_api(mut self, base: Url) -> Self {
        self.pushover_api = base;
        self
    }

    /// Process one batch of due work using the supplied UTC Unix time.
    pub async fn run_once(&mut self, now: i64) -> Result<()> {
        self.deliver_due(|| now).await
    }

    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        tokio::select! {
            biased;
            _ = stop.wait_for(|requested| *requested) => {}
            _ = self.poll() => {}
        }
    }

    async fn poll(&self) {
        let mut turns = FuturesUnordered::new();
        let mut busy = BTreeSet::new();
        let mut last = 0;
        let mut ticks = time::interval(POLL_INTERVAL);
        ticks.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            let outcome = tokio::select! {
                Some((organization, outcome)) = turns.next() => {
                    busy.remove(&organization);
                    outcome
                }
                _ = ticks.tick() => match self.store.organizations_with_due_deliveries(clock::now()).await {
                    Ok(due) => {
                        for scope in next_turns(due, &busy, last) {
                            last = scope.org_id;
                            busy.insert(last);
                            turns.push(async move { (scope.org_id, self.deliver(scope, clock::now).await) });
                        }
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
            };
            if outcome.is_err() {
                tracing::warn!(outcome = "outbox_error", "notification outbox poll failed");
            }
        }
    }

    async fn deliver_due(&self, now: impl Fn() -> i64) -> Result<()> {
        for scope in self.store.organizations_with_due_deliveries(now()).await? {
            self.deliver(scope, &now).await?;
        }
        Ok(())
    }

    async fn deliver(&self, scope: OrgScope, now: impl Fn() -> i64) -> Result<()> {
        let started = time::Instant::now();
        for id in self.store.due_delivery_ids(&scope, now()).await? {
            if started.elapsed() >= TURN {
                break;
            }
            let job = match self.store.load_delivery(&scope, id, now()).await {
                Ok(job) => job,
                // A concurrent edit can remove a channel or monitor and cascade to its jobs.
                Err(Error::NotFound) => continue,
                Err(error) => return Err(error),
            };
            let expires_at = job.created_at.saturating_add(clock::DAY);
            let started_at = now();
            let remaining = expires_at.saturating_sub(started_at);
            let notices = match self.notices(&scope, &job).await? {
                Some(notices) => notices,
                None if started_at.saturating_sub(job.created_at) < INCIDENT_WAIT_S => continue,
                None => vec![],
            };
            let is_email = job.kind == Kind::Email.code();
            let outcome = if remaining <= 0 {
                Outcome::Dropped("expired")
            } else if !job.enabled {
                Outcome::Dropped("disabled")
            } else if is_email
                && !self
                    .store
                    .read(move |conn| quotas::has_room_for_email(conn, scope, started_at))
                    .await?
            {
                Outcome::Dropped("mail_limit_reached")
            } else {
                let deadline = SEND_TIMEOUT.min(Duration::from_secs(remaining as u64));
                time::timeout(
                    deadline,
                    self.send(&scope, &job, &notices, started_at)
                        .with_subscriber(tracing::Dispatch::none()),
                )
                .await
                .unwrap_or(Outcome::Transport("timeout"))
            };
            let attempted_at = now();
            let next_attempt = outcome.retry_at(attempted_at, job.attempts);
            let (code, next_attempt) = match next_attempt {
                Some(_) if attempted_at >= expires_at => ("expired".into(), None),
                Some(next) => (outcome.code(), Some(next.min(expires_at))),
                None => (outcome.code(), None),
            };
            tracing::debug!(outcome = %code, "notification delivery attempt");
            let sent_email = is_email && matches!(outcome, Outcome::Sent);
            self.store
                .finish_delivery(&scope, job, attempted_at, code, next_attempt)
                .await?;
            if sent_email {
                self.store
                    .write(move |tx| quotas::count_email(tx, scope, attempted_at))
                    .await?;
            }
        }
        Ok(())
    }

    /// What visitors read or are about to read about this alert.
    async fn notices(&self, scope: &OrgScope, job: &PendingDelivery) -> Result<Option<Vec<Notice>>> {
        let (Some(public_url), Some(_)) = (&self.public_url, job.monitor_id) else {
            return Ok(Some(vec![]));
        };
        let Ok(event) = serde_json::from_str::<OutboxEvent>(&job.payload) else {
            return Ok(Some(vec![]));
        };
        let found = incidents::notices(&self.store, *scope, &event.beat, event.notify).await?;
        Ok(found.map(|found| {
            found
                .into_iter()
                .map(|incident| Notice {
                    url: incident_url(public_url, &incident, console::enabled()),
                    incident,
                })
                .collect()
        }))
    }

    async fn send(&self, scope: &OrgScope, job: &PendingDelivery, notices: &[Notice], started_at: i64) -> Outcome {
        let Some((event, mut message)) = DeliveryEvent::from_job(scope, job) else {
            return Outcome::Dropped("invalid_event");
        };
        for notice in notices {
            message.text.push('\n');
            message.text.push_str(&notice.text());
        }
        let Ok(kind) = Kind::from_code(&job.kind) else {
            return Outcome::Dropped("invalid_channel");
        };
        let Ok(credentials) = Credentials::open(kind, *scope, &self.key, &job.config) else {
            return Outcome::Dropped("invalid_channel");
        };
        let guard = match kind {
            // One address for everyone, chosen by the operator.
            Kind::Telegram | Kind::Pushover => None,
            _ => self.targets.guard(),
        };
        let client = guard.as_deref().map_or(&self.client, |guard| guard.client(false));
        let request = match kind {
            Kind::Ntfy => ntfy::request(client, &credentials, &message.text),
            Kind::Telegram => telegram::request(client, self.telegram_api.as_ref(), &credentials, &message.text),
            Kind::Gotify => gotify::request(client, &credentials, &message.text),
            Kind::Pushover => pushover::request(client, &self.pushover_api, &credentials, &message.text),
            Kind::Matrix => matrix::request(client, &credentials, job, &message.text),
            Kind::Email => return email::send(self.smtp.as_ref(), &credentials, &message.text, guard.is_some()).await,
            Kind::Sms => {
                use crate::subscribers::sms::{Sent, Sms};
                if matches!(message.event, "test" | crate::subscribers::sms::LIMIT_EVENT) {
                    return Outcome::Dropped("invalid_event");
                }
                let Some(id) = credentials
                    .get(Field::SmsContact)
                    .and_then(|value| value.expose().parse().ok())
                else {
                    return Outcome::Dropped("invalid_channel");
                };
                let Some(origin) = self.public_url.clone() else {
                    return Outcome::Dropped("invalid_channel");
                };
                let scope = *scope;
                let key = self.key.clone();
                let idempotency = base64::Engine::encode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    key.digest(
                        "sms:team-delivery",
                        &format!("{}:{}:{}:{}", scope.org_id, job.id, job.created_at, job.payload),
                    ),
                );
                let name = match event {
                    DeliveryEvent::Monitor(_, name) | DeliveryEvent::Domain(_, name) => name.to_owned(),
                    DeliveryEvent::Collector(event) => event.name,
                };
                let sms = self
                    .store
                    .write(move |tx| {
                        Sms::for_team(
                            tx,
                            scope,
                            &key,
                            id,
                            &origin,
                            (&name, message.event, idempotency),
                            started_at,
                        )
                    })
                    .await;
                return match sms {
                    Ok(Some(sms)) => match sms.send(&self.targets, &self.client).await {
                        Ok(Sent::Accepted) => Outcome::Sent,
                        Ok(Sent::Retry) => Outcome::Transport("network_error"),
                        _ => Outcome::Dropped("sms_refused"),
                    },
                    Ok(None) => Outcome::Dropped("sms_limit_reached"),
                    Err(_) => Outcome::Dropped("sms_refused"),
                };
            }
            _ => webhook_request(client, kind, &credentials, &event, &message, notices),
        };
        let request = match request {
            Ok(request) => request.header(header::CONTENT_TYPE, "application/json").build(),
            Err(outcome) => return outcome,
        };
        let Ok(request) = request else {
            return Outcome::Transport("network_error");
        };
        if guard.as_deref().is_some_and(|guard| !guard.allows_url(request.url())) {
            return Outcome::Dropped("target_refused");
        }
        let response = client.execute(request).await.map_err(reqwest::Error::without_url);
        match response {
            Ok(response) => {
                let outcome = Outcome::from_response(response.status(), response.headers());
                if kind == Kind::Telegram && matches!(outcome, Outcome::Http(StatusCode::TOO_MANY_REQUESTS, None)) {
                    return Outcome::Http(
                        StatusCode::TOO_MANY_REQUESTS,
                        telegram::retry_delay(response).await.map(RetryAfter::Delay),
                    );
                }
                outcome
            }
            Err(error) if error.is_timeout() => Outcome::Transport("timeout"),
            Err(error) if is_refused(&error) => Outcome::Dropped("target_refused"),
            Err(_) => Outcome::Transport("network_error"),
        }
    }
}

/// The organisations to start with, following the last one served so that none is left out.
fn next_turns(mut due: Vec<OrgScope>, busy: &BTreeSet<i64>, last: i64) -> Vec<OrgScope> {
    due.retain(|scope| !busy.contains(&scope.org_id));
    due.sort_unstable_by_key(|scope| (scope.org_id <= last, scope.org_id));
    due.truncate(PARALLEL_TURNS.saturating_sub(busy.len()));
    due
}

fn webhook_request(
    client: &reqwest::Client,
    kind: Kind,
    credentials: &Credentials,
    event: &DeliveryEvent<'_>,
    message: &Message,
    notices: &[Notice],
) -> std::result::Result<reqwest::RequestBuilder, Outcome> {
    let url = destination(credentials, Field::Url)?;
    let body = match kind {
        Kind::Webhook => match event {
            DeliveryEvent::Monitor(event, name) => webhook::body(event, name, message, notices),
            DeliveryEvent::Collector(event) => webhook::collector_body(event, message),
            DeliveryEvent::Domain(event, name) => webhook::domain_body(event, name, message),
        },
        Kind::Discord => Ok(discord::payload(&message.text).to_string().into_bytes()),
        Kind::Slack => Ok(slack::payload(&message.text).to_string().into_bytes()),
        Kind::Teams => Ok(teams::payload(&message.text).to_string().into_bytes()),
        Kind::GoogleChat => Ok(google_chat::payload(&message.text).to_string().into_bytes()),
        Kind::Mattermost => Ok(mattermost::payload(&message.text).to_string().into_bytes()),
        _ => return Err(Outcome::Dropped("invalid_channel")),
    }
    .map_err(|_| Outcome::Dropped("invalid_event"))?;
    Ok(client.post(url).body(body))
}

fn destination(credentials: &Credentials, field: Field) -> std::result::Result<Url, Outcome> {
    credentials
        .get(field)
        .and_then(|value| Url::parse(value.expose()).ok())
        .filter(valid_web_url)
        .ok_or(Outcome::Dropped("invalid_channel"))
}

/// Add path segments to a configured server that may live under a sub-path.
fn endpoint(mut base: Url, segments: &[&str]) -> std::result::Result<Url, Outcome> {
    base.path_segments_mut()
        .map_err(|_| Outcome::Dropped("invalid_channel"))?
        .pop_if_empty()
        .extend(segments);
    Ok(base)
}

/// Monitor names are written by people. Keep their punctuation out of the Markdown.
fn escape_markdown(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for letter in text.chars() {
        if matches!(letter, '\\' | '*' | '_' | '[' | ']' | '`' | '<' | '>' | '~') {
            plain.push('\\');
        }
        plain.push(letter);
    }
    plain
}

/// A monitorless job uses the same event envelope and provider message formats.
pub(crate) fn test_event(scope: OrgScope, now: i64) -> OutboxEvent {
    OutboxEvent {
        notify: Notify::Up,
        beat: Beat {
            uuid: Uuid::new_v4(),
            org_id: scope.org_id,
            monitor_id: 0,
            time: now,
            status: Status::Up,
            msg: TEST_TEXT.into(),
            ping_ms: None,
            important: false,
            duration_s: 0,
            retries: 0,
        },
    }
}

pub(crate) fn known_delivery_outcome(code: &str) -> bool {
    if let Some(status) = code.strip_prefix("http_") {
        return status.len() == 3 && StatusCode::from_bytes(status.as_bytes()).is_ok();
    }
    matches!(
        code,
        "sent"
            | "timeout"
            | "network_error"
            | "expired"
            | "disabled"
            | "invalid_event"
            | "invalid_channel"
            | "smtp_unavailable"
            | "smtp_invalid_recipient"
            | "smtp_invalid_message"
            | "smtp_message_too_large"
            | "smtp_deferred"
            | "smtp_rejected"
            | "smtp_authentication"
            | "smtp_timeout"
            | "smtp_tls"
            | "smtp_protocol"
            | "smtp_network"
            | "telegram_unavailable"
            | "target_refused"
            | "mail_limit_reached"
            | "sms_limit_reached"
            | "sms_refused"
    )
}

enum Outcome {
    Sent,
    Http(StatusCode, Option<RetryAfter>),
    Transport(&'static str),
    Dropped(&'static str),
}

impl Outcome {
    fn from_response(status: StatusCode, headers: &HeaderMap) -> Self {
        if status.is_success() {
            return Self::Sent;
        }
        let retry_after = if status == StatusCode::TOO_MANY_REQUESTS {
            headers
                .get(header::RETRY_AFTER)
                .and_then(|value| RetryAfter::parse(value.to_str().ok()?))
        } else {
            None
        };
        Self::Http(status, retry_after)
    }

    fn code(&self) -> String {
        match self {
            Self::Sent => "sent".into(),
            Self::Http(status, _) => format!("http_{}", status.as_u16()),
            Self::Transport(code) | Self::Dropped(code) => (*code).into(),
        }
    }

    fn retry_at(&self, now: i64, attempts: u32) -> Option<i64> {
        let backoff = || now.saturating_add(60 * (1_i64 << attempts.min(6)).min(60));
        match self {
            Self::Http(StatusCode::TOO_MANY_REQUESTS, retry_after) => {
                Some(retry_after.as_ref().map_or_else(backoff, |value| value.at(now)))
            }
            Self::Http(status, _) if status.is_server_error() => Some(backoff()),
            Self::Transport(_) => Some(backoff()),
            _ => None,
        }
    }
}

enum RetryAfter {
    Delay(i64),
    Date(i64),
}

impl RetryAfter {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Some(Self::Delay(value.parse().unwrap_or(i64::MAX)));
        }
        let date = httpdate::parse_http_date(value).ok()?;
        let epoch_seconds = date.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
        Some(Self::Date(epoch_seconds))
    }

    fn at(&self, now: i64) -> i64 {
        match *self {
            Self::Delay(seconds) => now.saturating_add(seconds),
            Self::Date(seconds) => seconds.max(now),
        }
    }
}

enum DeliveryEvent<'a> {
    Monitor(OutboxEvent, &'a str),
    Collector(CollectorEvent),
    Domain(DomainEvent, &'a str),
}

impl<'a> DeliveryEvent<'a> {
    fn from_job(scope: &OrgScope, job: &'a PendingDelivery) -> Option<(Self, Message)> {
        if job.collector_event_id.is_some() {
            if job.monitor_id.is_some() {
                return None;
            }
            let event: CollectorEvent = serde_json::from_str(&job.payload).ok()?;
            let message = Message {
                event: event.code(),
                days: None,
                text: event.message(),
            };
            return Some((Self::Collector(event), message));
        }
        if let Ok(event) = serde_json::from_str::<DomainEvent>(&job.payload) {
            let name = job.monitor_name.as_deref()?;
            if event.org_id != scope.org_id || Some(event.monitor_id) != job.monitor_id {
                return None;
            }
            let message = Message::domain(name, &event);
            return Some((Self::Domain(event, name), message));
        }
        let event: OutboxEvent = serde_json::from_str(&job.payload).ok()?;
        if event.beat.org_id != scope.org_id {
            return None;
        }
        match (job.monitor_id, job.monitor_name.as_deref()) {
            (Some(id), Some(name)) if id == event.beat.monitor_id => {
                let message = Message::new(name, &event);
                Some((Self::Monitor(event, name), message))
            }
            (None, None) if event.beat.monitor_id == 0 && event.beat.time == job.created_at => {
                let (name, code, text) = if event.beat.msg == crate::subscribers::sms::LIMIT_EVENT {
                    (
                        "SMS",
                        crate::subscribers::sms::LIMIT_EVENT,
                        "La limite quotidienne de SMS est atteinte.\nThe daily SMS limit has been reached.",
                    )
                } else {
                    (TEST_NAME, "test", TEST_TEXT)
                };
                Some((
                    Self::Monitor(event, name),
                    Message {
                        event: code,
                        days: None,
                        text: text.into(),
                    },
                ))
            }
            _ => None,
        }
    }
}

struct Notice {
    incident: IncidentNotice,
    url: Url,
}

impl Notice {
    fn text(&self) -> String {
        let IncidentNotice { page, state, .. } = &self.incident;
        let state = match state {
            NoticeState::Draft => format!("A message for “{page}” is ready, not published"),
            NoticeState::Scheduled(at) => format!("A message goes out on “{page}” at {}", when(*at)),
            NoticeState::Published => format!("A message is published on “{page}”"),
        };
        format!("{state}: {}", self.url)
    }
}

/// Opening this address only shows the incident: chat tools open links to build previews.
fn incident_url(public_url: &Url, incident: &IncidentNotice, console: bool) -> Url {
    let mut url = public_url.clone();
    url.set_query(None);
    if console {
        url.set_path(console::HOME);
        url.set_fragment(Some(&format!(
            "/incidents/{}?organisation={}",
            incident.incident_id, incident.organisation
        )));
    } else {
        url.set_path(&paths::incident(&incident.organisation, incident.incident_id));
    }
    url
}

struct Message {
    event: &'static str,
    days: Option<u64>,
    text: String,
}

impl Message {
    fn domain(name: &str, event: &DomainEvent) -> Self {
        let host = &event.host;
        match &event.domain_alert {
            DomainAlert::Expiry { expires_on, days } => Self {
                event: "domain_expiry",
                text: format!(
                    "⚠️ [{name}] Domain {host} expires in {days} {} ({expires_on})",
                    if *days == 1 { "day" } else { "days" }
                ),
                days: Some(u64::from(*days)),
            },
            DomainAlert::Status(status) => Self {
                event: "domain_status",
                text: format!("⚠️ [{name}] Domain {host}: {}", status.code().replace('-', " ")),
                days: None,
            },
            DomainAlert::SettingsChanged(change) => {
                let name: String = name.chars().take(80).collect();
                let mut text = format!("⚠️ [{name}] DNS settings changed for {host}");
                let more = "\nSee the monitor for all values.";
                for (record, before) in &change.before {
                    let Some(after) = change.after.get(record) else {
                        continue;
                    };
                    let label = format!("\n{record}");
                    let budget =
                        1024usize.saturating_sub(text.chars().count() + label.chars().count() + more.len() + 20);
                    if budget < 2 {
                        text.push_str(more);
                        break;
                    }
                    let values = |values: &[String]| {
                        if values.is_empty() {
                            "(none)".into()
                        } else {
                            values.join(", ")
                        }
                    };
                    let before = values(before);
                    let after = values(after);
                    if before.chars().count() + after.chars().count() <= budget {
                        text.push_str(&format!("{label}\nBefore: {before}\nAfter: {after}"));
                    } else {
                        let before: String = before.chars().take(budget / 2 - 1).collect();
                        let after: String = after.chars().take(budget / 2 - 1).collect();
                        text.push_str(&format!("{label}\nBefore: {before}…\nAfter: {after}…{more}"));
                        break;
                    }
                }
                Self {
                    event: "domain_settings_changed",
                    text,
                    days: None,
                }
            }
        }
    }

    fn new(name: &str, event: &OutboxEvent) -> Self {
        let beat = &event.beat;
        let (event, text, days) = match event.notify {
            Notify::Down => (
                "down",
                format!("🔴 [{name}] is down: {} ({})", beat.msg, when(beat.time)),
                None,
            ),
            Notify::Up => (
                "up",
                format!(
                    "✅ [{name}] is up again after {} ({})",
                    duration(beat.duration_s),
                    when(beat.time)
                ),
                None,
            ),
            Notify::Reminder { count } => (
                "reminder",
                format!("🔴 [{name}] is still down after {count} checks: {}", beat.msg),
                None,
            ),
            Notify::Certificate { not_after } => {
                let days = cert::remaining_days(not_after, beat.time);
                (
                    "certificate",
                    format!(
                        "⚠️ [{name}] TLS certificate expires in {days} days ({})",
                        clock::date(not_after)
                    ),
                    Some(days),
                )
            }
            Notify::Slow { threshold_ms } => (
                "slow",
                format!(
                    "🟠 [{name}] is slow: {} ms, above {threshold_ms} ms ({})",
                    beat.ping_ms.unwrap_or_default(),
                    when(beat.time)
                ),
                None,
            ),
        };
        Self { event, days, text }
    }
}

fn when(seconds: i64) -> String {
    let second_of_day = seconds.rem_euclid(clock::DAY);
    format!(
        "{} {:02}:{:02} UTC",
        clock::date(seconds),
        second_of_day / 3600,
        second_of_day % 3600 / 60
    )
}

fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= clock::DAY {
        format!("{}d {:02}h", seconds / clock::DAY, seconds % clock::DAY / 3600)
    } else if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}
