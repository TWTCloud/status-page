//! Sealed transactional account mail and a shared SMTP transport.

mod queue;
mod smtp;

pub use queue::AccountMailQueue;
pub use smtp::{SmtpError, SmtpSettings, SmtpTls, SmtpTransport};

use super::{AdminState, Locale};
use crate::crypto::Key;
use crate::error::{Error, Result};
use crate::http::admin::OpenApiOperation;
use crate::http::console;
use crate::store::Store;
use axum::Router;
use queue::{ClaimedJob, Completion};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{sync::watch, time};
use url::Url;
use zeroize::Zeroizing;

// These point to the identity forms that submit the code by POST. With the console, its own screens
// take their place, except for sign-up, which it does not have.
pub const VERIFY_EMAIL_PATH: &str = "/app/account";
pub const RESET_PASSWORD_PATH: &str = "/app/recover";
pub const EMAIL_SIGN_IN_PATH: &str = "/app/email-sign-in";
pub const ACCEPT_INVITATION_PATH: &str = "/app/invitations/accept";
pub const SIGN_UP_PATH: &str = "/app/sign-up";

pub fn routes() -> Router<AdminState> {
    Router::new()
}

pub fn openapi() -> Vec<OpenApiOperation> {
    Vec::new()
}

/// Completes account mail outside the writer transaction. The lease bounds
/// recovery after cancellation, including when a relay already received the mail.
pub struct MailWorker {
    store: Store,
    key: Key,
    public_url: Url,
    smtp: Option<SmtpTransport>,
    console: bool,
    now: Box<dyn Fn() -> Duration + Send + Sync>,
}

impl fmt::Debug for MailWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailWorker").finish_non_exhaustive()
    }
}

impl MailWorker {
    /// With no SMTP transport, poll only to clear expired jobs from earlier runs.
    pub fn new(store: Store, key: Key, public_url: Url, smtp: Option<SmtpTransport>) -> Result<Self> {
        if !matches!(public_url.scheme(), "http" | "https")
            || public_url.host().is_none()
            || !public_url.username().is_empty()
            || public_url.password().is_some()
        {
            return Err(Error::Code("invalid mail public URL"));
        }
        Ok(Self {
            store,
            key,
            public_url,
            smtp,
            console: console::enabled(),
            now: Box::new(|| SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()),
        })
    }

    pub fn with_clock(mut self, now: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.now = Box::new(move || Duration::from_secs(now().max(0) as u64));
        self
    }

    #[doc(hidden)]
    pub fn with_console(mut self, console: bool) -> Self {
        self.console = console;
        self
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
            match self.run_once().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(_) => tracing::warn!(outcome = "mail_queue_error", "mail queue poll failed"),
            }
            time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Sweep expired payloads and process at most one due job.
    pub async fn run_once(&self) -> Result<bool> {
        let job = queue::claim(&self.store, (self.now)().as_secs() as i64, self.smtp.is_some()).await?;
        let (Some(job), Some(smtp)) = (job, &self.smtp) else {
            return Ok(false);
        };
        let outcome = self.deliver(smtp, &job).await;
        let now = (self.now)().as_secs() as i64;
        let completion = match outcome {
            Attempt::Sent => Completion::Sent,
            Attempt::Expired => Completion::Expired,
            _ if now >= job.expires_at() => Completion::Expired,
            Attempt::Smtp(error) if error.is_retryable() => {
                let delay = (15 * (1_i64 << job.attempts.saturating_sub(1).min(5))).min(300);
                Completion::RetryAt(now.saturating_add(delay).min(job.expires_at()))
            }
            _ => Completion::Failed,
        };
        if queue::finish(&self.store, job, now, &completion).await? {
            tracing::debug!(
                status = completion.status(),
                outcome = outcome.code(),
                "mail delivery attempt"
            );
        }
        Ok(true)
    }

    async fn deliver(&self, smtp: &SmtpTransport, job: &ClaimedJob) -> Attempt {
        use super::contract::MailKind;

        let Ok((recipient, code, locale)) = job.open(&self.key) else {
            return Attempt::InvalidPayload;
        };
        let kind = job.kind();
        let (subject, body) = if kind == MailKind::CollectorNotice {
            (locale.text("mail.collector_notice.subject").to_owned(), Zeroizing::new(code.expose().to_owned()))
        } else {
            let (path, screen) = match kind {
                MailKind::VerifyEmail if job.sign_up() => (SIGN_UP_PATH, None),
                MailKind::VerifyEmail => (VERIFY_EMAIL_PATH, Some("/account")),
                MailKind::ResetPassword => (RESET_PASSWORD_PATH, Some("/recover?step=code")),
                MailKind::EmailSignIn => (EMAIL_SIGN_IN_PATH, Some("/email-sign-in?step=code")),
                MailKind::Invitation => (ACCEPT_INVITATION_PATH, Some("/invitation")),
                MailKind::CollectorNotice => unreachable!(),
            };
            let screen = screen.filter(|_| self.console);
            let mut link = self.public_url.clone();
            link.set_path(if screen.is_some() { console::HOME } else { path });
            link.set_query(None);
            link.set_fragment(screen);
            let message = if job.sign_up() { "sign_up" } else { kind.as_str() };
            let subject_key = format!("mail.{message}.subject");
            let instruction_key = if job.platform_invitation() {
                "mail.platform_invitation.instruction".to_owned()
            } else {
                format!("mail.{message}.instruction")
            };
            (locale.text(&subject_key).to_owned(), body(locale, &instruction_key, &link, code.expose()))
        };

        let expires_at = Duration::from_secs(job.expires_at().max(0) as u64);
        let remaining = expires_at.saturating_sub((self.now)());
        if remaining.is_zero() {
            return Attempt::Expired;
        }
        match smtp
            .send_with_limit(&recipient, &subject, &body, remaining)
            .await
        {
            Ok(()) => Attempt::Sent,
            Err(error) => Attempt::Smtp(error),
        }
    }
}

fn body(locale: Locale, instruction: &str, link: &Url, code: &str) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "{}\r\n\r\n{link}\r\n\r\n{}\r\n{code}\r\n\r\n{}\r\n",
        locale.text(instruction),
        locale.text("mail.code"),
        locale.text("mail.ignore"),
    ))
}

enum Attempt {
    Sent,
    Expired,
    InvalidPayload,
    Smtp(SmtpError),
}

impl Attempt {
    const fn code(&self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Expired => "expired",
            Self::InvalidPayload => "invalid_mail_payload",
            Self::Smtp(error) => error.code(),
        }
    }
}
