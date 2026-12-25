use super::form::Fields;
use super::super::status_admin::{paths, StatusActor, StatusAdmin, StatusFeature, StatusNavigation, StatusSection};
use super::super::{AdminState, ApiProblem, AppShell, Locale, NavigationLink, PageSize, Shell, REGISTERED_FEATURES};
use crate::error::{Error, FieldError};
use crate::http::admin::status_admin::resource_problem;
use crate::http::admin::Permission;
use crate::store::incidents::{AdminPagination, IncidentStatus, IncidentSummary};
use crate::store::pages::{is_asset_path, BrandingKind, FooterLink, Lifecycle, Locale as PageLocale, Page, Visibility};
use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use crate::http::admin::{time_iso, Zone};
use serde::Deserialize;
use std::collections::BTreeMap;
use url::Url;

pub(super) struct Screen<'a> {
    state: &'a AdminState,
    actor: &'a StatusActor,
    pub repos: &'a StatusAdmin,
    pub locale: Locale,
    zone: Zone,
    slug: &'a str,
    pub root: String,
    can_write: bool,
}

impl<'a> Screen<'a> {
    pub fn new(state: &'a AdminState, actor: &'a StatusActor) -> Result<Self, ApiProblem> {
        let identity = actor.actor().session().ok_or_else(ApiProblem::forbidden)?;
        let slug = &actor.actor().organisation().slug;
        Ok(Self {
            state,
            actor,
            repos: state.status_admin()?,
            locale: identity.locale,
            zone: identity.time_zone.parse().unwrap_or(Zone::UTC),
            slug,
            root: paths::pages(slug),
            can_write: actor.actor().allows(Permission::ManagePages),
        })
    }

    pub fn edit_path(&self, id: i64) -> String {
        paths::page_edit(self.slug, id)
    }

    fn new_path(&self) -> String {
        format!("{}/new", self.root)
    }

    fn incident(&self, record: IncidentSummary) -> LastIncident {
        LastIncident {
            href: StatusFeature::Incidents.is_available(self.state).then(|| paths::incident(self.slug, record.id)),
            name: record.name,
            state: self.locale.text(match record.status {
                IncidentStatus::Investigating => "pages.incident.investigating",
                IncidentStatus::Identified => "pages.incident.identified",
                IncidentStatus::Monitoring => "pages.incident.monitoring",
                IncidentStatus::Resolved => "pages.incident.resolved",
            }),
            date: self.locale.format_datetime(record.created_at, self.zone),
            iso: time_iso(record.created_at).unwrap_or_default(),
        }
    }

    async fn latest_incidents(&self) -> Result<BTreeMap<i64, LastIncident>, ApiProblem> {
        let codec = self.state.cursor_codec()?;
        let actor = self.actor.incident_actor();
        let mut next = None;
        let mut incidents = BTreeMap::new();
        loop {
            let records = self.repos.incidents.admin_latest_published(
                &self.actor.scope(),
                &actor.authority,
                AdminPagination { codec: &codec, size: PageSize::new(Some(100))?, cursor: next.as_deref() },
            ).await?;
            incidents.extend(records.items.into_iter().map(|record| (record.page_id, self.incident(record))));
            next = records.next_cursor;
            if next.is_none() {
                return Ok(incidents);
            }
        }
    }

    pub async fn list(&self, notice: Option<Notice>) -> Result<Response, ApiProblem> {
        let pages = self.repos.pages.list(&self.actor.scope()).await.map_err(resource_problem)?;
        let mut incidents = if pages.is_empty() { BTreeMap::new() } else { self.latest_incidents().await? };
        let rows: Vec<_> = pages.iter().map(|page| self.row(page, incidents.remove(&page.id))).collect();
        let count = self.locale.format_count(rows.len() as u64);
        let count_label = self.locale.text(if rows.len() == 1 { "pages.count.one" } else { "pages.count.many" });
        self.render(self.locale.text("nav.pages"), true, StatusCode::OK, |shell| ListTemplate {
            shell, rows, count, count_label, notice, can_write: self.can_write, new_url: self.new_path(),
        }.render())
    }

