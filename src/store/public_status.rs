//! SQLite adapter for the public publication gate and projections.

use crate::clock::{self, DAY};
use crate::engine::{
    stats::{Bucket, Stats},
    Status,
};
use crate::error::{Error, FieldError, Result};
use crate::public_extras::automatic_mark;
use crate::public_json::{self as wire, history, policy, PagePublication, PublicProjection};
use crate::store::{collectors::remote_observation_in, incidents, pages, OrgScope, Store};
use crate::supplier_status::{SupplierRead, SupplierStatus};
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http::uri::Authority;
use incidents::{
    EventCursor, IncidentQuery, IncidentRepo, PublishedIncident, PublishedMaintenance, ReportFields, Window,
};
use policy::{Cadence, Observation, Sample};
use rusqlite::{params, Connection, OptionalExtension, Params, Row, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use url::Url;
use wire::{ComponentStatus as State, EventStatus, Indicator};

const PAGE_SELECT: &str = "SELECT p.org_id, p.id, p.public_id, p.slug, p.revision, p.visibility = 'unlisted', p.locale, (SELECT value FROM setting WHERE key = 'snapshot_epoch')
    FROM status_page AS p JOIN organization AS o ON o.id = p.org_id
    WHERE p.lifecycle = 'published' AND o.suspended_at IS NULL";
const MONITOR_SELECT: &str = "SELECT m.id, m.active, m.kind = 'group', m.interval, m.retry_interval, m.timeout,
        CASE WHEN l.kind = 'agent' THEN l.id END, m.assignment_generation
    FROM monitor AS m JOIN location AS l ON l.id = m.location_id AND (l.org_id IS NULL OR l.org_id = m.org_id)";
const PAGE_SIZE: usize = 20;
const MAX_FEED_UPDATES: u16 = 100;
const MAX_MONITOR_GROUP_DEPTH: u8 = 5;
const END_OF_RFC3339_RANGE: i64 = 253_402_300_800;
const HOUR: i64 = 3_600;
const CHART_HOURS: usize = 7 * 24;
const CHART_DAYS: usize = 90;

pub struct HostBinding {
    pub origin: Url,
    pub page_public_id: String,
}

/// The trusted operator/host registry. Resolve only currently active bindings
/// and use the provided read snapshot when backed by SQLite.
pub trait HostBindings: Send + Sync {
    fn active_binding(&self, tx: &Transaction<'_>, host: &str) -> Result<Option<HostBinding>>;
}

/// An opaque grant for one public page, authority and publication revision.
#[derive(Clone, PartialEq, Eq)]
pub struct PublishedPage {
    scope: OrgScope,
    id: i64,
    public_id: String,
    slug: String,
    revision: i64,
    unlisted: bool,
    locale: pages::Locale,
    snapshot_epoch: String,
    canonical_url: String,
    host: String,
    requested_slug: Option<String>,
    on_shell: bool,
    data_url: String,
}

impl PublishedPage {
    pub(crate) fn scope(&self) -> OrgScope {
        self.scope
    }

    pub(crate) fn id(&self) -> i64 {
        self.id
    }

    /// The page's URL on the public origin, which serves its data and feeds.
    pub(crate) fn data_url(&self) -> &str {
        &self.data_url
    }

    /// Where the page's HTML lives when the status page is hosted on the
    /// shell origin: the same relative path and query under its canonical URL.
    pub(crate) fn shell_location(&self, uri: &http::Uri) -> Option<String> {
        if !self.on_shell {
            return None;
        }
        let relative = uri.path().strip_prefix(&format!("/p/{}", self.slug))?;
        let mut location = format!("{}{}", self.canonical_url, relative.trim_start_matches('/'));
        if let Some(query) = uri.query() {
            location.push('?');
            location.push_str(query);
        }
        Some(location)
    }
}

impl PagePublication for PublishedPage {
    fn public_id(&self) -> &str {
        &self.public_id
    }

    fn slug(&self) -> &str {
        &self.slug
    }

    fn canonical_url(&self) -> &str {
        &self.canonical_url
    }

    fn publication_revision(&self) -> i64 {
        self.revision
    }

    fn is_unlisted(&self) -> bool {
        self.unlisted
    }
}

#[derive(Clone)]
pub struct PublicStatusRepo {
    store: Store,
    pub(crate) incidents: IncidentRepo,
    path_origin: Url,
    shell_origin: Option<Url>,
    hosts: Option<Arc<dyn HostBindings>>,
    mail: bool,
    pub(crate) suppliers: Arc<SupplierStatus>,
}

impl PublicStatusRepo {
    pub(crate) async fn branding(
        &self,
        host: &str,
        slug: Option<&str>,
        kind: pages::BrandingKind,
        hash: String,
    ) -> Result<(bool, String, Vec<u8>)> {
        let repo = self.clone();
        let (host, slug) = (host.to_owned(), slug.map(str::to_owned));
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let page = repo.resolve_in(&tx, &host, slug.as_deref())?;
                let (content_type, bytes) = pages::PageRepo::branding_in(&page.scope, &tx, page.id, kind, &hash)?;
                Ok((page.unlisted, content_type, bytes))
            })
            .await
    }

    pub fn new(store: Store, incidents: IncidentRepo, public_url: Url) -> Result<Self> {
        let path_origin = origin(public_url).ok_or(Error::Code("invalid public origin"))?;
        Ok(Self {
            store,
            incidents,
            path_origin,
            shell_origin: None,
            hosts: None,
            mail: false,
            suppliers: Arc::default(),
        })
    }

    /// Publish path-based page links on `shell_origin`, which hosts the page
    /// files, while requests keep arriving on the public origin.
    pub fn with_shell_origin(mut self, shell_origin: Option<Url>) -> Result<Self> {
        self.shell_origin = shell_origin
            .map(|url| origin(url).ok_or(Error::Code("invalid shell origin")))
            .transpose()?;
        Ok(self)
    }

    pub(crate) fn with_mail(mut self, mail: bool) -> Self {
        self.mail = mail;
        self
    }

    pub fn with_host_bindings(mut self, hosts: Arc<dyn HostBindings>) -> Self {
        self.hosts = Some(hosts);
        self
    }

    /// The origin of path-based page links.
    pub(crate) fn page_origin(&self) -> &Url {
        self.shell_origin.as_ref().unwrap_or(&self.path_origin)
    }

    /// The supplier addresses that each organisation shows.
    pub(crate) async fn supplier_urls(&self) -> Result<BTreeMap<i64, Vec<String>>> {
        self.store
            .read(|conn| {
                let shown = rows(
                    conn,
                    "SELECT DISTINCT c.org_id, c.supplier_url FROM page_component AS c
                     JOIN status_page AS p ON (p.org_id, p.id) = (c.org_id, c.page_id)
                     JOIN organization AS o ON o.id = c.org_id
                     WHERE o.suspended_at IS NULL AND p.lifecycle = 'published'
                       AND c.published = 1 AND c.supplier_url IS NOT NULL",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let mut addresses = BTreeMap::<i64, Vec<String>>::new();
                for (org_id, url) in shown {
                    addresses.entry(org_id).or_default().push(url);
                }
                Ok(addresses)
            })
            .await
    }

    fn supplier_reads(&self, layout: &pages::PublishedLayout) -> HashMap<String, Option<Arc<SupplierRead>>> {
        let mut reads = HashMap::new();
        for supplier in layout
            .components
            .iter()
            .filter_map(|entry| entry.component.fields.supplier.as_ref())
        {
            reads
                .entry(supplier.url.clone())
                .or_insert_with(|| self.suppliers.cached(&supplier.url));
        }
        reads
    }

    fn resolve_in(&self, tx: &Transaction<'_>, host: &str, slug: Option<&str>) -> Result<PublishedPage> {
        let authority = host.parse::<Authority>().map_err(|_| Error::NotFound)?;
        if host.len() > 260
            || host.contains('@')
            || (authority.host() != host && authority.port().is_none())
            || slug.is_some_and(|slug| !public_id(slug))
        {
            return Err(Error::NotFound);
        }

        let (condition, key, canonical_origin) = if matches_authority(&self.path_origin, &authority) {
            ("p.slug", slug.ok_or(Error::NotFound)?.to_owned(), None)
        } else {
            let hosts = self.hosts.as_ref().ok_or(Error::NotFound)?;
            let binding = hosts.active_binding(tx, &host.to_ascii_lowercase())?;
            let binding = match binding {
                None if authority.port().is_some() => {
                    hosts.active_binding(tx, &authority.host().to_ascii_lowercase())?
                }
                binding => binding,
            }
            .ok_or(Error::NotFound)?;
            let canonical_origin = origin(binding.origin)
                .filter(|url| matches_authority(url, &authority))
                .ok_or(Error::NotFound)?;
            ("p.public_id", binding.page_public_id, Some(canonical_origin))
        };
        let mut page = tx
            .query_row(&format!("{PAGE_SELECT} AND {condition} = ?1"), [key], |row| {
                Ok(PublishedPage {
                    scope: OrgScope { org_id: row.get(0)? },
                    id: row.get(1)?,
                    public_id: row.get(2)?,
                    slug: row.get(3)?,
                    revision: row.get(4)?,
                    unlisted: row.get(5)?,
                    locale: match row.get_ref(6)?.as_str()? {
                        "en" => pages::Locale::En,
                        "fr" => pages::Locale::Fr,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    },
                    snapshot_epoch: row.get(7)?,
                    canonical_url: String::new(),
                    host: host.to_ascii_lowercase(),
                    requested_slug: slug.map(str::to_owned),
                    on_shell: false,
                    data_url: String::new(),
                })
            })
            .optional()?
            .ok_or(Error::NotFound)?;
        if slug.is_some_and(|slug| slug != page.slug) {
            return Err(Error::NotFound);
        }
        page.on_shell = canonical_origin.is_none() && self.shell_origin.is_some();
        let path_url = |origin: &Url| {
            let mut url = origin.clone();
            url.set_path(&format!("/p/{}/", page.slug));
            String::from(url)
        };
        (page.canonical_url, page.data_url) = match canonical_origin {
            Some(url) => (url.to_string(), url.into()),
            None => (path_url(self.page_origin()), path_url(&self.path_origin)),
        };
        Ok(page)
    }

    fn takes_email(&self, tx: &Transaction<'_>, page: &PublishedPage) -> Result<bool> {
        Ok(self.mail && pages::email_enabled_in(&page.scope, tx, page.id)?)
    }

    /// The page a visitor writes to, checked in the transaction that serves the request.
    pub(crate) fn page_for_visitor(
        &self,
        tx: &Transaction<'_>,
        host: &str,
        slug: Option<&str>,
    ) -> Result<PublishedPage> {
        self.resolve_in(tx, host, slug)
    }

    /// A page at the address its visitors know: its own domain when it has one.
    pub(crate) fn page_at_its_address(
        &self,
        tx: &Transaction<'_>,
        scope: &OrgScope,
        page_id: i64,
    ) -> Result<PublishedPage> {
        let (slug, domain): (String, Option<String>) = tx
            .query_row(
                "SELECT slug, (SELECT hostname FROM page_domain AS d
                               WHERE d.org_id = p.org_id AND d.page_id = p.id AND d.active = 1
                               ORDER BY d.activated_at, d.id LIMIT 1)
                 FROM status_page AS p WHERE p.org_id = ?1 AND p.id = ?2",
                params![scope.org_id, page_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        match domain.filter(|_| self.hosts.is_some()) {
            Some(domain) => self.resolve_in(tx, &domain, None),
            None => self.resolve_in(tx, self.path_authority(), Some(&slug)),
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        page: &PublishedPage,
        now: i64,
        project: impl FnOnce(View<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let repo = self.clone();
        let expected = page.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let current = repo.resolve_in(&tx, &expected.host, expected.requested_slug.as_deref())?;
                if current != expected {
                    return Err(Error::NotFound);
                }
                if !(0..END_OF_RFC3339_RANGE).contains(&now) {
                    return Err(Error::Code("invalid public projection time"));
                }
                let layout = pages::PageRepo::published_layout_in(&current.scope, &tx, current.id)?;
                project(View {
                    conn: &tx,
                    page: &current,
                    supplier_reads: repo.supplier_reads(&layout),
                    layout,
                    incidents: &repo.incidents,
                    email_subscriptions: repo.takes_email(&tx, &current)?,
                    browser_subscriptions: current.canonical_url.starts_with("https://")
                        && pages::subscription_enabled_in(&current.scope, &tx, current.id, "browser")?,
                    now,
                })
            })
            .await
    }
}

#[async_trait]
impl PublicProjection for PublicStatusRepo {
    type Page = PublishedPage;

    async fn resolve_page(&self, host: &str, slug: Option<&str>) -> Result<PublishedPage> {
        let (host, slug) = (host.to_owned(), slug.map(str::to_owned));
        let repo = self.clone();
        self.store
            .read(move |conn| repo.resolve_in(&conn.unchecked_transaction()?, &host, slug.as_deref()))
            .await
    }

    async fn summary(&self, page: &PublishedPage, now: i64) -> Result<wire::Summary> {
        self.read(page, now, |view| view.summary(view.components()?)).await
    }

    async fn history(&self, page: &PublishedPage, now: i64) -> Result<wire::History> {
        self.read(page, now, |view| view.history()).await
    }

    async fn response_times(&self, page: &PublishedPage, now: i64) -> Result<wire::ResponseTimes> {
        self.read(page, now, |view| view.response_times()?.ok_or(Error::NotFound))
            .await
    }

    async fn incident_list(
        &self,
        page: &PublishedPage,
        now: i64,
        month: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<wire::IncidentList> {
        let (month, cursor) = (month.map(str::to_owned), cursor.map(str::to_owned));
        self.read(page, now, move |view| {
            view.archive(&view.components()?, month.as_deref(), cursor.as_deref())
        })
        .await
    }

    async fn incident_detail(&self, page: &PublishedPage, now: i64, event_id: &str) -> Result<wire::IncidentDetail> {
        let event_id = event_id.to_owned();
        self.read(page, now, move |view| view.incident_detail(&event_id)).await
    }

    async fn embed_state(&self, page: &PublishedPage, now: i64, component_id: &str) -> Result<wire::EmbedState> {
        let component_id = component_id.to_owned();
        self.read(page, now, move |view| view.embed_state(&component_id)).await
    }

    async fn published_updates(&self, page: &PublishedPage, now: i64, limit: u16) -> Result<Vec<wire::FeedUpdate>> {
        self.read(page, now, move |view| view.feed(limit.min(MAX_FEED_UPDATES)))
            .await
    }

    async fn snapshot_documents(&self, page: &PublishedPage, now: i64) -> Result<wire::SnapshotDocuments> {
        self.read(page, now, |view| {
            let components = view.components()?;
            let incident_list = view.archive(&components, None, None)?;
            Ok(wire::SnapshotDocuments {
                summary: view.summary(components)?,
                history: view.history()?,
                incident_list,
            })
        })
        .await
    }
}

fn origin(mut url: Url) -> Option<Url> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

fn shows_response_times(entry: &pages::PublishedComponent) -> bool {
    !entry.monitor_is_group && entry.component.fields.public_response_times == Some(true)
}

fn matches_authority(origin: &Url, authority: &Authority) -> bool {
    origin
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(authority.host()))
        && match authority.port_u16() {
            Some(port) => origin.port_or_known_default() == Some(port),
            None => origin.port().is_none(),
        }
}

pub(crate) fn public_id(value: &str) -> bool {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.len() <= 63
        && value.bytes().next().is_some_and(alphanumeric)
        && value.bytes().all(|b| alphanumeric(b) || b == b'-')
}

/// What a page shows for a monitor. An automatic message reads the same state,
/// so that it never says something else than the page.
pub(super) fn observe_in(
    conn: &Connection,
    scope: &OrgScope,
    monitor_id: i64,
    threshold: Option<u32>,
    now: i64,
) -> Result<Observation> {
    let monitors = Monitors {
        conn,
        scope: *scope,
        now,
    };
    monitors.observe(monitors.get(monitor_id)?, threshold, 0)
}

struct Monitors<'a> {
    conn: &'a Connection,
    scope: OrgScope,
    now: i64,
}

impl Monitors<'_> {
    fn get(&self, id: i64) -> Result<Monitor> {
        self.conn
            .query_row(
                &format!("{MONITOR_SELECT} WHERE m.org_id = ?1 AND m.id = ?2"),
                params![self.scope.org_id, id],
                monitor,
            )
            .optional()?
            .ok_or(Error::NotFound)
    }

    fn observe(&self, monitor: Monitor, threshold: Option<u32>, depth: u8) -> Result<Observation> {
        if !monitor.active {
            return Ok(Observation::unknown());
        }
        if monitor.collector_id.is_some() {
            return self.observe_remote(monitor, threshold);
        }
        if !monitor.group {
            let mut query = self.conn.prepare(
                "SELECT time, status, ping_ms FROM heartbeat
                 WHERE org_id = ?1 AND monitor_id = ?2 AND time <= ?3 AND assignment_generation = ?4
                 ORDER BY time DESC, rowid DESC LIMIT 1",
            )?;
            let mut beats = query.query(params![self.scope.org_id, monitor.id, self.now, monitor.generation])?;
            return Ok(match beats.next()? {
                Some(beat) => Observation::from_sample(sample(beat)?, monitor.cadence, threshold, self.now),
                None => Observation::unknown(),
            });
        }
        if depth >= MAX_MONITOR_GROUP_DEPTH {
            return Ok(Observation::unknown());
        }
        let children = rows(
            self.conn,
            &format!("{MONITOR_SELECT} WHERE m.org_id = ?1 AND m.parent = ?2 AND m.active = 1"),
            params![self.scope.org_id, monitor.id],
            self::monitor,
        )?;
        let observations = children
            .into_iter()
            .map(|child| self.observe(child, None, depth + 1))
            .collect::<Result<Vec<_>>>()?;
        Ok(Observation {
            status: policy::aggregate(observations.iter().map(|entry| entry.status)),
            time: observations.iter().filter_map(|entry| entry.time).max(),
            delayed: observations.iter().any(|entry| entry.delayed),
            response_time_ms: None,
        })
    }

    fn observe_remote(&self, monitor: Monitor, threshold: Option<u32>) -> Result<Observation> {
        let remote = match remote_observation_in(self.conn, self.scope, monitor.id) {
            Ok(remote) => remote,
            // An unavailable placement (for example a suspended collector)
            // still has a published component.
            Err(Error::NotFound) => return Ok(Observation::unknown()),
            Err(error) => return Err(error),
        };
        let freshness = remote.freshness_at(self.now);
        let time = remote.sample.map(|sample| sample.observed_at.min(self.now));
        let (Some(status), Some(sample)) = (freshness.observed, remote.sample) else {
            return Ok(Observation {
                time,
                delayed: freshness.data_delayed,
                ..Observation::unknown()
            });
        };
        // The persisted watermark supplies status even when beat retention
        // removed the corresponding latency. A replay at that timestamp is
        // history and must not supply a public latency or change the status.
        let ping_ms = self
            .conn
            .query_row(
                "SELECT ping_ms FROM heartbeat
             WHERE org_id = ?1 AND monitor_id = ?2 AND time = ?3 AND assignment_generation = ?4
               AND incident_eligible = 1 AND status = ?5
             ORDER BY rowid DESC LIMIT 1",
                params![
                    self.scope.org_id,
                    monitor.id,
                    sample.observed_at,
                    monitor.generation,
                    status as u8
                ],
                |row| row.get::<_, Option<u32>>(0),
            )
            .optional()?
            .flatten();
        Ok(Observation {
            status: policy::sample_status(
                Sample {
                    time: sample.observed_at,
                    status,
                    ping_ms,
                },
                threshold,
            ),
            time,
            delayed: freshness.data_delayed,
            response_time_ms: if freshness.current && status == Status::Up {
                ping_ms
            } else {
                None
            },
        })
    }
}

