use super::{
    writable, AdminState, ApiProblem, ConnectionForm, OidcForm, PlatformSettings, Reply, SessionRequest, SmtpForm, WEB,
};
use crate::error::Error;
use crate::http::admin::contract::Confirmation;
use crate::http::admin::mail::SmtpTls;
use crate::http::admin::status_admin::StatusSection;
use crate::http::admin::{AppShell, NavigationLink, Shell};
use crate::settings::{EffectiveSettings, SettingSource};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use one_auth::settings::ProviderSettings;
use serde_json::{json, Value};

const CHOOSER: &str = "/app/organisations";

pub(super) enum Draft<'a> {
    None,
    Connection(&'a ConnectionForm),
    Smtp(&'a SmtpForm),
    Oidc(&'a OidcForm),
}

pub(super) enum Feedback {
    None,
    Saved { origin_changed: bool },
    Invalid { field: &'static str, message: &'static str },
    MailSent,
    MailFailed,
    /// The change asks for a recent confirmation of identity first.
    Unconfirmed,
    Failed,
}

impl Feedback {
    pub fn stale(error: &Error) -> bool {
        matches!(error, Error::Validation(errors) if errors.iter().any(|error| error.field == "revision"))
    }

    pub fn error(error: Error) -> Self {
        match error {
            Error::Validation(ref errors) => {
                let field = errors.first().map_or("", |error| error.field);
                let message = match field {
                    "revision" => "platform.settings.stale",
                    "source" => "platform.settings.source_locked",
                    "smtp.password" | "smtp.credentials" => "platform.settings.invalid_smtp_credentials",
                    "oidc.client_secret" => "platform.settings.invalid_client_secret",
                    "trusted_proxies" => "platform.settings.invalid_proxies",
                    "telegram_api" => "platform.settings.invalid_telegram_api",
                    _ => "platform.settings.invalid_value",
                };
                let field = match field {
                    "smtp.credentials" => "smtp.password",
                    "oidc" => "oidc.name",
                    _ => field,
                };
                Self::Invalid { field, message }
            }
            _ => Self::Failed,
        }
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::Invalid { field: "revision", .. } => StatusCode::CONFLICT,
            Self::Invalid { field: "source", .. } => StatusCode::FORBIDDEN,
            Self::Invalid { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::MailFailed => StatusCode::BAD_GATEWAY,
            Self::Unconfirmed => StatusCode::FORBIDDEN,
            Self::Failed => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::OK,
        }
    }
}

struct Input {
    field: &'static str,
    kind: &'static str,
    value: String,
    help: Option<&'static str>,
    source: Option<SettingSource>,
    locked: bool,
    required: bool,
}

impl Input {
    fn text(field: &'static str, value: impl Into<String>) -> Self {
        Self {
            field,
            kind: "text",
            value: value.into(),
            help: None,
            source: None,
            locked: false,
            required: false,
        }
    }

    fn id(&self) -> String {
        format!("platform-{}", self.field.replace(['.', '_'], "-"))
    }

    fn name(&self) -> &str {
        self.field.rsplit('.').next().unwrap_or(self.field)
    }

    fn label(&self) -> String {
        format!("platform.settings.{}", self.field)
    }

    fn kind(mut self, kind: &'static str) -> Self {
        self.kind = kind;
        self
    }

    fn help(mut self, help: &'static str) -> Self {
        self.help = Some(help);
        self
    }

    fn source(mut self, source: SettingSource) -> Self {
        self.source = Some(source);
        self.locked = !writable(source);
        self
    }

    fn required(mut self) -> Self {
        self.required = true;
        self
    }
}

struct SmtpView {
    fields: Vec<Input>,
    source: SettingSource,
    configured: bool,
    recipient: Input,
}

impl SmtpView {
    fn new(db: &PlatformSettings, effective: &EffectiveSettings, draft: Option<&SmtpForm>) -> Self {
        let source = effective.sources.smtp;
        let (settings, secret_set) = saved_relay(db, effective);
        let submitted = draft.filter(|_| writable(source)).unwrap_or(&settings);
        let tls = match submitted.tls {
            SmtpTls::StartTls => "starttls",
            SmtpTls::Implicit => "implicit",
        };
        let fields = vec![
            Input::text("smtp.host", &submitted.host).required(),
            Input::text("smtp.port", &submitted.port)
                .kind("number")
                .help("platform.settings.smtp_port_help"),
            Input::text("smtp.tls", tls).kind("tls"),
            Input::text("smtp.from", &submitted.from).kind("email").required(),
            Input::text("smtp.username", &submitted.username),
            secret_field("smtp.password", secret_set, writable(source)),
        ];
        let fields = fields
            .into_iter()
            .map(|mut field| {
                field.locked = !writable(source);
                field
            })
            .collect();
        Self {
            source,
            fields,
            configured: effective.smtp.is_some(),
            recipient: Input::text("smtp.recipient", draft.map_or("", |form| form.recipient.as_str())).kind("email"),
        }
    }
}

/// The relay as a screen shows it, and whether it has a password.
fn saved_relay(db: &PlatformSettings, effective: &EffectiveSettings) -> (SmtpForm, bool) {
    let mut secret_set = false;
    let mut settings = SmtpForm::default();
    if let Some(smtp) = db.smtp.as_ref().filter(|_| writable(effective.sources.smtp)) {
        settings.host.clone_from(&smtp.host);
        settings.port = smtp.port.map_or_else(String::new, |port| port.to_string());
        settings.tls = smtp.tls;
        settings.from.clone_from(&smtp.from);
        settings.username = smtp.username.clone().unwrap_or_default();
        secret_set = smtp.password.is_some();
    } else if let Some(smtp) = &effective.settings.smtp {
        settings.host.clone_from(&smtp.host);
        settings.port = smtp.port.map_or_else(String::new, |port| port.to_string());
        settings.tls = smtp.tls;
        settings.from = smtp.from.expose().into();
        if smtp.username.is_some() {
            settings.username = "••••••".into();
        }
        secret_set = smtp.password_file.is_some();
    }
    (settings, secret_set)
}

/// The address to register with a provider; `{name}` stands for a name that is not usable yet.
fn callback_address(effective: &EffectiveSettings, name: Option<&str>) -> String {
    let path_name = name.filter(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    });
    let origin = effective.settings.public_url.origin().ascii_serialization();
    format!("{origin}/app/sign-in/oidc/{}/callback", path_name.unwrap_or("{name}"))
}

struct OidcView<'a> {
    fields: Vec<Input>,
    providers: &'a [ProviderSettings],
    source: SettingSource,
    configured: bool,
    callback: String,
}

