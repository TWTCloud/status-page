mod discord;
mod webhook;

#[cfg(test)]
mod tests;

use crate::clock;
use crate::crypto::Key;
use crate::engine::{cert, Notify};
use crate::error::{Context, Error, Result};
use crate::monitor::valid_web_url;
use crate::probe::{restricted_client, tls};
use crate::store::{OrgScope, OutboxEvent, PendingDelivery, Store};
use http::{header, HeaderMap, StatusCode};
use std::time::{Duration, UNIX_EPOCH};
use tokio::{sync::watch, time};
use tracing::instrument::WithSubscriber;
use url::Url;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// A single consumer for the server's durable outbox. The writer is free
/// during network I/O. A cancelled send leaves its row ready for the next run.
pub struct Worker {
    store: Store,
    key: Key,
    client: reqwest::Client,
}

impl Worker {
    pub fn new(store: Store, key: Key) -> Result<Self> {
        let client = restricted_client(tls::client_config(false)).or_code("cannot initialize notification client")?;
        Ok(Self { store, key, client })
    }

    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        tokio::select! {
            biased;
            _ = stop.wait_for(|requested| *requested) => {}
            _ = self.poll() => {}
        }
    }

    async fn poll(&self) {
        loop {
            if let Err(error) = self.deliver_due(clock::now).await {
                tracing::warn!(%error, "notification outbox poll failed");
            }
            time::sleep(POLL_INTERVAL).await;
        }
    }

    async fn deliver_due(&self, now: impl Fn() -> i64) -> Result<()> {
        for scope in self.store.organizations_with_due_deliveries(now()).await? {
            for id in self.store.due_delivery_ids(&scope, now()).await? {
                let job = match self.store.load_delivery(&scope, id, now()).await {
                    Ok(job) => job,
                    // A concurrent edit can remove a channel or monitor and cascade to its jobs.
                    Err(Error::NotFound) => continue,
                    Err(error) => return Err(error),
                };
                let expires_at = job.created_at.saturating_add(clock::DAY);
                let remaining = expires_at.saturating_sub(now());
                let outcome = if remaining <= 0 {
                    Outcome::Dropped("expired")
                } else if !job.enabled {
                    Outcome::Dropped("disabled")
                } else {
                    let deadline = SEND_TIMEOUT.min(Duration::from_secs(remaining as u64));
                    time::timeout(deadline, self.send(&scope, &job))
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
                self.store
                    .finish_delivery(&scope, job, attempted_at, code, next_attempt)
                    .await?;
            }
        }
        Ok(())
    }

    async fn send(&self, scope: &OrgScope, job: &PendingDelivery) -> Outcome {
        let Ok(event) = serde_json::from_str::<OutboxEvent>(&job.payload) else {
            return Outcome::Dropped("invalid_event");
        };
        if event.beat.org_id != scope.org_id || event.beat.monitor_id != job.monitor_id {
            return Outcome::Dropped("invalid_event");
        }
        let Ok(secret) = job.open_url(scope, &self.key) else {
            return Outcome::Dropped("invalid_channel");
        };
        let Ok(url) = Url::parse(secret.expose()) else {
            return Outcome::Dropped("invalid_channel");
        };
        if !valid_web_url(&url) {
            return Outcome::Dropped("invalid_channel");
        }

        let message = Message::new(&job.monitor_name, &event);
        let body = match job.kind.as_str() {
            "webhook" => webhook::body(&event, &job.monitor_name, &message),
            "discord" => discord::body(&message.text),
            _ => return Outcome::Dropped("invalid_channel"),
        };
        let Ok(body) = body else {
            return Outcome::Dropped("invalid_event");
        };
        let response = self
            .client
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .with_subscriber(tracing::Dispatch::none())
            .await
            .map_err(reqwest::Error::without_url);
        match response {
            Ok(response) => Outcome::from_response(response.status(), response.headers()),
            Err(error) if error.is_timeout() => Outcome::Transport("timeout"),
            Err(_) => Outcome::Transport("network_error"),
        }
    }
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

struct Message {
    event: &'static str,
    days: Option<u64>,
    text: String,
}

impl Message {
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
