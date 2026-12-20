use super::{Feedback, Step, STEPS};
use crate::http::admin::{time_zone_names, Locale, Shell};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use std::collections::BTreeMap;

pub(super) struct View<'a> {
    pub locale: Locale,
    pub step: Step,
    pub origin: &'a str,
    pub csrf: Option<&'a str>,
    pub notice: Option<Feedback>,
    pub status: StatusCode,
    pub values: BTreeMap<&'static str, String>,
    pub summary: Vec<ReviewGroup>,
    pub furthest_step: Step,
    pub skipped: Vec<Step>,
    pub editing: bool,
    pub sign_in: Option<&'a str>,
}

pub(super) struct ReviewGroup {
    title: &'static str,
    edit_label: String,
    edit_step: &'static str,
    rows: Vec<ReviewRow>,
    secondary_edit: Option<ReviewAction>,
}

impl ReviewGroup {
    pub(super) fn new(locale: Locale, title: &'static str, step: Step, rows: Vec<ReviewRow>) -> Self {
        Self {
            title,
            edit_label: edit_label(locale, title),
            edit_step: step.name(),
            rows,
            secondary_edit: None,
        }
    }

    pub(super) fn with_secondary_edit(mut self, locale: Locale, label: &'static str, step: Step) -> Self {
        self.secondary_edit = Some(ReviewAction {
            label: edit_label(locale, label),
            step: step.name(),
        });
        self
    }
}

fn edit_label(locale: Locale, title: &str) -> String {
    locale.text("setup.edit_label").replace("{section}", title)
}

struct ReviewAction {
    label: String,
    step: &'static str,
}

pub(super) struct ReviewRow {
    title: &'static str,
    value: String,
}

impl ReviewRow {
    pub(super) fn new(title: &'static str, value: impl Into<String>) -> Self {
        Self {
            title,
            value: value.into(),
        }
    }
}

struct StepItem {
    title: &'static str,
    current: bool,
    optional: bool,
    done: bool,
    skipped: bool,
}

struct Choice {
    value: &'static str,
    label: &'static str,
    lang: Option<&'static str>,
}

impl Choice {
    fn new(value: &'static str, label: &'static str) -> Self {
        Self {
            value,
            label,
            lang: None,
        }
    }
}

struct Field {
    name: &'static str,
    kind: &'static str,
    label: &'static str,
    help: Option<&'static str>,
    error: Option<&'static str>,
    description: String,
    value: String,
    required: bool,
    autocomplete: Option<&'static str>,
    min_length: Option<usize>,
    max_length: Option<usize>,
    choices: Vec<Choice>,
}

impl Field {
    fn help(mut self, help: &'static str) -> Self {
        self.help = Some(help);
        self
    }

    fn required(mut self) -> Self {
        self.required = true;
        self
    }

    fn limited(mut self, max_length: usize) -> Self {
        self.max_length = Some(max_length);
        self
    }

    fn autocomplete(mut self, value: &'static str) -> Self {
        self.autocomplete = Some(value);
        self
    }

    fn choices(mut self, choices: Vec<Choice>) -> Self {
        self.choices = choices;
        self
    }

    fn validation(&mut self, field: Option<&str>, message: &'static str) {
        if field == Some(self.name) && self.kind != "checkbox" {
            self.error = Some(message);
        }
        let mut descriptions = Vec::new();
        if self.help.is_some() {
            descriptions.push(format!("{}-help", self.name));
        }
        if self.error.is_some() {
            descriptions.push(format!("{}-error", self.name));
        }
        self.description = descriptions.join(" ");
    }
}

#[derive(Template)]
#[template(path = "admin/setup.html")]
struct SetupPage<'a> {
    shell: Shell<'a>,
    detail: &'static str,
    progress: Option<String>,
    step: &'static str,
    fields: Vec<Field>,
    summary: Vec<ReviewGroup>,
    steps: Vec<StepItem>,
    alert: Option<String>,
    confirmation: Option<&'static str>,
    sign_in: Option<&'a str>,
    smtp: bool,
    can_skip: bool,
    can_go_back: bool,
    callback: Option<String>,
    submit: &'static str,
}

