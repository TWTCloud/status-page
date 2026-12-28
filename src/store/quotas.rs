//! What one organisation may hold. An absent limit is no limit, which is the only state of a
//! self-hosted instance. The checks run in the transaction that writes, whatever the caller.

use super::OrgScope;
use crate::clock;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::monitor::{Kind, Monitor};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// The field of a refused creation. It names no input: the whole organisation is concerned.
pub(crate) const FIELD: &str = "quota";
const BELOW_MINIMUM: &str = "below_quota";

const MONITORS: &str = "SELECT count(*) FROM monitor WHERE org_id = ?1";
const PAGES: &str = "SELECT count(*) FROM status_page WHERE org_id = ?1";
const COLLECTORS: &str = "SELECT count(*) FROM location WHERE org_id = ?1 AND kind = 'agent'";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Quota {
    pub max_monitors: Option<u32>,
    pub max_pages: Option<u32>,
    /// Private collectors. Shared ones belong to the platform.
    pub max_collectors: Option<u32>,
    pub min_interval_s: Option<u32>,
    /// Invitations and email channels, from midnight UTC.
    pub max_emails_per_day: Option<u32>,
}

/// What the organisation holds now, which may exceed a quota lowered afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Usage {
    pub monitors: i64,
    pub pages: i64,
    pub collectors: i64,
    pub fastest_interval_s: Option<i64>,
    pub emails_today: u32,
}

/// The emails sent for an organisation on one UTC day. Only the last day is kept.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Emails {
    day: i64,
    sent: u32,
}

fn key(scope: OrgScope) -> String {
    format!("quota.organisation.{}", scope.org_id)
}

fn emails_key(scope: OrgScope) -> String {
    format!("quota.emails.{}", scope.org_id)
}

/// What the pages of an organisation send. Confirmations have a limit of their own: strangers ask
/// for them, and must not use up what the subscribers wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageEmail {
    News,
    Confirmation,
}

/// The messages of one kind that an organisation may send in the day, and those it has left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageEmailAllowance {
    pub limit: u32,
    pub left: u32,
}

fn page_emails_key(scope: OrgScope, kind: PageEmail) -> String {
    match kind {
        PageEmail::News => format!("quota.page_emails.{}", scope.org_id),
        PageEmail::Confirmation => format!("quota.page_confirmations.{}", scope.org_id),
    }
}

fn stored<T: DeserializeOwned>(conn: &Connection, key: &str) -> Result<Option<T>> {
    conn.query_row("SELECT value FROM setting WHERE key = ?1", [key], |row| {
        row.get::<_, String>(0)
    })
    .optional()?
    .map(|value| serde_json::from_str(&value).or_code("invalid stored quota"))
    .transpose()
}

fn store<T: Serialize>(tx: &Transaction<'_>, key: &str, value: &T) -> Result<()> {
    let value = serde_json::to_string(value).or_code("cannot encode quota")?;
    tx.execute(
        "INSERT INTO setting (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [key, &value],
    )?;
    Ok(())
}

impl Quota {
    pub fn validate(self) -> Result<Self> {
        match self.min_interval_s {
            Some(seconds) if !(20..=86_400).contains(&seconds) => Err(invalid("min_interval_s")),
            _ => Ok(self),
        }
    }

    pub fn require_every_limit(self) -> Result<()> {
        let missing: Vec<_> = [
            ("max_monitors", self.max_monitors),
            ("max_pages", self.max_pages),
            ("max_collectors", self.max_collectors),
            ("min_interval_s", self.min_interval_s),
            ("max_emails_per_day", self.max_emails_per_day),
        ]
        .into_iter()
        .filter(|(_, limit)| limit.is_none())
        .map(|(field, _)| FieldError {
            field,
            code: "required",
        })
        .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(Error::Validation(missing))
        }
    }

    pub fn load(conn: &Connection, scope: OrgScope) -> Result<Self> {
        Ok(stored(conn, &key(scope))?.unwrap_or_default())
    }

    pub fn save(self, tx: &Transaction<'_>, scope: OrgScope) -> Result<()> {
        if self == Self::default() {
            tx.execute("DELETE FROM setting WHERE key = ?1", [key(scope)])?;
            return Ok(());
        }
        store(tx, &key(scope), &self)
    }
}

