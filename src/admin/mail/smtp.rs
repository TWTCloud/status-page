use crate::crypto::Secret;
use crate::error::{invalid, Context, Result};
use crate::files;
use lettre::message::header::{ContentTransferEncoding, ContentType, HeaderName, HeaderValue};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters};
use lettre::transport::smtp::response::{Category, Code};
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use std::error::Error as _;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::instrument::WithSubscriber;
use url::Url;
use zeroize::Zeroizing;

const MAX_MESSAGE_BYTES: usize = 32 * 1024;
const MAX_CREDENTIAL_BYTES: usize = 4096;
const MAX_CA_BYTES: u64 = 1024 * 1024;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A relay may inspect a message before it answers. Giving up earlier sends the message again.
const SUBSCRIBER_TIMEOUT: Duration = Duration::from_secs(30);

/// A configured instance relay. The application can deserialize an optional
/// `smtp` section and validate it before opening the database.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpSettings {
    pub host: String,
    pub port: Option<u16>,
    #[serde(default)]
    pub tls: SmtpTls,
    pub from: Secret,
    pub username: Option<Secret>,
    pub password_file: Option<PathBuf>,
    /// Optional PEM roots for a relay using a private CA.
    pub ca_file: Option<PathBuf>,
}

impl fmt::Debug for SmtpSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpSettings").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpTls {
    #[default]
    #[serde(rename = "starttls")]
    StartTls,
    Implicit,
}

impl SmtpSettings {
    /// Check local settings and load credentials. This does not contact the relay.
    pub fn validate(&self) -> Result<SmtpTransport> {
        self.transport(None)
    }

    pub(crate) fn transport(&self, inline_password: Option<&Secret>) -> Result<SmtpTransport> {
        let host = self.host.as_str();
        rustls::pki_types::ServerName::try_from(host).map_err(|_| invalid("smtp.host"))?;
        let from = address(&self.from).ok_or_else(|| invalid("smtp.from"))?;
        let port = self.port.unwrap_or(match self.tls {
            SmtpTls::StartTls => 587,
            SmtpTls::Implicit => 465,
        });
        if port == 0 {
            return Err(invalid("smtp.port"));
        }

        let mut tls = TlsParameters::builder(host.to_owned()).certificate_store(CertificateStore::WebpkiRoots);
        if let Some(path) = &self.ca_file {
            tls = tls.add_root_certificate(load_ca(path)?);
        }
        let tls = tls.build_rustls().map_err(|_| invalid("smtp.tls"))?;
        let tls = match self.tls {
            SmtpTls::StartTls => Tls::Required(tls),
            SmtpTls::Implicit => Tls::Wrapper(tls),
        };
        let mut relay = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(port)
            .tls(tls)
            .timeout(Some(SUBSCRIBER_TIMEOUT));
        let password = match (&self.password_file, inline_password) {
            (Some(path), None)
                if self
                    .username
                    .as_ref()
                    .is_some_and(|user| valid_credential(user.expose())) =>
            {
                Some(load_password(path)?)
            }
            (None, Some(password)) if valid_credential(password.expose()) => Some(password.clone()),
            (None, None) => None,
            _ => return Err(invalid("smtp.credentials")),
        };
        match (&self.username, password) {
            (None, None) => {}
            (Some(username), Some(password)) if valid_credential(username.expose()) => {
                relay = relay.credentials(Credentials::new(
                    username.expose().to_owned(),
                    password.expose().to_owned(),
                ));
            }
            _ => return Err(invalid("smtp.credentials")),
        }
        Ok(SmtpTransport {
            from,
            relay: Arc::new(relay.build()),
        })
    }
}

fn load_password(path: &Path) -> Result<Secret> {
    let mut buffer = Zeroizing::new(String::new());
    files::open_private(path, false)?
        .take(MAX_CREDENTIAL_BYTES as u64 + 3)
        .read_to_string(&mut buffer)
        .or_code("cannot read SMTP password file")?;
    let password = buffer
        .strip_suffix('\n')
        .map_or(buffer.as_str(), |line| line.strip_suffix('\r').unwrap_or(line));
    if !valid_credential(password) {
        return Err(invalid("smtp.password_file"));
    }
    Ok(Secret::new(password))
}

fn load_ca(path: &Path) -> Result<Certificate> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .or_code("cannot open SMTP CA file")?;
    if !file.metadata().or_code("cannot inspect SMTP CA file")?.is_file() {
        return Err(invalid("smtp.ca_file"));
    }
    let mut pem = Vec::new();
    file.take(MAX_CA_BYTES + 1)
        .read_to_end(&mut pem)
        .or_code("cannot read SMTP CA file")?;
    if pem.len() as u64 > MAX_CA_BYTES {
        return Err(invalid("smtp.ca_file"));
    }
    Certificate::from_pem(&pem).or_code("invalid SMTP CA certificate")
}

fn valid_credential(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_CREDENTIAL_BYTES && !value.contains(char::is_control)
}

pub(super) fn address(value: &Secret) -> Option<Address> {
    let value = value.expose();
    if value.len() > 254 || value.contains(char::is_control) {
        return None;
    }
    value.parse().ok()
}