struct View<'a> {
    conn: &'a Connection,
    page: &'a PublishedPage,
    layout: pages::PublishedLayout,
    incidents: &'a IncidentRepo,
    email_subscriptions: bool,
    browser_subscriptions: bool,
    supplier_reads: HashMap<String, Option<Arc<SupplierRead>>>,
    now: i64,
}

impl View<'_> {
    fn locale(&self) -> wire::Locale {
        match self.layout.page.fields.locale {
            pages::Locale::En => wire::Locale::En,
            pages::Locale::Fr => wire::Locale::Fr,
        }
    }

    fn metadata(&self) -> wire::Page {
        let page = &self.layout.page;
        let fields = &page.fields;
        let branding_url =
            |kind: pages::BrandingKind, hash: &str| format!("{}{}", self.page.data_url(), kind.asset_path(hash));
        wire::Page {
            id: page.public_id.clone(),
            name: fields.title.clone(),
            url: self.page.canonical_url.clone(),
            description: fields.description.clone(),
            // Advance the history anchor at UTC midnight even when the page copy is unchanged.
            updated_at: clock::stamp(page.updated_at.min(self.now).max(clock::day_start(self.now))),
            time_zone: "Etc/UTC".into(),
            locale: self.locale(),
            logo_url: page
                .branding
                .logo
                .as_deref()
                .map(|hash| branding_url(pages::BrandingKind::Logo, hash))
                .or_else(|| fields.logo_url.clone()),
            favicon_url: page
                .branding
                .favicon
                .as_deref()
                .map(|hash| branding_url(pages::BrandingKind::Favicon, hash))
                .or_else(|| fields.favicon_url.clone()),
            accent_color: fields.accent_color.clone(),
            footer_links: (!fields.footer_links.is_empty()).then(|| {
                fields
                    .footer_links
                    .iter()
                    .map(|link| wire::FooterLink {
                        label: link.label.clone(),
                        url: link.url.clone(),
                    })
                    .collect()
            }),
            bar_style: fields.bar_style,
            layout: fields.layout,
            theme: fields.theme,
            powered_by: fields.powered_by,
            github_link: fields.github_link,
            email_subscriptions: self.email_subscriptions,
            browser_subscriptions: self.browser_subscriptions,
            response_times: self.layout.components.iter().any(shows_response_times),
        }
    }

    fn summary(&self, components: Vec<wire::Component>) -> Result<wire::Summary> {
        let scope = &self.page.scope;
        let page_id = self.page.id;
        let active_ids: Vec<String> = rows(
            self.conn,
            "SELECT public_id FROM incident WHERE org_id = ?1 AND page_id = ?2
             AND published_at IS NOT NULL AND resolved_at IS NULL ORDER BY created_at DESC, public_id DESC",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?;
        let incidents: Vec<_> = active_ids
            .into_iter()
            .map(|id| {
                self.incidents
                    .published_incident_in(scope, self.conn, page_id, &id)
                    .map(|event| incident(event, &components))
            })
            .collect::<Result<_>>()?;
        let maintenances = self.maintenances(Window {
            starts_at: self.now,
            ends_at: i64::MAX,
        })?;
        let active_maintenance = maintenances.iter().any(|entry| entry.window.starts_at <= self.now);
        let scheduled_maintenances = maintenances
            .into_iter()
            .map(|entry| maintenance(entry, &components))
            .collect();
        let component_indicator = components
            .iter()
            .map(|component| policy::indicator(component.status))
            .max()
            .unwrap_or(Indicator::Unknown);
        let indicator = incidents
            .iter()
            .map(|event| policy::impact_indicator(event.impact))
            .chain(active_maintenance.then_some(Indicator::Maintenance))
            .fold(component_indicator, Indicator::max);
        Ok(wire::Summary {
            page: self.metadata(),
            status: policy::overall(indicator, self.locale()),
            components,
            incidents,
            scheduled_maintenances,
        })
    }

    fn components(&self) -> Result<Vec<wire::Component>> {
        let overrides = self.overrides()?;
        let mut roots = Vec::new();
        let mut grouped: HashMap<i64, Vec<wire::Component>> = HashMap::new();
        for entry in &self.layout.components {
            let source = &entry.component;
            let (_, state) = self.component_state(source, &overrides)?;
            let group = self.display_group(source);
            let dto = wire::Component {
                id: source.public_id.clone(),
                name: source.fields.name.clone(),
                description: source.fields.description.clone(),
                status: state.status,
                group: false,
                group_id: group.map(|group| group.public_id.clone()),
                position: source.fields.position,
                updated_at: clock::stamp(state.time.unwrap_or(0).max(source.updated_at.min(self.now))),
                data_delayed: state.delayed,
                supplier: source.fields.supplier.as_ref().map(|supplier| {
                    let reading = self.supplier_reads[&supplier.url].as_deref();
                    wire::SupplierSource {
                        name: reading.map(|reading| reading.name.clone()).unwrap_or_else(|| {
                            Url::parse(&supplier.url)
                                .ok()
                                .and_then(|url| url.host_str().map(str::to_owned))
                                .unwrap_or_default()
                        }),
                        read_at: reading.map(|reading| clock::stamp(reading.read_at)),
                    }
                }),
            };
            if let Some(group) = group {
                grouped.entry(group.id).or_default().push(dto);
            } else {
                roots.push((dto, Vec::new()));
            }
        }
        for group in &self.layout.groups {
            let members = grouped.remove(&group.id).unwrap_or_default();
            let group_time = clock::stamp(group.updated_at.min(self.now));
            let updated_at = members
                .iter()
                .map(|member| &member.updated_at)
                .chain(std::iter::once(&group_time))
                .max()
                .expect("group time")
                .clone();
            roots.push((
                wire::Component {
                    id: group.public_id.clone(),
                    name: group.fields.name.clone(),
                    description: group.fields.description.clone(),
                    status: policy::aggregate(members.iter().map(|member| member.status)),
                    group: true,
                    group_id: None,
                    position: group.fields.position,
                    updated_at,
                    data_delayed: members.iter().any(|entry| entry.data_delayed),
                    supplier: None,
                },
                members,
            ));
        }
        roots.sort_by(|(left, _), (right, _)| (left.position, &left.id).cmp(&(right.position, &right.id)));
        Ok(roots
            .into_iter()
            .flat_map(|(root, members)| std::iter::once(root).chain(members))
            .collect())
    }

    fn display_group(&self, component: &pages::Component) -> Option<&pages::PageGroup> {
        component
            .fields
            .group_id
            .and_then(|id| self.layout.groups.iter().find(|group| group.id == id))
    }

    fn overrides(&self) -> Result<HashMap<i64, State>> {
        let mut overrides = HashMap::new();
        for entry in self
            .incidents
            .active_overrides_in(&self.page.scope, self.conn, self.page.id)?
        {
            overrides
                .entry(entry.component_id)
                .or_insert_with(|| incident_state(entry.state));
        }
        Ok(overrides)
    }

    fn component_state(
        &self,
        component: &pages::Component,
        overrides: &HashMap<i64, State>,
    ) -> Result<(Option<Monitor>, Observation)> {
        let monitors = self.monitors();
        let monitor = component.fields.monitor_id.map(|id| monitors.get(id)).transpose()?;
        let mut state = if let Some(monitor) = monitor {
            monitors.observe(monitor, component.fields.latency_threshold_ms, 0)?
        } else if let Some(supplier) = &component.fields.supplier {
            let Some(reading) = self.supplier_reads[&supplier.url].as_deref() else {
                return Ok((None, Observation::unknown()));
            };
            let mut state = Observation {
                time: Some(reading.read_at.min(self.now)),
                ..Observation::unknown()
            };
            let Some(selected) = reading
                .components
                .iter()
                .find(|entry| entry.id == supplier.component_id)
            else {
                return Ok((None, state));
            };
            state.status = selected.status;
            if state.status == State::Unknown {
                return Ok((None, state));
            }
            state
        } else {
            return Err(Error::Code("missing component source"));
        };
        if let Some(override_state) = component
            .operator_override
            .map(operator_state)
            .or_else(|| overrides.get(&component.id).copied())
        {
            state.status = override_state;
        }
        Ok((monitor, state))
    }

    fn monitors(&self) -> Monitors<'_> {
        Monitors {
            conn: self.conn,
            scope: self.page.scope,
            now: self.now,
        }
    }

    fn embed_state(&self, id: &str) -> Result<wire::EmbedState> {
        if let Some(entry) = self
            .layout
            .components
            .iter()
            .find(|entry| entry.component.public_id == id)
        {
            let component = &entry.component;
            let (monitor, state) = self.component_state(component, &self.overrides()?)?;
            let uptime = match monitor {
                Some(monitor) if !monitor.group => history::percent(total(&self.stats(monitor.id)?)),
                _ => None,
            };
            let (label, color) = policy::badge(state.status, self.locale());
            return Ok(wire::EmbedState {
                id: id.into(),
                name: component.fields.name.clone(),
                status: state.status,
                label: label.into(),
                color: color.into(),
                uptime_percent: uptime,
                response_time_ms: state.response_time_ms,
                data_delayed: state.delayed,
            });
        }
        let group = self
            .layout
            .groups
            .iter()
            .find(|group| group.public_id == id)
            .ok_or(Error::NotFound)?;
        let overrides = self.overrides()?;
        let states = self
            .layout
            .components
            .iter()
            .filter(|entry| entry.component.fields.group_id == Some(group.id))
            .map(|entry| {
                self.component_state(&entry.component, &overrides)
                    .map(|(_, state)| state)
            })
            .collect::<Result<Vec<_>>>()?;
        let status = policy::aggregate(states.iter().map(|entry| entry.status));
        let (label, color) = policy::badge(status, self.locale());
        Ok(wire::EmbedState {
            id: id.into(),
            name: group.fields.name.clone(),
            status,
            label: label.into(),
            color: color.into(),
            uptime_percent: None,
            response_time_ms: None,
            data_delayed: states.iter().any(|entry| entry.delayed),
        })
    }

    fn maintenances(&self, range: Window) -> Result<Vec<PublishedMaintenance>> {
        self.incidents
            .published_maintenances_in(&self.page.scope, self.conn, self.page.id, range, self.now)
    }

    fn incident_detail(&self, id: &str) -> Result<wire::IncidentDetail> {
        if !public_id(id) {
            return Err(Error::NotFound);
        }
        let (scope, page) = (&self.page.scope, self.page.id);
        let event = match self.incidents.published_incident_in(scope, self.conn, page, id) {
            Ok(event) => incident(event, &self.components()?),
            Err(Error::NotFound) => {
                let event = self
                    .incidents
                    .published_maintenance_in(scope, self.conn, page, id, self.now)?;
                maintenance(event, &self.components()?)
            }
            Err(error) => return Err(error),
        };
        Ok(wire::IncidentDetail {
            page: self.metadata(),
            incident: event,
        })
    }

    fn archive(
        &self,
        components: &[wire::Component],
        month: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<wire::IncidentList> {
        let window = month.map(month_window).transpose()?;
        let before = cursor
            .map(|cursor| ArchiveKey::decode(cursor, &self.page.public_id, month))
            .transpose()?;
        let after_filter = before.as_ref().map(|key| EventCursor {
            created_at: key.time,
            public_id: &key.id,
        });
        let incidents = self.incidents.published_incidents_in(
            &self.page.scope,
            self.conn,
            self.page.id,
            IncidentQuery::Resolved {
                window,
                before: after_filter,
            },
            (PAGE_SIZE + 1) as u16,
        )?;
        let range = window.unwrap_or(Window {
            starts_at: 0,
            ends_at: self.now + 1,
        });
        let maintenances = self.maintenances(range)?;
        let mut events: Vec<_> = incidents
            .into_iter()
            .map(|event| {
                (
                    ArchiveKey {
                        time: event.created_at,
                        id: event.public_id.clone(),
                    },
                    incident(event, components),
                )
            })
            .collect();
        events.extend(maintenances.into_iter().filter_map(|event| {
            let time = event.window.starts_at;
            let key = ArchiveKey {
                time,
                id: event.public_id.clone(),
            };
            (event.status == incidents::MaintenanceStatus::Completed
                && time >= range.starts_at
                && before.as_ref().is_none_or(|before| key < *before))
            .then(|| (key, maintenance(event, components)))
        }));
        events.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
        let has_next = events.len() > PAGE_SIZE;
        events.truncate(PAGE_SIZE);
        let next_cursor = events
            .last()
            .filter(|_| has_next)
            .map(|(key, _)| key.encode(&self.page.public_id, month));
        let (incidents, scheduled_maintenances) = events
            .into_iter()
            .map(|(_, event)| event)
            .partition(|event| event.status == EventStatus::Resolved);
        Ok(wire::IncidentList {
            page: self.metadata(),
            incidents,
            scheduled_maintenances,
            next_cursor,
        })
    }

    fn feed(&self, limit: u16) -> Result<Vec<wire::FeedUpdate>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut updates = rows(
            self.conn,
            "SELECT i.public_id, i.name, u.public_id, u.body_text, u.status,
                    coalesce(r.updated_at, u.display_at) AS feed_date,
                    r.what_happened, r.impact, r.cause, r.follow_up, i.created_at, i.resolved_at,
                    CASE WHEN r.published_at IS NOT NULL THEN (
                        SELECT group_concat(name, ', ') FROM (
                            SELECT c.name FROM incident_component AS link
                            JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (link.org_id, link.page_id, link.component_id)
                            WHERE (link.org_id, link.page_id, link.incident_id) = (i.org_id, i.page_id, i.id)
                              AND c.published = 1 ORDER BY c.position, c.id
                        )
                    ) END,
                    u.automatic
             FROM incident AS i JOIN incident_update AS u ON (u.org_id, u.incident_id) = (i.org_id, i.id)
             LEFT JOIN incident_report AS r ON (r.org_id, r.incident_id) = (i.org_id, i.id)
                 AND i.resolved_at IS NOT NULL AND r.published_at IS NOT NULL AND r.updated_at <= ?3
             WHERE i.org_id = ?1 AND i.page_id = ?2 AND i.published_at IS NOT NULL AND u.display_at <= ?3
               AND (r.published_at IS NULL OR u.id = (
                   SELECT max(latest.id) FROM incident_update AS latest
                   WHERE (latest.org_id, latest.incident_id) = (i.org_id, i.id) AND latest.display_at <= ?3
               ))
             ORDER BY feed_date DESC, i.public_id DESC, u.public_id DESC LIMIT ?4",
            params![self.page.scope.org_id, self.page.id, self.now, limit],
            |row| {
                let mut body = row.get(3)?;
                let mut automatic = row.get(13)?;
                if let Some(what_happened) = row.get(6)? {
                    let fields = ReportFields {
                        what_happened,
                        impact: row.get(7)?,
                        cause: row.get(8)?,
                        follow_up: row.get(9)?,
                    };
                    // A person wrote what follows: the mark stays with the update.
                    if std::mem::take(&mut automatic) {
                        body = format!("{body}\n\n{}", automatic_mark(self.layout.page.fields.locale));
                    }
                    let services: Option<String> = row.get(12)?;
                    let locale = self.layout.page.fields.locale;
                    let report = fields.text(locale, row.get(10)?, row.get(11)?, services.as_deref().unwrap_or_default());
                    body = format!("{body}\n\n{}\n\n{report}", ReportFields::title(locale));
                }
                Ok(wire::FeedUpdate {
                    event_id: row.get(0)?,
                    event_name: row.get(1)?,
                    update: wire::EventUpdate {
                        id: row.get(2)?,
                        body,
                        status: event_status(row.get(4)?),
                        display_at: clock::stamp(row.get(5)?),
                        automatic,
                    },
                })
            },
        )?;
        for event in self.maintenances(Window {
            starts_at: 0,
            ends_at: i64::MAX,
        })? {
            updates.extend(
                event
                    .updates
                    .into_iter()
                    .filter(|update| update.display_at <= self.now)
                    .map(|update| wire::FeedUpdate {
                        event_id: event.public_id.clone(),
                        event_name: event.name.clone(),
                        update: maintenance_update(update.public_id, update.body, update.status, update.display_at),
                    }),
            );
        }
        updates.sort_unstable_by(|a, b| {
            (&b.update.display_at, &b.event_id, &b.update.id).cmp(&(&a.update.display_at, &a.event_id, &a.update.id))
        });
        updates.truncate(usize::from(limit));
        Ok(updates)
    }

    fn stats(&self, monitor: i64) -> Result<Vec<(i64, Stats)>> {
        rows(
            self.conn,
            "SELECT timestamp, up, down, maintenance FROM stat_daily
             WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp BETWEEN ?3 AND ?4 ORDER BY timestamp",
            params![
                self.page.scope.org_id,
                monitor,
                history::first_day(self.now),
                clock::day_start(self.now)
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    Stats {
                        up: row.get(1)?,
                        down: row.get(2)?,
                        maintenance: row.get(3)?,
                        ..Stats::default()
                    },
                ))
            },
        )
    }

    fn response_times(&self) -> Result<Option<wire::ResponseTimes>> {
        let hourly_start = Bucket::Hour.start(self.now) - (CHART_HOURS as i64 - 1) * HOUR;
        let daily_start = Bucket::Day.start(self.now) - (CHART_DAYS as i64 - 1) * DAY;
        let mut components = BTreeMap::new();
        for entry in &self.layout.components {
            let component = &entry.component;
            let Some(monitor) = component.fields.monitor_id.filter(|_| shows_response_times(entry)) else {
                continue;
            };
            components.insert(
                component.public_id.clone(),
                wire::ResponseTimeSeries {
                    hourly: self.response_time_buckets(monitor, "stat_hourly", hourly_start, HOUR, CHART_HOURS)?,
                    daily: self.response_time_buckets(monitor, "stat_daily", daily_start, DAY, CHART_DAYS)?,
                },
            );
        }
        Ok((!components.is_empty()).then(|| wire::ResponseTimes {
            page_id: self.page.public_id.clone(),
            hourly_start,
            daily_start,
            components,
        }))
    }

    fn response_time_buckets(
        &self,
        monitor: i64,
        table: &str,
        start: i64,
        width: i64,
        count: usize,
    ) -> Result<Vec<Option<u32>>> {
        let mut values = vec![None; count];
        let mut statement = self.conn.prepare(&format!(
            "SELECT timestamp, ping_avg FROM {table}
             WHERE org_id = ?1 AND monitor_id = ?2 AND timestamp BETWEEN ?3 AND ?4
             AND up > 0 AND ping_avg > 0"
        ))?;
        let end = start + (count as i64 - 1) * width;
        let mut rows = statement.query(params![self.page.scope.org_id, monitor, start, end])?;
        while let Some(row) = rows.next()? {
            let offset = row.get::<_, i64>(0)? - start;
            let average: f64 = row.get(1)?;
            // Existing rollups use zero for successful checks without a duration.
            if offset % width == 0 && average <= f64::from(u32::MAX) {
                values[(offset / width) as usize] = Some(average.round().max(1.0) as u32);
            }
        }
        Ok(values)
    }

    fn history(&self) -> Result<wire::History> {
        let first = history::first_day(self.now);
        let refs = self.history_events(first)?;
        let mut components = Vec::new();
        let mut ordered: Vec<_> = self.layout.components.iter().map(|entry| &entry.component).collect();
        ordered.sort_by_key(|component| {
            let root = self
                .display_group(component)
                .map_or((component.fields.position, component.public_id.as_str()), |group| {
                    (group.fields.position, group.public_id.as_str())
                });
            (root, component.fields.position, component.id)
        });
        for component in ordered {
            let Some(monitor_id) = component.fields.monitor_id else {
                continue;
            };
            let monitor = self.monitors().get(monitor_id)?;
            let stats = self.stats(monitor.id)?;
            let uptime_percent = history::percent(total(&stats));
            let mut stats = stats.into_iter().peekable();
            let mut observed =
                history::ObservedHistory::new(first, monitor.cadence, component.fields.latency_threshold_ms);
            let start = first - monitor.cadence.lookback();
            let mut gaps = match monitor.collector_id {
                Some(collector_id) => self.contact_losses(collector_id, start)?,
                None => Vec::new(),
            }
            .into_iter()
            .peekable();
            let mut query = self.conn.prepare(
                "SELECT time, status, ping_ms, assignment_generation FROM heartbeat
                 WHERE org_id = ?1 AND monitor_id = ?2 AND time BETWEEN ?3 AND ?4 ORDER BY time, rowid",
            )?;
            let mut beats = query.query(params![self.page.scope.org_id, monitor.id, start, self.now])?;
            let mut previous_generation = None;
            while let Some(beat) = beats.next()? {
                let sample = sample(beat)?;
                let generation: i64 = beat.get(3)?;
                let mut crossed_gap = false;
                while gaps.next_if(|at| *at <= sample.time).is_some() {
                    crossed_gap = true;
                }
                if previous_generation.is_some_and(|previous| previous != generation)
                    || (generation == monitor.generation && crossed_gap)
                {
                    observed.break_interval();
                }
                observed.observe(sample);
                previous_generation = Some(generation);
            }
            let events = refs.get(&component.public_id).map(Vec::as_slice).unwrap_or_default();
            // Remote history accounts for recorded observations, including
            // backfill. Collector silence cannot extend an open outage.
            let days = observed
                .finish(self.now, monitor.active && monitor.collector_id.is_none())
                .into_iter()
                .enumerate()
                .map(|(index, evidence)| {
                    let day = first + index as i64 * DAY;
                    let end = (day + DAY).min(self.now + 1);
                    let incidents = events
                        .iter()
                        .filter(|event| event.start < end && event.end > day)
                        .map(|event| event.reference.clone())
                        .collect();
                    let mut bucket = Stats::default();
                    while let Some((timestamp, data)) = stats.next_if(|(timestamp, _)| *timestamp <= day) {
                        if timestamp == day {
                            bucket = data;
                        }
                    }
                    evidence.project(day, bucket, incidents)
                })
                .collect();
            components.push(wire::HistorySeries {
                id: component.public_id.clone(),
                uptime_percent,
                days,
            });
        }
        Ok(wire::History {
            page: self.metadata(),
            components,
        })
    }

    fn contact_losses(&self, collector_id: i64, start: i64) -> Result<Vec<i64>> {
        rows(
            self.conn,
            "SELECT occurred_at FROM collector_event
             WHERE org_id = ?1 AND collector_id = ?2 AND kind = 'collector_offline'
               AND occurred_at BETWEEN ?3 AND ?4 ORDER BY occurred_at",
            params![self.page.scope.org_id, collector_id, start, self.now],
            |row| row.get(0),
        )
    }

    fn history_events(&self, first: i64) -> Result<HashMap<String, Vec<HistoryLink>>> {
        let end = self.now + 1;
        let incidents: Vec<(String, HistoryLink)> = rows(self.conn,
            "SELECT c.public_id, i.public_id, i.name, i.created_at, max(i.created_at + 1, coalesce(i.resolved_at, ?3))
             FROM incident AS i
             JOIN incident_component AS link ON (link.org_id, link.page_id, link.incident_id) = (i.org_id, i.page_id, i.id)
             JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (link.org_id, link.page_id, link.component_id)
             WHERE i.org_id = ?1 AND i.page_id = ?2 AND i.published_at IS NOT NULL AND c.published = 1
               AND i.created_at < ?3 AND max(i.created_at + 1, coalesce(i.resolved_at, ?3)) > ?4
             ORDER BY i.created_at DESC, i.public_id DESC",
            params![self.page.scope.org_id, self.page.id, end, first], |row| Ok((row.get(0)?, HistoryLink {
                reference: wire::HistoryEvent { id: row.get(1)?, name: row.get(2)? },
                start: row.get(3)?, end: row.get(4)?,
            })),
        )?;
        let mut refs: HashMap<String, Vec<HistoryLink>> = HashMap::new();
        for (component, event) in incidents {
            refs.entry(component).or_default().push(event);
        }
        for event in self.maintenances(Window {
            starts_at: first,
            ends_at: end,
        })? {
            for component in event.component_ids {
                refs.entry(component).or_default().push(HistoryLink {
                    reference: wire::HistoryEvent {
                        id: event.public_id.clone(),
                        name: event.name.clone(),
                    },
                    start: event.window.starts_at,
                    end: event.window.ends_at,
                });
            }
        }
        Ok(refs)
    }
}

