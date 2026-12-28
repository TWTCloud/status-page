//! Visitors who ask to be told about the incidents of a status page.
//!
//! An address is proved before it is stored: the request travels in the link of the confirmation,
//! sealed for its page, and waits nowhere else than in the queue that sends it.

mod browser;
mod delivery;
pub(crate) mod maintenance;
mod message;
pub(crate) mod sms;

pub(crate) use browser::{BrowserReply, BrowserRequest, VAPID_KEY_AAD};
pub(crate) use delivery::{Deliveries, Next};

use crate::crypto::{open_with_aad, seal_with_aad, Key};
use crate::error::{invalid, Context, Error, Result};
use crate::http::admin::identity::{admit_subscription, admit_subscription_share, valid_email, Admission};
use crate::public_json::PagePublication;
use crate::public_snapshot::Clock;
use crate::store::pages::{
    decode_enum, email_aad, email_enabled_in, AuditActor, Locale, PageRepo, SubscriberList, SubscriptionSettings,
    SubscriptionView,
};
use crate::store::public_status::{PublicStatusRepo, PublishedPage};
use crate::store::quotas::{page_email_allowance, PageEmail};
use crate::store::{OrgScope, Store};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use url::Url;
use zeroize::Zeroizing;

const CONFIRM_WITHIN: i64 = 24 * 60 * 60;
/// Keeps the link of a confirmation short enough for every mail client.
const MAX_COMPONENTS: usize = 50;
/// Of the confirmations an organisation may send in a day, one network asks for a quarter at most.
const NETWORKS_PER_DAY: u32 = 4;

#[derive(Clone)]
pub struct Subscribers {
    store: Store,
    key: Key,
    pages: PublicStatusRepo,
    layout: PageRepo,
    clock: Clock,
    mail: bool,
}

/// The address a visitor opened, and where the request comes from.
#[derive(Clone)]
pub(crate) struct Visit {
    pub host: String,
    pub slug: Option<String>,
    pub client: IpAddr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    email: String,
    /// Public identifiers. Absent for the whole page.
    #[serde(default)]
    components: Option<Vec<String>>,
    #[serde(default)]
    every_update: bool,
}

/// What the page of a link shows to its reader.
pub(crate) struct Followed {
    pub title: String,
    pub locale: Locale,
}

struct Leaver {
    scope: OrgScope,
    page_id: i64,
    subscriber: i64,
    followed: Followed,
}

/// What a confirmation carries.
#[derive(Serialize, Deserialize)]
struct Pending {
    email: String,
    components: Option<Vec<i64>>,
    every_update: bool,
    expires_at: i64,
}

impl Subscribers {
    pub(crate) fn new(
        store: Store,
        key: Key,
        pages: PublicStatusRepo,
        layout: PageRepo,
        clock: Clock,
        mail: bool,
    ) -> Self {
        Self {
            store,
            key,
            pages,
            layout,
            clock,
            mail,
        }
    }

    pub(crate) fn page_origin(&self) -> &Url {
        self.pages.page_origin()
    }

    pub(crate) async fn settings(&self, scope: &OrgScope, page: i64) -> Result<SubscriptionView> {
        self.layout.subscriptions(scope, page, self.mail, (self.clock)()).await
    }

    pub(crate) async fn set_settings(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page: i64,
        settings: SubscriptionSettings,
    ) -> Result<SubscriptionView> {
        self.layout
            .set_subscriptions(scope, actor, page, settings, self.mail, (self.clock)())
            .await
    }

    pub(crate) async fn list(
        &self,
        scope: &OrgScope,
        page: i64,
        after: i64,
        limit: usize,
        sms: bool,
    ) -> Result<SubscriberList> {
        self.layout.subscribers(scope, page, after, limit, sms).await
    }

    pub(crate) async fn remove(&self, scope: &OrgScope, actor: AuditActor, page: i64, id: i64) -> Result<()> {
        self.layout.remove_subscriber(scope, actor, page, id).await
    }

    /// The page, when it takes subscriptions by email.
    fn open_page(&self, tx: &Transaction<'_>, visit: &Visit) -> Result<PublishedPage> {
        let page = self.pages.page_for_visitor(tx, &visit.host, visit.slug.as_deref())?;
        if self.mail && email_enabled_in(&page.scope(), tx, page.id())? {
            Ok(page)
        } else {
            Err(Error::NotFound)
        }
    }