impl<'a> OidcView<'a> {
    fn new(db: &PlatformSettings, effective: &'a EffectiveSettings, draft: Option<&OidcForm>) -> Self {
        let source = effective.sources.oidc;
        let providers = &effective.auth.oidc.providers;
        let mut fields = Vec::new();
        let mut callback = String::new();
        if writable(source) {
            let saved = db.oidc.as_ref();
            let name = draft
                .map(|form| form.name.as_str())
                .or_else(|| saved.map(|provider| provider.name.as_str()));
            let issuer = draft
                .map(|form| form.issuer.as_str())
                .or_else(|| saved.map(|provider| provider.issuer.as_str()));
            let client_id = draft
                .map(|form| form.client_id.as_str())
                .or_else(|| saved.map(|provider| provider.client_id.as_str()));
            let label = draft
                .map(|form| form.label.as_str())
                .or_else(|| saved.and_then(|provider| provider.label.as_deref()));
            fields = vec![
                Input::text("oidc.name", name.unwrap_or_default())
                    .required()
                    .help("platform.settings.oidc_name_help"),
                Input::text("oidc.issuer", issuer.unwrap_or_default())
                    .kind("url")
                    .required(),
                Input::text("oidc.client_id", client_id.unwrap_or_default()).required(),
                Input::text("oidc.label", label.unwrap_or_default()),
                secret_field("oidc.client_secret", saved.is_some(), true),
            ];
            callback = callback_address(effective, name);
        }
        Self {
            fields,
            providers,
            source,
            configured: !providers.is_empty(),
            callback,
        }
    }
}

fn secret_field(field: &'static str, present: bool, editable: bool) -> Input {
    let value = if present && !editable { "••••••" } else { "" };
    let input = Input::text(field, value).kind("password");
    if present && editable {
        input.help("platform.settings.secret_kept")
    } else {
        input
    }
}