pub(super) fn render(view: View<'_>) -> Response {
    let locale = view.locale;
    let step = view.step;
    let is_completed = view.sign_in.is_some();
    let mut fields = if view.csrf.is_some() && !is_completed {
        fields(&view)
    } else {
        Vec::new()
    };
    let invalid = match &view.notice {
        Some(Feedback::Invalid(name)) => Some(*name),
        Some(Feedback::InvalidCode) => Some("code"),
        _ => None,
    };
    for field in &mut fields {
        field.validation(invalid, validation_message(locale, field.name));
    }
    let field_error = fields.iter().any(|field| field.error.is_some());
    let (alert, confirmation) = feedback(locale, view.notice.as_ref(), field_error);
    let callback = (step == Step::Oidc).then(|| {
        let public_url = view.values.get("public_url").map_or(view.origin, String::as_str);
        let provider = view.values.get("oidc_name").map_or("oidc", String::as_str);
        format!(
            "{}/app/sign-in/oidc/{provider}/callback",
            public_url.trim_end_matches('/')
        )
    });
    let step_name = if is_completed { "completed" } else { step.name() };
    let title = text(locale, &format!("setup.step.{step_name}.title"), "Set up Status Page");
    let detail = text(locale, &format!("setup.step.{step_name}.detail"), "");
    let progress = (!is_completed && view.csrf.is_some()).then(|| {
        locale
            .text("setup.progress")
            .replace("{step}", &step.index().to_string())
            .replace("{total}", &Step::Review.index().to_string())
    });
    let steps = if progress.is_some() {
        STEPS
            .into_iter()
            .map(|item| {
                let current = item == step;
                let skipped = !current && view.skipped.contains(&item);
                StepItem {
                    title: text(locale, &format!("setup.step.{}.title", item.name()), item.name()),
                    current,
                    optional: item.is_optional(),
                    done: !current && !skipped && item.index() < view.furthest_step.index(),
                    skipped,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let page = SetupPage {
        shell: Shell {
            locale,
            title,
            home_href: view.sign_in.unwrap_or("/setup"),
            csrf_token: view.csrf,
        },
        detail,
        progress,
        step: step_name,
        fields,
        summary: view.summary,
        steps,
        alert,
        confirmation,
        sign_in: view.sign_in,
        smtp: step == Step::Smtp,
        can_skip: step.is_optional(),
        can_go_back: view.editing || !matches!(step, Step::Code | Step::Connection),
        callback,
        submit: locale.text(match step {
            Step::Code => "setup.unlock",
            Step::Review => "setup.apply",
            _ => "setup.next",
        }),
    };
    match page.render() {
        Ok(html) => (view.status, Html(html)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn fields(view: &View<'_>) -> Vec<Field> {
    let field = |name, kind, default: &str| {
        let label = text(view.locale, &format!("setup.field.{name}"), name);
        let help = view
            .locale
            .messages()
            .get(&format!("setup.help.{name}"))
            .map(String::as_str);
        let value = if kind == "password" {
            String::new()
        } else {
            view.values.get(name).cloned().unwrap_or_else(|| default.to_owned())
        };
        Field {
            name,
            kind,
            label,
            help,
            error: None,
            description: String::new(),
            value,
            required: false,
            autocomplete: None,
            min_length: None,
            max_length: None,
            choices: Vec::new(),
        }
    };
    let has_saved = |name| view.values.get(name).is_some_and(|value| value == "true");
    let language = |lang, label| Choice {
        value: lang,
        label,
        lang: Some(lang),
    };
    let account_password = || {
        let password = field("password", "password", "")
            .autocomplete("new-password")
            .limited(1024);
        let mut password = if view.editing {
            password.help(view.locale.text("setup.help.password_saved"))
        } else {
            password.required()
        };
        password.min_length = Some(15);
        password
    };
    match view.step {
        Step::Code => vec![
            field("code", "password", "")
                .required()
                .autocomplete("one-time-code")
                .limited(128),
            field("lang", "select", view.locale.code())
                .required()
                .choices(vec![language("en", "English"), language("fr", "Français")]),
        ],
        Step::Connection => vec![
            field("public_url", "url", view.origin).required(),
            field("trusted_proxies", "textarea", ""),
        ],
        Step::Account => vec![
            field("email", "email", "")
                .required()
                .autocomplete("username")
                .limited(254),
            account_password(),
            field("time_zone", "select", "UTC").required().choices(
                time_zone_names()
                    .iter()
                    .map(|zone| Choice::new(zone.name(), zone.name()))
                    .collect(),
            ),
        ],
        Step::Organisation => vec![field("organisation", "text", "").required().limited(128)],
        Step::Smtp => {
            let mut password = field("smtp_password", "password", "").autocomplete("off").limited(4096);
            if has_saved("smtp_saved") {
                password = password.help(view.locale.text("setup.help.smtp_saved"));
            }
            vec![
                field("smtp_host", "text", "").required(),
                field("smtp_port", "number", ""),
                field("smtp_tls", "select", "starttls").required().choices(vec![
                    Choice::new("starttls", view.locale.text("setup.smtp.starttls")),
                    Choice::new("implicit", view.locale.text("setup.smtp.implicit")),
                ]),
                field("smtp_from", "email", "").required().limited(254),
                field("smtp_username", "text", "").autocomplete("off"),
                password,
            ]
        }
        Step::Telegram => {
            let token = field("telegram_token", "password", "").autocomplete("off");
            let chat = field("telegram_chat", "password", "").autocomplete("off");
            if has_saved("telegram_saved") {
                vec![token.help(view.locale.text("setup.help.telegram_saved")), chat]
            } else {
                vec![token.required(), chat.required()]
            }
        }
        Step::Oidc => {
            let mut secret = field("oidc_client_secret", "password", "").autocomplete("off");
            if has_saved("oidc_saved") {
                secret = secret.help(view.locale.text("setup.help.oidc_saved"));
            } else {
                secret = secret.required();
            }
            vec![
                field("oidc_name", "text", "oidc").required().limited(32),
                field("oidc_issuer", "url", "").required(),
                field("oidc_client_id", "text", "").required(),
                secret,
                field("oidc_label", "text", ""),
            ]
        }
        Step::Monitor => vec![
            field("monitor_name", "text", "").required(),
            field("monitor_url", "url", "").required(),
        ],
        Step::Page => vec![
            field("page_title", "text", "").required(),
            field("page_slug", "text", "status").required(),
            field("publish_page", "checkbox", ""),
        ],
        Step::Review => Vec::new(),
    }
}

fn feedback(locale: Locale, feedback: Option<&Feedback>, field_error: bool) -> (Option<String>, Option<&'static str>) {
    let key = match feedback {
        None => return (None, None),
        Some(Feedback::Invalid(_) | Feedback::InvalidCode) if field_error => return (None, None),
        Some(Feedback::SmtpSent) => return (None, Some(locale.text("setup.smtp.sent"))),
        Some(Feedback::Invalid(_)) => "setup.error.invalid",
        Some(Feedback::InvalidCode) => "setup.error.code",
        Some(Feedback::Expired) => "setup.error.expired",
        Some(Feedback::Forbidden) => "setup.error.forbidden",
        Some(Feedback::Unavailable) => "setup.error.unavailable",
        Some(Feedback::SmtpFailed) => "setup.smtp.failed",
        Some(Feedback::FinishFailed) => "setup.error.finish",
        Some(Feedback::RateLimited(seconds)) => {
            let message = locale
                .text("setup.error.rate_limited")
                .replace("{seconds}", &locale.format_count(*seconds));
            return (Some(message), None);
        }
    };
    (Some(locale.text(key).to_owned()), None)
}

fn validation_message(locale: Locale, field: &str) -> &'static str {
    text(
        locale,
        &format!("setup.error.{field}"),
        locale.text("setup.error.field"),
    )
}

fn text(locale: Locale, key: &str, fallback: &'static str) -> &'static str {
    locale.messages().get(key).map_or(fallback, String::as_str)
}