    /// Queues a confirmation. False when too many people ask at once: nothing about an address may
    /// change the answer, neither that it is already subscribed nor that it has had its share.
    pub(crate) async fn request(&self, visit: Visit, request: Request) -> Result<bool> {
        let email = valid_email(&request.email)
            .filter(|email| has_public_domain(email))
            .ok_or_else(|| invalid("email"))?;
        if request
            .components
            .as_ref()
            .is_some_and(|ids| ids.is_empty() || ids.len() > MAX_COMPONENTS)
        {
            return Err(invalid("components"));
        }
        let (repo, now) = (self.clone(), (self.clock)());
        self.store
            .write(move |tx| {
                let page = repo.open_page(tx, &visit)?;
                let scope = page.scope();
                let components = request
                    .components
                    .map(|ids| {
                        ids.iter()
                            .map(|id| component_in(&scope, tx, page.id(), id))
                            .collect::<Result<_>>()
                    })
                    .transpose()?;
                if let Some(allowance) = page_email_allowance(tx, scope, PageEmail::Confirmation, now)? {
                    let share = (allowance.limit / NETWORKS_PER_DAY).max(1);
                    if delivery::waiting(tx, scope, PageEmail::Confirmation, None)? >= allowance.left.into()
                        || !admit_subscription_share(tx, visit.client, scope.org_id, share, now)?
                    {
                        return Ok(false);
                    }
                }
                let mailbox = mailbox(&repo.key, &email);
                match admit_subscription(tx, visit.client, page.public_id(), &mailbox, now)? {
                    Admission::Granted => {}
                    Admission::Silent => return Ok(true),
                    Admission::Busy => return Ok(false),
                }
                let pending = Pending {
                    email,
                    components,
                    every_update: request.every_update,
                    expires_at: now + CONFIRM_WITHIN,
                };
                let sealed = repo.seal_pending(&page, &pending)?;
                tx.execute(
                    "INSERT INTO page_delivery (org_id, page_id, request, expires_at, next_attempt_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![scope.org_id, page.id(), sealed, pending.expires_at, now],
                )?;
                Ok(true)
            })
            .await
    }

    /// Subscribes the address, or replaces its earlier choices.
    pub(crate) async fn confirm(&self, visit: Visit, token: String) -> Result<()> {
        let (repo, now) = (self.clone(), (self.clock)());
        self.store
            .write(move |tx| {
                let page = repo.open_page(tx, &visit)?;
                let sealed = URL_SAFE_NO_PAD.decode(token.trim()).map_err(|_| Error::NotFound)?;
                let pending = repo.open_pending(&page, &sealed).map_err(|_| Error::NotFound)?;
                if now >= pending.expires_at {
                    return Err(Error::NotFound);
                }
                let address = seal_with_aad(
                    &repo.key,
                    &pending.email,
                    email_aad(&page.scope(), page.id()).as_bytes(),
                )?;
                let digest = repo.key.digest("page-subscriber:email", &pending.email);
                repo.save(
                    tx,
                    &page,
                    ("email", &address, &digest),
                    (pending.components, pending.every_update),
                    now,
                )
            })
            .await
    }