#[derive(Template)]
#[template(path = "admin/platform/settings.html")]
struct Screen<'a> {
    shell: AppShell<'a>,
    feedback: Feedback,
    revision: i64,
    connection: Vec<Input>,
    smtp: SmtpView,
    oidc: OidcView<'a>,
    new_address: Option<String>,
    confirmation: Confirmation,
    /// Whether this session may change the confirmation rule now.
    confirmed: bool,
}

impl Screen<'_> {
    fn text<'a>(&self, key: &'a str) -> &'a str {
        self.shell.page.text(key)
    }

    fn label(&self, input: &Input) -> String {
        self.text(&input.label()).to_owned()
    }

    fn source(&self, source: &SettingSource) -> &str {
        self.text(match source {
            SettingSource::Database => "platform.settings.source_db",
            SettingSource::File => "platform.settings.source_file",
            SettingSource::Environment => "platform.settings.source_env",
            SettingSource::Default => "platform.settings.source_default",
        })
    }

    fn input_source(&self, input: &Input, source: &SettingSource) -> &str {
        if input.field == "trusted_proxies" && *source == SettingSource::Environment {
            self.text("platform.settings.source_env_trusted_proxies")
        } else {
            self.source(source)
        }
    }

    fn writable(&self, source: &SettingSource) -> bool {
        writable(*source)
    }

    fn confirmations(&self) -> [Confirmation; 4] {
        Confirmation::ALL
    }

    fn confirmation_label(&self, mode: &Confirmation) -> String {
        self.text(&format!("platform.settings.confirmation_{}", mode.key())).to_owned()
    }

    fn connection_writable(&self) -> bool {
        self.connection.iter().any(|field| !field.locked)
    }

    fn notice(&self) -> Option<&str> {
        let key = match self.feedback {
            Feedback::Saved { .. } => "platform.settings.saved",
            Feedback::MailSent => "platform.settings.test_sent",
            _ => return None,
        };
        Some(self.text(key))
    }

    fn refusal(&self) -> Option<&str> {
        let key = match self.feedback {
            Feedback::Invalid { message, .. } => message,
            Feedback::MailFailed => "platform.settings.test_failed",
            Feedback::Unconfirmed => "access.reauthentication_note",
            Feedback::Failed => "platform.settings.failed",
            _ => return None,
        };
        Some(self.text(key))
    }

    fn invalid(&self, input: &Input) -> bool {
        !input.locked && matches!(self.feedback, Feedback::Invalid { field, .. } if input.field == field)
    }

    fn focus_refusal(&self) -> bool {
        !self
            .connection
            .iter()
            .chain(&self.smtp.fields)
            .chain(std::iter::once(&self.smtp.recipient))
            .chain(&self.oidc.fields)
            .any(|input| self.invalid(input))
    }

    fn described_by(&self, input: &Input, group_source: &str) -> String {
        let id = input.id();
        let mut descriptions = Vec::new();
        if self.invalid(input) {
            descriptions.push(format!("{id}-error"));
        }
        if input.source.is_some() {
            descriptions.push(format!("{id}-source"));
        } else if !group_source.is_empty() {
            descriptions.push(group_source.into());
        }
        if input.help.is_some() {
            descriptions.push(format!("{id}-help"));
        }
        descriptions.join(" ")
    }
}

