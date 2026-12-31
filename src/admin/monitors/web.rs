#[path = "form.rs"]
mod form;
#[path = "phase5_form.rs"]
mod phase5_form;

use super::model::{clone_configuration, parse_kind, Filters, Health, MonitorType, Period};
use super::{
    active_command, command, events, getting_started, query, run_test, AdminState, ApiProblem, ListQuery, MonitorId,
    OrgRequest, Permission, StatsQuery,
};
use crate::collector_contract::{LocationKind, Transport};
use crate::error::Error;
use crate::http::admin::status_admin::{StatusNavigation, StatusSection};
use crate::http::admin::{time_iso, Zone, Actor, AppShell, BrowserForm, Locale, NavigationLink, Shell};
use crate::platform_control::PlatformControl;
use crate::store::monitor_administration::{self as repo, Command};
use askama::Template;
use axum::body::to_bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use form::{Draft, Form};
use serde::Deserialize;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/app/o/{slug}/monitors", get(dashboard))
        .route("/app/o/{slug}/monitors/getting-started/dismiss", post(getting_started::dismiss))
        .route("/app/o/{slug}/monitors/events", get(browser_events))
        .route("/app/o/{slug}/monitors/new", get(new_monitor).post(create_monitor))
        .route("/app/o/{slug}/monitors/bulk", post(bulk))
        .route("/app/o/{slug}/monitors/{id}", get(detail))
        .route("/app/o/{slug}/monitors/{id}/edit", get(edit_monitor).post(update_monitor))
        .route("/app/o/{slug}/monitors/{id}/clone", get(clone_monitor))
        .route("/app/o/{slug}/monitors/{id}/pause", post(pause))
        .route("/app/o/{slug}/monitors/{id}/resume", post(resume))
        .route("/app/o/{slug}/monitors/{id}/delete", post(remove))
        .route("/app/o/{slug}/monitors/{id}/test", post(test_now))
}

struct Workspace<'a> {
    request: &'a OrgRequest,
    base: String,
    collectors: String,
    status_navigation: StatusNavigation,
    locale: Locale,
    zone: Zone,
    can_manage: bool,
    can_operate: bool,
}

impl<'a> Workspace<'a> {
    fn new(state: &AdminState, request: &'a OrgRequest) -> Result<Self, ApiProblem> {
        let actor = request.actor();
        let identity = actor.session().ok_or_else(ApiProblem::unauthorized)?;
        Ok(Self {
            request,
            base: format!("/app/o/{}/monitors", actor.organisation().slug),
            collectors: format!("/app/o/{}/collectors", actor.organisation().slug),
            status_navigation: StatusNavigation::new(state, actor, identity.locale, Some(StatusSection::Monitors)),
            locale: identity.locale,
            zone: identity.time_zone.parse().unwrap_or(Zone::UTC),
            can_manage: actor.allows(Permission::ManageMonitors),
            can_operate: actor.allows(Permission::OperateMonitors),
        })
    }

    fn actor(&self) -> &Actor {
        self.request.actor()
    }

    fn text<'b>(&self, key: &'b str) -> &'b str {
        self.locale.text(key)
    }

    fn label(&self, category: &str, code: &str) -> String {
        self.text(&format!("monitors.{category}.{code}")).to_owned()
    }

    fn shell<'b>(
        &'b self, title: &'b str, token: Option<&'b str>,
        breadcrumbs: &'b [NavigationLink<'b>],
    ) -> AppShell<'b> {
        AppShell {
            page: Shell {
                locale: self.locale,
                title,
                home_href: &self.base,
                csrf_token: token,
            },
            navigation: &self.status_navigation,
            breadcrumbs,
            account: Some(NavigationLink {
                href: "/app/account",
                label: self.text("nav.account"),
                current: false,
            }),
            sign_out: Some("/app/sign-out"),
        }
    }

    fn breadcrumbs<'b>(&'b self, title: &'b str) -> [NavigationLink<'b>; 2] {
        [
            NavigationLink { href: &self.base, label: self.text("nav.monitors"), current: false },
            NavigationLink { href: &self.base, label: title, current: true },
        ]
    }

    fn number(&self, value: f64, decimals: usize) -> String {
        let text = format!("{value:.decimals$}");
        if self.locale == Locale::Fr { text.replace('.', ",") } else { text }
    }

    fn uptime(&self, value: Option<f64>) -> String {
        value.map_or_else(|| self.text("monitors.no_data").to_owned(), |value| {
            let separator = if self.locale == Locale::Fr { "\u{a0}" } else { "" };
            format!("{}{separator}%", self.number(value * 100.0, 2))
        })
    }

    fn latency(&self, value: Option<f64>) -> String {
        value.map_or_else(|| self.text("monitors.no_data").to_owned(), |value| format!("{}\u{a0}ms", self.number(value, 0)))
    }

    fn time(&self, seconds: i64) -> TimeView {
        TimeView {
            label: self.locale.format_datetime(seconds, self.zone).unwrap_or_default(),
            iso: time_iso(seconds).unwrap_or_default(),
        }
    }

    fn path(&self, id: i64) -> String {
        format!("{}/{id}", self.base)
    }
}

