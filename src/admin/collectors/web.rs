use super::{credential_request, repo, Caller, Resource, StateCode, PLATFORM_WEB};
use crate::collector_contract::{CollectorChange, CollectorCommand, CollectorSummary, LocationKind};
use crate::crypto::Secret;
use crate::engine::Status;
use crate::error::invalid;
use crate::http::admin::status_admin::StatusNavigation;
use crate::http::admin::{
    embedded_asset, AdminState, ApiProblem, AppShell, BrowserForm, Locale, NavigationLink, OrgRequest, Permission,
    SessionRequest, Shell, REGISTERED_FEATURES,
};
use crate::store::collectors::{CollectorEvent, CollectorEventKind};
use askama::Template;
use axum::extract::{FromRequest, OriginalUri, Request, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use uuid::Uuid;

const REAUTH: &str = "/app/account/reauthenticate";
const CHOOSER: &str = "/app/organisations";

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
            .route(action, post(change))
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
    zone: Tz,
    base: String,
    status_navigation: StatusNavigation,
}

impl Page {
    async fn new(state: &AdminState, caller: Caller) -> Result<Self, ApiProblem> {
        let identity = caller.identity()?;
        let (locale, zone) = (identity.locale, identity.time_zone.parse().unwrap_or(chrono_tz::UTC));
        let base = caller
            .organisation()
            .map_or_else(|| PLATFORM_WEB.into(), |org| format!("/app/o/{}/collectors", org.slug));
        let csrf = caller.csrf()?;
        let status_navigation = match &caller {
            Caller::Organisation(org) => StatusNavigation::for_actor(state, org.actor(), locale),
            Caller::Platform(session) => super::super::access::account_status_navigation(
                state, identity.account_id, session.credential_digest(), locale,
            ).await?,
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
            iso: DateTime::<Utc>::from_timestamp(timestamp, 0)?.to_rfc3339(),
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
        let navigation_config = [
            ("monitors", "monitors", "nav.monitors", None),
            ("collectors", "collectors", "nav.collectors", None),
            ("maintenances", "maintenance", "nav.maintenance", None),
            ("notifications", "channels", "nav.notifications", None),
            ("members", "access", "nav.members", Some(Permission::ManageMembers)),
            ("tokens", "access", "nav.tokens", Some(Permission::ReadTokens)),
            ("audit", "access", "nav.audit", Some(Permission::ReadAudit)),
            (
                "settings",
                "access",
                "nav.settings",
                Some(Permission::ManageOrganisation),
            ),
        ];
        let paths: Vec<_> = navigation_config
            .iter()
            .filter_map(|(path, feature, label, permission)| {
                let root = org_root.as_ref()?;
                (REGISTERED_FEATURES.contains(feature)
                    && permission.is_none_or(|permission| self.caller.allows(permission)))
                .then(|| (format!("{root}/{path}"), self.text(label), *path == "collectors"))
            })
            .collect();
        let mut links: Vec<_> = if org.is_some() {
            paths
                .iter()
                .map(|(href, label, current)| NavigationLink {
                    href,
                    label,
                    current: *current,
                })
                .collect()
        } else {
            vec![NavigationLink {
                href: &self.base,
                label: self.text("nav.collectors"),
                current: true,
            }]
        };
        let position = usize::from(org.is_none() || REGISTERED_FEATURES.contains(&"monitors"));
        links.splice(position..position, self.status_navigation.links());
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
            organisation: org.map(|org| NavigationLink {
                href: CHOOSER,
                label: &org.name,
                current: false,
            }),
            navigation: &links,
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
            can_create: page.caller.allows(Permission::ManageOrganisation),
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
    let (paired, probes) = if show_details {
        let detail = repo::details(&state.store, page.caller.scope(), resource.id).await?;
        let status = StateCode::remote(&summary, now);
        (
            detail.paired,
            detail
                .assignments
                .into_iter()
                .map(|p| Probe::view(&page, p, status))
                .collect(),
        )
    } else {
        (false, Vec::new())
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
            version: summary.binary_version.as_deref().unwrap_or("—"),
            probes,
            show_details,
            paired,
            can_manage,
            can_remove: can_manage && summary.assignment_count == 0,
            fresh: page.fresh(now),
            request_key: Uuid::new_v4(),
            create_probe,
        }
        .render()
    })
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Form {
    name: String,
    region: String,
    expires_on: String,
    request_key: String,
}

impl Form {
    fn expiry(&self) -> Result<Option<i64>, ApiProblem> {
        if self.expires_on.is_empty() {
            return Ok(None);
        }
        let next = NaiveDate::parse_from_str(&self.expires_on, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.succ_opt())
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .ok_or_else(|| invalid("expires_at"))?;
        Ok(Some(next.and_utc().timestamp()))
    }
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
    expires_on: &'a str,
    invalid: bool,
}

fn render_create(page: &Page, now: i64, form: &Form, status: StatusCode) -> Result<Response, ApiProblem> {
    let platform = page.caller.scope().is_none();
    let title = page.text(if platform {
        "collectors.create_shared"
    } else {
        "collectors.create_private"
    });
    page.render(title, false, status, |shell| {
        Create {
            shell,
            base: &page.base,
            platform,
            fresh: page.fresh(now),
            request_key: Uuid::new_v4(),
            name: &form.name,
            region: &form.region,
            expires_on: &form.expires_on,
            invalid: status == StatusCode::UNPROCESSABLE_ENTITY,
        }
        .render()
    })
}

async fn create_form(State(state): State<AdminState>, caller: Caller) -> Result<Response, ApiProblem> {
    let page = Page::new(&state, caller).await?;
    if !page.caller.allows(Permission::ManageOrganisation) {
        return Err(ApiProblem::forbidden());
    }
    render_create(&page, state.now(), &Form::default(), StatusCode::OK)
}

async fn create(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    FormPost(page, form): FormPost,
) -> Result<Response, ApiProblem> {
    if !page.caller.allows(Permission::ManageOrganisation) {
        return Err(ApiProblem::forbidden());
    }
    let now = state.now();
    let result = async {
        let command = CollectorCommand::CreateAndPair {
            name: form.name.clone(),
            region: (!form.region.is_empty()).then(|| form.region.clone()),
            expires_at: form.expiry()?,
        };
        let key = credential_request(uri.path(), &form.request_key, &command)?;
        match page.caller.apply(&state, command, Some(key)).await? {
            CollectorChange::CreatedAndPaired { collector_id, secret } => paired(&page, collector_id, &secret),
            _ => Err(ApiProblem::internal()),
        }
    }
    .await;
    match result {
        Err(err) if err.status() == StatusCode::UNPROCESSABLE_ENTITY => render_create(&page, now, &form, err.status()),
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
            Some("pair") => CollectorCommand::Pair {
                id,
                expires_at: form.expiry()?,
            },
            Some("rotate") => CollectorCommand::IssueCredential {
                id,
                expires_at: form.expiry()?,
            },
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
        let key = credential_request(uri.path(), &form.request_key, &command)?;
        match page.caller.apply(&state, command, Some(key)).await? {
            CollectorChange::Credential { secret, .. } => paired(&page, id, &secret),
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
    token: &'a str,
}

fn paired(page: &Page, id: i64, token: &Secret) -> Result<Response, ApiProblem> {
    let done = format!("{}/{id}", page.base);
    page.render(
        page.text("collectors.pairing_title"),
        false,
        StatusCode::CREATED,
        |shell| {
            Pairing {
                shell,
                done: &done,
                base: &page.base,
                token: token.expose(),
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
    reauth: Option<&'static str>,
}

fn feedback(page: &Page, back: &str, problem: ApiProblem) -> Result<Response, ApiProblem> {
    let message = match problem.code() {
        "reauthentication_required" => "collectors.error.reauthenticate",
        "collector_assigned" => "collectors.error.assigned",
        "already_issued" | "idempotency_conflict" => "collectors.error.already_issued",
        "collector_already_paired" => "collectors.error.already_paired",
        "validation_failed" => "collectors.error.expiry",
        _ => return Err(problem),
    };
    page.render(page.text("nav.collectors"), false, problem.status(), |shell| {
        Feedback {
            shell,
            back,
            message: page.text(message),
            reauth: (problem.code() == "reauthentication_required").then_some(REAUTH),
        }
        .render()
    })
}
