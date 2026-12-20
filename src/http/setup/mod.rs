//! Browser-only initialization on the local TLS listener.

mod forms;
mod resources;
pub mod session;
mod view;

use self::forms::{smtp_tls, take_secret, Intent, SetupForm};
use self::resources::{InitialMonitor, InitialPage, InitialResources, InitialTelegram, PreparedAdmin};
use self::session::{setup_origin, Browser, SessionError, SetupSession, SetupTls};
use self::view::{render, ReviewGroup, ReviewRow, View};
use super::admin::{admin_headers, Locale, Zone};
use crate::clock;
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::platform_control::PlatformControl;
use crate::platform_settings::{setup_available, PlatformSettings, PlatformSmtp};
use crate::store::Store;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{middleware, Extension, Form, Router};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    #[default]
    Code,
    Connection,
    Account,
    Organisation,
    Smtp,
    Telegram,
    Oidc,
    Monitor,
    Page,
    Review,
}

const STEPS: [Step; 10] = [
    Step::Code,
    Step::Connection,
    Step::Account,
    Step::Organisation,
    Step::Smtp,
    Step::Telegram,
    Step::Oidc,
    Step::Monitor,
    Step::Page,
    Step::Review,
];

impl Step {
    fn name(self) -> &'static str {
        [
            "code",
            "connection",
            "account",
            "organisation",
            "smtp",
            "telegram",
            "oidc",
            "monitor",
            "page",
            "review",
        ][self as usize]
    }

    fn index(self) -> usize {
        self as usize + 1
    }

    fn previous(self) -> Self {
        STEPS[(self as usize).saturating_sub(1).max(1)]
    }

    fn next(self) -> Self {
        STEPS[(self.index()).min(STEPS.len() - 1)]
    }

    fn is_optional(self) -> bool {
        matches!(
            self,
            Self::Smtp | Self::Telegram | Self::Oidc | Self::Monitor | Self::Page
        )
    }
}