/// For the deletion of the organisation, whose identifier may be given again.
pub(crate) fn forget(tx: &Transaction<'_>, scope: OrgScope) -> Result<()> {
    tx.execute(
        "DELETE FROM setting WHERE key IN (?1, ?2, ?3, ?4, ?5)",
        [
            key(scope),
            emails_key(scope),
            page_emails_key(scope, PageEmail::News),
            page_emails_key(scope, PageEmail::Confirmation),
            format!("quota.sms.{}", scope.org_id),
        ],
    )?;
    Ok(())
}

impl Emails {
    fn load(conn: &Connection, key: &str, now: i64) -> Result<Self> {
        let day = now.div_euclid(clock::DAY);
        let last: Option<Self> = stored(conn, key)?;
        Ok(last.filter(|emails| emails.day == day).unwrap_or(Self { day, sent: 0 }))
    }
}

pub(crate) fn has_room_for_email(conn: &Connection, scope: OrgScope, now: i64) -> Result<bool> {
    let limit = Quota::load(conn, scope)?.max_emails_per_day;
    let sent = Emails::load(conn, &emails_key(scope), now)?.sent;
    Ok(limit.is_none_or(|limit| sent < limit))
}

/// The emails to the subscribers of its pages have the same daily limit, counted apart: they must
/// not use up what the organisation needs for its own alerts.
pub(crate) fn page_email_allowance(
    conn: &Connection,
    scope: OrgScope,
    kind: PageEmail,
    now: i64,
) -> Result<Option<PageEmailAllowance>> {
    let Some(limit) = Quota::load(conn, scope)?.max_emails_per_day else {
        return Ok(None);
    };
    let sent = Emails::load(conn, &page_emails_key(scope, kind), now)?.sent;
    let left = limit.saturating_sub(sent);
    Ok(Some(PageEmailAllowance { limit, left }))
}

pub(crate) fn has_room_for_page_email(conn: &Connection, scope: OrgScope, kind: PageEmail, now: i64) -> Result<bool> {
    Ok(page_email_allowance(conn, scope, kind, now)?.is_none_or(|allowance| allowance.left > 0))
}

/// Counted before the message leaves, since several leave at once.
pub(crate) fn admit_page_email(tx: &Transaction<'_>, scope: OrgScope, kind: PageEmail, now: i64) -> Result<bool> {
    if !has_room_for_page_email(tx, scope, kind, now)? {
        return Ok(false);
    }
    add_one(tx, &page_emails_key(scope, kind), now)?;
    Ok(true)
}

/// The message counted at `now` has not left.
pub(crate) fn return_page_email(tx: &Transaction<'_>, scope: OrgScope, kind: PageEmail, now: i64) -> Result<()> {
    let key = page_emails_key(scope, kind);
    let mut emails = Emails::load(tx, &key, now)?;
    emails.sent = emails.sent.saturating_sub(1);
    store(tx, &key, &emails)
}

pub(crate) fn sms_remaining(conn: &Connection, scope: OrgScope, limit: u32, now: i64) -> Result<u32> {
    Ok(limit.saturating_sub(Emails::load(conn, &format!("quota.sms.{}", scope.org_id), now)?.sent))
}

pub(crate) fn admit_sms(tx: &Transaction<'_>, scope: OrgScope, limit: u32, now: i64) -> Result<bool> {
    let left = sms_remaining(tx, scope, limit, now)?;
    if left <= 1 {
        crate::subscribers::sms::queue_limit_alert(tx, scope, now)?;
    }
    if left > 0 {
        add_one(tx, &format!("quota.sms.{}", scope.org_id), now)?;
    }
    Ok(left > 0)
}