fn render(template: impl Template, status: StatusCode) -> Result<Response, ApiProblem> {
    Ok((status, Html(template.render().map_err(|_| ApiProblem::internal())?)).into_response())
}

#[derive(Clone)]
struct OptionLabel {
    value: String,
    label: String,
}

struct RowView {
    id: i64,
    name: String,
    label: String,
    collector: String,
    status: String,
    class: &'static str,
    uptime: String,
    history: Vec<&'static str>,
    selected: bool,
    href: String,
    tags: String,
}

struct CountView {
    class: &'static str,
    label: String,
    count: String,
}

struct TimeView {
    iso: String,
    label: String,
}

struct BeatView {
    class: &'static str,
    label: String,
    time: TimeView,
    latency: String,
}

struct SeriesRow {
    time: TimeView,
    latency: String,
    uptime: String,
}

struct SummaryRow {
    label: String,
    average: String,
    peak: String,
}

#[derive(Clone, Copy)]
enum IntervalPage {
    First,
    Before(i64),
    After(i64),
}

struct IntervalDetails {
    rows: Vec<SeriesRow>,
    previous: Option<String>,
    next: Option<String>,
}

impl IntervalDetails {
    fn new(ws: &Workspace<'_>, href: &str, buckets: &[super::model::Point], page: IntervalPage) -> Self {
        const PAGE_SIZE: usize = 50;
        let measured: Vec<_> = buckets
            .iter()
            .rev()
            .filter(|point| point.up > 0 || point.down > 0)
            .collect();
        let (start, end) = match page {
            IntervalPage::First => (0, PAGE_SIZE.min(measured.len())),
            IntervalPage::Before(cursor) => {
                let start = measured.partition_point(|point| point.timestamp >= cursor);
                let start = if start == measured.len() {
                    start.saturating_sub(PAGE_SIZE)
                } else {
                    start
                };
                (start, (start + PAGE_SIZE).min(measured.len()))
            }
            IntervalPage::After(cursor) => {
                let end = measured.partition_point(|point| point.timestamp > cursor);
                let end = if end == 0 { PAGE_SIZE.min(measured.len()) } else { end };
                (end.saturating_sub(PAGE_SIZE), end)
            }
        };
        Self {
            rows: measured[start..end]
                .iter()
                .map(|point| SeriesRow {
                    time: ws.time(point.timestamp),
                    latency: ws.latency(point.ping_avg),
                    uptime: ws.uptime(point.uptime),
                })
                .collect(),
            previous: (start > 0).then(|| format!("{href}&after={}#series-table", measured[start].timestamp)),
            next: (end < measured.len()).then(|| format!("{href}&before={}#series-table", measured[end - 1].timestamp)),
        }
    }
}

struct PeriodLink {
    href: String,
    label: String,
    pressed: bool,
}

struct ChartView {
    data: String,
    has_data: bool,
    zone: Zone,
    height: u16,
    peak: String,
    label: String,
    metrics: Vec<(String, String)>,
    summary: Vec<SummaryRow>,
    short_check_count: Option<String>,
    periods: Vec<PeriodLink>,
    table_href: Option<String>,
    details: Option<IntervalDetails>,
}

impl ChartView {
    fn new(
        ws: &Workspace<'_>,
        href: &str,
        chart: repo::ChartReport,
        options: &DetailOptions,
    ) -> Result<Self, ApiProblem> {
        let repo::ChartReport {
            report,
            selected,
            periods,
            short_history,
        } = chart;
        let timestamps: Vec<_> = report.buckets.iter().map(|point| point.timestamp).collect();
        let values: Vec<_> = report.buckets.iter().map(|point| point.ping_avg).collect();
        let data = serde_json::to_string(&(timestamps, &values)).map_err(|_| ApiProblem::internal())?;
        let has_data = values.iter().any(Option::is_some);
        let label = match &short_history {
            Some(history) if history.since_creation => ws.text("monitors.since_creation").to_owned(),
            Some(_) => ws.text("monitors.available_measurements").to_owned(),
            None => ws.label("period", selected.code()),
        };
        let metrics = Period::UPTIME
            .iter()
            .filter(|period| {
                options.compact || periods.contains(period) || (**period == selected && short_history.is_some())
            })
            .map(|period| {
                let label = if short_history.is_some() {
                    label.clone()
                } else {
                    ws.label("period", period.code())
                };
                (label, ws.uptime(report.uptime.get(period.code()).copied().flatten()))
            })
            .collect();
        let summary = report
            .summaries
            .iter()
            .filter(|summary| periods.iter().any(|period| period.code() == summary.period))
            .map(|summary| SummaryRow {
                label: ws.label("period", summary.period),
                average: ws.latency(summary.average),
                peak: ws.latency(summary.peak.map(f64::from)),
            })
            .collect();
        let peak = report
            .summaries
            .iter()
            .find(|row| row.period == selected.code())
            .and_then(|row| row.peak)
            .map(f64::from);
        let periods = periods
            .iter()
            .map(|period| PeriodLink {
                href: format!("{href}?period={}", period.code()),
                label: ws.label("period", period.code()),
                pressed: *period == selected,
            })
            .collect();
        let table_path = format!("{href}?period={}&table=true", selected.code());
        let table_href = (!options.compact).then(|| format!("{table_path}#series-table"));
        let details = options
            .table
            .map(|page| IntervalDetails::new(ws, &table_path, &report.buckets, page));
        Ok(Self {
            data,
            has_data,
            zone: ws.zone,
            height: if options.compact { 166 } else { 218 },
            peak: ws.latency(peak),
            label,
            metrics,
            summary,
            short_check_count: short_history.map(|history| ws.locale.format_count(history.checks)),
            periods,
            table_href,
            details,
        })
    }
}

