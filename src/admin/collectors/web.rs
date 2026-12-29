use super::{credential_request, repo, Caller, Resource, StateCode, PLATFORM_WEB};
use crate::collector_contract::{CollectorChange, CollectorCommand, CollectorSummary, LocationKind};
use crate::crypto::Secret;
use crate::engine::Status;
use crate::http::admin::status_admin::{StatusNavigation, StatusSection};
use crate::http::admin::{
    embedded_asset, time_iso, AdminState, ApiProblem, AppShell, BrowserForm, Locale, NavigationLink, OrgRequest,
    Permission, SessionRequest, Shell, Zone, REGISTERED_FEATURES,
};
use crate::store::collectors::{CollectorEvent, CollectorEventKind};
use crate::store::quotas;
use askama::Template;
use axum::extract::{FromRequest, OriginalUri, Request, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::{Host, Url};
use uuid::Uuid;

const REAUTH: &str = "/app/account/reauthenticate";
const COLLECTOR_IMAGE: Option<&str> = option_env!("TWT_STATUS_COLLECTOR_IMAGE");

pub(super) fn routes() -> Router<AdminState> {
    [
        [
            "/app/o/{slug}/collectors",
            "/app/o/{slug}/collectors/new",
            "/app/o/{slug}/collectors/{id}",
            "/app/o/{slug}/collectors/{id}/{action}",
        ],
        [
            PLATFORM_WEB,
            "/platform/collectors/new",
            "/platform/collectors/{id}",
            "/platform/collectors/{id}/{action}",
        ],
    ]
    .into_iter()
    .fold(Router::new(), |router, [root, new, detail, action]| {
        router
            .route(root, get(list))
            .route(new, get(create_form).post(create))
            .route(detail, get(show))
            .route(action, get(pairing_status).post(change))
    })
    .route(
        "/assets/admin/collectors.js",
        get(|| async {
            embedded_asset(
                "text/javascript; charset=utf-8",
                include_bytes!("../../../assets/admin/collectors.js"),
            )
        }),
    )
}

struct Page {
    caller: Caller,
    csrf: Secret,
    locale: Locale,
    zone: Zone,
    base: String,
    status_navigation: StatusNavigation,
}

impl Page {
    async fn new(state: &AdminState, caller: Caller) -> Result<Self, ApiProblem> {
        let identity = caller.identity()?;
        let (locale, zone) = (identity.locale, identity.time_zone.parse().unwrap_or(Zone::UTC));
        let base = caller
            .organisation()
            .map_or_else(|| PLATFORM_WEB.into(), |org| format!("/app/o/{}/collectors", org.slug));
        let csrf = caller.csrf()?;
        let status_navigation = match &caller {
            Caller::Organisation(org) => {
                StatusNavigation::new(state, org.actor(), locale, Some(StatusSection::Collectors))
            }
            Caller::Platform(session) => {
                super::super::access::workspace_navigation(
                    state,
                    identity.account_id,
                    session.credential_digest(),
                    identity.platform_admin,
                    locale,
                    Some(StatusSection::PlatformCollectors),
                )
                .await?
            }
        };
        Ok(Self {
            caller,
            csrf,
            locale,
            zone,
            base,
            status_navigation,
        })
    }

    fn text<'a>(&self, key: &'a str) -> &'a str {
        self.locale.text(key)
    }

    fn fresh(&self, now: i64) -> bool {
        self.caller
            .identity()
            .and_then(|identity| identity.require_recent_reauthentication(now))
            .is_ok()
    }

    fn time(&self, time: Option<i64>) -> Option<Time> {
        let timestamp = time?;
        Some(Time {
            label: self.locale.format_datetime(timestamp, self.zone)?,
            iso: time_iso(timestamp)?,
        })
    }

    fn render(
        &self,
        title: &str,
        at_root: bool,
        status: StatusCode,
        template: impl FnOnce(AppShell<'_>) -> askama::Result<String>,
    ) -> Result<Response, ApiProblem> {
        let org = self.caller.organisation();
        let org_root = org.map(|org| format!("/app/o/{}", org.slug));
        let mut breadcrumbs = vec![NavigationLink {
            href: &self.base,
            label: self.text("nav.collectors"),
            current: at_root,
        }];
        if let (Some(org), Some(root)) = (org, org_root.as_ref()) {
            breadcrumbs.insert(
                0,
                NavigationLink {
                    href: root,
                    label: &org.name,
                    current: false,
                },
            );
        }
        if !at_root {
            breadcrumbs.push(NavigationLink {
                href: "",
                label: title,
                current: true,
            });
        }
        let identity = REGISTERED_FEATURES.contains(&"identity");
        let body = template(AppShell {
            page: Shell {
                locale: self.locale,
                title,
                home_href: org_root.as_deref().unwrap_or(&self.base),
                csrf_token: Some(self.csrf.expose()),
            },
            navigation: &self.status_navigation,
            breadcrumbs: &breadcrumbs,
            account: identity.then(|| NavigationLink {
                href: "/app/account",
                label: self.text("identity.account"),
                current: false,
            }),
            sign_out: identity.then_some("/app/sign-out"),
        })
        .map_err(|_| ApiProblem::internal())?;
        Ok((status, Html(body)).into_response())
    }
}

