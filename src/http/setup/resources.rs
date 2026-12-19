use crate::crypto::{Key, Secret};
use crate::error::{invalid, Error, Result};
use crate::http::admin::access::{prepare_initial_organisation, rename_initial_organisation};
use crate::http::admin::channels::create_initial_telegram;
use crate::http::admin::{append_audit_for, ActorId, AuditAction, AuditResource, Locale};
use crate::monitor::{valid_web_url, HttpSpec, Kind, Monitor, Timing};
use crate::notify::channel::Field;
use crate::store::pages::{self, ComponentFields, PageAudit, PageAuditEvent, PageFields, PageRepo, Visibility};
use crate::store::{monitors, OrgScope, Phase3Store};
use rusqlite::Transaction;
use url::Url;

pub(crate) use crate::http::admin::identity::PreparedAdmin;

pub(crate) fn prepare_organisation(name: &str) -> Result<String> {
    prepare_initial_organisation(name)
}

#[derive(Clone)]
pub(crate) struct InitialTelegram {
    bot_token: Secret,
    chat_id: Secret,
}

pub(crate) fn prepare_telegram(bot_token: Secret, chat_id: Secret) -> Result<InitialTelegram> {
    if !Field::BotToken.valid(&bot_token) {
        return Err(invalid("telegram_token"));
    }
    if !Field::ChatId.valid(&chat_id) {
        return Err(invalid("telegram_chat"));
    }
    Ok(InitialTelegram { bot_token, chat_id })
}

#[derive(Clone)]
pub(crate) struct InitialMonitor {
    name: String,
    spec: HttpSpec,
}

impl InitialMonitor {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The query string is stored separately so URL credentials stay out of HTML.
    pub(crate) fn url(&self) -> &Url {
        &self.spec.url
    }

    fn create_in(self, tx: &Transaction<'_>, scope: OrgScope, key: &Key, account_id: i64, now: i64) -> Result<Monitor> {
        let location_id = monitors::local_id(tx)?;
        let monitor = monitors::create_in(
            &scope,
            tx,
            key,
            Monitor {
                id: 0,
                org_id: scope.org_id,
                name: self.name,
                description: None,
                active: true,
                location_id,
                kind: Kind::Http(self.spec),
                timing: Timing::default(),
                parent: None,
                upside_down: false,
                expiry_notification: false,
                notifications: Vec::new(),
            },
        )?;
        append_audit_for(
            tx,
            scope,
            ActorId::Account(account_id),
            AuditResource::Monitor,
            Some(monitor.id),
            AuditAction::Created,
            now,
        )?;
        Ok(monitor)
    }
}

pub(crate) fn prepare_monitor(name: &str, url: &str) -> Result<InitialMonitor> {
    let name = name.trim();
    if name.is_empty() || name.contains(char::is_control) || name.chars().count() > 128 {
        return Err(invalid("monitor_name"));
    }
    let url = Url::parse(url.trim())
        .ok()
        .filter(valid_web_url)
        .ok_or_else(|| invalid("monitor_url"))?;
    Ok(InitialMonitor {
        name: name.into(),
        spec: HttpSpec::new(url),
    })
}

#[derive(Clone)]
pub(crate) struct InitialPage {
    fields: PageFields,
    publish: bool,
}

impl InitialPage {
    pub(crate) fn title(&self) -> &str {
        &self.fields.title
    }

    pub(crate) fn slug(&self) -> &str {
        &self.fields.slug
    }

    pub(crate) fn publish(&self) -> bool {
        self.publish
    }