struct HistoryLink {
    reference: wire::HistoryEvent,
    start: i64,
    end: i64,
}

#[derive(Clone, Copy)]
struct Monitor {
    id: i64,
    active: bool,
    group: bool,
    cadence: Cadence,
    collector_id: Option<i64>,
    generation: i64,
}

fn monitor(row: &Row<'_>) -> rusqlite::Result<Monitor> {
    Ok(Monitor {
        id: row.get(0)?,
        active: row.get(1)?,
        group: row.get(2)?,
        cadence: Cadence {
            interval: row.get(3)?,
            retry_interval: row.get(4)?,
            timeout: row.get(5)?,
        },
        collector_id: row.get(6)?,
        generation: row.get(7)?,
    })
}

fn sample(row: &Row<'_>) -> Result<Sample> {
    Ok(Sample {
        time: row.get(0)?,
        status: Status::try_from(row.get::<_, u8>(1)?)?,
        ping_ms: row.get(2)?,
    })
}

fn total(buckets: &[(i64, Stats)]) -> Stats {
    buckets.iter().fold(Stats::default(), |mut sum, (_, day)| {
        sum.up += day.up;
        sum.down += day.down;
        sum
    })
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    decode: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = conn.prepare(sql)?;
    let items = statement.query_map(params, decode)?;
    Ok(items.collect::<rusqlite::Result<_>>()?)
}