#[derive(Serialize)]
struct Time {
    label: String,
    iso: String,
}

struct Row {
    label: String,
    kind: &'static str,
    href: Option<String>,
    state: Option<StateCode>,
    contact: Option<Time>,
    assignments: String,
}

impl Row {
    fn remote(page: &Page, summary: &CollectorSummary, now: i64) -> Self {
        let shared = match &summary.location.kind {
            LocationKind::Shared { region } => Some(region),
            _ => None,
        };
        let telemetry = page.caller.can_see_telemetry(summary);
        Self {
            label: if telemetry {
                summary.name.clone()
            } else {
                shared.cloned().unwrap_or_default()
            },
            kind: if shared.is_some() {
                "collectors.shared"
            } else {
                "collectors.private"
            },
            href: telemetry.then(|| format!("{}/{}", page.base, summary.location.id)),
            state: telemetry.then(|| StateCode::remote(summary, now)),
            contact: if telemetry {
                page.time(summary.last_contact_at)
            } else {
                None
            },
            assignments: page.locale.format_count(summary.assignment_count),
        }
    }
}

struct EventRow {
    name: String,
    label: &'static str,
    time: Option<Time>,
    count: Option<String>,
}

impl EventRow {
    fn new(page: &Page, event: CollectorEvent) -> Self {
        let (label, count) = match event.kind {
            CollectorEventKind::CollectorOffline => ("collectors.event.offline", None),
            CollectorEventKind::CollectorReplay { count, .. } => {
                ("collectors.event.replay", Some(page.locale.format_count(count)))
            }
        };
        Self {
            name: event.name,
            label,
            time: page.time(Some(event.occurred_at)),
            count,
        }
    }
}

#[derive(Template)]
#[template(path = "admin/collectors/list.html")]
struct List<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    platform: bool,
    rows: Vec<Row>,
    events: Vec<EventRow>,
    can_create: bool,
}

async fn list(State(state): State<AdminState>, caller: Caller) -> Result<Response, ApiProblem> {
    let page = Page::new(&state, caller).await?;
    let now = state.now();
    let mut rows = Vec::new();
    let summaries = page.caller.list(&state).await?;
    if let Some(scope) = page.caller.scope() {
        let (_, count) = repo::local(&state.store, scope).await?;
        rows.push(Row {
            label: page.text("collectors.local").into(),
            kind: "collectors.built_in",
            href: None,
            state: Some(StateCode::Local),
            contact: None,
            assignments: page.locale.format_count(count),
        });
    }
    rows.extend(
        summaries
            .iter()
            .filter(|s| matches!(s.location.kind, LocationKind::Shared { .. }))
            .map(|s| Row::remote(&page, s, now)),
    );
    rows.extend(
        summaries
            .iter()
            .filter(|s| matches!(s.location.kind, LocationKind::Private { .. }))
            .map(|s| Row::remote(&page, s, now)),
    );
    let events = repo::recent_events(&state.store, page.caller.scope())
        .await?
        .into_iter()
        .map(|event| EventRow::new(&page, event))
        .collect();
    page.render(page.text("nav.collectors"), true, StatusCode::OK, |shell| {
        List {
            shell,
            base: &page.base,
            platform: page.caller.scope().is_none(),
            rows,
            events,
            can_create: page.caller.can_create_and_pair(),
        }
        .render()
    })
}