struct Certificate {
    subject: String,
    issuer: String,
    expiry: TimeView,
    expired: bool,
}

struct ProbeView {
    name: String,
    description: String,
    location_target: String,
    collector: String,
    remote: bool,
    kind: String,
    status: String,
    class: &'static str,
    href: String,
    active: bool,
    testable: bool,
    last: Option<TimeView>,
    recent: Vec<BeatView>,
    events: Vec<BeatView>,
    certificate: Option<Certificate>,
    show_certificate: bool,
    chart: ChartView,
}

impl ProbeView {
    fn new(
        ws: &Workspace<'_>, detail: repo::Detail, report: repo::ChartReport, options: DetailOptions,
    ) -> Result<Self, ApiProblem> {
        let monitor = detail.monitor;
        let remote = !detail.placement.is_local();
        let kind = monitor.kind.name();
        let reason = detail.placement.check(kind, monitor.kind.transport())?;
        let latest = detail.recent.first();
        let health = if monitor.active && reason.is_some() { Health::Unknown } else if monitor.active { latest.map_or(Health::Unknown, |row| row.status) } else { Health::Paused };
        let last = latest.map(|beat| ws.time(beat.time));
        let beat = |beat: &repo::BeatView| BeatView {
            class: beat.status.class(),
            label: ws.label("status", beat.status.code()),
            time: ws.time(beat.time),
            latency: ws.latency(beat.ping_ms.map(f64::from)),
        };
        let href = ws.path(monitor.id);
        let chart = ChartView::new(ws, &href, report, &options)?;
        let certificate = detail.certificate.map(|certificate| Certificate {
            subject: certificate.info.subject,
            issuer: certificate.info.issuer,
            expiry: ws.time(certificate.info.not_after),
            expired: certificate.info.not_after <= options.now,
        });
        let (location_target, show_certificate) = match &monitor.kind {
            crate::monitor::Kind::Http(http)
            | crate::monitor::Kind::Keyword(http, _)
            | crate::monitor::Kind::JsonQuery(http, _) => (http.url.to_string(), http.url.scheme() == "https"),
            crate::monitor::Kind::WebSocketUpgrade(spec) if !options.compact => (spec.url.to_string(), false),
            crate::monitor::Kind::Dns(spec) => (spec.host.clone(), false),
            crate::monitor::Kind::Port(spec) => (format!("{} · {}", spec.host, spec.port), spec.tls),
            crate::monitor::Kind::Ping(spec) => (spec.host.clone(), false),
            crate::monitor::Kind::Domain(spec) => (spec.host.clone(), false),
            crate::monitor::Kind::Group => {
                let count = ws.locale.format_count(detail.children.len() as u64);
                (format!("{count} {}", ws.text("monitors.children")), false)
            }
            _ => (String::new(), false),
        };
        let view = Self {
            name: monitor.name,
            description: monitor.description.unwrap_or_default(),
            location_target,
            collector: detail.placement.label(ws.locale).into(),
            remote,
            kind: ws.label("type", kind),
            status: reason.map_or_else(|| ws.label("status", health.code()), |code| ws.label("placement", code)),
            class: health.class(),
            href,
            active: monitor.active,
            testable: !remote && reason.is_none() && !matches!(monitor.kind, crate::monitor::Kind::Push | crate::monitor::Kind::Group | crate::monitor::Kind::Domain(_)),
            last,
            recent: detail.recent.iter().rev().map(beat).collect(),
            events: detail.events.iter().map(beat).collect(),
            show_certificate: show_certificate || certificate.is_some(),
            certificate,
            chart,
        };
        Ok(view)
    }
}

struct DetailOptions {
    period: Period,
    compact: bool,
    table: Option<IntervalPage>,
    now: i64,
}