pub(super) async fn render(
    state: &AdminState,
    session: &SessionRequest,
    current: &PlatformSettings,
    effective: &EffectiveSettings,
    draft: Draft<'_>,
    feedback: Feedback,
) -> Reply {
    let locale = session.identity.locale;
    let csrf = session.csrf_token();
    let navigation = super::super::access::workspace_navigation(
        state,
        session.identity.account_id,
        session.credential_digest(),
        session.identity.platform_admin,
        locale,
        Some(StatusSection::PlatformSettings),
    )
    .await?;
    let current_link = NavigationLink {
        href: WEB,
        label: locale.text("platform.settings.title"),
        current: true,
    };
    let breadcrumbs = [current_link];
    let new_address = if matches!(feedback, Feedback::Saved { origin_changed: true }) {
        effective.settings.public_url.join(WEB).ok().map(|url| url.to_string())
    } else {
        None
    };
    let (connection, smtp, oidc) = match draft {
        Draft::None => (None, None, None),
        Draft::Connection(form) => (Some(form), None, None),
        Draft::Smtp(form) => (None, Some(form), None),
        Draft::Oidc(form) => (None, None, Some(form)),
    };
    let status = feedback.status();
    let view = Screen {
        shell: AppShell {
            page: Shell {
                locale,
                title: current_link.label,
                home_href: CHOOSER,
                csrf_token: Some(csrf.expose()),
            },
            navigation: &navigation,
            breadcrumbs: &breadcrumbs,
            account: Some(NavigationLink {
                href: "/app/account",
                label: locale.text("nav.account"),
                current: false,
            }),
            sign_out: Some("/app/sign-out"),
        },
        feedback,
        revision: current.revision,
        connection: connections(effective, connection),
        smtp: SmtpView::new(current, effective, smtp),
        oidc: OidcView::new(current, effective, oidc),
        new_address,
        confirmation: session.identity.confirmation,
        confirmed: session.identity.require_recent_reauthentication(state.now()).is_ok(),
    };
    let html = view.render().map_err(|_| ApiProblem::internal())?;
    Ok((status, Html(html)).into_response())
}

fn connections(settings: &EffectiveSettings, draft: Option<&ConnectionForm>) -> Vec<Input> {
    let source = &settings.sources;
    let draft = |source, value: fn(&ConnectionForm) -> Option<&str>| draft.filter(|_| writable(source)).and_then(value);
    let public_url =
        draft(source.public_url, |form| form.public_url.as_deref()).unwrap_or(settings.settings.public_url.as_str());
    let networks = draft(source.trusted_proxies, |form| form.trusted_proxies.as_deref())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            settings
                .settings
                .trusted_proxies
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        });
    let telegram_api = draft(source.telegram_api, |form| form.telegram_api.as_deref())
        .or(settings.settings.telegram_api.as_ref().map(url::Url::as_str))
        .unwrap_or_default();
    vec![
        Input::text("public_url", public_url)
            .kind("url")
            .required()
            .help("platform.settings.public_url_help")
            .source(source.public_url),
        Input::text("trusted_proxies", networks)
            .kind("textarea")
            .help("platform.settings.trusted_proxies_help")
            .source(source.trusted_proxies),
        Input::text("telegram_api", telegram_api)
            .kind("url")
            .help("platform.settings.telegram_api_help")
            .source(source.telegram_api),
    ]
}

fn source_key(source: SettingSource) -> &'static str {
    match source {
        SettingSource::Default => "default",
        SettingSource::Database => "database",
        SettingSource::File => "file",
        SettingSource::Environment => "environment",
    }
}

/// What the console reads: the same values as the screen. Secrets stay on the server.
pub(super) fn document(current: &PlatformSettings, effective: &EffectiveSettings, confirmation: Confirmation) -> Value {
    let sources = &effective.sources;
    let (relay, password_set) = saved_relay(current, effective);
    let provider = current
        .oidc
        .as_ref()
        .filter(|_| writable(sources.oidc))
        .map(|provider| {
            json!({
                "name": provider.name,
                "issuer": provider.issuer.as_str(),
                "client_id": provider.client_id,
                "label": provider.label
            })
        });
    let read_only = effective.auth.oidc.providers.iter().filter(|_| !writable(sources.oidc));
    let providers: Vec<Value> = read_only
        .map(|provider| {
            json!({
                "name": provider.name,
                "issuer": provider.issuer,
                "client_id": provider.client_id,
                "label": provider.label,
                "secret_set": provider.client_secret.is_some() || provider.client_secret_file.is_some()
            })
        })
        .collect();
    let mut document = json!({
        "revision": current.revision,
        "smtp": {
            "source": source_key(sources.smtp),
            "configured": effective.smtp.is_some(),
            "host": relay.host,
            "port": relay.port,
            "tls": relay.tls,
            "from": relay.from,
            "username": relay.username,
            "password_set": password_set
        },
        "oidc": {
            "source": source_key(sources.oidc),
            "configured": !effective.auth.oidc.providers.is_empty(),
            "callback": callback_address(effective, None),
            "provider": provider,
            "providers": providers
        },
        "confirmation": confirmation.key()
    });
    for input in connections(effective, None) {
        document[input.field] = json!({"value": input.value, "source": input.source.map(source_key)});
    }
    document
}
