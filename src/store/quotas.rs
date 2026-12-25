//! What one organisation may hold. An absent limit is no limit, which is the only state of a
//! self-hosted instance. The checks run in the transaction that writes, whatever the caller.

use super::OrgScope;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::monitor::{Kind, Monitor};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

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
}

/// What the organisation holds now, which may exceed a quota lowered afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Usage {
    pub monitors: i64,
    pub pages: i64,
    pub collectors: i64,
    pub fastest_interval_s: Option<i64>,
}

fn key(scope: OrgScope) -> String {
    format!("quota.organisation.{}", scope.org_id)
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
        let stored = conn
            .query_row("SELECT value FROM setting WHERE key = ?1", [key(scope)], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        match stored {
            Some(value) => serde_json::from_str(&value).or_code("invalid stored quota"),
            None => Ok(Self::default()),
        }
    }

    pub fn save(self, tx: &Transaction<'_>, scope: OrgScope) -> Result<()> {
        if self == Self::default() {
            return Self::clear(tx, scope);
        }
        let value = serde_json::to_string(&self).or_code("cannot encode quota")?;
        tx.execute(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key(scope), value],
        )?;
        Ok(())
    }

    /// Also called with the deletion of the organisation, whose identifier may be given again.
    pub fn clear(tx: &Transaction<'_>, scope: OrgScope) -> Result<()> {
        tx.execute("DELETE FROM setting WHERE key = ?1", [key(scope)])?;
        Ok(())
    }
}

impl Usage {
    pub fn load(conn: &Connection, scope: OrgScope) -> Result<Self> {
        Ok(Self {
            monitors: count(conn, scope, MONITORS)?,
            pages: count(conn, scope, PAGES)?,
            collectors: count(conn, scope, COLLECTORS)?,
            fastest_interval_s: conn.query_row(
                "SELECT min(min(interval, retry_interval)) FROM monitor WHERE org_id = ?1 AND kind <> 'group'",
                [scope.org_id],
                |row| row.get(0),
            )?,
        })
    }
}

fn count(conn: &Connection, scope: OrgScope, sql: &str) -> Result<i64> {
    Ok(conn.query_row(sql, [scope.org_id], |row| row.get(0))?)
}

fn room(conn: &Connection, scope: OrgScope, limit: Option<u32>, sql: &str, code: &'static str) -> Result<()> {
    match limit {
        Some(limit) if count(conn, scope, sql)? >= i64::from(limit) => {
            Err(Error::Validation(vec![FieldError { field: FIELD, code }]))
        }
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
            .read(|conn| Ok((Quota::load(conn, SCOPE)?, Usage::load(conn, SCOPE)?)))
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