async fn probe(
    state: &AdminState,
    ws: &Workspace<'_>,
    id: i64,
    options: DetailOptions,
) -> Result<ProbeView, ApiProblem> {
    let scope = ws.actor().scope();
    repo::exists(&state.store, scope, id).await?;
    ws.actor().require(Permission::Read)?;
    let detail = repo::detail(&state.store, scope, state.instance_key()?, id).await?;
    let chart = repo::chart_report(&state.store, scope, id, options.period, options.now, options.compact).await?;
    ProbeView::new(ws, detail, chart, options)
}

#[derive(Template)]
#[template(path = "admin/monitors/dashboard.html")]
struct Dashboard<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    getting_started: Option<Vec<getting_started::Item>>,
    events_href: String,
    counts: Vec<CountView>,
    total: String,
    matching: String,
    rows: Vec<RowView>,
    first_use: bool,
    can_manage: bool,
    can_operate: bool,
    filters: Filters,
    kinds: Vec<OptionLabel>,
    statuses: Vec<OptionLabel>,
    tags: Vec<String>,
    preview: Option<ProbeView>,
    next: Option<String>,
    can_reset: bool,
    feedback: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DashboardQuery {
    preview: Option<i64>,
    completed: Option<u32>,
    action: Option<String>,
}

fn listing_href(base: &str, filters: &Filters, preview: Option<i64>, cursor: Option<&str>, limit: Option<u32>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (field, value) in [("search", &filters.search), ("kind", &filters.kind), ("status", &filters.status), ("tag", &filters.tag)] {
        if !value.is_empty() {
            query.append_pair(field, value);
        }
    }
    if let Some(preview) = preview {
        query.append_pair("preview", &preview.to_string());
    }
    if let Some(cursor) = cursor {
        query.append_pair("cursor", cursor);
    }
    if let Some(limit) = limit {
        query.append_pair("limit", &limit.to_string());
    }
    let encoded = query.finish();
    if encoded.is_empty() { base.to_owned() } else { format!("{base}?{encoded}") }
}

fn kinds(ws: &Workspace<'_>) -> Vec<OptionLabel> {
    MonitorType::ALL.into_iter().map(|kind| OptionLabel {
        value: kind.code().into(), label: ws.label("type", kind.code()),
    }).collect()
}

async fn dashboard(
    State(state): State<AdminState>, org: OrgRequest, OriginalUri(uri): OriginalUri,
    platform: Option<Extension<PlatformControl>>,
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(&state, &org)?;
    let selection: DashboardQuery = query(&uri)?;
    let list: ListQuery = query(&uri)?;
    let filters = list.filters()?;
    let scope = ws.actor().scope();
    let revision = repo::revision(&state.store, scope).await?;
    let since = state.cursor_codec()?.encode(scope, "monitor-events", &[], &revision)?;
    let (page, cursor) = list.listing(&state, ws.actor()).await?;

    let selected = selection.preview.or_else(|| page.items.first().map(|first| first.id));
    let preview = if let Some(id) = selected {
        let options = DetailOptions { period: Period::Day, compact: true, table: None, now: state.now() };
        Some(probe(&state, &ws, id, options).await?)
    } else {
        None
    };
    let rows: Vec<_> = page.items.into_iter().map(|item| RowView {
        id: item.id,
        name: item.name,
        label: ws.label("type", &item.kind),
        collector: item.remote_collector.unwrap_or_else(|| ws.text("monitors.local").to_owned()),
        status: ws.label("status", item.status.code()),
        class: item.status.class(),
        uptime: ws.uptime(item.uptime_24h),
        history: item.recent.into_iter().map(Health::class).collect(),
        selected: Some(item.id) == selected,
        href: listing_href(&ws.base, &filters, Some(item.id), list.cursor.as_deref(), list.limit),
        tags: item.tags.join(", "),
    }).collect();
    let statuses = Health::ALL.into_iter().map(|status| OptionLabel {
        value: status.code().into(), label: ws.label("status", status.code()),
    }).collect();
    let counts = page.counts.into_iter().map(|(status, count)| CountView {
        class: status.class(),
        label: ws.label("status", status.code()),
        count: ws.locale.format_count(count),
    }).collect();
    let feedback = selection.completed.zip(selection.action.as_deref()).and_then(|(count, action)| {
        let label = match action {
            "pause" => ws.text("monitors.bulk_paused"),
            "resume" => ws.text("monitors.bulk_resumed"),
            "delete" => ws.text("monitors.deleted"),
            _ => return None,
        };
        Some(if action == "delete" { label.to_owned() } else { format!("{count} / {count} · {label}") })
    });
    let token = org.csrf_token();
    let title = ws.text("nav.monitors");
    let can_reset = list.cursor.is_some() || !filters.search.is_empty() || !filters.status.is_empty()
        || !filters.kind.is_empty() || !filters.tag.is_empty();
    let getting_started = if platform.is_some() {
        getting_started::items(&state, ws.actor()).await?
    } else {
        None
    };
    let template = Dashboard {
        shell: ws.shell(title, token.as_ref().map(crate::crypto::Secret::expose), &[]),
        base: &ws.base,
        getting_started,
        events_href: format!("{}/events?since={since}", ws.base),
        counts,
        total: ws.locale.format_count(page.total as u64),
        matching: ws.locale.format_count(page.matching as u64),
        first_use: rows.is_empty() && !can_reset,
        rows,
        can_manage: ws.can_manage,
        can_operate: ws.can_operate,
        kinds: kinds(&ws),
        statuses,
        tags: page.tags,
        preview,
        next: cursor.as_deref().map(|cursor| listing_href(&ws.base, &filters, None, Some(cursor), list.limit)),
        can_reset,
        feedback,
        filters,
    };
    render(template, StatusCode::OK)
}