fn affected(ids: &[String], components: &[wire::Component]) -> Vec<wire::AffectedComponent> {
    components
        .iter()
        .filter(|component| ids.contains(&component.id))
        .map(|component| wire::AffectedComponent {
            id: component.id.clone(),
            name: component.name.clone(),
            status: component.status,
        })
        .collect()
}

fn incident(event: PublishedIncident, components: &[wire::Component]) -> wire::Event {
    let report = event.report.and_then(|report| {
        let published_at = report.published_at?;
        let resolved_at = event.resolved_at?;
        let fields = report.fields.public_text();
        Some(wire::IncidentReport {
            what_happened: fields.what_happened,
            impact: fields.impact,
            cause: fields.cause,
            follow_up: fields.follow_up,
            duration_seconds: resolved_at.saturating_sub(event.created_at).max(0),
            published_at: clock::stamp(published_at),
            updated_at: clock::stamp(report.updated_at),
        })
    });
    wire::Event {
        id: event.public_id,
        name: event.name,
        status: event_status(event.status),
        impact: match event.impact {
            incidents::Impact::None => wire::Impact::None,
            incidents::Impact::Minor => wire::Impact::Minor,
            incidents::Impact::Major => wire::Impact::Major,
            incidents::Impact::Critical => wire::Impact::Critical,
        },
        created_at: clock::stamp(event.created_at),
        updated_at: clock::stamp(event.updated_at),
        resolved_at: event.resolved_at.map(clock::stamp),
        scheduled_for: None,
        scheduled_until: None,
        components: affected(&event.component_ids, components),
        incident_updates: event
            .updates
            .into_iter()
            .map(|update| wire::EventUpdate {
                id: update.public_id,
                body: update.body,
                status: event_status(update.status),
                display_at: clock::stamp(update.display_at),
                automatic: update.automatic,
            })
            .collect(),
        report,
    }
}