pub(crate) fn count_email(tx: &Transaction<'_>, scope: OrgScope, now: i64) -> Result<()> {
    add_one(tx, &emails_key(scope), now)
}

fn add_one(tx: &Transaction<'_>, key: &str, now: i64) -> Result<()> {
    let mut emails = Emails::load(tx, key, now)?;
    emails.sent = emails.sent.saturating_add(1);
    store(tx, key, &emails)
}

/// Counts an email that a member asks for, or refuses it.
pub(crate) fn admit_email(tx: &Transaction<'_>, scope: OrgScope, now: i64) -> Result<()> {
    if !has_room_for_email(tx, scope, now)? {
        return Err(refused("emails_reached"));
    }
    count_email(tx, scope, now)
}

impl Usage {
    pub fn load(conn: &Connection, scope: OrgScope, now: i64) -> Result<Self> {
        Ok(Self {
            monitors: count(conn, scope, MONITORS)?,
            pages: count(conn, scope, PAGES)?,
            collectors: count(conn, scope, COLLECTORS)?,
            fastest_interval_s: conn.query_row(
                "SELECT min(min(interval, retry_interval)) FROM monitor WHERE org_id = ?1 AND kind <> 'group'",
                [scope.org_id],
                |row| row.get(0),
            )?,
            emails_today: Emails::load(conn, &emails_key(scope), now)?.sent,
        })
    }
}

pub(super) fn refused(code: &'static str) -> Error {
    Error::Validation(vec![FieldError { field: FIELD, code }])
}

fn count(conn: &Connection, scope: OrgScope, sql: &str) -> Result<i64> {
    Ok(conn.query_row(sql, [scope.org_id], |row| row.get(0))?)
}

fn room(conn: &Connection, scope: OrgScope, limit: Option<u32>, sql: &str, code: &'static str) -> Result<()> {
    match limit {
        Some(limit) if count(conn, scope, sql)? >= i64::from(limit) => Err(refused(code)),
        _ => Ok(()),
    }
}

pub(super) fn check_monitor(conn: &Connection, scope: OrgScope, monitor: &Monitor, creating: bool) -> Result<()> {
    let quota = Quota::load(conn, scope)?;
    if creating {
        room(conn, scope, quota.max_monitors, MONITORS, "monitors_reached")?;
    }
    let Some(minimum) = quota.min_interval_s.filter(|_| !matches!(monitor.kind, Kind::Group)) else {
        return Ok(());
    };
    // A failing monitor is checked at the retry interval, for as long as it fails.
    let refused: Vec<_> = [
        ("interval", monitor.timing.interval),
        ("retry_interval", monitor.timing.retry_interval),
    ]
    .into_iter()
    .filter(|(_, seconds)| *seconds < minimum)
    .map(|(field, _)| FieldError {
        field,
        code: BELOW_MINIMUM,
    })
    .collect();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(Error::Validation(refused))
    }
}

pub(super) fn check_new_page(conn: &Connection, scope: OrgScope) -> Result<()> {
    let quota = Quota::load(conn, scope)?;
    room(conn, scope, quota.max_pages, PAGES, "pages_reached")
}