    fn row<'p>(&self, page: &'p Page, incident: Option<LastIncident>) -> Row<'p> {
        let fields = &page.fields;
        let path = self.repos.page_path_url(page);
        Row {
            name: if fields.title.trim().is_empty() { &fields.slug } else { &fields.title },
            locale: self.locale.text(match fields.locale {
                PageLocale::En => "pages.language.en",
                PageLocale::Fr => "pages.language.fr",
            }),
            visibility: self.locale.text(match fields.visibility {
                Visibility::Public => "pages.visibility.public",
                Visibility::Unlisted => "pages.visibility.unlisted",
            }),
            edit: self.edit_path(page.id),
            published: page.lifecycle == Lifecycle::Published,
            public: self.repos.published_page_url(page).map(PublicLink::new),
            future_path: path.path().into(),
            components: StatusFeature::PageLayout.is_available(self.state).then(|| paths::page_components(self.slug, page.id)),
            incidents: StatusFeature::Incidents.is_available(self.state).then(|| format!("{}?page={}", paths::incidents(self.slug), page.id)),
            incident,
        }
    }

    pub fn form_error(&self, mut editor: Editor<'_>, error: Error) -> Result<Response, ApiProblem> {
        let Error::Validation(errors) = error else { return Err(resource_problem(error)); };
        editor.errors = errors;
        self.editor(editor, StatusCode::UNPROCESSABLE_ENTITY)
    }

    pub fn editor(&self, editor: Editor<'_>, status: StatusCode) -> Result<Response, ApiProblem> {
        let row = editor.page.map(|page| self.row(page, None));
        let title = row.as_ref().map_or_else(|| self.locale.text("pages.create.title"), |row| row.name);
        let form_url = row.as_ref().map_or_else(|| self.new_path(), |row| row.edit.clone());
        let action_root = editor.page.map(|page| format!("{}/{}", self.root, page.id)).unwrap_or_default();
        let preview = Preview::new(&editor, &action_root);
        let mut links = editor.fields.links();
        if self.can_write && links.is_empty() {
            links.push(FooterLink { label: String::new(), url: String::new() });
        }
        self.render(title, false, status, |shell| EditorTemplate {
            shell,
            root: &self.root,
            editor: &editor,
            row,
            can_write: self.can_write,
            form_url,
            action_root,
            preview,
            links,
        }.render())
    }

    fn render(
        &self,
        title: &str,
        at_root: bool,
        status: StatusCode,
        template: impl FnOnce(AppShell<'_>) -> askama::Result<String>,
    ) -> Result<Response, ApiProblem> {
        let actor = self.actor.actor();
        let org = actor.organisation();
        let home = format!("/app/o/{}", org.slug);
        let navigation = StatusNavigation::new(self.state, actor, self.locale, Some(StatusSection::Pages));
        let mut breadcrumbs = vec![
            NavigationLink { href: &home, label: &org.name, current: false },
            NavigationLink { href: &self.root, label: self.locale.text("nav.pages"), current: at_root },
        ];
        if !at_root {
            breadcrumbs.push(NavigationLink { href: "", label: title, current: true });
        }
        let identity = REGISTERED_FEATURES.contains(&"identity");
        let body = template(AppShell {
            page: Shell { locale: self.locale, title, home_href: &home, csrf_token: Some(self.actor.csrf_token().expose()) },
            navigation: &navigation,
            breadcrumbs: &breadcrumbs,
            account: identity.then(|| NavigationLink { href: "/app/account", label: self.locale.text("identity.account"), current: false }),
            sign_out: identity.then_some("/app/sign-out"),
        }).map_err(|_| ApiProblem::internal())?;
        Ok((status, Html(body)).into_response())
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Notice {
    Created,
    Saved,
    Published,
    Unpublished,
    Deleted,
    ImageSaved,
    ImageRemoved,
}

impl Notice {
    fn key(self) -> &'static str {
        match self {
            Self::Created => "pages.notice.created",
            Self::Saved => "pages.notice.saved",
            Self::Published => "pages.notice.published",
            Self::Unpublished => "pages.notice.unpublished",
            Self::Deleted => "pages.notice.deleted",
            Self::ImageSaved => "pages.notice.image_saved",
            Self::ImageRemoved => "pages.notice.image_removed",
        }
    }
}

struct PublicLink {
    url: Url,
    label: String,
}

impl PublicLink {
    fn new(url: Url) -> Self {
        let label = url[url::Position::BeforeHost..].trim_end_matches('/').to_owned();
        Self { url, label }
    }
}

struct LastIncident {
    name: String,
    href: Option<String>,
    state: &'static str,
    date: Option<String>,
    iso: String,
}

struct Row<'a> {
    name: &'a str,
    locale: &'static str,
    visibility: &'static str,
    edit: String,
    published: bool,
    public: Option<PublicLink>,
    future_path: String,
    components: Option<String>,
    incidents: Option<String>,
    incident: Option<LastIncident>,
}

