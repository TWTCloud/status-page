use super::api::{self, ListQuery};
use super::repo::{self, Changes};
use super::{channel_id, ApiResult, ChannelPath};
use crate::crypto::Secret;
use crate::http::admin::status_admin::StatusNavigation;
use crate::http::admin::{
    AdminState, ApiProblem, AppShell, BrowserForm, Locale, NavigationLink, OrgRequest, Permission, Shell,
    REGISTERED_FEATURES,
};
use crate::import::SecretInput;
use crate::notify::channel::{Field, Kind};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use chrono::DateTime;
use chrono_tz::Tz;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
pub(super) struct ListPageQuery {
    cursor: Option<String>,
    notice: Option<Notice>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Notice {
    Created,
    Saved,
    Deleted,
    Queued,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::Created => "channels.feedback.created",
            Self::Saved => "channels.feedback.saved",
            Self::Deleted => "channels.feedback.deleted",
            Self::Queued => "channels.feedback.queued",
        }
    }
}

#[derive(Deserialize)]
pub(super) struct EditForm {
    name: String,
    #[serde(rename = "type")]
    kind: Kind,
    enabled: Option<String>,
    is_default: Option<String>,
    edit_assignments: Option<String>,
    #[serde(flatten)]
    fields: BTreeMap<String, Secret>,
}