pub(super) fn check_new_collector(conn: &Connection, scope: OrgScope) -> Result<()> {
    let quota = Quota::load(conn, scope)?;
    room(conn, scope, quota.max_collectors, COLLECTORS, "collectors_reached")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;
    use crate::monitor::Timing;
    use crate::store::{monitors, Store};

    const SCOPE: OrgScope = OrgScope { org_id: 1 };

    fn monitor(name: &str, kind: Kind, interval: u32) -> Monitor {
        Monitor {
            id: 0,
            org_id: SCOPE.org_id,
            name: name.into(),
            description: None,
            active: true,
            location_id: 1,
            kind,
            timing: Timing {
                interval,
                retry_interval: interval,
                ..Timing::default()
            },
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        }
    }

    async fn limit(store: &Store, quota: Quota) {
        store.write(move |tx| quota.save(tx, SCOPE)).await.unwrap();
    }

    fn refusals(outcome: Result<Monitor>) -> Vec<(&'static str, &'static str)> {
        match outcome {
            Err(Error::Validation(fields)) => fields.iter().map(|error| (error.field, error.code)).collect(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_organisation_has_no_limit_until_one_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        for index in 0..12 {
            let probe = monitor(&format!("Probe {index}"), Kind::Push, 60);
            monitors::create(&SCOPE, &store, &key, probe).await.unwrap();
        }
        let (quota, usage) = store
            .read(|conn| Ok((Quota::load(conn, SCOPE)?, Usage::load(conn, SCOPE, 0)?)))
            .await
            .unwrap();
        assert_eq!(quota, Quota::default());
        assert_eq!((usage.monitors, usage.fastest_interval_s), (12, Some(60)));
    }

    #[tokio::test]
    async fn a_reached_limit_refuses_additions_and_leaves_changes_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let quota = Quota {
            max_monitors: Some(1),
            ..Quota::default()
        };
        limit(&store, quota).await;
        let mut kept = monitors::create(&SCOPE, &store, &key, monitor("Kept", Kind::Push, 60))
            .await
            .unwrap();
        let refused = monitors::create(&SCOPE, &store, &key, monitor("Group", Kind::Group, 60)).await;
        assert_eq!(refusals(refused), [(FIELD, "monitors_reached")]);

        kept.name = "Renamed".into();
        monitors::update(&SCOPE, &store, &key, kept).await.unwrap();
    }

    #[tokio::test]
    async fn the_minimum_interval_applies_to_creations_and_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let earlier = monitors::create(&SCOPE, &store, &key, monitor("Earlier", Kind::Push, 60))
            .await
            .unwrap();
        let quota = Quota {
            min_interval_s: Some(300),
            ..Quota::default()
        };
        limit(&store, quota).await;
        let both = [("interval", BELOW_MINIMUM), ("retry_interval", BELOW_MINIMUM)];
        let created = monitors::create(&SCOPE, &store, &key, monitor("Fast", Kind::Push, 299)).await;
        assert_eq!(refusals(created), both);
        assert_eq!(refusals(monitors::update(&SCOPE, &store, &key, earlier).await), both);

        let mut retries = monitor("Retries", Kind::Push, 300);
        retries.timing.retry_interval = 20;
        let created = monitors::create(&SCOPE, &store, &key, retries).await;
        assert_eq!(refusals(created), [("retry_interval", BELOW_MINIMUM)]);

        monitors::create(&SCOPE, &store, &key, monitor("Slow", Kind::Push, 300))
            .await
            .unwrap();
        monitors::create(&SCOPE, &store, &key, monitor("Group", Kind::Group, 60))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_emails_of_a_day_are_limited_until_midnight() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let evening = 20_000 * clock::DAY - 60;
        let send = async |now: i64| store.write(move |tx| admit_email(tx, SCOPE, now)).await;
        for _ in 0..3 {
            send(evening).await.unwrap();
        }
        let quota = Quota {
            max_emails_per_day: Some(4),
            ..Quota::default()
        };
        limit(&store, quota).await;
        send(evening).await.unwrap();
        assert_eq!(send(evening).await, Err(refused("emails_reached")));
        let other = OrgScope { org_id: 2 };
        store.write(move |tx| admit_email(tx, other, evening)).await.unwrap();
        send(evening + 60).await.unwrap();
        let usage = store
            .read(move |conn| Usage::load(conn, SCOPE, evening + 60))
            .await
            .unwrap();
        assert_eq!(usage.emails_today, 1);
    }

    #[tokio::test]
    async fn removing_every_limit_removes_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let quota = Quota {
            max_pages: Some(0),
            ..Quota::default()
        };
        limit(&store, quota).await;
        assert_eq!(store.read(|conn| Quota::load(conn, SCOPE)).await.unwrap(), quota);
        limit(&store, Quota::default()).await;
        let rows: i64 = store
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT count(*) FROM setting WHERE key LIKE 'quota.%'", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }
}
