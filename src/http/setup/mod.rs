//! Browser-only initialization over direct or proxied HTTPS.

mod collector;
mod console_api;
mod forms;
pub mod session;
mod view;

pub use collector::{collector_status_routes, CollectorSetupError, Contact, ContactIssue};

use self::forms::{take_secret, Intent, SetupForm};
use self::session::{is_https, setup_origin, Browser, BrowserAccess, SessionError, SetupSession, SetupTls};
use self::view::{render, ReviewGroup, ReviewRow, View};
use super::admin::access::{prepare_initial_organisation, rename_initial_organisation};
use super::admin::identity::PreparedAdmin;
use super::admin::{admin_headers, ApiProblem, Locale, Zone};
use super::HEALTH_PATH;
use crate::clock;
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::platform_control::PlatformControl;
use crate::platform_settings::{setup_available, PlatformSettings};
use crate::store::Store;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{middleware, Extension, Form, Router};
use ipnet::IpNet;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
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
    Role,
    Collector,
    Account,
    Organisation,
    Review,
}

const STEPS: [Step; 4] = [Step::Code, Step::Account, Step::Organisation, Step::Review];

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Role => "role",
            Self::Collector => "collector",
            Self::Account => "account",
            Self::Organisation => "organisation",
            Self::Review => "review",
        }
    }

    fn progress_step(self) -> Self {
        match self {
            Self::Role | Self::Collector => Self::Code,
            step => step,
        }
    }

    fn index(self) -> usize {
        STEPS
            .iter()
            .position(|step| *step == self.progress_step())
            .expect("visible setup step")
            + 1
    }

    fn previous(self) -> Self {
        match self {
            Self::Role | Self::Collector | Self::Account => Self::Role,
            _ => STEPS[self.index().saturating_sub(2).max(1)],
        }
    }

    fn next(self) -> Self {
        STEPS[self.index().min(STEPS.len() - 1)]
    }
}

#[derive(Clone, Copy)]
enum Feedback {
    Invalid(&'static str),
    InvalidCode,
    RateLimited(u64),
    Expired,
    Forbidden,
    OpenHttps,
    OtherBrowser,
    Unavailable,
    FinishFailed,
    Collector(CollectorSetupError),
}

#[derive(Default)]
struct Draft {
    step: Step,
    furthest_step: Step,
    editing: bool,
    expiry: Option<Arc<()>>,
    locale: Option<Locale>,
    settings: PlatformSettings,
    admin: Option<PreparedAdmin>,
    email: String,
    time_zone: Option<Zone>,
    organisation: String,
    collector_url: String,
    detected_proxy: Option<IpNet>,
    startup_proxies: Vec<IpNet>,
}

#[derive(Clone)]
pub struct Wizard(Arc<Inner>);

struct Inner {
    session: SetupSession,
    control: PlatformControl,
    store: Store,
    draft: Mutex<Draft>,
    done: AtomicBool,
    collector_ready: AtomicBool,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    configure_collector: Option<Box<ConfigureCollector>>,
    console: bool,
}

type CollectorResult = std::result::Result<(), CollectorSetupError>;
type CollectorFuture = Pin<Box<dyn Future<Output = CollectorResult> + Send>>;
type ConfigureCollector = dyn Fn(String, Secret, Locale) -> CollectorFuture + Send + Sync;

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
            collector_ready: AtomicBool::new(false),
            now: Box::new(now),
            configure_collector: None,
            console: super::console::enabled(),
        })))
    }

    /// Lead the first start to the React console. `TWT_STATUS_CONSOLE` decides it by default.
    #[doc(hidden)]
    pub fn with_console(mut self, console: bool) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("wizard configured before sharing")
            .console = console;
        self
    }

    pub fn with_collector_setup(
        mut self,
        configure: impl Fn(String, Secret, Locale) -> CollectorFuture + Send + Sync + 'static,
    ) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("wizard configured before sharing")
            .configure_collector = Some(Box::new(configure));
        self
    }

    pub fn routes(&self) -> Router {
        let mut routes = Router::new()
            .route("/setup", get(show).post(submit))
            .route_layer(middleware::from_fn(require_https));
        if self.0.console {
            routes = routes.merge(console_api::routes());
        }
        routes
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

    fn expire_draft(&self, draft: &mut Draft, actual: i64, expires_at: i64) {
        let weak = Arc::downgrade(&self.0);
        let expiry = Arc::new(());
        let active = Arc::downgrade(&expiry);
        draft.expiry = Some(expiry);
        let lifetime = Duration::from_secs(expires_at.saturating_sub(actual).max(0).unsigned_abs());
        tokio::spawn(async move {
            tokio::time::sleep(lifetime).await;
            if let Some(inner) = weak.upgrade() {
                let mut draft = inner.draft.lock().await;
                if active.upgrade().is_some() {
                    *draft = Draft::default();
                }
            }
        });
    }

    fn destination(&self) -> &'static str {
        if self.0.collector_ready.load(Ordering::Acquire) {
            "/collector"
        } else if self.0.console {
            super::console::HOME
        } else {
            "/app/sign-in"
        }
    }
}