#[derive(Deserialize)]
struct EventQuery {
    since: Option<String>,
}

async fn browser_events(
    State(state): State<AdminState>, org: OrgRequest, OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiProblem> {
    let workspace = Workspace::new(&state, &org)?;
    let actor = workspace.actor();
    let cursor = query::<EventQuery>(&uri)?.since;
    let since = cursor.as_deref().map(|cursor| {
        state.cursor_codec()?.decode(actor.scope(), "monitor-events", &[], cursor)
    }).transpose()?;
    events(state, actor.clone(), query(&uri)?, since)
}

#[derive(Template)]
#[template(path = "admin/monitors/detail.html")]
struct Detail<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    view: ProbeView,
    can_manage: bool,
    can_operate: bool,
    feedback: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DetailQuery {
    period: Option<String>,
    table: bool,
    before: Option<i64>,
    after: Option<i64>,
}

async fn detail(
    State(state): State<AdminState>,
    org: OrgRequest,
    MonitorId(id): MonitorId,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiProblem> {
    let input: DetailQuery = query(&uri)?;
    let period = StatsQuery { period: input.period, ..StatsQuery::default() }.period()?;
    let table = input.table.then_some(match (input.before, input.after) {
        (Some(cursor), _) => IntervalPage::Before(cursor),
        (_, Some(cursor)) => IntervalPage::After(cursor),
        _ => IntervalPage::First,
    });
    render_detail(&state, &org, id, period, table, (StatusCode::OK, String::new())).await
}

async fn render_detail(
    state: &AdminState,
    org: &OrgRequest,
    id: i64,
    period: Period,
    table: Option<IntervalPage>,
    feedback: (StatusCode, String),
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(state, org)?;
    let view = probe(
        state,
        &ws,
        id,
        DetailOptions {
            period,
            compact: false,
            table,
            now: state.now(),
        },
    )
    .await?;
    let title = view.name.clone();
    let breadcrumbs = ws.breadcrumbs(&title);
    let token = org.csrf_token();
    render(
        Detail {
            shell: ws.shell(
                &title,
                token.as_ref().map(crate::crypto::Secret::expose),
                &breadcrumbs,
            ),
            base: &ws.base,
            view,
            can_manage: ws.can_manage,
            can_operate: ws.can_operate,
            feedback: feedback.1,
        },
        feedback.0,
    )
}

#[derive(Clone, Copy)]
enum FormMode {
    New,
    Edit(i64),
    Clone(i64),
}

impl FormMode {
    fn id(self) -> Option<i64> {
        match self {
            Self::New => None,
            Self::Edit(id) | Self::Clone(id) => Some(id),
        }
    }

    fn path(self, ws: &Workspace<'_>) -> String {
        match self {
            Self::New | Self::Clone(_) => format!("{}/new", ws.base),
            Self::Edit(id) => format!("{}/edit", ws.path(id)),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::New => "monitors.new",
            Self::Edit(_) => "monitors.edit",
            Self::Clone(_) => "monitors.clone",
        }
    }

    fn domain_console(self) -> Result<Response, ApiProblem> {
        if !crate::http::console::enabled() {
            return Err(crate::error::invalid("kind").into());
        }
        let path = match self {
            Self::New => "/console/#/monitors/new?type=domain".into(),
            Self::Edit(id) => format!("/console/#/monitors/{id}/edit"),
            Self::Clone(id) => format!("/console/#/monitors/{id}/clone"),
        };
        Ok(Redirect::to(&path).into_response())
    }
}

struct ChoiceView {
    value: i64,
    label: String,
    checked: bool,
}

struct LocationChoice {
    group: &'static str,
    id: i64,
    label: String,
    local: bool,
    selected: bool,
    reason: String,
    proxy_reason: String,
    blocked: bool,
    proxy_blocked: bool,
}

#[derive(Template)]
#[template(path = "admin/monitors/form.html")]
struct EditForm<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    action: String,
    test: Option<String>,
    remote: bool,
    remote_source: bool,
    collectors: &'a str,
    locations: Vec<LocationChoice>,
    location_reason: String,
    phase_fields: Vec<phase5_form::Field>,
    title: &'a str,
    submit: &'a str,
    type_focus: bool,
    kinds: Vec<OptionLabel>,
    parents: Vec<ChoiceView>,
    children: Vec<ChoiceView>,
    channels: Vec<ChoiceView>,
    min_interval: Option<u32>,
    draft: Draft,
    errors: Vec<String>,
    variant: &'static str,
    http: bool,
    tls: bool,
    push_path: String,
}

impl EditForm<'_> {
    fn has_locations(&self, group: &str) -> bool {
        self.locations.iter().any(|choice| choice.group == group)
    }

    fn invalid(&self, field: &str) -> bool {
        self.errors.iter().any(|entry| entry == field)
    }

    fn field_name(&self, field: &str) -> String {
        self.shell.page.text(&format!("monitors.field.{field}")).to_owned()
    }

    fn choice_name(&self, value: &str) -> String {
        if value.is_empty() {
            self.shell.page.text("monitors.phase5.none").into()
        } else if matches!(value, "plain" | "verified" | "starttls" | "implicit_tls" | "equals" | "contains"
            | "lt" | "le" | "gt" | "ge" | "descriptor_set" | "proto_files") {
            self.shell.page.text(&format!("monitors.phase5.choice.{value}")).into()
        } else {
            value.into()
        }
    }

    fn focus(&self, field: &str) -> bool {
        self.errors.first().is_some_and(|entry| entry == field)
    }
}

