use super::repo::{rows, Change, IncidentRepo};
use super::*;
use crate::store::pages::email_enabled_in;
use crate::subscribers::maintenance as email;
use rusqlite::{params, OptionalExtension, Row};

pub struct MaintenanceTarget<'a> {
    pub maintenance_id: i64,
    pub occurrence: &'a str,
    pub page_id: i64,
    pub monitor_ids: &'a [i64],
}

pub trait MaintenanceSource: Send + Sync {
    /// Resolve a stable Phase 2 occurrence key to its current half-open UTC window.
    /// Check organisation, rule ownership and coverage of the scoped page/monitors.
    /// Return NotFound for a removed occurrence or an invalid target.
    fn occurrence(&self, scope: &OrgScope, conn: &Connection, target: MaintenanceTarget<'_>) -> Result<Window>;
}

pub(crate) struct ReviewedAnnouncement {
    pub window: Window,
    pub announcement: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceStatus {
    Scheduled,
    InProgress,
    Completed,
}

#[derive(Debug)]
pub struct PublishedMaintenance {
    pub public_id: String,
    pub name: String,
    pub window: Window,
    pub status: MaintenanceStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub component_ids: Vec<String>,
    pub updates: Vec<MaintenanceUpdate>,
}

#[derive(Debug)]
pub struct MaintenanceUpdate {
    pub public_id: String,
    pub body: String,
    pub status: MaintenanceStatus,
    pub display_at: i64,
}

struct Notice {
    id: i64,
    maintenance_id: i64,
    occurrence: String,
    public_id: String,
    update_id: String,
    name: String,
    body_text: String,
    created_at: i64,
    updated_at: i64,
}

const NOTICE_FIELDS: &str =
    "id, maintenance_id, occurrence, public_id, update_id, name, body_text, created_at, updated_at";

impl IncidentRepo {
    pub(super) fn announce(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        rule: i64,
        input: AnnounceMaintenance,
        review: Option<ReviewedAnnouncement>,
        now: i64,
    ) -> Result<Change> {
        self.require_published_page(scope, tx, input.page_id)?;
        validate_name(&input.name, "name")?;
        if input.occurrence.is_empty() || input.occurrence.len() > 200 || input.occurrence.chars().any(char::is_control)
        {
            return Err(invalid("occurrence"));
        }
        let text = plain_text::body(&input.body_markdown)?;
        let components =
            self.validate_components(scope, tx, input.page_id, input.component_ids.iter().copied(), true)?;
        let window = match self.occurrence(scope, tx, input.page_id, rule, &input.occurrence, &components) {
            Err(Error::NotFound) if review.is_some() => return Err(invalid("occurrence")),
            current => current?,
        };
        if let Some(review) = review {
            if window != review.window || window.starts_at <= now {
                return Err(invalid("occurrence"));
            }
            if let Some(id) = review.announcement {
                let active = tx
                    .prepare(
                        "SELECT 1 FROM maintenance_announcement
                     WHERE org_id = ?1 AND page_id = ?2 AND maintenance_id = ?3 AND occurrence = ?4
                       AND id = ?5 AND withdrawn = 0",
                    )?
                    .exists(params![scope.org_id, input.page_id, rule, input.occurrence, id])?;
                if !active {
                    return Err(invalid("review"));
                }
            }
        }
        if input.reminder_hours == Some(0) || input.reminder_hours.is_some() && input.notify_subscribers != Some(true) {
            return Err(invalid("reminder_hours"));
        }

        let (id, public_id) = tx.query_row(
            "INSERT INTO maintenance_announcement
                 (org_id, page_id, maintenance_id, occurrence, name, body_markdown, body_text, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT (org_id, maintenance_id, page_id, occurrence) DO UPDATE SET
                 name = excluded.name, body_markdown = excluded.body_markdown, body_text = excluded.body_text,
                 updated_at = max(maintenance_announcement.updated_at, excluded.updated_at),
                 email_due_at = CASE WHEN withdrawn = 1 THEN NULL ELSE email_due_at END, withdrawn = 0
             RETURNING id, public_id",
            params![
                scope.org_id,
                input.page_id,
                rule,
                input.occurrence,
                input.name,
                input.body_markdown,
                text,
                now
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.execute(
            "DELETE FROM maintenance_announcement_component WHERE org_id = ?1 AND page_id = ?2 AND announcement_id = ?3",
            params![scope.org_id, input.page_id, id],
        )?;
        for component in &input.component_ids {
            tx.execute(
                "INSERT INTO maintenance_announcement_component (org_id, page_id, announcement_id, component_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![scope.org_id, input.page_id, id, component],
            )?;
        }
        tx.execute(
            "DELETE FROM page_delivery WHERE announcement_id = ?1 AND maintenance_message = 'cancellation'",
            [id],
        )?;
        let (started, hours): (Option<i64>, Option<u32>) = tx.query_row(
            "SELECT email_started_at, reminder_hours FROM maintenance_announcement WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let reminder_hours = if input.notify_subscribers == Some(true) {
            input.reminder_hours
        } else {
            hours
        };
        let notify_subscribers = started.is_some() || input.notify_subscribers == Some(true);
        if notify_subscribers && started.is_none() {
            if window.starts_at <= now || !email_enabled_in(scope, tx, input.page_id)? {
                return Err(invalid("notify_subscribers"));
            }
            tx.execute(
                "UPDATE maintenance_announcement SET email_started_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            email::queue(
                tx,
                *scope,
                input.page_id,
                id,
                "announcement",
                now,
                window.starts_at.min(now + email::KEEP_FOR),
                now,
            )?;
        }
        if notify_subscribers && (started.is_none() || hours != reminder_hours) {
            email::reschedule(tx, id, reminder_hours, window.starts_at, now)?;
        }
        Change::new(
            Announcement {
                id,
                page_id: input.page_id,
                public_id,
                occurrence: input.occurrence,
                name: input.name,
                body_markdown: input.body_markdown,
                component_ids: input.component_ids,
                notify_subscribers,
                reminder_hours,
            },
            id,
            Some(input.page_id),
        )
    }

    pub(super) fn withdraw(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        rule: i64,
        id: i64,
        now: i64,
    ) -> Result<Change> {
        let page_id = tx
            .query_row(
                "UPDATE maintenance_announcement SET withdrawn = 1
             WHERE org_id = ?1 AND maintenance_id = ?2 AND id = ?3 AND withdrawn = 0 RETURNING page_id",
                params![scope.org_id, rule, id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        email::cancel(tx, id, now)?;
        Change::new(serde_json::json!({"id": id, "withdrawn": true}), id, Some(page_id))
    }

    pub async fn announcement(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        rule: i64,
        id: i64,
    ) -> Result<Announcement> {
        let scope = *scope;
        let authority = authority.clone();
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let mut notice = tx
                    .query_row(
                        "SELECT page_id, occurrence, public_id, name, body_markdown, email_started_at IS NOT NULL,
                                reminder_hours FROM maintenance_announcement
                 WHERE org_id = ?1 AND maintenance_id = ?2 AND id = ?3 AND withdrawn = 0",
                        params![scope.org_id, rule, id],
                        |r| {
                            Ok(Announcement {
                                id,
                                page_id: r.get(0)?,
                                occurrence: r.get(1)?,
                                public_id: r.get(2)?,
                                name: r.get(3)?,
                                body_markdown: r.get(4)?,
                                component_ids: vec![],
                                notify_subscribers: r.get(5)?,
                                reminder_hours: r.get(6)?,
                            })
                        },
                    )
                    .optional()?
                    .ok_or(Error::NotFound)?;
                repo.authorize_page(&scope, &tx, &authority, notice.page_id)?;
                notice.component_ids = component_ids(&scope, &tx, notice.page_id, id)?;
                Ok(notice)
            })
            .await
    }

    pub fn published_maintenances_in(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        range: Window,
        now: i64,
    ) -> Result<Vec<PublishedMaintenance>> {
        self.require_published_page(scope, conn, page_id)?;
        let notices = rows(
            conn,
            &format!(
            "SELECT {NOTICE_FIELDS} FROM maintenance_announcement WHERE org_id = ?1 AND page_id = ?2 AND withdrawn = 0"
        ),
            params![scope.org_id, page_id],
            read_notice,
        )?;

        let mut events = Vec::new();
        for notice in notices {
            match self.project_notice(scope, conn, page_id, notice, now) {
                Ok(event) if event.window.starts_at < range.ends_at && event.window.ends_at > range.starts_at => {
                    events.push(event);
                }
                Ok(_) | Err(Error::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        events.sort_unstable_by(|a, b| (b.window.starts_at, &b.public_id).cmp(&(a.window.starts_at, &a.public_id)));
        Ok(events)
    }

    pub fn published_maintenance_in(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        public_id: &str,
        now: i64,
    ) -> Result<PublishedMaintenance> {
        self.require_published_page(scope, conn, page_id)?;
        let record = conn
            .query_row(
                &format!(
                    "SELECT {NOTICE_FIELDS} FROM maintenance_announcement
             WHERE org_id = ?1 AND page_id = ?2 AND public_id = ?3 AND withdrawn = 0"
                ),
                params![scope.org_id, page_id, public_id],
                read_notice,
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        self.project_notice(scope, conn, page_id, record, now)
    }

    fn project_notice(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        notice: Notice,
        now: i64,
    ) -> Result<PublishedMaintenance> {
        let ids = component_ids(scope, conn, page_id, notice.id)?;
        let components = self.validate_components(scope, conn, page_id, ids.into_iter(), false)?;
        let window = self.occurrence(
            scope,
            conn,
            page_id,
            notice.maintenance_id,
            &notice.occurrence,
            &components,
        )?;
        let mut updates = vec![MaintenanceUpdate {
            public_id: notice.update_id.clone(),
            body: notice.body_text.clone(),
            status: MaintenanceStatus::Scheduled,
            display_at: notice.created_at,
        }];
        if now >= window.starts_at {
            updates.push(MaintenanceUpdate {
                public_id: format!("{}-start", notice.update_id),
                body: notice.body_text.clone(),
                status: MaintenanceStatus::InProgress,
                display_at: notice.created_at.max(window.starts_at),
            });
        }
        if now >= window.ends_at {
            updates.push(MaintenanceUpdate {
                public_id: format!("{}-end", notice.update_id),
                body: notice.body_text,
                status: MaintenanceStatus::Completed,
                display_at: notice.created_at.max(window.ends_at),
            });
        }
        updates.reverse();
        Ok(PublishedMaintenance {
            public_id: notice.public_id,
            name: notice.name,
            window,
            status: updates[0].status,
            created_at: notice.created_at,
            updated_at: notice.updated_at.max(updates[0].display_at),
            component_ids: components
                .into_iter()
                .filter(|component| component.published)
                .map(|component| component.public_id)
                .collect(),
            updates,
        })
    }

    fn occurrence(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        rule: i64,
        key: &str,
        components: &[Component],
    ) -> Result<Window> {
        let monitors: Vec<i64> = components
            .iter()
            .map(|component| component.monitor_id)
            .collect::<Option<_>>()
            .ok_or(Error::NotFound)?;
        let window = self.ports.maintenance.occurrence(
            scope,
            conn,
            MaintenanceTarget {
                maintenance_id: rule,
                occurrence: key,
                page_id,
                monitor_ids: &monitors,
            },
        )?;
        if window.starts_at < 0 || window.ends_at <= window.starts_at {
            return Err(Error::Code("invalid maintenance scheduler window"));
        }
        Ok(window)
    }
}

pub(super) fn announcement_page(scope: &OrgScope, conn: &Connection, rule: i64, id: i64) -> Result<i64> {
    conn.query_row(
        "SELECT page_id FROM maintenance_announcement WHERE org_id = ?1 AND maintenance_id = ?2 AND id = ?3",
        params![scope.org_id, rule, id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn component_ids(scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<Vec<i64>> {
    rows(
        conn,
        "SELECT component_id FROM maintenance_announcement_component
         WHERE org_id = ?1 AND page_id = ?2 AND announcement_id = ?3 ORDER BY component_id",
        params![scope.org_id, page_id, id],
        |r| r.get(0),
    )
}

fn read_notice(r: &Row<'_>) -> rusqlite::Result<Notice> {
    Ok(Notice {
        id: r.get(0)?,
        maintenance_id: r.get(1)?,
        occurrence: r.get(2)?,
        public_id: r.get(3)?,
        update_id: r.get(4)?,
        name: r.get(5)?,
        body_text: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}