async fn guide(State(wizard): State<Wizard>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    let head = request.method() == Method::HEAD;
    let page = (request.method() == Method::GET || head)
        && !matches!(path, "/setup" | HEALTH_PATH)
        && !path.starts_with("/assets/admin/");
    let setup_route = path == console_api::PATH;
    let console_file = page && (path == "/console" || path.starts_with("/console/"));
    if !(page || api) || !wizard.pending().await.unwrap_or(false) {
        return next.run(request).await;
    }
    // The console has its own setup screen and route, which ask for all that `/setup` asks for.
    if wizard.0.console && (setup_route || console_file && setup_request(&request).is_ok()) {
        return next.run(request).await;
    }
    let mut response = if api {
        ApiProblem::new(StatusCode::SERVICE_UNAVAILABLE, "setup_required").into_response()
    } else {
        match setup_request(&request) {
            Ok(_) if wizard.0.console => Redirect::to(super::console::HOME).into_response(),
            Ok(_) => Redirect::to("/setup").into_response(),
            Err(error) => error.render(Locale::from_accept_language(request.headers())),
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

#[derive(Clone)]
struct SetupRequest {
    url: Url,
    proxy: Option<IpNet>,
}

enum SetupAccessError {
    Origin,
    Http(Url),
}

impl SetupAccessError {
    fn render(self, locale: Locale) -> Response {
        match self {
            Self::Origin => session_error(locale, "", SessionError::Origin, None),
            Self::Http(mut url) => {
                url.set_port(None).expect("HTTPS origin accepts a port");
                render_feedback(
                    locale,
                    &url_origin(&url),
                    StatusCode::FORBIDDEN,
                    Feedback::OpenHttps,
                    None,
                )
            }
        }
    }
}

fn setup_request(request: &Request) -> std::result::Result<SetupRequest, SetupAccessError> {
    let url = setup_origin(request.uri(), request.headers()).map_err(|_| SetupAccessError::Origin)?;
    let direct_tls = request.extensions().get::<SetupTls>().is_some();
    if !is_https(direct_tls, request.headers()) {
        return Err(SetupAccessError::Http(url));
    }
    let proxy = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .filter(|_| !direct_tls)
        .map(|ConnectInfo(peer)| IpNet::from(peer.ip().to_canonical()));
    Ok(SetupRequest { url, proxy })
}

async fn require_https(mut request: Request, next: Next) -> Response {
    match setup_request(&request) {
        Ok(setup) => request.extensions_mut().insert(setup),
        Err(error) => return error.render(Locale::from_accept_language(request.headers())),
    };
    next.run(request).await
}

async fn show(
    State(wizard): State<Wizard>,
    Extension(request): Extension<SetupRequest>,
    headers: HeaderMap,
) -> Response {
    let locale = Locale::from_accept_language(&headers);
    let origin = url_origin(&request.url);
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return Redirect::to(wizard.destination()).into_response(),
        Err(_) => return session_error(locale, &origin, SessionError::Unavailable, None),
    }
    let draft = wizard.0.draft.lock().await;
    let browser = match wizard.0.session.visit(&headers, &origin, (wizard.0.now)()) {
        Ok(browser) => browser,
        Err(error) => return session_error(locale, &origin, error, None),
    };
    let response = if browser.access == BrowserAccess::Other {
        render_feedback(locale, &origin, StatusCode::OK, Feedback::OtherBrowser, Some(&browser))
    } else {
        show_step(&draft, locale, &origin, &browser, StatusCode::OK, None, None)
    };
    with_browser_cookie(response, &browser)
}

async fn submit(
    State(wizard): State<Wizard>,
    Extension(request): Extension<SetupRequest>,
    headers: HeaderMap,
    form: std::result::Result<Form<SetupForm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let locale = Locale::from_accept_language(&headers);
    let origin = url_origin(&request.url);
    match wizard.pending().await {
        Ok(true) => {}
        Ok(false) => return Redirect::to(wizard.destination()).into_response(),
        Err(_) => return session_error(locale, &origin, SessionError::Unavailable, None),
    }
    let Ok(Form(mut form)) = form else {
        return session_error(locale, &origin, SessionError::Forbidden, None);
    };
    let mut draft = wizard.0.draft.lock().await;
    match apply(&wizard, &mut draft, &request, &headers, &mut form, locale).await {
        Outcome::Step => Redirect::to("/setup").into_response(),
        Outcome::Paired => forget_browser(Redirect::to("/collector").into_response()),
        Outcome::Completed(locale, sign_in) => forget_browser(render_completed(locale, &origin, &sign_in)),
        Outcome::Refused(locale, error, browser) => session_error(locale, &origin, error, browser.as_ref()),
        Outcome::OtherBrowser(browser) => {
            with_browser_cookie(forbid_other_browser(locale, &origin, &browser), &browser)
        }
        Outcome::Rejected(browser, status, notice) => {
            show_step(&draft, locale, &origin, &browser, status, Some(notice), Some(&form))
        }
    }
}

/// Where a submitted step leads, whether it came from the form or from the console.
enum Outcome {
    /// Show the current step: the code was accepted, the draft moved, or the submission was stale.
    Step,
    /// This machine now collects for another server.
    Paired,
    /// The administrator exists and signs in at this address.
    Completed(Locale, Url),
    Refused(Locale, SessionError, Option<Browser>),
    /// Another browser holds the session.
    OtherBrowser(Browser),
    /// The current step, with why it was not accepted.
    Rejected(Browser, StatusCode, Feedback),
}

/// One submitted step, from either interface: same session, code, attempt limit and order.
/// The caller has checked that setup is still pending and holds the draft.
async fn apply(
    wizard: &Wizard,
    draft: &mut Draft,
    request: &SetupRequest,
    headers: &HeaderMap,
    form: &mut SetupForm,
    locale: Locale,
) -> Outcome {
    let origin = url_origin(&request.url);
    let now = (wizard.0.now)();
    let browser = match wizard.0.session.check_form(headers, &origin, &form.csrf_token, now) {
        Ok(browser) => browser,
        Err(SessionError::MissingCookie) => {
            return match wizard.0.session.visit(headers, &origin, now) {
                Ok(browser) if browser.access == BrowserAccess::Other => Outcome::OtherBrowser(browser),
                Ok(_) => Outcome::Refused(locale, SessionError::Forbidden, None),
                Err(error) => Outcome::Refused(locale, error, None),
            };
        }
        Err(error) => return Outcome::Refused(locale, error, None),
    };
    if browser.access != BrowserAccess::Owner {
        if form.step != Step::Code || form.intent != Intent::Continue {
            return if browser.access == BrowserAccess::Other {
                Outcome::OtherBrowser(browser)
            } else {
                Outcome::Refused(locale, SessionError::Forbidden, None)
            };
        }
        let chosen = match form.lang.as_str() {
            "fr" => Locale::Fr,
            "en" => Locale::En,
            _ => locale,
        };
        let code = form.code.as_ref().map_or("", |value| value.expose());
        let expires_at = match wizard.0.session.redeem(&browser, code, now) {
            Ok(expires_at) => expires_at,
            Err(error) => return Outcome::Refused(chosen, error, Some(browser)),
        };
        if browser.access == BrowserAccess::Code {
            draft.start(&wizard.0.control, request.clone(), chosen);
            wizard.expire_draft(draft, now, expires_at);
        }
        return Outcome::Step;
    }
    if form.step != draft.step {
        return Outcome::Step;
    }
    if form.intent == Intent::Restart {
        let locale = draft.locale.unwrap_or(locale);
        draft.start(&wizard.0.control, request.clone(), locale);
        return Outcome::Step;
    }
    if form.intent == Intent::Edit {
        let Some(target) = form
            .edit_step
            .filter(|step| matches!(step, Step::Account | Step::Organisation))
        else {
            return Outcome::Refused(draft.locale.unwrap_or(locale), SessionError::Forbidden, None);
        };
        if draft.step != Step::Review {
            return Outcome::Refused(draft.locale.unwrap_or(locale), SessionError::Forbidden, None);
        }
        draft.editing = true;
        draft.step = target;
        return Outcome::Step;
    }
    if form.intent == Intent::Back {
        draft.step = if std::mem::take(&mut draft.editing) {
            Step::Review
        } else {
            draft.step.previous()
        };
        return Outcome::Step;
    }
    if draft.step == Step::Role {
        match form.role {
            Some(forms::Role::Server) => draft.move_forward(Step::Account),
            Some(forms::Role::Collector) => draft.move_forward(Step::Collector),
            None => return Outcome::Refused(locale, SessionError::Forbidden, None),
        }
        return Outcome::Step;
    }
    if draft.step == Step::Collector {
        let result = match (&wizard.0.configure_collector, take_secret(&mut form.pairing_code)) {
            (Some(configure), Some(code)) => {
                configure(form.server_url.trim().into(), code, draft.locale.unwrap_or(locale)).await
            }
            (_, None) => Err(CollectorSetupError::Code),
            (None, _) => Err(CollectorSetupError::Storage),
        };
        if let Err(error) = result {
            draft.collector_url = form.display_server_url();
            return Outcome::Rejected(browser, StatusCode::UNPROCESSABLE_ENTITY, Feedback::Collector(error));
        }
        wizard.0.collector_ready.store(true, Ordering::Release);
        wizard.0.done.store(true, Ordering::Release);
        let _ = wizard.0.session.complete(&browser, (wizard.0.now)());
        *draft = Draft::default();
        return Outcome::Paired;
    }
    match advance(draft, form).await {
        Ok(()) => {
            if draft.step == Step::Review {
                return finish(wizard, draft, browser, locale, now).await;
            }
            let next_step = if std::mem::take(&mut draft.editing) {
                Step::Review
            } else {
                draft.step.next()
            };
            draft.move_forward(next_step);
            Outcome::Step
        }
        Err(error) => Outcome::Rejected(
            browser,
            StatusCode::UNPROCESSABLE_ENTITY,
            Feedback::Invalid(form_field(&error, draft.step)),
        ),
    }
}

async fn advance(draft: &mut Draft, form: &mut SetupForm) -> Result<()> {
    let locale = draft.locale.unwrap_or(Locale::En);
    match (draft.step, form.intent) {
        (Step::Review, Intent::Continue) if draft.detected_proxy.is_some() => {
            draft.settings.trusted_proxies = Some(form.proxies()?);
        }
        (Step::Review, Intent::Continue) => {}
        (Step::Account, Intent::Continue) => {
            let zone = form.time_zone.parse().map_err(|_| invalid("time_zone"))?;
            let admin =
                match take_secret(&mut form.password) {
                    Some(password) => PreparedAdmin::new(&form.email, password, locale, zone).await?,
                    None => draft.admin.as_ref().ok_or_else(|| invalid("password"))?.with_profile(
                        &form.email,
                        locale,
                        zone,
                    )?,
                };
            draft.email = form.email.trim().into();
            draft.time_zone = Some(zone);
            draft.admin = Some(admin);
        }
        (Step::Organisation, Intent::Continue) => {
            draft.organisation = prepare_initial_organisation(&form.organisation)?
        }
        _ => return Err(invalid("step")),
    }
    Ok(())
}

async fn finish(wizard: &Wizard, draft: &mut Draft, browser: Browser, locale: Locale, now: i64) -> Outcome {
    let result = async {
        let admin = draft.admin.clone().ok_or_else(|| invalid("email"))?;
        let organisation = draft.organisation.clone();
        let mut sign_in = draft
            .settings
            .public_url
            .as_ref()
            .ok_or_else(|| invalid("public_url"))?
            .join(wizard.destination())
            .map_err(|_| invalid("public_url"))?;
        sign_in
            .query_pairs_mut()
            .append_pair("lang", draft.locale.unwrap_or(locale).code());
        wizard
            .0
            .control
            .finish_setup(draft.settings.clone(), move |tx, _| {
                let (account, scope) = admin.create_in(tx, now)?;
                rename_initial_organisation(tx, scope, account, &organisation, now)
            })
            .await?;
        Ok::<_, Error>(sign_in)
    }
    .await;
    match result {
        Ok(sign_in) => {
            let locale = draft.locale.unwrap_or(locale);
            wizard.0.done.store(true, Ordering::Release);
            let _ = wizard.0.session.complete(&browser, (wizard.0.now)());
            *draft = Draft::default();
            Outcome::Completed(locale, sign_in)
        }
        Err(error) => {
            tracing::warn!(%error, "first configuration could not be applied");
            Outcome::Rejected(browser, StatusCode::CONFLICT, Feedback::FinishFailed)
        }
    }
}

fn render_completed(locale: Locale, origin: &str, sign_in: &Url) -> Response {
    render(View {
        locale,
        step: Step::Review,
        origin,
        csrf: None,
        notice: None,
        status: StatusCode::OK,
        resume: false,
        values: BTreeMap::new(),
        summary: vec![],
        furthest_step: Step::Review,
        has_password: false,
        editing: false,
        sign_in: Some(sign_in.as_str()),
        detected_proxy: None,
    })
}

/// Setup has finished in this browser: its cookie is of no more use.
fn forget_browser(mut response: Response) -> Response {
    response
        .headers_mut()
        .append(header::SET_COOKIE, SetupSession::clear_cookie());
    response
}

/// What a refused browser or code is told, and with which status.
fn session_feedback(error: SessionError) -> (StatusCode, Feedback) {
    match error {
        SessionError::InvalidCode => (StatusCode::FORBIDDEN, Feedback::InvalidCode),
        SessionError::Forbidden | SessionError::MissingCookie | SessionError::Origin => {
            (StatusCode::FORBIDDEN, Feedback::Forbidden)
        }
        SessionError::Expired => (StatusCode::GONE, Feedback::Expired),
        SessionError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, Feedback::Unavailable),
        SessionError::RateLimited(wait) => (StatusCode::TOO_MANY_REQUESTS, Feedback::RateLimited(wait)),
    }
}

fn session_error(locale: Locale, origin: &str, error: SessionError, browser: Option<&Browser>) -> Response {
    let (status, notice) = session_feedback(error);
    let browser = browser.filter(|_| matches!(notice, Feedback::InvalidCode | Feedback::RateLimited(_)));
    let mut response = render_feedback(locale, origin, status, notice, browser);
    if let Feedback::RateLimited(wait) = notice {
        if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

fn forbid_other_browser(locale: Locale, origin: &str, browser: &Browser) -> Response {
    render_feedback(
        locale,
        origin,
        StatusCode::FORBIDDEN,
        Feedback::OtherBrowser,
        Some(browser),
    )
}

fn with_browser_cookie(mut response: Response, browser: &Browser) -> Response {
    if let Some(cookie) = &browser.cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie.clone());
    }
    response
}

fn render_feedback(
    locale: Locale,
    origin: &str,
    status: StatusCode,
    notice: Feedback,
    browser: Option<&Browser>,
) -> Response {
    render(View {
        locale,
        step: Step::Code,
        origin,
        csrf: browser.map(|browser| browser.csrf.expose()),
        notice: Some(notice),
        status,
        resume: browser.is_some_and(|browser| browser.access == BrowserAccess::Other),
        values: BTreeMap::new(),
        summary: vec![],
        furthest_step: Step::Code,
        has_password: false,
        editing: false,
        sign_in: None,
        detected_proxy: None,
    })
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
    let mut values = draft.values();
    if let Some(form) = submitted {
        values.extend(form.visible_values());
    }
    let summary = if draft.step == Step::Review {
        draft.summary(locale)
    } else {
        vec![]
    };
    let detected_proxy = draft
        .detected_proxy
        .filter(|_| draft.step == Step::Review)
        .map(|ip| ip.to_string());
    render(View {
        locale,
        step: draft.step,
        origin,
        csrf: Some(browser.csrf.expose()),
        notice,
        status,
        resume: false,
        values,
        summary,
        furthest_step: draft.furthest_step,
        has_password: draft.admin.is_some(),
        editing: draft.editing,
        sign_in: None,
        detected_proxy: detected_proxy
            .as_deref()
            .map(|proxy| submitted.map_or(proxy, |form| form.trusted_proxies.as_str())),
    })
}

impl Draft {
    fn start(&mut self, control: &PlatformControl, request: SetupRequest, locale: Locale) {
        let proxies = control.source().environment_trusted_proxies();
        *self = Self {
            step: Step::Role,
            furthest_step: Step::Role,
            expiry: self.expiry.take(),
            locale: Some(locale),
            settings: PlatformSettings {
                public_url: Some(request.url),
                ..PlatformSettings::default()
            },
            detected_proxy: request.proxy.filter(|_| proxies.is_none()),
            startup_proxies: proxies.unwrap_or_default().to_vec(),
            ..Self::default()
        };
    }

    fn move_forward(&mut self, step: Step) {
        self.step = step;
        if step.index() > self.furthest_step.index() {
            self.furthest_step = step;
        }
    }

    fn values(&self) -> BTreeMap<&'static str, String> {
        let mut values = BTreeMap::new();
        match self.step {
            Step::Account => values.extend([
                ("email", self.email.clone()),
                ("time_zone", self.time_zone.unwrap_or(Zone::UTC).to_string()),
            ]),
            Step::Organisation => {
                values.insert("organisation", self.organisation.clone());
            }
            Step::Collector => {
                values.insert("server_url", self.collector_url.clone());
            }
            _ => {}
        }
        values
    }

    fn proxies(&self) -> String {
        self.startup_proxies
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn summary(&self, locale: Locale) -> Vec<ReviewGroup> {
        let text = |key| locale.text(key);
        let row = |key, value| ReviewRow::new(text(key), value);
        let group = |key, step, rows| ReviewGroup::new(locale, text(key), step, rows);
        let mut access = vec![row(
            "setup.summary.public_url",
            self.settings.public_url.as_ref().map_or_else(String::new, url_origin),
        )];
        if self.detected_proxy.is_none() {
            let proxies = self.proxies();
            access.push(row(
                "setup.summary.trusted_proxies",
                if proxies.is_empty() {
                    text("setup.summary.no_proxies").into()
                } else {
                    proxies
                },
            ));
        }
        vec![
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
            ReviewGroup::read_only(text("setup.group.access"), access),
        ]
    }
}

fn url_origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn form_field(error: &Error, step: Step) -> &'static str {
    match error {
        Error::Validation(errors) => match errors.first().map(|error| error.field).unwrap_or("step") {
            "name" if step == Step::Organisation => "organisation",
            field => field,
        },
        _ => "step",
    }
}