impl EditForm {
    fn changes(mut self) -> ApiResult<Changes> {
        let mut secrets = BTreeMap::new();
        for &field in self.kind.fields() {
            if self.fields.remove(&format!("clear_{}", field.code())).is_some() {
                secrets.insert(field, None);
            } else if let Some(value) = self.fields.remove(field.code()).filter(|value| !value.expose().is_empty()) {
                secrets.insert(field, Some(SecretInput::Plain(value)));
            }
        }
        let monitor_ids = self.edit_assignments.map(|_| {
            self.fields.keys().filter_map(|key| key.strip_prefix("monitor_"))
                .map(|id| id.parse().map_err(|_| ApiProblem::not_found()))
                .collect::<ApiResult<Vec<i64>>>()
        }).transpose()?;
        Ok(Changes {
            name: Some(self.name),
            kind: Some(self.kind),
            enabled: Some(self.enabled.is_some()),
            is_default: Some(self.is_default.is_some()),
            secrets,
            monitor_ids,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct EmptyForm {}

pub(super) async fn list(
    guard: OrgRequest, State(state): State<AdminState>, RawQuery(query): RawQuery,
) -> ApiResult<Response> {
    render(&state, &guard, None, super::parse_query(query)?, None).await
}

pub(super) async fn edit(
    guard: OrgRequest, State(state): State<AdminState>, path: ChannelPath,
) -> ApiResult<Response> {
    render(&state, &guard, Some(channel_id(path)?), ListPageQuery::default(), None).await
}

pub(super) async fn create(
    State(state): State<AdminState>, BrowserForm { guard, form }: BrowserForm<OrgRequest, EditForm>,
) -> ApiResult<Response> {
    save(state, guard, None, form).await
}

pub(super) async fn update(
    State(state): State<AdminState>, path: ChannelPath,
    BrowserForm { guard, form }: BrowserForm<OrgRequest, EditForm>,
) -> ApiResult<Response> {
    save(state, guard, Some(channel_id(path)?), form).await
}

async fn save(
    state: AdminState, guard: OrgRequest, id: Option<i64>, form: EditForm,
) -> ApiResult<Response> {
    let actor = guard.actor().clone();
    require_browser(&guard)?;
    if let Some(id) = id {
        repo::require(&state.store, actor.scope(), id).await?;
    }
    let changes = form.changes()?;
    repo::require_monitors(&state.store, actor.scope(), &changes).await?;
    actor.require(Permission::ManageChannels)?;
    let key = state.instance_key()?.clone();
    let now = state.now();
    let result = state.store.write_with(move |tx| repo::save(tx, &actor, &key, id, changes, now)).await;
    match result {
        Ok(_) => Ok(redirect(&guard, if id.is_some() { "saved" } else { "created" })),
        Err(error) => render(&state, &guard, id, ListPageQuery::default(), Some(error)).await,
    }
}

pub(super) async fn test(
    State(state): State<AdminState>, path: ChannelPath,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, EmptyForm>,
) -> ApiResult<Response> {
    let id = channel_id(path)?;
    require_manage(&state, &guard, id).await?;
    let actor = guard.actor().clone();
    let delivery = state.channel_delivery.clone();
    let now = state.now();
    let result = state.store.write_with(move |tx| repo::queue_test(tx, &actor, id, now, delivery.as_ref())).await;
    match result {
        Ok(_) => Ok(redirect(&guard, "queued")),
        Err(error) => render(&state, &guard, None, ListPageQuery::default(), Some(error)).await,
    }
}

pub(super) async fn delete(
    State(state): State<AdminState>, path: ChannelPath,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, EmptyForm>,
) -> ApiResult<Response> {
    let id = channel_id(path)?;
    require_manage(&state, &guard, id).await?;
    let actor = guard.actor().clone();
    let now = state.now();
    state.store.write(move |tx| repo::delete(tx, &actor, id, now)).await?;
    Ok(redirect(&guard, "deleted"))
}

async fn require_manage(state: &AdminState, guard: &OrgRequest, id: i64) -> ApiResult<()> {
    require_browser(guard)?;
    let actor = guard.actor();
    repo::require(&state.store, actor.scope(), id).await?;
    actor.require(Permission::ManageChannels)
}

fn require_browser(guard: &OrgRequest) -> ApiResult<()> {
    guard.actor().session().ok_or_else(ApiProblem::unauthorized)?;
    Ok(())
}

fn base(guard: &OrgRequest) -> String {
    format!("/app/o/{}/notifications", guard.actor().organisation().slug)
}

fn redirect(guard: &OrgRequest, notice: &str) -> Response {
    Redirect::to(&format!("{}?notice={notice}", base(guard))).into_response()
}

#[derive(Template)]
#[template(path = "admin/channels/page.html")]
struct Page<'a> {
    shell: AppShell<'a>,
    base: &'a str,
    rows: Vec<ChannelRow>,
    form: Option<ChannelForm>,
    next: Option<String>,
    notice: Option<&'a str>,
    problem: Option<&'a str>,
    editing: bool,
}

struct ChannelRow {
    id: i64,
    name: String,
    kind: &'static str,
    default: bool,
    assignments: String,
    enabled: bool,
    outcome: &'static str,
    status_class: &'static str,
    timestamp: Option<(String, String)>,
}

struct ChannelForm {
    id: Option<i64>,
    name: String,
    is_default: bool,
    enabled: bool,
    kinds: Vec<KindOption>,
    groups: Vec<CredentialGroup>,
    monitors: Vec<MonitorOption>,
}

struct MonitorOption {
    id: i64,
    name: String,
    selected: bool,
}

struct KindOption {
    code: &'static str,
    label: &'static str,
    selected: bool,
}

struct CredentialGroup {
    kinds: &'static str,
    legend: &'static str,
    inputs: Vec<CredentialInput>,
}

struct CredentialInput {
    code: &'static str,
    label: &'static str,
    configured: bool,
    placeholder: &'static str,
    input_mode: &'static str,
}

async fn render(
    state: &AdminState, guard: &OrgRequest, id: Option<i64>, query: ListPageQuery, error: Option<ApiProblem>,
) -> ApiResult<Response> {
    let actor = guard.actor();
    let session = actor.session().ok_or_else(ApiProblem::unauthorized)?;
    let scope = actor.scope();
    let locale = session.locale;
    let zone = session.time_zone.parse().unwrap_or(chrono_tz::UTC);
    let can_manage = actor.allows(Permission::ManageChannels);
    let (rows, next, form) = if let Some(id) = id {
        require_manage(state, guard, id).await?;
        let channel = repo::get(&state.store, scope, state.instance_key()?.clone(), id).await?;
        let monitors = repo::monitors(&state.store, scope).await?;
        (Vec::new(), None, Some(form_view(locale, Some(channel), monitors)))
    } else {
        let (channels, next) = api::page(state, guard, ListQuery { limit: None, cursor: query.cursor }).await?;
        let rows = channels.into_iter().map(|channel| channel_row(locale, zone, channel)).collect();
        (rows, next, can_manage.then(|| form_view(locale, None, Vec::new())))
    };

    let (status, problem) = match error {
        Some(error) => (error.status(), Some(locale.text(match error.code() {
            "channel_name_exists" => "channels.feedback.name_exists",
            "validation_failed" => "channels.feedback.invalid",
            "channel_disabled" => "channels.feedback.disabled",
            "channel_test_rate_limited" => "channels.feedback.rate_limited",
            _ => return Err(error),
        }))),
        None => (StatusCode::OK, None),
    };
    let base = base(guard);
    let slug = &actor.organisation().slug;
    let org_name = &actor.organisation().name;
    let link = |href, label, current| NavigationLink { href, label: locale.text(label), current };
    let neighbours = [
        ("monitors", "monitors", "nav.monitors", true),
        ("channels", "notifications", "nav.notifications", true),
        ("maintenance", "maintenances", "nav.maintenance", true),
        ("access", "members", "nav.members", true),
        ("access", "tokens", "nav.tokens", actor.allows(Permission::ReadTokens)),
        ("access", "settings", "nav.settings", true),
        ("access", "audit", "nav.audit", actor.allows(Permission::ReadAudit)),
    ];
    let paths = neighbours.into_iter().filter(|(feature, _, _, allowed)| {
        *allowed && REGISTERED_FEATURES.contains(feature)
    }).map(|(_, path, label, _)| (format!("/app/o/{slug}/{path}"), label, path == "notifications")).collect::<Vec<_>>();
    let status_navigation = StatusNavigation::for_actor(state, actor, locale);
    let mut nav = paths.iter().map(|(href, label, current)| link(href, label, *current)).collect::<Vec<_>>();
    let position = usize::from(REGISTERED_FEATURES.contains(&"monitors"));
    nav.splice(position..position, status_navigation.links());
    let has_account = REGISTERED_FEATURES.contains(&"identity");
    let title = if id.is_some() { locale.text("channels.edit") } else { locale.text("nav.notifications") };
    let mut crumbs = vec![
        NavigationLink { href: if has_account { "/app/organisations" } else { &base }, label: org_name, current: false },
        link(&base, "nav.notifications", id.is_none()),
    ];
    if id.is_some() {
        crumbs.push(link("", "channels.edit", true));
    }
    let csrf = guard.csrf_token().ok_or_else(ApiProblem::unauthorized)?;
    let shell = AppShell {
        page: Shell { title, locale, home_href: &base, csrf_token: Some(csrf.expose()) },
        navigation: &nav,
        breadcrumbs: &crumbs,
        organisation: has_account.then(|| NavigationLink { href: "/app/organisations", label: org_name, current: false }),
        account: has_account.then(|| link("/app/account", "nav.account", false)),
        sign_out: has_account.then_some("/app/sign-out"),
    };
    let body = Page { shell, base: &base, rows, form, next, problem,
        notice: query.notice.map(|notice| locale.text(notice.key())), editing: id.is_some(),
    }.render().map_err(|_| ApiProblem::internal())?;
    let mut response = (status, Html(body)).into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(repo::TEST_INTERVAL as u64));
    }
    Ok(response)
}

fn channel_row(locale: Locale, zone: Tz, channel: repo::Channel) -> ChannelRow {
    let (outcome, status_class) = match channel.last_delivery_outcome.as_deref() {
        None => ("channels.delivery.none", "paused"),
        Some("sent") => ("channels.delivery.sent", "up"),
        Some("expired") => ("channels.delivery.expired", "down"),
        Some("disabled") => ("channels.disabled", "paused"),
        Some(code) if is_retry(code) => ("channels.delivery.retry", "pending"),
        Some(_) => ("channels.delivery.failed", "down"),
    };
    let timestamp = channel.last_delivery_at.and_then(|time| {
        Some((DateTime::from_timestamp(time, 0)?.to_rfc3339(), locale.format_datetime(time, zone)?))
    });
    let count = channel.monitor_count;
    let plural = count != 1 && (count != 0 || locale != Locale::Fr);
    let unit = if plural { "channels.monitors.plural" } else { "channels.monitors.singular" };
    ChannelRow {
        id: channel.id, name: channel.name, kind: type_label(locale, channel.kind), default: channel.is_default,
        assignments: format!("{} {}", locale.format_count(count), locale.text(unit)),
        enabled: channel.enabled, outcome: locale.text(outcome), status_class, timestamp,
    }
}

fn is_retry(code: &str) -> bool {
    code.starts_with("http_5") || matches!(code,
        "http_429" | "timeout" | "network_error" | "smtp_deferred" | "smtp_unavailable" |
        "smtp_timeout" | "smtp_network" | "telegram_unavailable"
    )
}

fn type_label(locale: Locale, kind: Kind) -> &'static str {
    locale.messages().get(&format!("channels.type.{}", kind.code())).map_or(kind.code(), String::as_str)
}

