//! What the owner of a page sees and decides about its subscribers.

use super::repo::{page_in, require_changed};
use super::{AuditActor, PageRepo};
use crate::crypto::open_with_aad;
use crate::error::{invalid, Result};
use crate::store::quotas::{has_room_for_page_email, PageEmail};
use crate::store::OrgScope;
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};

/// An address only opens for the page it was given to.
pub(crate) fn email_aad(scope: &OrgScope, page_id: i64) -> String {
    format!("page-subscriber:email:v1:{}:{page_id}", scope.org_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionSettings {
    pub email: Option<bool>,
    pub browser: Option<bool>,
    pub sms: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SubscriptionView {
    pub email: bool,
    /// Whether the instance can send email.
    pub email_available: bool,
    pub browser: bool,
    pub browser_subscribers: i64,
    pub sms: bool,
    pub sms_available: bool,
    pub sms_subscribers: i64,

    pub email_subscribers: i64,
    /// The messages of the day are held back: the organisation has reached its limit.
    pub email_limit_reached: bool,
    /// No visitor can subscribe before tomorrow, for the same reason.
    pub confirmation_limit_reached: bool,
    /// Some messages did not leave at the first attempt and wait for another one.
    pub email_delayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subscriber {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone_suffix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sms_purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<bool>,
    pub every_update: bool,
    /// Null for the whole page.
    pub component_ids: Option<Vec<i64>>,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct SubscriberList {
    pub items: Vec<Subscriber>,
    pub next_cursor: Option<String>,
}

pub(crate) fn email_enabled_in(scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool> {
    subscription_enabled_in(scope, conn, page_id, "email")
}

pub(crate) fn subscription_enabled_in(scope: &OrgScope, conn: &Connection, page_id: i64, kind: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM page_subscription WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3)",
        params![scope.org_id, page_id, kind],
        |row| row.get(0),
    )?)
}

fn view_in(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    available: bool,
    now: i64,
) -> Result<SubscriptionView> {
    page_in(scope, tx, page_id)?;
    Ok(SubscriptionView {
        email: email_enabled_in(scope, tx, page_id)?,
        email_available: available,
        browser: subscription_enabled_in(scope, tx, page_id, "browser")?,
        sms: subscription_enabled_in(scope, tx, page_id, "sms")?,
        sms_available: tx
            .prepare("SELECT 1 FROM sms_gateway WHERE org_id = ?1")?
            .exists([scope.org_id])?,
        sms_subscribers: tx.query_row(
            "SELECT count(*) FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'sms'
             AND sms_purpose <> 'test' AND (sms_until IS NULL OR sms_until > ?3)",
            params![scope.org_id, page_id, now],
            |row| row.get(0),
        )?,
        browser_subscribers: tx.query_row(
            "SELECT count(*) FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'browser'",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?,
        email_subscribers: tx.query_row(
            "SELECT count(*) FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'email'",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?,
        email_limit_reached: !has_room_for_page_email(tx, *scope, PageEmail::News, now)?,
        confirmation_limit_reached: !has_room_for_page_email(tx, *scope, PageEmail::Confirmation, now)?,
        email_delayed: tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM page_delivery AS d WHERE org_id = ?1 AND page_id = ?2 AND attempts > 1
                 AND (subscriber_id IS NULL OR EXISTS (SELECT 1 FROM page_subscriber AS s
                      WHERE s.id = d.subscriber_id AND s.kind = 'email')))",
            params![scope.org_id, page_id],
            |row| row.get(0),
        )?,
    })
}

impl PageRepo {
    pub(crate) async fn subscriptions(
        &self,
        scope: &OrgScope,
        page_id: i64,
        available: bool,
        now: i64,
    ) -> Result<SubscriptionView> {
        let scope = *scope;
        self.store()
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                view_in(&scope, &tx, page_id, available, now)
            })
            .await
    }

    /// Turning it off keeps the subscribers and stops their messages.
    pub(crate) async fn set_subscriptions(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        settings: SubscriptionSettings,
        available: bool,
        now: i64,
    ) -> Result<SubscriptionView> {
        if settings.email == Some(true) && !available {
            return Err(invalid("email"));
        }
        self.write(scope, actor, "page.subscriptions.update", move |_, scope, tx| {
            page_in(scope, tx, page_id)?;
            let mut changed = 0;
            for (kind, enabled) in [
                ("email", settings.email),
                ("browser", settings.browser),
                ("sms", settings.sms),
            ] {
                let affected = match enabled {
                    Some(true) => {
                        if kind == "sms"
                            && !tx
                                .prepare("SELECT 1 FROM sms_gateway WHERE org_id = ?1")?
                                .exists([scope.org_id])?
                        {
                            return Err(invalid("sms"));
                        }
                        tx.execute(
                            "INSERT OR IGNORE INTO page_subscription (org_id, page_id, kind) VALUES (?1, ?2, ?3)",
                            params![scope.org_id, page_id, kind],
                        )?
                    }
                    Some(false) => {
                        tx.execute(
                            "DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2
                             AND ((subscriber_id IS NULL AND ?3 = 'email') OR subscriber_id IN (
                                 SELECT id FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3
                             ))",
                            params![scope.org_id, page_id, kind],
                        )?;
                        if kind == "sms" {
                            tx.execute(
                                "DELETE FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'sms'
                                 AND (sms_code IS NOT NULL OR sms_purpose = 'test')",
                                params![scope.org_id, page_id],
                            )?;
                        }
                        tx.execute(
                            "DELETE FROM page_subscription WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3",
                            params![scope.org_id, page_id, kind],
                        )?
                    }
                    None => 0,
                };
                if kind != "sms" {
                    changed += affected;
                }
            }
            if changed != 0 {
                // The public documents say whether the page takes subscriptions.
                tx.execute(
                    "UPDATE status_page SET revision = revision + 1 WHERE org_id = ?1 AND id = ?2",
                    params![scope.org_id, page_id],
                )?;
            }
            Ok((view_in(scope, tx, page_id, available, now)?, page_id, None))
        })
        .await
    }

    pub(crate) async fn subscribers(
        &self,
        scope: &OrgScope,
        page_id: i64,
        after: i64,
        limit: usize,
        sms: bool,
    ) -> Result<SubscriberList> {
        let (scope, key) = (*scope, self.key().clone());
        self.store()
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                page_in(&scope, &tx, page_id)?;
                let mut query = tx.prepare(
                    "SELECT s.id, s.address, s.every_update, s.created_at, s.whole_page,
                            (SELECT json_group_array(c.component_id) FROM page_subscriber_component AS c
                             WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id)),
                            s.sms_purpose, s.sms_code IS NULL
                     FROM page_subscriber AS s
                     WHERE s.org_id = ?1 AND s.page_id = ?2 AND s.kind = ?5 AND s.id > ?3
                       AND s.sms_purpose IS NOT 'test'
                     ORDER BY s.id LIMIT ?4",
                )?;
                let kind = if sms { "sms" } else { "email" };
                let mut rows = query.query(params![scope.org_id, page_id, after, limit as i64 + 1, kind])?;
                let aad = if sms {
                    crate::subscribers::sms::address_aad(scope, page_id)
                } else {
                    email_aad(&scope, page_id)
                };
                let mut items = Vec::new();
                while let Some(row) = rows.next()? {
                    let components: String = row.get(5)?;
                    let address = open_with_aad(&key, &row.get::<_, Vec<u8>>(1)?, aad.as_bytes())?;
                    items.push(Subscriber {
                        id: row.get(0)?,
                        email: (!sms).then(|| address.expose().to_owned()),
                        phone_suffix: sms.then(|| address.expose()[address.expose().len() - 4..].to_owned()),
                        sms_purpose: row.get(6)?,
                        confirmed: if sms { Some(row.get(7)?) } else { None },
                        every_update: row.get(2)?,
                        created_at: row.get(3)?,
                        component_ids: if row.get(4)? {
                            None
                        } else {
                            Some(serde_json::from_str(&components).map_err(|_| invalid("component_ids"))?)
                        },
                    });
                }
                let more = items.len() > limit;
                items.truncate(limit);
                let next_cursor = items.last().filter(|_| more).map(|last| last.id.to_string());
                Ok(SubscriberList { items, next_cursor })
            })
            .await
    }

    pub(crate) async fn remove_subscriber(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        id: i64,
    ) -> Result<()> {
        self.write(scope, actor, "page.subscriber.delete", move |_, scope, tx| {
            require_changed(tx.execute(
                "DELETE FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page_id, id],
            )?)?;
            Ok(((), page_id, None))
        })
        .await
    }
}