fn maintenance(event: PublishedMaintenance, components: &[wire::Component]) -> wire::Event {
    wire::Event {
        id: event.public_id,
        name: event.name,
        status: maintenance_status(event.status),
        impact: wire::Impact::None,
        created_at: clock::stamp(event.created_at),
        updated_at: clock::stamp(event.updated_at),
        resolved_at: None,
        scheduled_for: Some(clock::stamp(event.window.starts_at)),
        scheduled_until: Some(clock::stamp(event.window.ends_at)),
        components: affected(&event.component_ids, components),
        incident_updates: event
            .updates
            .into_iter()
            .map(|update| maintenance_update(update.public_id, update.body, update.status, update.display_at))
            .collect(),
        report: None,
    }
}

// Map public statuses explicitly across the management and wire contracts.
fn operator_state(state: pages::ComponentStatus) -> State {
    use pages::ComponentStatus as Source;
    match state {
        Source::Operational => State::Operational,
        Source::DegradedPerformance => State::DegradedPerformance,
        Source::PartialOutage => State::PartialOutage,
        Source::MajorOutage => State::MajorOutage,
        Source::UnderMaintenance => State::UnderMaintenance,
        Source::Unknown => State::Unknown,
    }
}

fn incident_state(state: incidents::ComponentState) -> State {
    use incidents::ComponentState as Source;
    match state {
        Source::Operational => State::Operational,
        Source::DegradedPerformance => State::DegradedPerformance,
        Source::PartialOutage => State::PartialOutage,
        Source::MajorOutage => State::MajorOutage,
        Source::UnderMaintenance => State::UnderMaintenance,
        Source::Unknown => State::Unknown,
    }
}