fn form_view(locale: Locale, channel: Option<repo::Channel>, monitors: Vec<repo::MonitorChoice>) -> ChannelForm {
    let kind = channel.as_ref().map_or(Kind::Email, |channel| channel.kind);
    let kinds = Kind::ALL.into_iter().map(|option| KindOption {
        code: option.code(), label: type_label(locale, option), selected: option == kind,
    }).collect();
    let group = |kinds, legend, fields: &[Field]| CredentialGroup {
        kinds,
        legend: locale.text(legend),
        inputs: fields.iter().map(|&field| {
            let placeholder = match field {
                Field::Recipient => "alerts@example.com",
                Field::Server => "https://example.org",
                _ => "",
            };
            let configured = channel.as_ref().and_then(|row| row.secrets.get(&field)).is_some_and(|flag| flag.set);
            CredentialInput {
                code: field.code(), label: locale.messages().get(&format!("channels.field.{}", field.code())).map_or(field.code(), String::as_str), configured,
                placeholder,
                input_mode: match field {
                    Field::Recipient => "email",
                    Field::Url | Field::Server => "url",
                    _ => "text",
                },
            }
        }).collect(),
    };
    let groups = vec![
        group("email", "channels.destination.email", &[Field::Recipient]),
        group("slack teams webhook discord", "channels.destination.url", &[Field::Url]),
        group("telegram", "channels.destination.telegram", &[Field::BotToken, Field::ChatId]),
        group("ntfy", "channels.destination.ntfy", &[Field::Server, Field::Topic, Field::Token]),
    ];
    let selected = channel.as_ref().and_then(|row| row.monitor_ids.as_ref()).map_or(&[][..], Vec::as_slice);
    let monitors = monitors.into_iter().map(|monitor| MonitorOption {
        id: monitor.id, name: monitor.name, selected: selected.binary_search(&monitor.id).is_ok(),
    }).collect();
    ChannelForm {
        id: channel.as_ref().map(|channel| channel.id),
        name: channel.as_ref().map_or_else(String::new, |channel| channel.name.clone()),
        is_default: channel.as_ref().is_some_and(|channel| channel.is_default),
        enabled: channel.as_ref().is_none_or(|channel| channel.enabled),
        kinds, groups, monitors,
    }
}