struct Probe {
    name: String,
    href: Option<String>,
    kind: String,
    status: String,
    class: &'static str,
    last: Option<Time>,
}

impl Probe {
    fn view(page: &Page, probe: repo::AssignedProbe, collector: StateCode) -> Self {
        let (key, class) = match (probe.active, collector, probe.last_status) {
            (false, _, _) => ("paused", "paused"),
            (true, StateCode::Online, Some(Status::Up)) => ("up", "up"),
            (true, StateCode::Online, Some(Status::Down)) => ("down", "down"),
            (true, StateCode::Online, Some(Status::Maintenance)) => ("maintenance", "maintenance"),
            (true, StateCode::Online, Some(Status::Pending)) => ("pending", "pending"),
            _ => ("unknown", "paused"),
        };
        Self {
            name: probe.name,
            href: page
                .caller
                .organisation()
                .map(|org| format!("/app/o/{}/monitors/{}", org.slug, probe.id)),
            kind: page.text(&format!("monitors.type.{}", probe.kind)).into(),
            status: page.text(&format!("monitors.status.{key}")).into(),
            class,
            last: page.time(probe.last_beat_at),
        }
    }
}

#[derive(Template)]
#[template(path = "admin/collectors/detail.html")]
struct Detail<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    href: String,
    row: Row,
    region: Option<&'a str>,
    queue: Option<String>,
    version: &'a str,
    probes: Vec<Probe>,
    show_details: bool,
    paired: bool,
    can_revoke: bool,
    can_pair: bool,
    can_manage: bool,
    can_remove: bool,
    fresh: bool,
    request_key: Uuid,
    create_probe: Option<String>,
}

async fn show(State(state): State<AdminState>, caller: Caller, resource: Resource) -> Result<Response, ApiProblem> {
    let page = Page::new(&state, caller).await?;
    let summary = page.caller.get(&state, resource.id).await?;
    let now = state.now();
    let row = Row::remote(&page, &summary, now);
    let region = match &summary.location.kind {
        LocationKind::Shared { region } => Some(region.as_str()),
        _ => None,
    };
    let show_details = page.caller.can_see_telemetry(&summary);
    let (paired, can_revoke, probes) = if show_details {
        let detail = repo::details(&state.store, page.caller.scope(), resource.id).await?;
        let status = StateCode::remote(&summary, now);
        (
            detail.paired,
            detail.paired || detail.pairing_pending,
            detail
                .assignments
                .into_iter()
                .map(|p| Probe::view(&page, p, status))
                .collect(),
        )
    } else {
        (false, false, Vec::new())
    };
    let can_manage = show_details && page.caller.allows(Permission::ManageOrganisation);
    let create_probe = page
        .caller
        .organisation()
        .filter(|_| page.caller.allows(Permission::ManageMonitors))
        .map(|org| {
            format!(
                "/app/o/{}/monitors/new?location_id={}#field-location",
                org.slug, resource.id
            )
        });
    let title = row.label.clone();
    page.render(&title, false, StatusCode::OK, |shell| {
        Detail {
            shell,
            base: &page.base,
            href: format!("{}/{}", page.base, resource.id),
            row,
            region,
            queue: summary.queue.map(|q| page.locale.format_count(q.pending.into())),
            version: summary.binary_version.as_deref().unwrap_or_else(|| page.text("common.unknown_feminine")),
            probes,
            show_details,
            paired,
            can_revoke: can_revoke && page.caller.allows(Permission::RevokeTokens),
            can_pair: show_details && page.caller.allows(Permission::IssueTokens),
            can_manage,
            can_remove: can_manage && summary.assignment_count == 0,
            fresh: page.fresh(now),
            request_key: Uuid::new_v4(),
            create_probe,
        }
        .render()
    })
}