    fn create_in(
        self,
        tx: &Transaction<'_>,
        scope: OrgScope,
        key: &Key,
        account_id: i64,
        monitor: Option<Monitor>,
    ) -> Result<()> {
        let audit = Phase3Store::default();
        let page = PageRepo::create_in(&scope, tx, &self.fields)?;
        let actor = pages::AuditActor::Account(account_id);
        let record = |action, subject_id| {
            audit.record(
                &scope,
                tx,
                actor,
                PageAuditEvent {
                    action,
                    page_id: page.id,
                    subject_id,
                },
            )
        };
        record("page.create", None)?;
        if let Some(monitor) = monitor {
            let component = PageRepo::create_component_in(
                &scope,
                tx,
                key,
                &page,
                &ComponentFields {
                    monitor_id: monitor.id,
                    group_id: None,
                    name: monitor.name,
                    description: String::new(),
                    position: 0,
                    published: true,
                    latency_threshold_ms: None,
                },
            )?;
            record("page.component.create", Some(component.id))?;
        }
        if self.publish {
            PageRepo::publish_in(&scope, tx, key, page.id)?;
            record("page.publish", None)?;
        }
        Ok(())
    }
}

pub(crate) fn prepare_page(title: &str, slug: &str, locale: Locale, publish: bool) -> Result<InitialPage> {
    let fields = PageFields {
        slug: slug.trim().into(),
        title: title.trim().into(),
        description: String::new(),
        visibility: Visibility::Public,
        locale: match locale {
            Locale::En => pages::Locale::En,
            Locale::Fr => pages::Locale::Fr,
        },
        logo_url: None,
        favicon_url: None,
        accent_color: None,
        footer_links: Vec::new(),
    };
    PageRepo::validate_initial_page(&fields).map_err(|error| match error {
        Error::Validation(mut fields) => {
            for entry in &mut fields {
                entry.field = match entry.field {
                    "title" => "page_title",
                    "slug" => "page_slug",
                    field => field,
                };
            }
            Error::Validation(fields)
        }
        error => error,
    })?;
    Ok(InitialPage { fields, publish })
}

pub(crate) struct InitialResources {
    pub organisation: String,
    pub telegram: Option<InitialTelegram>,
    pub monitor: Option<InitialMonitor>,
    pub page: Option<InitialPage>,
}

