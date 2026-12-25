//! Shared browser contracts for managing status pages and communications.

use super::contract::{Membership, Organisation};
use super::{time_iso, AdminState, Locale, NavigationLink, Zone, REGISTERED_FEATURES};
use crate::crypto::Secret;
use crate::error::Error;
use crate::http::admin::{Actor, ActorId, ApiProblem, BrowserForm, OpenApiOperation, OrgRequest, Permission};
use crate::phase3::Phase3;
use crate::store::incidents::{self, IncidentRepo};
use crate::store::pages::{page_address, AuditActor, Lifecycle, Page, PageRepo};
use crate::store::OrgScope;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;
use url::Url;

/// Browser-only feature modules can re-export this for build.rs registration.
pub fn openapi() -> Vec<OpenApiOperation> {
    Vec::new()
}

/// A machine-readable instant paired with its label in the selected time zone.
pub(crate) struct DisplayDate {
    pub iso: String,
    pub label: String,
}

impl DisplayDate {
    pub(crate) fn new(locale: Locale, zone: Zone, instant: i64) -> Option<Self> {
        Some(Self {
            iso: time_iso(instant)?,
            label: locale.format_datetime(instant, zone)?,
        })
    }
}

#[derive(Clone)]
pub struct StatusAdmin {
    pub pages: PageRepo,
    pub incidents: IncidentRepo,
    path_origin: Url,
}

impl StatusAdmin {
    pub(super) fn from_phase3(phase3: &Phase3) -> Self {
        Self {
            pages: phase3.pages.clone(),
            incidents: phase3.incidents.clone(),
            path_origin: phase3.public.page_origin().clone(),
        }
    }

    /// Build the path-based public address from a scoped repository record.
    /// For an unpublished page use this address as text in the editor.
    pub fn page_path_url(&self, page: &Page) -> Url {
        page_address(&self.path_origin, &page.fields.slug)
    }

    pub fn published_page_url(&self, page: &Page) -> Option<Url> {
        (page.lifecycle == Lifecycle::Published).then(|| self.page_path_url(page))
    }
}

/// Absolute Axum route patterns and matching link builders. Use the slug
/// from the resolved organisation, and IDs from scoped repository records.
pub mod paths {
    pub const PAGES: &str = "/app/o/{slug}/pages";
    pub const PAGE_EDIT: &str = "/app/o/{slug}/pages/{page}/edit";
    pub const PAGE_COMPONENTS: &str = "/app/o/{slug}/pages/{page}/components";
    pub const INCIDENTS: &str = "/app/o/{slug}/incidents";
    pub const INCIDENT: &str = "/app/o/{slug}/incidents/{id}";
    pub const INCIDENT_TEMPLATES: &str = "/app/o/{slug}/incident-templates";
    pub const MAINTENANCE_ANNOUNCEMENTS: &str = "/app/o/{slug}/maintenances/{id}/announcements";

    pub fn pages(slug: &str) -> String {
        PAGES.replace("{slug}", slug)
    }

    pub fn page_edit(slug: &str, page: i64) -> String {
        PAGE_EDIT.replace("{page}", &page.to_string()).replace("{slug}", slug)
    }

    pub fn page_components(slug: &str, page: i64) -> String {
        PAGE_COMPONENTS
            .replace("{page}", &page.to_string())
            .replace("{slug}", slug)
    }

    pub fn incidents(slug: &str) -> String {
        INCIDENTS.replace("{slug}", slug)
    }

    pub fn incident(slug: &str, id: i64) -> String {
        INCIDENT.replace("{id}", &id.to_string()).replace("{slug}", slug)
    }

    pub fn incident_templates(slug: &str) -> String {
        INCIDENT_TEMPLATES.replace("{slug}", slug)
    }

    pub fn maintenance_announcements(slug: &str, id: i64) -> String {
        MAINTENANCE_ANNOUNCEMENTS
            .replace("{id}", &id.to_string())
            .replace("{slug}", slug)
    }
}

#[derive(Clone, Copy)]
pub enum StatusFeature {
    Pages,
    PageLayout,
    Incidents,
    MaintenanceAnnouncements,
}

impl StatusFeature {
    fn name(self) -> &'static str {
        match self {
            Self::Pages => "pages",
            Self::PageLayout => "page_layout",
            Self::Incidents => "incidents",
            Self::MaintenanceAnnouncements => "maintenance_announcements",
        }
    }

    pub fn is_available(self, state: &AdminState) -> bool {
        REGISTERED_FEATURES.contains(&self.name()) && state.status_admin().is_ok()
    }
}