async fn pairing_status(
    State(state): State<AdminState>,
    caller: Caller,
    resource: Resource,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<Value>, ApiProblem> {
    let (summary, status) = pairing_progress(&state, &caller, &resource, &uri).await?;
    let identity = caller.identity()?;
    let Some(status) = status else {
        return Ok(Json(json!({
            "state": "invalid",
            "tone": "down",
            "label": identity.locale.text("collectors.state.invalid_code"),
        })));
    };
    let contact = summary.last_contact_at.and_then(|timestamp| {
        Some(Time {
            label: identity
                .locale
                .format_datetime(timestamp, identity.time_zone.parse().unwrap_or(Zone::UTC))?,
            iso: time_iso(timestamp)?,
        })
    });
    Ok(Json(json!({
        "state": status.code(),
        "tone": status.class(),
        "label": status.label(&identity.locale),
        "contact": contact,
        "version": summary.binary_version,
    })))
}

#[derive(Deserialize)]
struct PairingStatus {
    installation: Option<Uuid>,
}

/// What both pairing-status routes check and read. The state is `None` once the code given to
/// `installation` no longer stands for anything.
pub(super) async fn pairing_progress(
    state: &AdminState,
    caller: &Caller,
    resource: &Resource,
    uri: &Uri,
) -> Result<(CollectorSummary, Option<StateCode>), ApiProblem> {
    if resource.action.as_deref() != Some("pairing-status") {
        return Err(ApiProblem::not_found());
    }
    let summary = caller.get(state, resource.id).await?;
    if !caller.can_see_telemetry(&summary) {
        return Err(ApiProblem::not_found());
    }
    caller.identity()?;
    let now = state.now();
    let query: PairingStatus = serde_urlencoded::from_str(uri.query().unwrap_or_default())
        .map_err(|_| ApiProblem::bad_request("invalid_pairing_status"))?;
    let status = match query.installation {
        Some(installation) => match repo::pairing_contacted(&state.store, resource.id, installation, now).await? {
            Some(true) => Some(StateCode::Online),
            Some(false) => Some(StateCode::Waiting),
            None => None,
        },
        None => Some(StateCode::remote(&summary, now)),
    };
    Ok((summary, status))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Form {
    name: String,
    region: String,
    request_key: String,
}

struct FormPost(Page, Form);

impl FromRequest<AdminState> for FormPost {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, ApiProblem> {
        if !state.collectors.is_available() {
            return Err(ApiProblem::not_found());
        }
        let (caller, form) = if super::is_platform(request.uri().path()) {
            let BrowserForm { guard, form } = BrowserForm::<SessionRequest, Form>::from_request(request, state).await?;
            (Caller::platform(guard)?, form)
        } else {
            let BrowserForm { guard, form } = BrowserForm::<OrgRequest, Form>::from_request(request, state).await?;
            (Caller::Organisation(guard), form)
        };
        Ok(Self(Page::new(state, caller).await?, form))
    }
}

#[derive(Template)]
#[template(path = "admin/collectors/create.html")]
struct Create<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    platform: bool,
    fresh: bool,
    request_key: Uuid,
    name: &'a str,
    region: &'a str,
    error: Option<&'a str>,
}

fn render_create(page: &Page, now: i64, form: &Form, problem: Option<&ApiProblem>) -> Result<Response, ApiProblem> {
    let platform = page.caller.scope().is_none();
    let title = page.text(if platform {
        "collectors.create_shared"
    } else {
        "collectors.create_private"
    });
    let error = problem.map(|problem| {
        page.text(if problem.field() == Some(quotas::FIELD) {
            "collectors.error.quota"
        } else {
            "collectors.error.create"
        })
    });
    let status = problem.map_or(StatusCode::OK, ApiProblem::status);
    page.render(title, false, status, |shell| {
        Create {
            shell,
            base: &page.base,
            platform,
            fresh: page.fresh(now),
            request_key: Uuid::new_v4(),
            name: &form.name,
            region: &form.region,
            error,
        }
        .render()
    })
}

async fn create_form(State(state): State<AdminState>, caller: Caller) -> Result<Response, ApiProblem> {
    let page = Page::new(&state, caller).await?;
    if !page.caller.can_create_and_pair() {
        return Err(ApiProblem::forbidden());
    }
    render_create(&page, state.now(), &Form::default(), None)
}

async fn create(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    FormPost(page, form): FormPost,
) -> Result<Response, ApiProblem> {
    if !page.caller.can_create_and_pair() {
        return Err(ApiProblem::forbidden());
    }
    let now = state.now();
    let result = async {
        let origin = pairing_origin(&state)?;
        let command = CollectorCommand::CreateAndPair {
            name: form.name.clone(),
            region: (!form.region.is_empty()).then(|| form.region.clone()),
        };
        let key = credential_request(uri.path(), &form.request_key, &command)?;
        match page.caller.apply(&state, command, Some(key)).await? {
            CollectorChange::PairingCodeIssued {
                collector_id,
                installation,
                secret,
            } => render_pairing(&page, collector_id, installation, &secret, &origin),
            _ => Err(ApiProblem::internal()),
        }
    }
    .await;
    match result {
        Err(err) if err.code() == "validation_failed" => render_create(&page, now, &form, Some(&err)),
        Err(err) => feedback(&page, &page.base, err),
        Ok(response) => Ok(response),
    }
}

async fn change(
    State(state): State<AdminState>,
    resource: Resource,
    OriginalUri(uri): OriginalUri,
    FormPost(page, form): FormPost,
) -> Result<Response, ApiProblem> {
    let id = resource.id;
    let href = format!("{}/{id}", page.base);
    let result = async {
        let summary = page.caller.get(&state, id).await?;
        if !page.caller.can_see_telemetry(&summary) {
            return Err(ApiProblem::not_found());
        }
        let command = match resource.action.as_deref() {
            Some("pair" | "rotate") => CollectorCommand::IssuePairingCode { id },
            Some("revoke") => {
                page.caller
                    .apply(&state, CollectorCommand::RevokeCredential { id }, None)
                    .await?;
                return Ok(Redirect::to(&href).into_response());
            }
            Some("delete") => {
                page.caller.apply(&state, CollectorCommand::Remove { id }, None).await?;
                return Ok(Redirect::to(&page.base).into_response());
            }
            _ => return Err(ApiProblem::not_found()),
        };
        let origin = pairing_origin(&state)?;
        let key = credential_request(uri.path(), &form.request_key, &command)?;
        match page.caller.apply(&state, command, Some(key)).await? {
            CollectorChange::PairingCodeIssued {
                collector_id,
                installation,
                secret,
            } => render_pairing(&page, collector_id, installation, &secret, &origin),
            _ => Err(ApiProblem::internal()),
        }
    }
    .await;
    result.or_else(|err| feedback(&page, &href, err))
}

#[derive(Template)]
#[template(path = "admin/collectors/pairing.html")]
struct Pairing<'a> {
    shell: AppShell<'a>,
    done: &'a str,
    base: &'a str,
    code: &'a str,
    origin: &'a str,
    status_href: &'a str,
    command: &'a str,
    /// The same command, with what lets the collector replace its container.
    updates_command: &'a str,
    /// On a server installed from a package, how to install the collector from one too.
    package_command: Option<&'a str>,
    port_command: &'a str,
}