#[derive(Clone, Copy)]
enum Feedback {
    Invalid(&'static str),
    InvalidCode,
    RateLimited(u64),
    Expired,
    Forbidden,
    Unavailable,
    SmtpSent,
    SmtpFailed,
    FinishFailed,
}

#[derive(Default)]
struct Draft {
    step: Step,
    furthest_step: Step,
    review_edit: Option<ReviewEdit>,
    locale: Option<Locale>,
    settings: PlatformSettings,
    admin: Option<PreparedAdmin>,
    email: String,
    time_zone: Option<Zone>,
    organisation: String,
    telegram: Option<InitialTelegram>,
    monitor: Option<InitialMonitor>,
    page: Option<InitialPage>,
}

#[derive(Default)]
struct ReviewEdit {
    tested_smtp: Option<PlatformSmtp>,
}

#[derive(Clone)]
pub struct Wizard(Arc<Inner>);

struct Inner {
    session: SetupSession,
    control: PlatformControl,
    store: Store,
    draft: Mutex<Draft>,
    done: AtomicBool,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Wizard {
    pub fn start(control: PlatformControl, store: Store, directory: &Path) -> Result<Self> {
        Self::with_clock(control, store, directory, clock::now)
    }

    #[doc(hidden)]
    pub fn with_clock(
        control: PlatformControl,
        store: Store,
        directory: &Path,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self> {
        Ok(Self(Arc::new(Inner {
            session: SetupSession::start(directory, now())?,
            control,
            store,
            draft: Mutex::default(),
            done: AtomicBool::new(false),
            now: Box::new(now),
        })))
    }

    /// Install this router only on the TLS listener that supplies `SetupTls`.
    pub fn routes(&self) -> Router {
        Router::new()
            .route("/setup", get(show).post(submit))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .route_layer(middleware::from_fn(admin_headers))
            .with_state(self.clone())
    }

    pub fn guide(&self, app: Router) -> Router {
        app.layer(middleware::from_fn_with_state(self.clone(), guide))
    }

    async fn pending(&self) -> Result<bool> {
        if self.0.done.load(Ordering::Acquire) {
            return Ok(false);
        }
        let pending = setup_available(&self.0.store).await?;
        if !pending {
            self.0.done.store(true, Ordering::Release);
            self.0.session.disable();
            *self.0.draft.lock().await = Draft::default();
        }
        Ok(pending)
    }

    fn expire_draft(&self, actual: i64, expires_at: i64) {
        let weak = Arc::downgrade(&self.0);
        let lifetime = Duration::from_secs(expires_at.saturating_sub(actual).max(0).unsigned_abs());
        tokio::spawn(async move {
            tokio::time::sleep(lifetime).await;
            if let Some(inner) = weak.upgrade() {
                *inner.draft.lock().await = Draft::default();
            }
        });
    }
}

async fn guide(State(wizard): State<Wizard>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if matches!(*request.method(), Method::GET | Method::HEAD)
        && (path == "/" || path == "/app" || path.starts_with("/app/"))
        && request.extensions().get::<SetupTls>().is_some()
        && setup_origin(request.headers()).is_ok()
        && wizard.pending().await.unwrap_or(false)
    {
        return Redirect::to("/setup").into_response();
    }
    next.run(request).await
}

async fn show(State(wizard): State<Wizard>, tls: Option<Extension<SetupTls>>, headers: HeaderMap) -> Response {
    let locale = Locale::from_accept_language(&headers);
    let origin = match checked_origin(tls, &headers) {
        Ok(origin) => origin,
        Err(error) => return session_error(locale, "", error, None),
    };
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return Redirect::to("/app/sign-in").into_response(),
        Err(_) => return session_error(locale, &origin, SessionError::Unavailable, None),
    }
    let draft = wizard.0.draft.lock().await;
    let browser = match wizard.0.session.visit(&headers, &origin, (wizard.0.now)()) {
        Ok(browser) => browser,
        Err(error) => return session_error(locale, &origin, error, None),
    };
    let mut response = show_step(&draft, locale, &origin, &browser, StatusCode::OK, None, None);
    if let Some(cookie) = browser.cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

async fn submit(
    State(wizard): State<Wizard>,
    tls: Option<Extension<SetupTls>>,
    headers: HeaderMap,
    form: std::result::Result<Form<SetupForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let locale = Locale::from_accept_language(&headers);
    let origin = match checked_origin(tls, &headers) {
        Ok(origin) => origin,
        Err(error) => return session_error(locale, "", error, None),
    };
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return Redirect::to("/app/sign-in").into_response(),
        Err(_) => return session_error(locale, &origin, SessionError::Unavailable, None),
    }
    let Ok(Form(mut form)) = form else {
        return session_error(locale, &origin, SessionError::Forbidden, None);
    };
    let mut draft = wizard.0.draft.lock().await;
    let now = (wizard.0.now)();
    let browser = match wizard.0.session.check_form(&headers, &origin, &form.csrf_token, now) {
        Ok(browser) => browser,
        Err(error) => return session_error(draft.locale.unwrap_or(locale), &origin, error, None),
    };
    if !browser.authorized {
        let chosen = match form.lang.as_str() {
            "fr" => Locale::Fr,
            "en" => Locale::En,
            _ => locale,
        };
        if form.step != Step::Code || form.intent != Intent::Continue {
            return session_error(chosen, &origin, SessionError::Forbidden, None);
        }
        let code = form.code.as_ref().map_or("", Secret::expose);
        if let Err(error) = wizard.0.session.redeem(&browser, code, now) {
            return session_error(chosen, &origin, error, Some(&browser));
        }
        let Ok(owner) = wizard.0.session.check_form(&headers, &origin, &form.csrf_token, now) else {
            return session_error(chosen, &origin, SessionError::Unavailable, None);
        };
        draft.locale = Some(chosen);
        draft.move_forward(Step::Connection);
        wizard.expire_draft(now, owner.expires_at);
        return Redirect::to("/setup").into_response();
    }
    if form.step != draft.step {
        return Redirect::to("/setup").into_response();
    }
    if form.intent == Intent::Edit {
        let Some(target) = form.edit_step.filter(|step| !matches!(step, Step::Code | Step::Review)) else {
            return session_error(draft.locale.unwrap_or(locale), &origin, SessionError::Forbidden, None);
        };
        if draft.step != Step::Review {
            return session_error(draft.locale.unwrap_or(locale), &origin, SessionError::Forbidden, None);
        }
        draft.review_edit = Some(ReviewEdit::default());
        draft.step = target;
        return Redirect::to("/setup").into_response();
    }
    if form.intent == Intent::Back {
        draft.step = if draft.review_edit.take().is_some() {
            Step::Review
        } else {
            draft.step.previous()
        };
        return Redirect::to("/setup").into_response();
    }
    if draft.step == Step::Review && form.intent == Intent::Continue {
        return finish(&wizard, &mut draft, &browser, locale, &origin, now).await;
    }
    match advance(&wizard.0.control, &mut draft, &mut form).await {
        Ok(Some(notice)) => show_step(&draft, locale, &origin, &browser, StatusCode::OK, Some(notice), None),
        Ok(None) => {
            let next_step = if draft.review_edit.take().is_some() {
                Step::Review
            } else {
                draft.step.next()
            };
            draft.move_forward(next_step);
            Redirect::to("/setup").into_response()
        }
        Err(error) => show_step(
            &draft,
            locale,
            &origin,
            &browser,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(Feedback::Invalid(form_field(&error, draft.step))),
            Some(&form),
        ),
    }
}

fn checked_origin(tls: Option<Extension<SetupTls>>, headers: &HeaderMap) -> std::result::Result<String, SessionError> {
    let Some(Extension(SetupTls)) = tls else {
        return Err(SessionError::Forbidden);
    };
    setup_origin(headers)
}

async fn advance(control: &PlatformControl, draft: &mut Draft, form: &mut SetupForm) -> Result<Option<Feedback>> {
    let locale = draft.locale.unwrap_or(Locale::En);
    match (draft.step, form.intent) {
        (Step::Connection, Intent::Continue) => {
            let (url, proxies) = form.connection()?;
            let candidate = PlatformSettings {
                public_url: Some(url),
                trusted_proxies: Some(proxies),
                ..draft.settings.clone()
            };
            control.source().resolve(&candidate)?;
            draft.settings = candidate;
        }
        (Step::Account, Intent::Continue) => {
            let zone = form.time_zone.parse().map_err(|_| invalid("time_zone"))?;
            let admin = match take_secret(&mut form.password) {
                Some(password) => PreparedAdmin::new(&form.email, password, locale, zone).await?,
                None if draft.review_edit.is_some() => draft
                    .admin
                    .as_ref()
                    .ok_or_else(|| invalid("password"))?
                    .with_profile(&form.email, locale, zone)?,
                None => return Err(invalid("password")),
            };
            draft.email = form.email.trim().into();
            draft.time_zone = Some(zone);
            draft.admin = Some(admin);
        }
        (Step::Organisation, Intent::Continue) => {
            draft.organisation = resources::prepare_organisation(&form.organisation)?
        }
        (Step::Smtp, Intent::Skip) => draft.settings.smtp = None,
        (Step::Smtp, Intent::Continue | Intent::TestSmtp) => {
            let smtp = form.smtp(draft.smtp_input())?;
            let transport = smtp.transport()?;
            if form.intent == Intent::TestSmtp {
                if let Some(edit) = draft.review_edit.as_mut() {
                    edit.tested_smtp = Some(smtp);
                } else {
                    draft.settings.smtp = Some(smtp);
                }
                let result = transport
                    .send(
                        &Secret::new(&draft.email),
                        locale.text("setup.smtp.test.subject"),
                        locale.text("setup.smtp.test.body"),
                    )
                    .await;
                return Ok(Some(if result.is_ok() {
                    Feedback::SmtpSent
                } else {
                    Feedback::SmtpFailed
                }));
            }
            draft.settings.smtp = Some(smtp);
        }
        (Step::Telegram, Intent::Skip) => {
            draft.telegram = None;
            draft.settings.telegram_api = None;
        }
        (Step::Telegram, Intent::Continue) => {
            let token = take_secret(&mut form.telegram_token);
            let chat = take_secret(&mut form.telegram_chat);
            if token.is_some() || chat.is_some() || draft.telegram.is_none() {
                draft.telegram = Some(resources::prepare_telegram(
                    token.ok_or_else(|| invalid("telegram_token"))?,
                    chat.ok_or_else(|| invalid("telegram_chat"))?,
                )?);
            }
            draft.settings.telegram_api = Some("https://api.telegram.org/".parse().expect("Telegram HTTPS origin"));
        }
        (Step::Oidc, Intent::Skip) => draft.settings.oidc = None,
        (Step::Oidc, Intent::Continue) => {
            if control.source().resolve(&draft.settings)?.sources.oidc.is_locked() {
                return Err(invalid("oidc"));
            }
            let oidc = form.oidc(draft.settings.oidc.as_ref())?;
            oidc.auth_settings()?;
            draft.settings.oidc = Some(oidc);
        }
        (Step::Monitor, Intent::Skip) => draft.monitor = None,
        (Step::Monitor, Intent::Continue) => {
            if draft.monitor.as_ref().is_none_or(|monitor| {
                monitor.name() != form.monitor_name.trim() || monitor.url().as_str() != form.monitor_url.trim()
            }) {
                draft.monitor = Some(resources::prepare_monitor(&form.monitor_name, &form.monitor_url)?);
            }
        }
        (Step::Page, Intent::Skip) => draft.page = None,
        (Step::Page, Intent::Continue) => {
            draft.page = Some(resources::prepare_page(
                &form.page_title,
                &form.page_slug,
                locale,
                form.publish_page,
            )?);
        }
        _ => return Err(invalid("step")),
    }
    Ok(None)
}

async fn finish(
    wizard: &Wizard,
    draft: &mut Draft,
    browser: &Browser,
    locale: Locale,
    origin: &str,
    now: i64,
) -> Response {
    let result = async {
        let admin = draft.admin.clone().ok_or_else(|| invalid("email"))?;
        let resources = InitialResources {
            organisation: draft.organisation.clone(),
            telegram: draft.telegram.clone(),
            monitor: draft.monitor.clone(),
            page: draft.page.clone(),
        };
        let mut sign_in = draft
            .settings
            .public_url
            .as_ref()
            .ok_or_else(|| invalid("public_url"))?
            .join("/app/sign-in")
            .map_err(|_| invalid("public_url"))?;
        sign_in
            .query_pairs_mut()
            .append_pair("lang", draft.locale.unwrap_or(locale).code());
        wizard
            .0
            .control
            .finish_setup(draft.settings.clone(), move |tx, key| {
                let (account, scope) = admin.create_in(tx, now)?;
                resources.create_in(tx, key, account, scope, now)
            })
            .await?;
        Ok::<_, Error>(sign_in)
    }
    .await;
    match result {
        Ok(sign_in) => {
            let locale = draft.locale.unwrap_or(locale);
            wizard.0.done.store(true, Ordering::Release);
            let _ = wizard.0.session.complete(browser, (wizard.0.now)());
            *draft = Draft::default();
            let mut response = render(View {
                locale,
                step: Step::Review,
                origin,
                csrf: None,
                notice: None,
                status: StatusCode::OK,
                values: BTreeMap::new(),
                summary: vec![],
                furthest_step: Step::Review,
                skipped: vec![],
                editing: false,
                sign_in: Some(sign_in.as_str()),
            });
            response
                .headers_mut()
                .append(header::SET_COOKIE, SetupSession::clear_cookie());
            response
        }
        Err(error) => {
            tracing::warn!(%error, "first configuration could not be applied");
            show_step(
                draft,
                locale,
                origin,
                browser,
                StatusCode::CONFLICT,
                Some(Feedback::FinishFailed),
                None,
            )
        }
    }
}

fn session_error(locale: Locale, origin: &str, error: SessionError, browser: Option<&Browser>) -> Response {
    let (status, notice) = match error {
        SessionError::InvalidCode => (StatusCode::FORBIDDEN, Feedback::InvalidCode),
        SessionError::Forbidden => (StatusCode::FORBIDDEN, Feedback::Forbidden),
        SessionError::Expired => (StatusCode::GONE, Feedback::Expired),
        SessionError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, Feedback::Unavailable),
        SessionError::RateLimited(wait) => (StatusCode::TOO_MANY_REQUESTS, Feedback::RateLimited(wait)),
    };
    let mut response = render(View {
        locale,
        step: Step::Code,
        origin,
        csrf: browser.map(|browser| browser.csrf.expose()),
        notice: Some(notice),
        status,
        values: BTreeMap::new(),
        summary: vec![],
        furthest_step: Step::Code,
        skipped: vec![],
        editing: false,
        sign_in: None,
    });
    if let Feedback::RateLimited(wait) = notice {
        if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

fn show_step(
    draft: &Draft,
    locale: Locale,
    origin: &str,
    browser: &Browser,
    status: StatusCode,
    notice: Option<Feedback>,
    submitted: Option<&SetupForm>,
) -> Response {
    let locale = draft.locale.unwrap_or(locale);
    let mut values = draft.values(origin);
    if let Some(form) = submitted {
        values.extend(form.visible_values());
    }
    let summary = if draft.step == Step::Review {
        draft.summary(locale)
    } else {
        vec![]
    };
    render(View {
        locale,
        step: draft.step,
        origin,
        csrf: Some(browser.csrf.expose()),
        notice,
        status,
        values,
        summary,
        furthest_step: draft.furthest_step,
        skipped: draft.skipped_steps(),
        editing: draft.review_edit.is_some(),
        sign_in: None,
    })
}

impl Draft {
    fn move_forward(&mut self, step: Step) {
        self.step = step;
        if step.index() > self.furthest_step.index() {
            self.furthest_step = step;
        }
    }

    fn skipped_steps(&self) -> Vec<Step> {
        [
            (Step::Smtp, self.settings.smtp.is_none()),
            (Step::Telegram, self.telegram.is_none()),
            (Step::Oidc, self.settings.oidc.is_none()),
            (Step::Monitor, self.monitor.is_none()),
            (Step::Page, self.page.is_none()),
        ]
        .into_iter()
        .filter_map(|(step, empty)| (empty && step.index() < self.furthest_step.index()).then_some(step))
        .collect()
    }

    fn smtp_input(&self) -> Option<&PlatformSmtp> {
        self.review_edit
            .as_ref()
            .and_then(|edit| edit.tested_smtp.as_ref())
            .or(self.settings.smtp.as_ref())
    }

    fn values(&self, origin: &str) -> BTreeMap<&'static str, String> {
        let mut values = BTreeMap::new();
        match self.step {
            Step::Connection => values.extend([
                (
                    "public_url",
                    self.settings
                        .public_url
                        .as_ref()
                        .map_or_else(|| origin.to_owned(), url_origin),
                ),
                ("trusted_proxies", self.proxies("\n")),
            ]),
            Step::Account => values.extend([
                ("email", self.email.clone()),
                ("time_zone", self.time_zone.unwrap_or(Zone::UTC).to_string()),
            ]),
            Step::Organisation => {
                values.insert("organisation", self.organisation.clone());
            }
            Step::Smtp => {
                if let Some(smtp) = self.smtp_input() {
                    values.extend([
                        ("smtp_host", smtp.host.clone()),
                        ("smtp_port", smtp.port.map_or_else(String::new, |port| port.to_string())),
                        ("smtp_tls", smtp_tls(smtp.tls).into()),
                        ("smtp_from", smtp.from.clone()),
                        ("smtp_username", smtp.username.clone().unwrap_or_default()),
                        ("smtp_saved", smtp.password.is_some().to_string()),
                    ]);
                }
            }
            Step::Telegram if self.telegram.is_some() => {
                values.insert("telegram_saved", "true".into());
            }
            Step::Oidc => {
                if let Some(oidc) = &self.settings.oidc {
                    values.extend([
                        ("oidc_name", oidc.name.clone()),
                        ("oidc_issuer", oidc.issuer.to_string()),
                        ("oidc_client_id", oidc.client_id.clone()),
                        ("oidc_label", oidc.label.clone().unwrap_or_default()),
                        ("oidc_saved", "true".into()),
                    ]);
                }
                if let Some(public_url) = &self.settings.public_url {
                    values.insert("public_url", url_origin(public_url));
                }
            }
            Step::Monitor => {
                if let Some(monitor) = &self.monitor {
                    values.extend([
                        ("monitor_name", monitor.name().into()),
                        ("monitor_url", monitor.url().to_string()),
                    ]);
                }
            }
            Step::Page => {
                if let Some(page) = &self.page {
                    values.extend([
                        ("page_title", page.title().into()),
                        ("page_slug", page.slug().into()),
                        ("publish_page", page.publish().to_string()),
                    ]);
                }
            }
            _ => {}
        }
        values
    }

    fn proxies(&self, separator: &str) -> String {
        self.settings
            .trusted_proxies
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn summary(&self, locale: Locale) -> Vec<ReviewGroup> {
        let text = |key| locale.text(key);
        let row = |key, value| ReviewRow::new(text(key), value);
        let group = |key, step, rows| ReviewGroup::new(locale, text(key), step, rows);
        let not_configured = text("setup.summary.not_configured");
        let proxies = self.proxies(", ");
        let publication = self.page.as_ref().map_or(not_configured, |page| {
            text(if page.publish() {
                "setup.page.public"
            } else {
                "setup.page.draft"
            })
        });
        vec![
            group(
                "setup.group.access",
                Step::Connection,
                vec![
                    row(
                        "setup.summary.public_url",
                        self.settings.public_url.as_ref().map_or_else(String::new, url_origin),
                    ),
                    row(
                        "setup.summary.trusted_proxies",
                        if proxies.is_empty() {
                            text("setup.summary.no_proxies").into()
                        } else {
                            proxies
                        },
                    ),
                ],
            ),
            group(
                "setup.group.account",
                Step::Account,
                vec![
                    row("setup.summary.email", self.email.clone()),
                    row(
                        "setup.summary.time_zone",
                        self.time_zone.unwrap_or(Zone::UTC).to_string(),
                    ),
                ],
            ),
            group(
                "setup.group.organisation",
                Step::Organisation,
                vec![row("setup.summary.organisation", self.organisation.clone())],
            ),
            group(
                "setup.group.notifications",
                Step::Smtp,
                vec![
                    row(
                        "setup.summary.smtp",
                        self.settings
                            .smtp
                            .as_ref()
                            .map_or(not_configured, |smtp| smtp.host.as_str())
                            .into(),
                    ),
                    row(
                        "setup.summary.telegram",
                        if self.telegram.is_some() {
                            text("setup.summary.enabled")
                        } else {
                            not_configured
                        }
                        .into(),
                    ),
                ],
            )
            .with_secondary_edit(locale, text("setup.group.telegram"), Step::Telegram),
            group(
                "setup.group.sign_in",
                Step::Oidc,
                vec![row(
                    "setup.summary.oidc",
                    self.settings
                        .oidc
                        .as_ref()
                        .map_or(not_configured, |oidc| oidc.label.as_deref().unwrap_or(&oidc.name))
                        .into(),
                )],
            ),
            group(
                "setup.group.monitoring",
                Step::Monitor,
                vec![
                    row(
                        "setup.summary.monitor",
                        self.monitor
                            .as_ref()
                            .map_or(not_configured, InitialMonitor::name)
                            .into(),
                    ),
                    row(
                        "setup.summary.page",
                        self.page.as_ref().map_or(not_configured, InitialPage::title).into(),
                    ),
                    row("setup.summary.publication", publication.into()),
                ],
            )
            .with_secondary_edit(locale, text("setup.group.page"), Step::Page),
        ]
    }
}

fn url_origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn form_field(error: &Error, step: Step) -> &'static str {
    match error {
        Error::Validation(errors) => match errors.first().map(|error| error.field).unwrap_or("step") {
            "smtp.from" => "smtp_from",
            "smtp.port" => "smtp_port",
            "smtp.credentials" => "smtp_password",
            "smtp.host" => "smtp_host",
            "smtp.tls" => "smtp_tls",
            "oidc" => "oidc_issuer",
            "bot_token" => "telegram_token",
            "chat_id" => "telegram_chat",
            "name" if step == Step::Organisation => "organisation",
            "name" if step == Step::Monitor => "monitor_name",
            "url" | "spec.url" => "monitor_url",
            "title" => "page_title",
            "slug" => "page_slug",
            field => field,
        },
        _ if step == Step::Smtp => "smtp_host",
        _ => "step",
    }
}
