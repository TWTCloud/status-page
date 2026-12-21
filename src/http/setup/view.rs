use super::{Feedback, Step, STEPS};
use crate::http::admin::{identity::PASSWORD_MIN_CHARS, time_zone_names, Locale, Shell};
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
    pub resume: bool,
    pub values: BTreeMap<&'static str, String>,
    pub detected_proxy: Option<&'a str>,
    pub summary: Vec<ReviewGroup>,
    pub furthest_step: Step,
    pub has_password: bool,
    pub editing: bool,
    pub sign_in: Option<&'a str>,
}

pub(super) struct ReviewGroup {
    title: &'static str,
    edit: Option<ReviewEdit>,
    rows: Vec<ReviewRow>,
}

struct ReviewEdit {
    label: String,
    step: &'static str,
}

impl ReviewGroup {
    pub(super) fn new(locale: Locale, title: &'static str, step: Step, rows: Vec<ReviewRow>) -> Self {
        Self {
            title,
            edit: Some(ReviewEdit {
                label: edit_label(locale, title),
                step: step.name(),
            }),
            rows,
        }
    }

    pub(super) fn read_only(title: &'static str, rows: Vec<ReviewRow>) -> Self {
        Self {
            title,
            edit: None,
            rows,
        }
    }
}

fn edit_label(locale: Locale, title: &str) -> String {
    locale.text("setup.edit_label").replace("{section}", title)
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
    done: bool,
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
        if field == Some(self.name) {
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
    form_step: &'static str,
    fields: Vec<Field>,
    summary: Vec<ReviewGroup>,
    steps: Vec<StepItem>,
    alert: Option<String>,
    sign_in: Option<&'a str>,
    https_host: Option<&'a str>,
    back: Option<&'static str>,
    restart: bool,
    submit: &'static str,
}

pub(super) fn render(view: View<'_>) -> Response {
    let locale = view.locale;
    let step = view.step;
    let is_completed = view.sign_in.is_some();
    let open_https = matches!(view.notice, Some(Feedback::OpenHttps));
    let has_step = !is_completed && view.csrf.is_some();
    let mut fields = if has_step { fields(&view) } else { Vec::new() };
    let invalid = match &view.notice {
        Some(Feedback::Invalid(name)) => Some(*name),
        Some(Feedback::InvalidCode) => Some("code"),
        Some(Feedback::Collector(super::CollectorSetupError::Address)) => Some("server_url"),
        Some(Feedback::Collector(super::CollectorSetupError::Code)) => Some("pairing_code"),
        _ => None,
    };
    for field in &mut fields {
        field.validation(invalid, validation_message(locale, field.name));
    }
    let field_error = fields.iter().any(|field| field.error.is_some());
    let alert = feedback(locale, view.notice.as_ref(), field_error);
    let step_name = if is_completed {
        "completed"
    } else if view.resume {
        "resume"
    } else if open_https {
        "https"
    } else {
        step.name()
    };
    let title = text(locale, &format!("setup.step.{step_name}.title"), "Set up Status Page");
    let detail = text(locale, &format!("setup.step.{step_name}.detail"), "");
    let progress = (has_step && !view.resume && step != Step::Collector).then(|| {
        locale
            .text("setup.progress")
            .replace("{step}", &step.index().to_string())
            .replace("{total}", &Step::Review.index().to_string())
    });
    let steps = if progress.is_some() {
        STEPS
            .into_iter()
            .map(|item| {
                let current = item == step.progress_step();
                StepItem {
                    title: if item == Step::Code {
                        locale.text("setup.field.code")
                    } else {
                        text(locale, &format!("setup.step.{}.title", item.name()), item.name())
                    },
                    current,
                    done: !current && item.index() < view.furthest_step.index(),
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
        form_step: step.name(),
        fields,
        summary: view.summary,
        steps,
        alert,
        sign_in: view.sign_in,
        https_host: open_https.then_some(view.origin),
        back: if view.editing {
            Some(locale.text("setup.cancel_edit"))
        } else if matches!(
            step,
            Step::Collector | Step::Account | Step::Organisation | Step::Review
        ) {
            Some(locale.text("setup.back"))
        } else {
            None
        },
        restart: has_step && step != Step::Code,
        submit: locale.text(match step {
            Step::Code if view.resume => "setup.resume",
            Step::Code => "setup.unlock",
            Step::Collector => "setup.pair",
            Step::Review => "setup.apply",
            _ if view.editing => "setup.save_edit",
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
    let language = |lang, label| Choice {
        value: lang,
        label,
        lang: Some(lang),
    };
    let account_password = || {
        let password = field("password", "password", "")
            .autocomplete("new-password")
            .limited(1024);
        let mut password = if view.has_password {
            password.help(view.locale.text("setup.help.password_saved"))
        } else {
            password.required()
        };
        password.min_length = Some(PASSWORD_MIN_CHARS);
        password
    };
    match view.step {
        Step::Code => {
            let mut fields = vec![field("code", "password", "")
                .required()
                .autocomplete("one-time-code")
                .limited(128)];
            if !view.resume {
                fields.push(
                    field("lang", "select", view.locale.code())
                        .required()
                        .choices(vec![language("en", "English"), language("fr", "Français")]),
                );
            }
            fields
        }
        Step::Collector => vec![
            field("server_url", "url", "").required().limited(1024),
            field("pairing_code", "password", "")
                .required()
                .autocomplete("one-time-code")
                .limited(128),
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
        Step::Review => view
            .detected_proxy
            .map(|proxy| field("trusted_proxies", "text", proxy).autocomplete("off"))
            .into_iter()
            .collect(),
        Step::Role => Vec::new(),
    }
}

fn feedback(locale: Locale, feedback: Option<&Feedback>, field_error: bool) -> Option<String> {
    let key = match feedback {
        None | Some(Feedback::OtherBrowser | Feedback::OpenHttps) => return None,
        Some(Feedback::Invalid(_) | Feedback::InvalidCode | Feedback::Collector(_)) if field_error => return None,
        Some(Feedback::Invalid(_)) => "setup.error.invalid",
        Some(Feedback::InvalidCode) => "setup.error.code",
        Some(Feedback::Expired) => "setup.error.expired",
        Some(Feedback::Forbidden) => "setup.error.forbidden",
        Some(Feedback::Unavailable) => "setup.error.unavailable",
        Some(Feedback::FinishFailed) => "setup.error.finish",
        Some(Feedback::Collector(error)) => error.message(),
        Some(Feedback::RateLimited(seconds)) => {
            let message = locale
                .text("setup.error.rate_limited")
                .replace("{seconds}", &locale.format_count(*seconds));
            return Some(message);
        }
    };
    Some(locale.text(key).to_owned())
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