fn public_origin(url: &Url, configured: bool) -> Result<String, ApiProblem> {
    if url.scheme() != "https" {
        return Err(ApiProblem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "collector_https_required",
        ));
    }
    let remote_host = match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.');
            domain != "*" && domain != "localhost" && !domain.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => !ip.is_loopback() && !ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => {
            !ip.is_loopback()
                && !ip.is_unspecified()
                && ip
                    .to_ipv4_mapped()
                    .is_none_or(|ip| !ip.is_loopback() && !ip.is_unspecified())
        }
        None => false,
    };
    if !configured || !remote_host {
        return Err(ApiProblem::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "collector_remote_origin_required",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// The address the collector machine is told to reach, or why no code can be issued.
pub(super) fn pairing_origin(state: &AdminState) -> Result<String, ApiProblem> {
    public_origin(state.public_url()?, state.public_url_configured)
}

pub(in super::super) fn shell_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(in super::super) fn collector_container_name(id: i64) -> String {
    format!("twt-status-collector-{id}")
}

/// What the collector machine runs. Every command but the last holds the one-time code.
pub(super) struct PairingCommands {
    pub(super) command: Secret,
    /// The same command, with what lets the collector replace its container.
    pub(super) updates_command: Secret,
    /// On a server installed from a package, how to install the collector from one too.
    pub(super) package_command: Option<Secret>,
    pub(super) port_command: String,
}

pub(super) fn pairing_commands(id: i64, code: &Secret, origin: &str) -> PairingCommands {
    let name = collector_container_name(id);
    let image = match crate::updates::installed_channel() {
        crate::updates::Channel::Stable => format!(
            "{}:{}",
            crate::updates::OFFICIAL_IMAGE,
            crate::updates::installed_version()
        ),
        crate::updates::Channel::Test => COLLECTOR_IMAGE.unwrap_or("ghcr.io/twtcloud/twt-status:main").into(),
    };
    let run = |options: &[&str]| {
        let mut lines = vec![
            "docker run -d --restart unless-stopped".into(),
            format!("  --name {name}"),
            "  --read-only --cap-drop ALL --security-opt no-new-privileges:true".into(),
            "  --sysctl 'net.ipv4.ping_group_range=65532 65532'".into(),
            format!("  -p 127.0.0.1::8788 -v {name}:/var/lib/twt-status"),
        ];
        lines.extend(options.iter().map(|option| format!("  {option}")));
        lines.extend([
            format!(
                "  -e {}",
                shell_arg(&format!("TWT_STATUS_AGENT_PAIRING_CODE={}", code.expose()))
            ),
            format!("  {} agent", shell_arg(&image)),
            format!("  --server-url {} --data-dir /var/lib/twt-status", shell_arg(origin)),
        ]);
        Secret::new(lines.join(" \\\n"))
    };
    PairingCommands {
        command: run(&[]),
        updates_command: run(&[
            "--mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock",
            "--group-add \"$(stat -Lc '%g' /var/run/docker.sock)\"",
            "-e TWT_STATUS_DOCKER_UPDATES=1",
        ]),
        package_command: crate::apt::installed_package().map(|_| {
            Secret::new(format!(
                "sudo apt-get update &&\nsudo apt-get install -y twt-status-collector &&\n\
                 sudo TWT_STATUS_AGENT_PAIRING_CODE={} twt-status-collector-pair {}",
                shell_arg(code.expose()),
                shell_arg(origin)
            ))
        }),
        port_command: format!("docker port {name} 8788/tcp"),
    }
}

fn render_pairing(
    page: &Page,
    id: i64,
    installation: Uuid,
    code: &Secret,
    origin: &str,
) -> Result<Response, ApiProblem> {
    let done = format!("{}/{id}", page.base);
    let status_href = format!("{done}/pairing-status?installation={installation}");
    let commands = pairing_commands(id, code, origin);
    page.render(
        page.text("collectors.pairing_title"),
        false,
        StatusCode::CREATED,
        |shell| {
            Pairing {
                shell,
                done: &done,
                base: &page.base,
                code: code.expose(),
                origin,
                status_href: &status_href,
                command: commands.command.expose(),
                updates_command: commands.updates_command.expose(),
                package_command: commands.package_command.as_ref().map(Secret::expose),
                port_command: &commands.port_command,
            }
            .render()
        },
    )
}

#[derive(Template)]
#[template(path = "admin/collectors/feedback.html")]
struct Feedback<'a> {
    shell: AppShell<'a>,
    back: &'a str,
    message: &'a str,
    reauth: Option<String>,
}

fn feedback(page: &Page, back: &str, problem: ApiProblem) -> Result<Response, ApiProblem> {
    let message = match problem.code() {
        "reauthentication_required" => "collectors.error.reauthenticate",
        "collector_assigned" => "collectors.error.assigned",
        "already_issued" | "idempotency_conflict" => "collectors.error.already_issued",
        "collector_https_required" => "collectors.error.https_required",
        "collector_remote_origin_required" => "collectors.error.remote_origin_required",
        _ => return Err(problem),
    };
    page.render(page.text("nav.collectors"), false, problem.status(), |shell| {
        Feedback {
            shell,
            back,
            message: page.text(message),
            reauth: (problem.code() == "reauthentication_required").then(|| format!("{REAUTH}?return_to={back}")),
        }
        .render()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_command_requires_a_server_on_a_remote_reachable_https_address() {
        for origin in [
            "http://status.example.com",
            "https://127.0.0.1:8788",
            "https://0.0.0.0",
            "https://[::]",
            "https://[::1]",
            "https://[::ffff:127.0.0.2]",
            "https://LOCALHOST.",
            "https://status.localhost",
        ] {
            assert!(public_origin(&Url::parse(origin).unwrap(), true).is_err(), "{origin}");
        }
        for origin in [
            "https://status.example.com",
            "https://192.0.2.15:8788",
            "https://192.168.10.1",
        ] {
            assert_eq!(public_origin(&Url::parse(origin).unwrap(), true).unwrap(), origin);
        }
        let legacy_default = Url::parse("https://status.example.com").unwrap();
        assert!(public_origin(&legacy_default, false).is_err());
    }
}