fn event_status(status: incidents::IncidentStatus) -> EventStatus {
    use incidents::IncidentStatus as Source;
    match status {
        Source::Investigating => EventStatus::Investigating,
        Source::Identified => EventStatus::Identified,
        Source::Monitoring => EventStatus::Monitoring,
        Source::Resolved => EventStatus::Resolved,
    }
}

fn maintenance_status(status: incidents::MaintenanceStatus) -> EventStatus {
    use incidents::MaintenanceStatus as Source;
    match status {
        Source::Scheduled => EventStatus::Scheduled,
        Source::InProgress => EventStatus::InProgress,
        Source::Completed => EventStatus::Completed,
    }
}

fn maintenance_update(
    id: String,
    body: String,
    status: incidents::MaintenanceStatus,
    display_at: i64,
) -> wire::EventUpdate {
    wire::EventUpdate {
        id,
        body,
        status: maintenance_status(status),
        display_at: clock::stamp(display_at),
        automatic: false,
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ArchiveKey {
    time: i64,
    id: String,
}

impl ArchiveKey {
    fn encode(&self, page: &str, month: Option<&str>) -> String {
        // All fields are public. The scoped read still gates every use of a cursor.
        URL_SAFE_NO_PAD.encode(format!(
            "1:{page}:{}:{}:{}",
            month.unwrap_or_default(),
            self.time,
            self.id
        ))
    }

    fn decode(encoded: &str, page: &str, month: Option<&str>) -> Result<Self> {
        if encoded.len() > 256 {
            return Err(Error::NotFound);
        }
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| Error::NotFound)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| Error::NotFound)?;
        let mut fields = text.split(':');
        let (Some("1"), Some(scope), Some(filter), Some(time), Some(id), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(Error::NotFound);
        };
        if scope != page || filter != month.unwrap_or_default() || !public_id(id) {
            return Err(Error::NotFound);
        }
        Ok(Self {
            time: time.parse().map_err(|_| Error::NotFound)?,
            id: id.into(),
        })
    }
}

