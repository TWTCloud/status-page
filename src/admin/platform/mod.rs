//! Instance settings for authenticated platform administrators.

mod api;
mod groups;
mod organisations;
pub(in super::super) mod permissions;
mod users;
mod view;

pub(super) use users::accept_invitation;

use super::AdminState;
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::contract::Confirmation;
use crate::http::admin::mail::SmtpTls;
use crate::http::admin::{identity, ApiProblem, BrowserForm, OpenApiOperation, SessionRequest};
use crate::platform_control::PlatformControl;
use crate::platform_settings::{PlatformOidc, PlatformSettings, PlatformSmtp};
use crate::settings::{EffectiveSettings, SettingSource};
use axum::extract::{DefaultBodyLimit, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde::Deserialize;
use url::Url;
use view::{Draft, Feedback};

const WEB: &str = "/platform/settings";
const TELEGRAM_API: &str = "https://api.telegram.org";

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(WEB, get(show))
        .route("/platform/settings/connection", post(save_connection))
        .route("/platform/settings/smtp", post(save_smtp))
        .route("/platform/settings/smtp/test", post(test_smtp))
        .route("/platform/settings/smtp/disable", post(disable_smtp))
        .route("/platform/settings/oidc", post(save_oidc))
        .route("/platform/settings/oidc/disable", post(disable_oidc))
        .route("/platform/settings/confirmation", post(save_confirmation))
        .merge(api::routes())
        .layer(DefaultBodyLimit::max(16 * 1024))
        .merge(users::routes())
        .merge(groups::routes())
        .merge(organisations::routes())
}

pub fn openapi() -> Vec<OpenApiOperation> {
    let mut operations = users::openapi();
    operations.extend(api::openapi());
    operations.extend(groups::openapi());
    operations.extend(organisations::openapi());
    operations
}

type Reply = std::result::Result<Response, ApiProblem>;

struct Editor {
    control: PlatformControl,
    session: SessionRequest,
    current: PlatformSettings,
    effective: EffectiveSettings,
}

impl Editor {
    async fn load(
        session: SessionRequest,
        control: Option<Extension<PlatformControl>>,
    ) -> std::result::Result<Self, ApiProblem> {
        if !session.identity.platform_admin {
            return Err(ApiProblem::forbidden());
        }
        let Extension(control) = control.ok_or_else(ApiProblem::not_found)?;
        let current = control.current().await?;
        let effective = control.source().resolve(&current)?;
        Ok(Self {
            control,
            session,
            current,
            effective,
        })
    }

    async fn render(&self, state: &AdminState, draft: Draft<'_>, feedback: Feedback) -> Reply {
        view::render(state, &self.session, &self.current, &self.effective, draft, feedback).await
    }

    async fn save(mut self, state: &AdminState, draft: Draft<'_>, candidate: Result<PlatformSettings>) -> Reply {
        match self.commit(candidate).await? {
            Ok(origin_changed) => {
                self.render(state, Draft::None, Feedback::Saved { origin_changed })
                    .await
            }
            Err(error) => self.render(state, draft, Feedback::error(error)).await,
        }
    }

    /// Applies a candidate. The inner error is a refusal to show; `true` means the public origin moved.
    async fn commit(&mut self, candidate: Result<PlatformSettings>) -> std::result::Result<Result<bool>, ApiProblem> {
        let candidate = match candidate {
            Ok(candidate) => candidate,
            Err(error) => return Ok(Err(error)),
        };
        if let Err(error) = self.control.apply(candidate).await {
            if Feedback::stale(&error) {
                self.refresh().await?;
            }
            return Ok(Err(error));
        }
        let previous = self.effective.settings.public_url.origin();
        self.refresh().await?;
        Ok(Ok(self.effective.settings.public_url.origin() != previous))
    }

    async fn refresh(&mut self) -> Result<()> {
        self.current = self.control.current().await?;
        self.effective = self.control.source().resolve(&self.current)?;
        Ok(())
    }

    fn candidate(&self, revision: i64) -> Result<PlatformSettings> {
        if revision != self.current.revision {
            return Err(Error::Validation(vec![crate::error::FieldError {
                field: "revision",
                code: "stale",
            }]));
        }
        Ok(self.current.clone())
    }
}

async fn show(
    State(state): State<AdminState>,
    session: SessionRequest,
    control: Option<Extension<PlatformControl>>,
) -> Reply {
    Editor::load(session, control)
        .await?
        .render(&state, Draft::None, Feedback::None)
        .await
}