async fn previous(state: &AdminState, ws: &Workspace<'_>, mode: FormMode) -> Result<Option<repo::Detail>, ApiProblem> {
    let scope = ws.actor().scope();
    if let Some(id) = mode.id() {
        repo::exists(&state.store, scope, id).await?;
    }
    ws.actor().require(Permission::ManageMonitors)?;
    match mode.id() {
        Some(id) => Ok(Some(repo::detail(&state.store, scope, state.instance_key()?, id).await?)),
        None => Ok(None),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FormQuery {
    kind: Option<String>,
    location_id: Option<i64>,
}

async fn initial_form(
    state: &AdminState, org: &OrgRequest, mode: FormMode, uri: Option<&Uri>,
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(state, org)?;
    let data = previous(state, &ws, mode).await?;
    let query = uri.map(query::<FormQuery>).transpose()?.unwrap_or_default();
    if data.as_ref().is_some_and(|detail| detail.monitor.kind.name() == "domain")
        || query.kind.as_deref() == Some("domain")
    {
        return mode.domain_console();
    }
    let mut data = data.map(|detail| (detail.monitor, detail.tags, detail.children));
    if let (FormMode::Clone(_), Some((source, _, children))) = (mode, &mut data) {
        *source = clone_configuration(source.clone());
        source.name = format!("{} · {}", source.name, ws.text("monitors.copy"));
        children.clear();
    }
    let kind = match query.kind.as_deref().or_else(|| data.as_ref().map(|(monitor, _, _)| monitor.kind.name())) {
        Some(code) => parse_kind(code)?,
        None => MonitorType::Http,
    };
    let options = repo::form_options(&state.store, ws.actor().scope()).await?;
    let mut draft = match data {
        Some((monitor, tags, children)) => Draft::from_monitor(kind, Some(&monitor), &tags, children),
        None => {
            let mut draft = Draft::from_monitor(kind, None, &[], Vec::new());
            draft.slow_down(options.min_interval);
            draft
        }
    };
    if let Some(id) = query.location_id.filter(|_| matches!(mode, FormMode::New)) {
        if !options.placements.iter().any(|choice| choice.location.id == id) {
            return Err(ApiProblem::not_found());
        }
        draft.set_location(id);
    }
    render_form(&ws, mode, draft, options, Vec::new(), false)
}

async fn new_monitor(State(state): State<AdminState>, org: OrgRequest, OriginalUri(uri): OriginalUri) -> Result<Response, ApiProblem> {
    initial_form(&state, &org, FormMode::New, Some(&uri)).await
}

async fn edit_monitor(
    State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId, OriginalUri(uri): OriginalUri,
) -> Result<Response, ApiProblem> {
    initial_form(&state, &org, FormMode::Edit(id), Some(&uri)).await
}

async fn clone_monitor(
    State(state): State<AdminState>, org: OrgRequest, MonitorId(id): MonitorId,
) -> Result<Response, ApiProblem> {
    initial_form(&state, &org, FormMode::Clone(id), None).await
}

fn render_form(
    ws: &Workspace<'_>, mode: FormMode, draft: Draft, options: repo::FormOptions, errors: Vec<String>, type_focus: bool,
) -> Result<Response, ApiProblem> {
    let title = ws.text(mode.label());
    let breadcrumbs = ws.breadcrumbs(title);
    let token = ws.request.csrf_token();
    let variant = draft.kind.code();
    let http = matches!(draft.kind, MonitorType::Http | MonitorType::Keyword | MonitorType::JsonQuery);
    let is_new = !matches!(mode, FormMode::Edit(_));
    let remote_source = !is_new && draft.source_location.is_some_and(|id| id != options.local);
    let mut test = match mode {
        FormMode::Edit(id) if draft.source_testable && !remote_source && !matches!(draft.kind, MonitorType::Push | MonitorType::Group) => {
            Some(format!("{}/test", ws.path(id)))
        }
        _ => None,
    };
    let selected = draft.location().unwrap_or(options.local);
    let remote = selected != options.local || remote_source;
    let locations = options.placements.into_iter().map(|choice| {
        let group = match choice.location.kind {
            LocationKind::Local => "local",
            LocationKind::Shared { .. } => "shared",
            LocationKind::Private { .. } => "private",
        };
        let local = choice.is_local();
        let reason = choice.check(variant, Transport::Direct)?.map_or_else(String::new, |code| ws.label("placement", code));
        let proxy_reason = if http { choice.check(variant, Transport::Proxy)?.map_or_else(String::new, |code| ws.label("placement", code)) } else { String::new() };
        let blocked = choice.check(variant, Transport::Direct)?.is_some();
        let proxy_blocked = http && choice.check(variant, Transport::Proxy)?.is_some();
        Ok::<_, ApiProblem>(LocationChoice {
            group, id: choice.location.id, label: choice.label(ws.locale).into(), local,
            selected: choice.location.id == selected, reason, proxy_reason, blocked, proxy_blocked,
        })
    }).collect::<Result<Vec<_>, _>>()?;
    let using_proxy = http && !draft.value("proxy_scheme").is_empty();
    let location_reason = locations.iter().find(|choice| choice.selected).map_or_else(String::new,
        |choice| if using_proxy { choice.proxy_reason.clone() } else { choice.reason.clone() });
    if !location_reason.is_empty() {
        test = None;
    }
    let phase_fields = phase5_form::fields(draft.kind);
    let min_interval = options.min_interval.filter(|_| draft.kind != MonitorType::Group);
    let id = mode.id();
    let parents = options.monitors.iter().filter(|choice| Some(choice.id) != id && choice.group).map(|choice| {
        ChoiceView { value: choice.id, label: choice.label.clone(), checked: draft.value("parent") == choice.id.to_string() }
    }).collect();
    let children = options.monitors.into_iter().filter(|choice| Some(choice.id) != id).map(|choice| {
        let label = if choice.parent.is_some() && choice.parent != id {
            format!("{} · {}", choice.label, ws.text("monitors.other_group"))
        } else {
            choice.label
        };
        ChoiceView { value: choice.id, label, checked: draft.children.contains(&choice.id) }
    }).collect();
    let channels = options.channels.into_iter().map(|choice| {
        ChoiceView { value: choice.id, label: choice.label, checked: draft.notifications.contains(&choice.id) }
    }).collect();
    let push_path = match mode {
        FormMode::Edit(id) => format!("/api/v1/monitors/{id}/heartbeats"),
        _ => "/api/v1/monitors/{id}/heartbeats".into(),
    };
    let status = if errors.is_empty() { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY };
    render(EditForm {
        shell: ws.shell(title, token.as_ref().map(crate::crypto::Secret::expose), &breadcrumbs),
        base: &ws.base,
        action: mode.path(ws),
        test, remote, remote_source, collectors: &ws.collectors, locations, location_reason, phase_fields,
        title,
        submit: if is_new { ws.text("monitors.create") } else { ws.text("monitors.save") },
        type_focus,
        kinds: kinds(ws).into_iter().filter(|kind| kind.value != "domain").collect(),
        parents, children, channels, min_interval, draft, errors, variant, http,
        tls: http || matches!(variant, "port" | "smtp" | "grpc-keyword" | "mqtt" | "rabbitmq" | "sip-options" | "websocket-upgrade"), push_path,
    }, status)
}

#[derive(Deserialize)]
struct ValidationProblem {
    errors: Vec<ValidationField>,
}

#[derive(Deserialize)]
struct ValidationField {
    field: String,
}

async fn error_fields(problem: ApiProblem) -> Result<Vec<String>, ApiProblem> {
    if problem.status() != StatusCode::UNPROCESSABLE_ENTITY {
        return Err(problem);
    }
    let bytes = to_bytes(problem.into_response().into_body(), 4096).await.map_err(|_| ApiProblem::internal())?;
    let problem: ValidationProblem = serde_json::from_slice(&bytes).map_err(|_| ApiProblem::internal())?;
    Ok(problem.errors.into_iter().map(|item| item.field).collect())
}

async fn save(
    state: &AdminState, org: &OrgRequest, mode: FormMode, form: Form,
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(state, org)?;
    let previous = previous(state, &ws, mode).await?;
    let options = repo::form_options(&state.store, ws.actor().scope()).await?;
    let kind = parse_kind(form::value(&form, "kind"))?;
    if kind == MonitorType::Domain || previous.as_ref().is_some_and(|detail| detail.monitor.kind.name() == "domain") {
        return mode.domain_console();
    }
    let choosing_type = form::value(&form, "intent") == "choose_type"
        || form.get("display_kind").is_some_and(|original| original.expose() != kind.code());
    let mut draft = match &previous {
        Some(detail) => Draft::from_monitor(kind, Some(&detail.monitor), &detail.tags, detail.children.clone()),
        None => Draft::from_monitor(kind, None, &[], Vec::new()),
    };
    draft.overlay(&form, choosing_type);
    if choosing_type {
        if matches!(kind, MonitorType::Push | MonitorType::Group) {
            draft.set_location(options.local);
        }
        return render_form(&ws, mode, draft, options, Vec::new(), true);
    }
    let input = match form::input(&form, previous.as_ref().map(|detail| &detail.monitor), options.local) {
        Ok(input) => input,
        Err(Error::Validation(fields)) => {
            return render_form(&ws, mode, draft, options, fields.into_iter().map(|item| item.field.into()).collect(), false);
        }
        Err(error) => return Err(error.into()),
    };
    match command(state, ws.actor(), Command::Save { id: mode.id(), input: Box::new(input) }, None).await {
        Ok(outcome) => Ok(Redirect::to(&ws.path(outcome.id.ok_or_else(ApiProblem::internal)?)).into_response()),
        Err(problem) => {
            let fields = error_fields(problem).await?;
            let options = if fields.iter().any(|field| field == "location_id") {
                repo::form_options(&state.store, ws.actor().scope()).await?
            } else {
                options
            };
            render_form(&ws, mode, draft, options, fields, false)
        }
    }
}

async fn create_monitor(
    State(state): State<AdminState>, BrowserForm { guard, form }: BrowserForm<OrgRequest, Form>,
) -> Result<Response, ApiProblem> {
    save(&state, &guard, FormMode::New, form).await
}

async fn update_monitor(
    State(state): State<AdminState>, MonitorId(id): MonitorId,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, Form>,
) -> Result<Response, ApiProblem> {
    save(&state, &guard, FormMode::Edit(id), form).await
}

async fn bulk(
    State(state): State<AdminState>, BrowserForm { guard, form }: BrowserForm<OrgRequest, Form>,
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(&state, &guard)?;
    let action = form::value(&form, "intent");
    let active = match action {
        "pause" => false,
        "resume" => true,
        _ => return Err(ApiProblem::bad_request("invalid_monitor_action")),
    };
    let ids = form::choices(&form, "monitor.");
    let outcome = command(&state, ws.actor(), active_command(ids, active)?, None).await?;
    Ok(Redirect::to(&format!("{}?completed={}&action={action}", ws.base, outcome.completed)).into_response())
}

async fn pause(
    State(state): State<AdminState>, MonitorId(id): MonitorId,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Form>,
) -> Result<Redirect, ApiProblem> {
    let ws = Workspace::new(&state, &guard)?;
    command(&state, ws.actor(), active_command(vec![id], false)?, None).await?;
    Ok(Redirect::to(&ws.path(id)))
}

async fn resume(
    State(state): State<AdminState>, MonitorId(id): MonitorId,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Form>,
) -> Result<Redirect, ApiProblem> {
    let ws = Workspace::new(&state, &guard)?;
    command(&state, ws.actor(), active_command(vec![id], true)?, None).await?;
    Ok(Redirect::to(&ws.path(id)))
}

async fn remove(
    State(state): State<AdminState>, MonitorId(id): MonitorId,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Form>,
) -> Result<Redirect, ApiProblem> {
    let ws = Workspace::new(&state, &guard)?;
    command(&state, ws.actor(), Command::Delete { id }, None).await?;
    Ok(Redirect::to(&format!("{}?completed=1&action=delete", ws.base)))
}

#[derive(Template)]
#[template(path = "admin/monitors/test_result.html")]
struct TestResult<'a> {
    feedback: &'a str,
}

async fn test_now(
    State(state): State<AdminState>, MonitorId(id): MonitorId, headers: HeaderMap,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, Form>,
) -> Result<Response, ApiProblem> {
    let ws = Workspace::new(&state, &guard)?;
    let (status, feedback) = match run_test(&state, ws.actor(), id, None).await {
        Ok(result) => {
            let mut feedback = ws.label("test", result.code);
            if let Some(elapsed) = result.ping_ms {
                feedback.push_str(&format!(" · {}", ws.latency(Some(f64::from(elapsed)))));
            }
            (StatusCode::OK, feedback)
        }
        Err(problem) if problem.status() == StatusCode::TOO_MANY_REQUESTS => {
            (problem.status(), ws.text("monitors.test.rate_limited").to_owned())
        }
        Err(problem) if problem.code() == "location_probe_unavailable" => {
            (problem.status(), ws.text("monitors.test.unsupported").to_owned())
        }
        Err(problem) if problem.code() == "remote_test_unavailable" => {
            (problem.status(), ws.text("monitors.test.remote").to_owned())
        }
        Err(error) => return Err(error),
    };
    if headers.get("hx-request").is_some_and(|header| header == "true") {
        render(TestResult { feedback: &feedback }, status)
    } else {
        render_detail(&state, &guard, id, Period::Day, None, (status, feedback)).await
    }
}