/// Sends one plain-text message. Notification callers keep their own outbox.
#[derive(Clone)]
pub struct SmtpTransport {
    from: Address,
    relay: Arc<AsyncSmtpTransport<Tokio1Executor>>,
}

impl fmt::Debug for SmtpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpTransport").finish_non_exhaustive()
    }
}

impl SmtpTransport {
    pub async fn send(&self, recipient: &Secret, subject: &str, body: &str) -> std::result::Result<(), SmtpError> {
        self.send_with_limit(recipient, subject, body, SEND_TIMEOUT).await
    }

    /// Mail clients show their own button for the address in `leave`, which they call with a POST.
    pub(crate) async fn send_to_subscriber(
        &self,
        recipient: &Secret,
        subject: &str,
        body: &str,
        leave: Option<&Url>,
    ) -> std::result::Result<(), SmtpError> {
        self.transmit(recipient, subject, body, leave, SUBSCRIBER_TIMEOUT).await
    }

    pub(super) async fn send_with_limit(
        &self,
        recipient: &Secret,
        subject: &str,
        body: &str,
        limit: Duration,
    ) -> std::result::Result<(), SmtpError> {
        self.transmit(recipient, subject, body, None, limit.min(SEND_TIMEOUT))
            .await
    }

    async fn transmit(
        &self,
        recipient: &Secret,
        subject: &str,
        body: &str,
        leave: Option<&Url>,
        limit: Duration,
    ) -> std::result::Result<(), SmtpError> {
        let deadline = tokio::time::Instant::now() + limit;
        let recipient = address(recipient).ok_or(SmtpError::InvalidRecipient)?;
        if subject.len().saturating_add(body.len()) > MAX_MESSAGE_BYTES {
            return Err(SmtpError::MessageTooLarge);
        }
        if subject.is_empty() || subject.contains(char::is_control) {
            return Err(SmtpError::InvalidMessage);
        }
        let mut message = Message::builder()
            .from(self.from.clone().into())
            .to(recipient.into())
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .header(ContentTransferEncoding::Base64)
            .body(body.to_owned())
            .map_err(|_| SmtpError::InvalidMessage)?;
        if let Some(leave) = leave {
            for (name, value) in [
                ("List-Unsubscribe", format!("<{leave}>")),
                ("List-Unsubscribe-Post", "List-Unsubscribe=One-Click".to_owned()),
            ] {
                let name = HeaderName::new_from_ascii_str(name);
                message.headers_mut().insert_raw(HeaderValue::new(name, value));
            }
        }
        let bytes = Zeroizing::new(message.formatted());
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(SmtpError::MessageTooLarge);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(SmtpError::Timeout);
        }

        // The relay can echo envelope and message contents in any reply.
        tokio::time::timeout_at(
            deadline,
            self.relay
                .send_raw(message.envelope(), &bytes)
                .with_subscriber(tracing::Dispatch::none()),
        )
        .await
        .map_err(|_| SmtpError::Timeout)?
        .map_err(SmtpError::from_relay)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpError {
    InvalidRecipient,
    InvalidMessage,
    MessageTooLarge,
    Deferred,
    Rejected,
    /// The relay refuses the account of the instance, whoever the recipient is.
    Authentication,
    Timeout,
    Tls,
    Protocol,
    Network,
}

impl SmtpError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRecipient => "smtp_invalid_recipient",
            Self::InvalidMessage => "smtp_invalid_message",
            Self::MessageTooLarge => "smtp_message_too_large",
            Self::Deferred => "smtp_deferred",
            Self::Rejected => "smtp_rejected",
            Self::Authentication => "smtp_authentication",
            Self::Timeout => "smtp_timeout",
            Self::Tls => "smtp_tls",
            Self::Protocol => "smtp_protocol",
            Self::Network => "smtp_network",
        }
    }

    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Deferred | Self::Timeout | Self::Network)
    }

    /// The next message would fail in the same way.
    pub(crate) const fn is_relay_failure(self) -> bool {
        matches!(
            self,
            Self::Authentication | Self::Timeout | Self::Tls | Self::Protocol | Self::Network
        )
    }

    fn from_relay(error: lettre::transport::smtp::Error) -> Self {
        let authentication = |code: Code| matches!(code.category, Category::Unspecified3);
        if error.is_transient() {
            Self::Deferred
        } else if error.is_permanent() && error.status().is_some_and(authentication) {
            Self::Authentication
        } else if error.is_permanent() {
            Self::Rejected
        } else if error.is_timeout() {
            Self::Timeout
        } else if error.is_tls() || rustls_failure(&error) {
            Self::Tls
        } else if error.is_client() {
            Self::Protocol
        } else {
            // A truncated SMTP response can result from a network interruption.
            Self::Network
        }
    }
}

fn rustls_failure(error: &lettre::transport::smtp::Error) -> bool {
    let mut source = error.source();
    while let Some(cause) = source {
        if cause.is::<rustls::Error>()
            || cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .is_some_and(|inner| inner.is::<rustls::Error>())
        {
            return true;
        }
        source = cause.source();
    }
    false
}

impl fmt::Display for SmtpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for SmtpError {}
