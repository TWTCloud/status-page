//! Session-backed administration screens for incidents and their templates.

mod create;
mod detail;
mod forms;
mod list;
mod templates;

pub use super::status_admin::openapi;
use super::status_admin::{paths, StatusActor, StatusNavigation, StatusSection};
use crate::http::admin::{embedded_asset, AdminState, ApiProblem, AppShell, Locale, NavigationLink, Permission, Shell};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use chrono::DateTime;
use chrono_tz::Tz;
use crate::store::pages::Page;

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(paths::INCIDENTS, get(list::show))
        .route("/app/o/{slug}/incidents/new", get(create::show).post(create::save))
        .route("/app/o/{slug}/incidents/new/preview", post(create::preview))
        .route(paths::INCIDENT, get(detail::show).post(detail::edit))
        .route("/app/o/{slug}/incidents/{id}/publish", post(detail::publish))
        .route("/app/o/{slug}/incidents/{id}/updates", post(detail::update))
        .route("/app/o/{slug}/incidents/{id}/updates/preview", post(detail::preview))
        .route("/app/o/{slug}/incidents/{id}/resolve", post(detail::resolve))
        .route(paths::INCIDENT_TEMPLATES, get(templates::show).post(templates::save))
        .route("/app/o/{slug}/incident-templates/preview", post(templates::preview))
        .route("/assets/admin/incidents.css", get(|| async {
            embedded_asset("text/css; charset=utf-8", include_bytes!("../../../assets/admin/incidents.css"))
        }))
        .route("/assets/admin/incidents.js", get(|| async {
            embedded_asset("text/javascript; charset=utf-8", include_bytes!("../../../assets/admin/incidents.js"))
        }))
}

struct Screen<'a> {
    state: &'a AdminState,
    actor: &'a StatusActor,
    slug: &'a str,
    locale: Locale,
    zone: Tz,
    list: String,
    templates: String,
}

impl<'a> Screen<'a> {
    fn new(state: &'a AdminState, actor: &'a StatusActor) -> Result<Self, ApiProblem> {
        let session = actor.actor().session().ok_or_else(ApiProblem::forbidden)?;
        let slug = &actor.actor().organisation().slug;
        Ok(Self {
            state,
            actor,
            slug,
            locale: session.locale,
            zone: session.time_zone.parse().unwrap_or(chrono_tz::UTC),
            list: paths::incidents(slug),
            templates: paths::incident_templates(slug),
        })
    }

    fn editable(&self) -> bool {
        self.actor.actor().allows(Permission::ManageIncidents)
    }

    fn text(&self, key: &'static str) -> &'static str {
        self.locale.text(key)
    }

    fn render(
        &self,
        title: &str,
        at_root: bool,
        status: StatusCode,
        template: impl FnOnce(AppShell<'_>) -> askama::Result<String>,
    ) -> Result<Response, ApiProblem> {
        let organisation = self.actor.actor().organisation();
        let navigation = StatusNavigation::new(self.state, self.actor.actor(), self.locale, Some(StatusSection::Incidents));
        let navigation = navigation.links();
        let mut breadcrumbs = vec![NavigationLink {
            href: &self.list,
            label: self.text("incidents.title"),
            current: at_root,
        }];
        if !at_root {
            breadcrumbs.push(NavigationLink { href: "", label: title, current: true });
        }
        let shell = AppShell {
            page: Shell {
                locale: self.locale,
                title,
                home_href: "/app",
                csrf_token: Some(self.actor.csrf_token().expose()),
            },
            organisation: Some(NavigationLink {
                href: "/app/organisations",
                label: &organisation.name,
                current: false,
            }),
            navigation: &navigation,
            breadcrumbs: &breadcrumbs,
            account: Some(NavigationLink { href: "/app/account", label: self.text("nav.account"), current: false }),
            sign_out: Some("/app/sign-out"),
        };
        let html = template(shell).map_err(|_| ApiProblem::internal())?;
        Ok((status, Html(html)).into_response())
    }

    fn time(&self, at: i64, zone: Tz) -> Time {
        Time {
            label: self.locale.format_datetime(at, zone).unwrap_or_default(),
            iso: DateTime::from_timestamp(at, 0).map(|time| time.to_rfc3339()).unwrap_or_default(),
        }
    }
}

struct Time {
    label: String,
    iso: String,
}

fn page_title(page: &Page) -> &str {
    if page.fields.title.is_empty() { &page.fields.slug } else { &page.fields.title }
}

fn selected_id(value: Option<&str>) -> Result<Option<i64>, ApiProblem> {
    value.filter(|value| !value.is_empty())
        .map(|value| value.parse().map_err(|_| ApiProblem::not_found()))
        .transpose()
}

fn form_key() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn query_url<'a>(base: &str, pairs: impl IntoIterator<Item = (&'a str, String)>) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish();
    if query.is_empty() { base.to_owned() } else { format!("{base}?{query}") }
}

fn parse_query<T: serde::de::DeserializeOwned>(query: Option<&str>) -> Result<T, ApiProblem> {
    serde_urlencoded::from_str(query.unwrap_or_default()).map_err(|_| ApiProblem::bad_request("invalid_query"))
}