#[derive(Template)]
#[template(path = "admin/pages/list.html")]
struct ListTemplate<'a> {
    shell: AppShell<'a>,
    rows: Vec<Row<'a>>,
    count: String,
    count_label: &'static str,
    notice: Option<Notice>,
    can_write: bool,
    new_url: String,
}

pub(super) struct Editor<'a> {
    page: Option<&'a Page>,
    pub fields: Fields,
    pub notice: Option<Notice>,
    pub focus: Option<String>,
    errors: Vec<FieldError>,
}

impl<'a> Editor<'a> {
    pub fn with_fields(page: Option<&'a Page>, fields: Fields) -> Self {
        Self { page, fields, notice: None, focus: None, errors: Vec::new() }
    }

    pub fn new(fields: Fields) -> Self {
        Self::with_fields(None, fields)
    }

    pub fn existing(page: &'a Page) -> Self {
        Self::with_fields(Some(page), Fields::from_page(&page.fields))
    }

    fn has_error(&self, field: &str) -> bool {
        self.errors.iter().any(|error| error.field == field)
    }

    fn should_focus_row(&self, index: &usize) -> bool {
        self.should_focus(&format!("footer-label-{index}"))
    }

    fn should_focus(&self, id: &str) -> bool {
        self.focus.as_deref() == Some(id)
    }
}

struct Preview<'a> {
    logo: Option<String>,
    favicon: Option<String>,
    color: &'a str,
}

impl<'a> Preview<'a> {
    fn new(editor: &'a Editor<'_>, action_root: &str) -> Self {
        let image = |kind: BrandingKind, hash: Option<&String>, legacy: Option<&String>| {
            hash.map(|hash| format!("{action_root}/{}", kind.asset_path(hash)))
                .or_else(|| legacy.filter(|path| is_asset_path(path)).cloned())
        };
        let (logo, favicon) = editor.page.map_or((None, None), |page| {
            (
                image(
                    BrandingKind::Logo,
                    page.branding.logo.as_ref(),
                    page.fields.logo_url.as_ref(),
                ),
                image(
                    BrandingKind::Favicon,
                    page.branding.favicon.as_ref(),
                    page.fields.favicon_url.as_ref(),
                ),
            )
        });
        let fields = &editor.fields;
        let color = fields
            .accent_color
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .map_or("#28664d", |_| &fields.accent_color);
        Self { logo, favicon, color }
    }
}

#[derive(Template)]
#[template(path = "admin/pages/editor.html")]
struct EditorTemplate<'a> {
    shell: AppShell<'a>,
    root: &'a str,
    editor: &'a Editor<'a>,
    row: Option<Row<'a>>,
    can_write: bool,
    form_url: String,
    action_root: String,
    preview: Preview<'a>,
    links: Vec<FooterLink>,
}

impl EditorTemplate<'_> {
    fn error_field(&self, error: &FieldError) -> Option<&'static str> {
        match error.field {
            "title" | "slug" | "visibility" | "locale" | "logo" | "favicon" | "accent_color" | "bar_style" | "layout" | "theme" => {
                Some(error.field)
            }
            "footer_links" => Some("footer-label-0"),
            _ => None,
        }
    }

    fn choice_text(&self, field: &str, value: &str) -> String {
        self.shell.page.text(&format!("pages.{field}.{value}")).to_owned()
    }

    fn error_text(&self, error: &FieldError) -> &str {
        let key = match (error.field, error.code) {
            ("slug", "taken") => "pages.error.slug_taken",
            ("slug", _) => "pages.error.slug",
            ("title", _) => "pages.error.title",
            ("visibility", _) => "pages.error.visibility",
            ("locale", _) => "pages.error.locale",
            ("logo", "too_large") => "pages.error.logo_size",
            ("favicon", "too_large") => "pages.error.favicon_size",
            ("logo" | "favicon", "image_dimensions") => "pages.error.image_dimensions",
            ("logo" | "favicon", _) => "pages.error.image_format",
            ("accent_color", _) => "pages.error.accent",
            ("bar_style", _) => "pages.error.bar_style",
            ("layout", _) => "pages.error.layout_style",
            ("theme", _) => "pages.error.theme",
            ("footer_links", _) => "pages.error.links",
            ("component.name" | "group.name", _) => "pages.error.layout",
            (crate::store::quotas::FIELD, _) => "pages.error.quota",
            _ => "status_admin.error.validation_failed",
        };
        self.shell.page.text(key)
    }
}