#[derive(Deserialize)]
struct ConnectionForm {
    revision: i64,
    public_url: Option<String>,
    trusted_proxies: Option<String>,
    telegram_api: Option<String>,
}

impl ConnectionForm {
    fn apply(&self, editor: &Editor) -> Result<PlatformSettings> {
        let mut candidate = editor.candidate(self.revision)?;
        let sources = &editor.effective.sources;
        if let Some(value) = self.public_url.as_deref().filter(|_| writable(sources.public_url)) {
            candidate.public_url = Some(parse_url(value, "public_url")?);
        }
        if let Some(value) = self
            .trusted_proxies
            .as_deref()
            .filter(|_| writable(sources.trusted_proxies))
        {
            let proxies = value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|value| !value.is_empty())
                .map(|value| value.parse().map_err(|_| invalid("trusted_proxies")))
                .collect::<Result<Vec<_>>>()?;
            candidate.trusted_proxies = Some(proxies);
        }
        if let Some(value) = self.telegram_api.as_deref().filter(|_| writable(sources.telegram_api)) {
            let address = nonempty(value)
                .map(|value| parse_url(value, "telegram_api"))
                .transpose()?;
            // The organisations' bot tokens follow this address. Another server is chosen on the machine itself.
            if address.is_some() && address != candidate.telegram_api && address != Url::parse(TELEGRAM_API).ok() {
                return Err(invalid("telegram_api"));
            }
            candidate.telegram_api = address;
        }
        Ok(candidate)
    }
}