fn communication_entries(state: &AdminState, slug: &str) -> [(String, &'static str, bool, StatusSection); 2] {
    [
        (
            paths::pages(slug),
            "nav.pages",
            StatusFeature::Pages.is_available(state),
            StatusSection::Pages,
        ),
        (
            paths::incidents(slug),
            "nav.incidents",
            StatusFeature::Incidents.is_available(state),
            StatusSection::Incidents,
        ),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StatusSection {
    Monitors,
    Pages,
    Incidents,
    Maintenance,
    Notifications,
    Collectors,
    Members,
    Roles,
    Tokens,
    Settings,
    Audit,
    PlatformUsers,
    PlatformGroups,
    PlatformSettings,
    PlatformCollectors,
    PlatformUpdates,
}

/// Sidebar links shared by organisation, account, and platform screens.
pub struct StatusNavigation {
    organisation: Option<String>,
    entries: Vec<(String, &'static str, bool)>,
    platform: Vec<NavigationLink<'static>>,
}

impl StatusNavigation {
    pub fn new(state: &AdminState, actor: &Actor, locale: Locale, current: Option<StatusSection>) -> Self {
        Self::build(
            state,
            Some((actor.organisation(), |permission| actor.allows(permission))),
            actor.session().is_some_and(|identity| identity.platform_admin),
            locale,
            current,
        )
    }

    pub(crate) fn for_account(
        state: &AdminState,
        membership: Option<&Membership>,
        platform_admin: bool,
        locale: Locale,
        current: Option<StatusSection>,
    ) -> Self {
        Self::build(
            state,
            membership.map(|member| {
                (&member.organisation, move |permission| {
                    member.permissions.contains(permission)
                })
            }),
            platform_admin,
            locale,
            current,
        )
    }

    fn build(
        state: &AdminState,
        context: Option<(&Organisation, impl Fn(Permission) -> bool)>,
        platform_admin: bool,
        locale: Locale,
        current: Option<StatusSection>,
    ) -> Self {
        let installed = |name| REGISTERED_FEATURES.contains(&name);
        let collectors = installed("collectors") && state.collectors.is_available();
        let organisation = installed("access").then(|| {
            context
                .as_ref()
                .map_or_else(|| locale.text("access.choose").to_owned(), |(org, _)| org.name.clone())
        });
        let entries = if let Some((org, allows)) = context.filter(|(_, allows)| allows(Permission::Read)) {
            let slug = &org.slug;
            let scoped = |path| format!("/app/o/{slug}/{path}");
            let [pages, incidents] = communication_entries(state, slug);
            [
                (
                    scoped("monitors"),
                    "nav.monitors",
                    installed("monitors"),
                    StatusSection::Monitors,
                ),
                pages,
                incidents,
                (
                    scoped("maintenances"),
                    "nav.maintenance",
                    installed("maintenance"),
                    StatusSection::Maintenance,
                ),
                (
                    scoped("notifications"),
                    "nav.notifications",
                    installed("channels"),
                    StatusSection::Notifications,
                ),
                (
                    scoped("collectors"),
                    "nav.collectors",
                    collectors,
                    StatusSection::Collectors,
                ),
                (
                    scoped("members"),
                    "nav.members",
                    installed("access") && allows(Permission::ManageMembers),
                    StatusSection::Members,
                ),
                (
                    scoped("roles"),
                    "access.roles.title",
                    installed("access") && allows(Permission::ManageRoles),
                    StatusSection::Roles,
                ),
                (
                    scoped("tokens"),
                    "nav.tokens",
                    installed("access") && (allows(Permission::ReadTokens) || allows(Permission::IssueTokens)),
                    StatusSection::Tokens,
                ),
                (
                    scoped("settings"),
                    "nav.settings",
                    installed("access") && allows(Permission::ManageOrganisation),
                    StatusSection::Settings,
                ),
                (
                    scoped("audit"),
                    "nav.audit",
                    installed("access") && allows(Permission::ReadAudit),
                    StatusSection::Audit,
                ),
            ]
            .into_iter()
            .filter(|(_, _, available, _)| *available)
            .map(|(href, label, _, section)| (href, locale.text(label), current == Some(section)))
            .collect()
        } else {
            Vec::new()
        };
        let platform = [
            (
                "/platform/users",
                "platform.users.title",
                installed("platform"),
                StatusSection::PlatformUsers,
            ),
            (
                "/platform/groups",
                "platform.groups.title",
                installed("platform"),
                StatusSection::PlatformGroups,
            ),
            (
                "/platform/settings",
                "nav.platform_settings",
                installed("platform") && state.platform_settings_available,
                StatusSection::PlatformSettings,
            ),
            (
                "/platform/collectors",
                "nav.platform_collectors",
                collectors,
                StatusSection::PlatformCollectors,
            ),
            (
                "/app/platform/updates",
                "nav.platform_updates",
                installed("updates") && state.updates.is_some(),
                StatusSection::PlatformUpdates,
            ),
        ]
        .into_iter()
        .filter(|(_, _, available, _)| platform_admin && *available)
        .map(|(href, label, _, section)| NavigationLink {
            href,
            label: locale.text(label),
            current: current == Some(section),
        })
        .collect();
        Self {
            organisation,
            entries,
            platform,
        }
    }

    pub fn organisation(&self) -> Option<&str> {
        self.organisation.as_deref()
    }

    pub fn links(&self) -> Vec<NavigationLink<'_>> {
        self.entries
            .iter()
            .map(|(href, label, current)| NavigationLink {
                href,
                label,
                current: *current,
            })
            .collect()
    }

    pub fn platform_links(&self) -> &[NavigationLink<'_>] {
        &self.platform
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.platform.is_empty()
    }
}

/// Use the same response for missing, foreign and wrong-parent resources.
/// Resolve all submitted references before checking write permission.
pub fn resource_problem(error: Error) -> ApiProblem {
    match error {
        incidents::FORBIDDEN => ApiProblem::forbidden(),
        incidents::KEY_CONFLICT => ApiProblem::conflict("idempotency_conflict"),
        error => error.into(),
    }
}

/// A live organisation session. Extraction from request parts only grants
/// read authority to the incident repository, even on an unsafe method.
pub struct StatusActor {
    actor: Actor,
    account_id: i64,
    csrf: Secret,
    csrf_verified: bool,
}

impl StatusActor {
    pub(crate) async fn from_multipart(
        request: Request,
        state: &AdminState,
    ) -> Result<(Self, axum::extract::Multipart), ApiProblem> {
        let (guard, multipart) = OrgRequest::multipart(request, state).await?;
        let mut actor = Self::from_session(guard)?;
        actor.csrf_verified = true;
        Ok((actor, multipart))
    }

    fn from_session(request: OrgRequest) -> Result<Self, ApiProblem> {
        let actor = request.actor();
        let (ActorId::Account(account_id), Some(csrf)) = (actor.id(), request.csrf_token()) else {
            return Err(ApiProblem::forbidden());
        };
        actor.require(Permission::Read)?;
        Ok(Self {
            actor: actor.clone(),
            account_id,
            csrf,
            csrf_verified: false,
        })
    }

    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    pub fn scope(&self) -> OrgScope {
        self.actor.scope()
    }

    pub fn csrf_token(&self) -> &Secret {
        &self.csrf
    }

    /// Obtain the write identity after resolving all scoped references.
    pub fn page_audit_actor(&self) -> Result<AuditActor, ApiProblem> {
        self.actor.require(Permission::ManagePages)?;
        if !self.csrf_verified {
            return Err(ApiProblem::forbidden());
        }
        Ok(AuditActor::Account(self.account_id))
    }

    pub fn incident_actor(&self) -> incidents::Actor {
        incidents::Actor {
            id: format!("account:{}", self.account_id),
            authority: incidents::Authority::Session {
                can_edit: self.actor.allows(Permission::ManageIncidents),
                csrf_verified: self.csrf_verified,
            },
        }
    }
}

impl FromRequestParts<AdminState> for StatusActor {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        Self::from_session(OrgRequest::from_request_parts(parts, state).await?)
    }
}

/// A browser session on a JSON route. `OrgRequest` has already checked the
/// origin and the CSRF header of an unsafe method, so writes are granted there.
pub struct StatusSession(pub StatusActor);

impl FromRequestParts<AdminState> for StatusSession {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        let verified = !parts.method.is_safe();
        let mut actor = StatusActor::from_request_parts(parts, state).await?;
        actor.csrf_verified = verified;
        Ok(Self(actor))
    }
}

/// Use as the last extractor on every status administration POST, including
/// previews. Do resource lookups from the handler after this extractor succeeds.
pub struct StatusForm<T> {
    pub actor: StatusActor,
    pub form: T,
}

impl<T: DeserializeOwned> FromRequest<AdminState> for StatusForm<T> {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self, ApiProblem> {
        let BrowserForm { guard, form } = BrowserForm::<OrgRequest, T>::from_request(request, state).await?;
        let mut actor = StatusActor::from_session(guard)?;
        actor.csrf_verified = true;
        Ok(Self { actor, form })
    }
}