fn month_window(month: &str) -> Result<Window> {
    let invalid = || {
        Error::Validation(vec![FieldError {
            field: "month",
            code: "invalid",
        }])
    };
    if month.len() != 7
        || !month.bytes().enumerate().all(|(index, byte)| {
            if index == 4 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return Err(invalid());
    }
    let year = month[..4].parse::<i64>().map_err(|_| invalid())?;
    let month = month[5..].parse::<u32>().map_err(|_| invalid())?;
    let start = clock::from_fields(year, month, 1, 0, 0, 0).ok_or_else(invalid)?;
    let end = if month == 12 {
        clock::from_fields(year + 1, 1, 1, 0, 0, 0).unwrap_or(END_OF_RFC3339_RANGE)
    } else {
        clock::from_fields(year, month + 1, 1, 0, 0, 0).ok_or_else(invalid)?
    };
    Ok(Window {
        starts_at: start,
        ends_at: end,
    })
}

impl PublicStatusRepo {
    pub(crate) async fn ensure_current(&self, page: &PublishedPage, now: i64) -> Result<()> {
        self.read(page, now, |_| Ok(())).await
    }

    /// The public origin of the instance, which keeps its address when a page changes its own.
    pub(crate) fn path_origin(&self) -> &Url {
        &self.path_origin
    }

    pub(crate) fn path_authority(&self) -> &str {
        &self.path_origin[url::Position::BeforeHost..url::Position::AfterPort]
    }

    pub(crate) async fn feed_slice(
        &self,
        page: &PublishedPage,
        now: i64,
        limit: u16,
    ) -> Result<(wire::Page, Vec<wire::FeedUpdate>)> {
        self.read(page, now, move |view| {
            Ok((view.metadata(), view.feed(limit.min(MAX_FEED_UPDATES))?))
        })
        .await
    }
}

impl PublishedPage {
    pub(crate) fn locale(&self) -> pages::Locale {
        self.locale
    }

    fn snapshot_publication(&self) -> Result<crate::public_snapshot::Publication> {
        crate::public_snapshot::Publication::new(&self.public_id, self.revision, self.unlisted)?
            .with_storage_epoch(&self.snapshot_epoch)
    }
}

#[async_trait]
impl crate::public_snapshot::PublicationGate for PublicStatusRepo {
    async fn resolve_page(&self, host: &str, slug: &str) -> Result<Option<crate::public_snapshot::Publication>> {
        match PublicProjection::resolve_page(self, host, Some(slug)).await {
            Ok(page) => Ok(Some(page.snapshot_publication()?)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[async_trait]
impl crate::public_snapshot::SnapshotProjection for PublicStatusRepo {
    async fn published_pages(&self) -> Result<Vec<crate::public_snapshot::PageKey>> {
        self.store
            .read(|conn| {
                rows(conn, &format!("{PAGE_SELECT} ORDER BY p.org_id, p.id"), [], |row| {
                    Ok(crate::public_snapshot::PageKey {
                        scope: OrgScope { org_id: row.get(0)? },
                        page_id: row.get(1)?,
                    })
                })
            })
            .await
    }

    async fn capture(
        &self,
        key: crate::public_snapshot::PageKey,
        generated_at: i64,
    ) -> Result<Option<crate::public_snapshot::Projection>> {
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let slug: Option<String> = tx
                    .query_row(
                        &format!("{PAGE_SELECT} AND p.org_id = ?1 AND p.id = ?2"),
                        params![key.scope.org_id, key.page_id],
                        |row| row.get(3),
                    )
                    .optional()?;
                let Some(slug) = slug else {
                    return Ok(None);
                };
                let page = repo.resolve_in(&tx, repo.path_authority(), Some(&slug))?;
                let layout = pages::PageRepo::published_layout_in(&key.scope, &tx, key.page_id)?;
                let view = View {
                    conn: &tx,
                    page: &page,
                    supplier_reads: repo.supplier_reads(&layout),
                    layout,
                    incidents: &repo.incidents,
                    email_subscriptions: repo.takes_email(&tx, &page)?,
                    browser_subscriptions: false,
                    now: generated_at,
                };
                let documents = view.capture_documents()?;
                Ok(Some(crate::public_snapshot::Projection {
                    publication: page.snapshot_publication()?,
                    documents,
                }))
            })
            .await
    }
}

impl View<'_> {
    fn capture_documents(&self) -> Result<crate::public_snapshot::PublicDocuments> {
        use std::collections::BTreeSet;

        let mut documents = crate::public_snapshot::PublicDocuments::default();
        let components = self.components()?;
        let archive = self.archive(&components, None, None)?;
        let summary = self.summary(components)?;
        let mut events = BTreeSet::new();
        for event in summary.incidents.iter().chain(&summary.scheduled_maintenances) {
            events.insert(event.id.clone());
        }
        // Capture the first two pages of the default and current-month archives.
        // Requests outside the bounded capture continue to use the live origin.
        self.capture_archive(&mut documents, &mut events, &summary.components, None, archive)?;
        let month = clock::stamp(self.now);
        let month = &month[..7];
        let archive = self.archive(&summary.components, Some(month), None)?;
        self.capture_archive(&mut documents, &mut events, &summary.components, Some(month), archive)?;
        for event in events {
            snapshot_json(
                &mut documents,
                &format!("incidents/{event}.json"),
                &self.incident_detail(&event)?,
            )?;
        }
        for component in &summary.components {
            let id = &component.id;
            snapshot_json(&mut documents, &format!("components/{id}.json"), &self.embed_state(id)?)?;
        }
        snapshot_json(&mut documents, "summary.json", &summary)?;
        snapshot_json(&mut documents, "history.json", &self.history()?)?;
        if let Some(response_times) = self.response_times()? {
            snapshot_json(&mut documents, "response-times.json", &response_times)?;
        }
        Ok(documents)
    }

    fn capture_archive(
        &self,
        documents: &mut crate::public_snapshot::PublicDocuments,
        events: &mut std::collections::BTreeSet<String>,
        components: &[wire::Component],
        month: Option<&str>,
        first: wire::IncidentList,
    ) -> Result<()> {
        let route = |cursor: Option<&str>| -> Result<String> {
            let mut query = Vec::new();
            if let Some(month) = month {
                query.push(("month", month));
            }
            if let Some(cursor) = cursor {
                query.push(("cursor", cursor));
            }
            if query.is_empty() {
                Ok("incidents.json".into())
            } else {
                let query = serde_urlencoded::to_string(query)
                    .map_err(|_| Error::Code("cannot encode snapshot archive query"))?;
                Ok(format!("incidents.json?{query}"))
            }
        };
        let mut insert = |list: &wire::IncidentList, cursor: Option<&str>| {
            for event in list.incidents.iter().chain(&list.scheduled_maintenances) {
                events.insert(event.id.clone());
            }
            snapshot_json(documents, &route(cursor)?, list)
        };
        insert(&first, None)?;
        if let Some(cursor) = first.next_cursor.as_deref() {
            insert(&self.archive(components, month, Some(cursor))?, Some(cursor))?;
        }
        Ok(())
    }
}

fn snapshot_json(
    documents: &mut crate::public_snapshot::PublicDocuments,
    route: &str,
    body: &impl serde::Serialize,
) -> Result<()> {
    let bytes = serde_json::to_vec(body).map_err(|_| Error::Code("cannot encode public snapshot"))?;
    documents.insert(route, bytes.into())
}