async fn save_connection(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, ConnectionForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let candidate = form.apply(&editor);
    editor.save(&state, Draft::Connection(&form), candidate).await
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SmtpForm {
    revision: i64,
    host: String,
    port: String,
    tls: SmtpTls,
    from: String,
    username: String,
    password: Option<Secret>,
    recipient: String,
}

impl SmtpForm {
    fn apply(&self, editor: &Editor) -> Result<PlatformSettings> {
        let mut candidate = editor.candidate(self.revision)?;
        require_writable(editor.effective.sources.smtp)?;
        let host = self.host.trim();
        let port = nonempty(&self.port)
            .map(|port| {
                port.parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
                    .ok_or_else(|| invalid("smtp.port"))
            })
            .transpose()?;
        let username = nonempty(&self.username).map(str::to_owned);
        let password = self
            .password
            .as_ref()
            .filter(|secret| !secret.expose().is_empty())
            .cloned();
        let password = password.or_else(|| {
            candidate
                .smtp
                .as_ref()
                .filter(|smtp| {
                    // A saved password belongs to the relay it was entered for.
                    smtp.host == host && smtp.port == port && smtp.tls == self.tls && smtp.username == username
                })
                .and_then(|smtp| smtp.password.clone())
        });
        if username.is_some() != password.is_some() {
            return Err(invalid("smtp.password"));
        }
        candidate.smtp = Some(PlatformSmtp {
            host: host.into(),
            port,
            tls: self.tls,
            from: self.from.trim().into(),
            username,
            password,
        });
        Ok(candidate)
    }
}

async fn save_smtp(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, SmtpForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let candidate = form.apply(&editor);
    editor.save(&state, Draft::Smtp(&form), candidate).await
}

async fn test_smtp(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, SmtpForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let feedback = send_test(&editor, &form).await;
    editor.render(&state, Draft::Smtp(&form), feedback).await
}

/// Sends the test message through the relay in the form, or the one in force when it is read-only.
async fn send_test(editor: &Editor, form: &SmtpForm) -> Feedback {
    let transport = if writable(editor.effective.sources.smtp) {
        form.apply(editor).and_then(|candidate| {
            editor
                .control
                .source()
                .resolve(&candidate)
                .map(|resolved| resolved.smtp)
        })
    } else {
        Ok(editor.effective.smtp.clone())
    };
    let locale = editor.session.identity.locale;
    match transport {
        Err(error) => Feedback::error(error),
        Ok(None) => Feedback::error(invalid("smtp.host")),
        Ok(Some(transport)) => match transport
            .send(
                &Secret::new(form.recipient.trim()),
                locale.text("platform.settings.test_subject"),
                locale.text("platform.settings.test_body"),
            )
            .await
        {
            Ok(()) => Feedback::MailSent,
            Err(super::mail::SmtpError::InvalidRecipient) => Feedback::error(invalid("smtp.recipient")),
            Err(_) => Feedback::MailFailed,
        },
    }
}

#[derive(Deserialize)]
struct RevisionForm {
    revision: i64,
}

async fn disable_smtp(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, RevisionForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let candidate = without_smtp(&editor, form.revision);
    editor.save(&state, Draft::None, candidate).await
}

fn without_smtp(editor: &Editor, revision: i64) -> Result<PlatformSettings> {
    require_writable(editor.effective.sources.smtp)?;
    let mut candidate = editor.candidate(revision)?;
    candidate.smtp = None;
    Ok(candidate)
}

#[derive(Deserialize)]
struct OidcForm {
    revision: i64,
    name: String,
    issuer: String,
    client_id: String,
    label: String,
    client_secret: Secret,
}

impl OidcForm {
    fn apply(&self, editor: &Editor) -> Result<PlatformSettings> {
        require_writable(editor.effective.sources.oidc)?;
        let mut candidate = editor.candidate(self.revision)?;
        let issuer = parse_url(&self.issuer, "oidc.issuer")?;
        let name = self.name.trim();
        let client_id = self.client_id.trim();
        let client_secret = if !self.client_secret.expose().is_empty() {
            self.client_secret.clone()
        } else {
            candidate
                .oidc
                .as_ref()
                .filter(|provider| {
                    provider.issuer == issuer && provider.name == name && provider.client_id == client_id
                })
                .map(|provider| provider.client_secret.clone())
                .ok_or_else(|| invalid("oidc.client_secret"))?
        };
        candidate.oidc = Some(PlatformOidc {
            issuer,
            name: name.into(),
            client_id: client_id.into(),
            label: nonempty(&self.label).map(str::to_owned),
            client_secret,
        });
        Ok(candidate)
    }
}

async fn save_oidc(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, OidcForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let candidate = form.apply(&editor);
    editor.save(&state, Draft::Oidc(&form), candidate).await
}

async fn disable_oidc(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, RevisionForm>,
) -> Reply {
    let editor = Editor::load(guard, control).await?;
    let candidate = without_oidc(&editor, form.revision);
    editor.save(&state, Draft::None, candidate).await
}

fn without_oidc(editor: &Editor, revision: i64) -> Result<PlatformSettings> {
    require_writable(editor.effective.sources.oidc)?;
    let mut candidate = editor.candidate(revision)?;
    candidate.oidc = None;
    Ok(candidate)
}

#[derive(Deserialize)]
struct ConfirmationForm {
    mode: String,
}

/// The rule that guards sensitive actions is itself changed under that rule.
async fn save_confirmation(
    State(state): State<AdminState>,
    control: Option<Extension<PlatformControl>>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, ConfirmationForm>,
) -> Reply {
    let mut editor = Editor::load(guard, control).await?;
    let Some(mode) = Confirmation::from_key(&form.mode) else {
        let feedback = Feedback::error(invalid("confirmation"));
        return editor.render(&state, Draft::None, feedback).await;
    };
    let changed = change_confirmation(&state, &editor.session, mode).await;
    let feedback = match changed {
        Ok(()) => {
            editor.session.identity.confirmation = mode;
            editor.session.identity.reauthenticated_at = None;
            Feedback::Saved { origin_changed: false }
        }
        Err(problem) if problem.code() == "reauthentication_required" => Feedback::Unconfirmed,
        Err(problem) => return Err(problem),
    };
    editor.render(&state, Draft::None, feedback).await
}

async fn change_confirmation(
    state: &AdminState,
    session: &SessionRequest,
    mode: Confirmation,
) -> std::result::Result<(), ApiProblem> {
    let now = state.now();
    let session = session.clone();
    state
        .store
        .write_with(move |tx| -> std::result::Result<(), ApiProblem> {
            // The request was authorized before its body arrived. This rule guards the others,
            // so only a session that may still change it when it is written does.
            let current = identity::session_in(tx, session.credential_digest(), now)?
                .filter(|current| current.platform_admin)
                .ok_or_else(ApiProblem::forbidden)?;
            current.require_recent_reauthentication(now)?;
            Ok(mode.save(tx, current.account_id, now)?)
        })
        .await
}

fn writable(source: SettingSource) -> bool {
    !source.is_locked()
}

fn require_writable(source: SettingSource) -> Result<()> {
    if writable(source) {
        Ok(())
    } else {
        Err(invalid("source"))
    }
}

fn parse_url(value: &str, field: &'static str) -> Result<Url> {
    value.trim().parse().map_err(|_| invalid(field))
}

fn nonempty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}