    fn save(
        &self,
        tx: &Transaction<'_>,
        page: &PublishedPage,
        (kind, address, digest): (&str, &[u8], &[u8]),
        (components, every_update): (Option<Vec<i64>>, bool),
        now: i64,
    ) -> Result<()> {
        let (scope, page_id) = (page.scope(), page.id());
        let id: i64 = tx.query_row(
            "INSERT INTO page_subscriber
                 (org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (org_id, page_id, kind, address_digest) DO UPDATE SET
                 address = excluded.address, whole_page = excluded.whole_page, every_update = excluded.every_update
             RETURNING id",
            params![
                scope.org_id,
                page_id,
                kind,
                address,
                digest,
                components.is_none(),
                every_update,
                now
            ],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM page_subscriber_component WHERE org_id = ?1 AND page_id = ?2 AND subscriber_id = ?3",
            params![scope.org_id, page_id, id],
        )?;
        for component in components.unwrap_or_default() {
            // A service may have left the page since the request.
            tx.execute(
                "INSERT OR IGNORE INTO page_subscriber_component (org_id, page_id, subscriber_id, component_id)
                 SELECT org_id, page_id, ?3, id FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND id = ?4",
                params![scope.org_id, page_id, id, component],
            )?;
        }
        Ok(())
    }

    /// The address, in every message, that lets its reader leave. It stands on the instance, so that
    /// it still works once the page has another address or is no longer published.
    fn leave_url(&self, page: &PublishedPage, subscriber: i64) -> Result<Url> {
        let token = leave_token(&self.key, page.scope(), page.id(), subscriber)?;
        leave_link(self.pages.path_origin(), page.public_id(), &token)
    }

    /// The page a link lets its reader leave, whether or not they already have.
    pub(crate) async fn followed(&self, page: String, token: String) -> Result<Followed> {
        let repo = self.clone();
        self.store
            .read(move |conn| Ok(repo.leaver(conn, &page, &token)?.followed))
            .await
    }

    /// Deletes the subscriber. Works while subscriptions are off, and again for a link already used.
    pub(crate) async fn leave(&self, page: String, token: String) -> Result<Followed> {
        let repo = self.clone();
        self.store
            .write(move |tx| {
                let leaver = repo.leaver(tx, &page, &token)?;
                tx.execute(
                    "DELETE FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND id = ?3 AND kind IN ('email', 'sms')",
                    params![leaver.scope.org_id, leaver.page_id, leaver.subscriber],
                )?;
                Ok(leaver.followed)
            })
            .await
    }

    fn leaver(&self, conn: &Connection, page: &str, token: &str) -> Result<Leaver> {
        let (scope, page_id, title, locale) = conn
            .query_row(
                "SELECT org_id, id, title, locale FROM status_page WHERE public_id = ?1",
                [page],
                |row| {
                    Ok((
                        OrgScope { org_id: row.get(0)? },
                        row.get(1)?,
                        row.get(2)?,
                        decode_enum(row.get_ref(3)?.as_str()?, 3)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let subscriber = URL_SAFE_NO_PAD
            .decode(token)
            .ok()
            .and_then(|sealed| open_with_aad(&self.key, &sealed, leave_aad(&scope, page_id).as_bytes()).ok())
            .and_then(|id| id.expose().parse().ok())
            .ok_or(Error::NotFound)?;
        Ok(Leaver {
            scope,
            page_id,
            subscriber,
            followed: Followed { title, locale },
        })
    }

    fn seal_pending(&self, page: &PublishedPage, pending: &Pending) -> Result<Vec<u8>> {
        let content = Zeroizing::new(serde_json::to_string(pending).or_code("cannot encode a subscription request")?);
        seal_with_aad(&self.key, &content, pending_aad(page).as_bytes())
    }

    fn open_pending(&self, page: &PublishedPage, sealed: &[u8]) -> Result<Pending> {
        let content = open_with_aad(&self.key, sealed, pending_aad(page).as_bytes())?;
        serde_json::from_str(content.expose()).or_code("invalid subscription request")
    }
}

fn pending_aad(page: &PublishedPage) -> String {
    format!("page-subscriber:request:v1:{}:{}", page.scope().org_id, page.id())
}

fn leave_aad(scope: &OrgScope, page_id: i64) -> String {
    format!("page-subscriber:leave:v1:{}:{page_id}", scope.org_id)
}

fn leave_token(key: &Key, scope: OrgScope, page: i64, subscriber: i64) -> Result<String> {
    let aad = leave_aad(&scope, page);
    Ok(URL_SAFE_NO_PAD.encode(seal_with_aad(key, &subscriber.to_string(), aad.as_bytes())?))
}

fn leave_link(origin: &Url, public_id: &str, token: &str) -> Result<Url> {
    origin
        .join(&format!("/p/{public_id}/unsubscribe/{token}"))
        .or_code("invalid page address")
}

/// Limits the requests for one mailbox: `name+label` usually reaches the same one as `name`. Gmail
/// also ignores the dots and has a second domain. Elsewhere, dots may tell two people apart.
fn mailbox(key: &Key, email: &str) -> String {
    let (local, domain) = email.split_once('@').unwrap_or((email, ""));
    let mut local = local.split('+').next().unwrap_or(local).to_owned();
    let mut domain = domain;
    if matches!(domain, "gmail.com" | "googlemail.com") {
        local.retain(|character| character != '.');
        domain = "gmail.com";
    }
    URL_SAFE_NO_PAD.encode(key.digest("page-subscriber:limit", &format!("{local}@{domain}")))
}

/// A visitor's address has a public domain. The relay may know others, on the network of the instance.
fn has_public_domain(email: &str) -> bool {
    email
        .rsplit_once('.')
        .is_some_and(|(before, last)| before.contains('@') && last.bytes().any(|byte| byte.is_ascii_alphabetic()))
}

fn component_in(scope: &OrgScope, tx: &Transaction<'_>, page_id: i64, public_id: &str) -> Result<i64> {
    tx.query_row(
        "SELECT id FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND public_id = ?3 AND published = 1",
        params![scope.org_id, page_id, public_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| invalid("components"))
}