impl InitialResources {
    pub(crate) fn create_in(
        self,
        tx: &Transaction<'_>,
        key: &Key,
        account_id: i64,
        scope: OrgScope,
        now: i64,
    ) -> Result<()> {
        rename_initial_organisation(tx, scope, account_id, &self.organisation, now)?;
        // A new monitor picks up the organisation's default notification channels.
        if let Some(telegram) = self.telegram {
            create_initial_telegram(tx, scope, account_id, key, telegram.bot_token, telegram.chat_id, now)?;
        }
        let monitor = self
            .monitor
            .map(|monitor| monitor.create_in(tx, scope, key, account_id, now))
            .transpose()?;
        if let Some(page) = self.page {
            page.create_in(tx, scope, key, account_id, monitor)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::admin::Zone;
    use crate::notify::channel::{Credentials, Kind as ChannelKind};
    use crate::store::Store;

    const NOW: i64 = 1_800_000_000;

    async fn administrator() -> PreparedAdmin {
        PreparedAdmin::new(
            "owner@example.com",
            Secret::new("A fictitious passphrase"),
            Locale::Fr,
            "Europe/Paris".parse::<Zone>().unwrap(),
        )
        .await
        .unwrap()
    }

    fn resources(slug: &str) -> InitialResources {
        InitialResources {
            organisation: prepare_organisation("Example team").unwrap(),
            telegram: Some(prepare_telegram(Secret::new("123:example-bot"), Secret::new("192001")).unwrap()),
            monitor: Some(prepare_monitor("Example monitor", "https://example.com/health?fixture=secret").unwrap()),
            page: Some(prepare_page("Example status", slug, Locale::Fr, true).unwrap()),
        }
    }

    #[tokio::test]
    async fn creates_scoped_resources_with_normal_encryption_audit_and_publication() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let administrator = administrator().await;
        let key = Key::from_bytes(&[41; 32]);
        let write_key = key.clone();
        let (account, scope) = store
            .write(move |tx| {
                let (account, scope) = administrator.create_in(tx, NOW)?;
                resources("etat").create_in(tx, &write_key, account, scope, NOW)?;
                Ok((account, scope))
            })
            .await
            .unwrap();
        let (monitor_id, page_id) = store
            .read(move |conn| {
                let identity: (bool, bool, String, String, String) = conn.query_row(
                    "SELECT a.platform_admin, a.email_verified_at IS NULL, a.locale, a.time_zone, m.role
                 FROM account a JOIN membership m ON a.id = m.account_id WHERE a.id = ?1 AND m.org_id = ?2",
                    (account, scope.org_id),
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )?;
                assert_eq!(
                    identity,
                    (true, true, "fr".into(), "Europe/Paris".into(), "owner".into())
                );
                let (name, slug): (String, String) = conn.query_row(
                    "SELECT name, slug FROM organization WHERE id = ?1",
                    [scope.org_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!((name.as_str(), slug.as_str()), ("Example team", "default"));
                let (sealed, monitor_id): (Vec<u8>, i64) = conn.query_row(
                    "SELECT n.config, link.monitor_id FROM notification n
                 JOIN monitor_notification link ON link.org_id = n.org_id AND link.notification_id = n.id
                 WHERE n.org_id = ?1 AND n.kind = 'telegram' AND n.is_default = 1",
                    [scope.org_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let credentials = Credentials::open(ChannelKind::Telegram, scope, &key, &sealed)?;
                assert_eq!(
                    credentials.get(Field::BotToken).map(Secret::expose),
                    Some("123:example-bot")
                );
                assert!(!sealed
                    .windows(b"123:example-bot".len())
                    .any(|window| window == b"123:example-bot"));
                let page: i64 = conn.query_row(
                    "SELECT id FROM status_page WHERE org_id = ?1 AND slug = 'etat' AND locale = 'fr'",
                    [scope.org_id],
                    |row| row.get(0),
                )?;
                let layout = PageRepo::published_layout_in(&scope, &conn.unchecked_transaction()?, page)?;
                assert_eq!(layout.components[0].component.fields.monitor_id, monitor_id);
                let audits: i64 = conn.query_row(
                    "SELECT count(*) FROM audit_event WHERE org_id = ?1 AND actor_id = ?2",
                    (scope.org_id, account),
                    |row| row.get(0),
                )?;
                assert_eq!(audits, 6);
                Ok((monitor_id, page))
            })
            .await
            .unwrap();
        assert!(monitor_id > 0 && page_id > 0);
    }

    #[tokio::test]
    async fn rolls_back_the_first_account_when_a_published_slug_is_taken() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[42; 32]);
        let write_key = key.clone();
        store
            .write(move |tx| {
                let scope = OrgScope {
                    org_id: tx.query_row("SELECT id FROM organization WHERE slug = 'default'", [], |row| {
                        row.get(0)
                    })?,
                };
                let page = prepare_page("Existing status", "etat", Locale::En, true)?;
                let page = PageRepo::create_in(&scope, tx, &page.fields)?;
                PageRepo::publish_in(&scope, tx, &write_key, page.id)?;
                Ok(())
            })
            .await
            .unwrap();
        let administrator = administrator().await;
        let outcome = store
            .write(move |tx| {
                let (account, scope) = administrator.create_in(tx, NOW)?;
                resources("etat").create_in(tx, &key, account, scope, NOW)
            })
            .await;
        assert_eq!(
            outcome,
            Err(crate::error::Error::Validation(vec![crate::error::FieldError {
                field: "slug",
                code: "taken"
            }]))
        );
        store
            .read(|conn| {
                let counts: (i64, i64, i64, i64, i64) = conn.query_row(
                    "SELECT (SELECT count(*) FROM account), (SELECT count(*) FROM notification),
                        (SELECT count(*) FROM monitor), (SELECT count(*) FROM audit_event),
                        (SELECT count(*) FROM status_page)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )?;
                assert_eq!(counts, (0, 0, 0, 0, 1));
                Ok(())
            })
            .await
            .unwrap();
    }
}
