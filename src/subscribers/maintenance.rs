pub(crate) use super::delivery::KEEP_FOR;
use super::delivery::{room, title, Envelope};
use super::{message, Subscribers};
use crate::error::{Error, Result};
use crate::public_json::PagePublication;
use crate::store::pages::email_enabled_in;
use crate::store::public_status::PublishedPage;
use crate::store::OrgScope;
use rusqlite::{params, OptionalExtension, Transaction};

pub(crate) fn reminder_due(start: i64, hours: Option<u32>, now: i64) -> Option<i64> {
    hours
        .map(|hours| start - i64::from(hours) * 3600)
        .filter(|at| *at > now)
}

pub(crate) fn reschedule(tx: &Transaction<'_>, id: i64, hours: Option<u32>, start: i64, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM page_delivery WHERE announcement_id = ?1 AND maintenance_message = 'reminder'",
        [id],
    )?;
    tx.execute(
        "UPDATE maintenance_announcement SET reminder_hours = ?2, email_due_at = ?3 WHERE id = ?1",
        params![id, hours, reminder_due(start, hours, now)],
    )?;
    tx.execute(
        "UPDATE page_delivery SET expires_at = min(?2, ?3 + (
             SELECT email_started_at FROM maintenance_announcement WHERE id = ?1
         ))
         WHERE announcement_id = ?1 AND maintenance_message = 'announcement'",
        params![id, start, KEEP_FOR],
    )?;
    Ok(())
}

pub(crate) fn cancel(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM page_delivery WHERE announcement_id = ?1 AND maintenance_message <> 'cancellation'",
        [id],
    )?;
    tx.execute(
        "UPDATE maintenance_announcement SET withdrawn = 1, email_due_at = ?2
         WHERE id = ?1 AND email_started_at IS NOT NULL",
        params![id, now],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn queue(
    tx: &Transaction<'_>,
    scope: OrgScope,
    page: i64,
    id: i64,
    message: &str,
    due: i64,
    expires: i64,
    now: i64,
) -> Result<()> {
    if expires <= now || !email_enabled_in(&scope, tx, page)? {
        return Ok(());
    }
    let room = room(tx, scope, None, now)?;
    tx.execute(
        "INSERT INTO page_delivery
             (org_id, page_id, subscriber_id, announcement_id, maintenance_message, expires_at, next_attempt_at)
         SELECT s.org_id, s.page_id, s.id, ?3, ?4, ?6, ?7
         FROM page_subscriber AS s LEFT JOIN page_subscriber_maintenance AS sent
           ON (sent.org_id, sent.page_id, sent.announcement_id, sent.subscriber_id) = (s.org_id, s.page_id, ?3, s.id)
         WHERE s.org_id = ?1 AND s.page_id = ?2 AND s.kind = 'email' AND CASE ?4
             WHEN 'cancellation' THEN sent.announced_at IS NOT NULL
             WHEN 'reminder' THEN sent.announced_at < ?5 AND sent.reminded = 0
             ELSE s.whole_page = 1 OR EXISTS (
                 SELECT 1 FROM page_subscriber_component AS c
                 JOIN maintenance_announcement_component AS x
                   ON (x.org_id, x.page_id, x.component_id) = (c.org_id, c.page_id, c.component_id)
                 WHERE (c.org_id, c.page_id, c.subscriber_id) = (s.org_id, s.page_id, s.id) AND x.announcement_id = ?3
             )
         END ORDER BY s.id LIMIT ?8",
        params![scope.org_id, page, id, message, due, expires, now, room],
    )?;
    Ok(())
}

pub(super) fn accepted(
    tx: &Transaction<'_>,
    scope: OrgScope,
    page: i64,
    id: i64,
    subscriber: i64,
    message: &str,
    now: i64,
) -> Result<()> {
    let key = params![scope.org_id, page, id, subscriber];
    if message == "announcement" {
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO page_subscriber_maintenance
                 (org_id, page_id, announcement_id, subscriber_id, announced_at)
             SELECT a.org_id, a.page_id, a.id, s.id, ?5
             FROM maintenance_announcement AS a JOIN page_subscriber AS s USING (org_id, page_id)
             WHERE a.org_id = ?1 AND a.page_id = ?2 AND a.id = ?3 AND s.id = ?4",
            params![scope.org_id, page, id, subscriber, now],
        )?;
        if inserted != 0 {
            // The withdrawal may have been processed while SMTP was accepting the announcement.
            tx.execute(
                "UPDATE maintenance_announcement SET email_due_at = coalesce(email_due_at, ?2)
                 WHERE id = ?1 AND withdrawn = 1",
                params![id, now],
            )?;
        }
    } else if message == "reminder" {
        tx.execute(
            "UPDATE page_subscriber_maintenance SET reminded = 1
             WHERE (org_id, page_id, announcement_id, subscriber_id) = (?1, ?2, ?3, ?4)",
            key,
        )?;
        tx.execute(
            "DELETE FROM page_delivery WHERE announcement_id = ?1 AND subscriber_id = ?2
             AND maintenance_message = 'reminder'",
            params![id, subscriber],
        )?;
    }
    Ok(())
}

impl Subscribers {
    pub(super) async fn maintenance_due(&self, now: i64) -> Result<()> {
        if !self.mail {
            return Ok(());
        }
        let repo = self.pages.clone();
        self.store
            .write(move |tx| {
                let mut statement = tx.prepare(
                    "SELECT a.id, a.org_id, a.page_id, a.public_id, a.withdrawn, a.email_due_at
                     FROM maintenance_announcement AS a JOIN organization AS o ON o.id = a.org_id
                     WHERE a.email_due_at <= ?1 AND o.suspended_at IS NULL
                     ORDER BY a.email_due_at, a.id LIMIT 100",
                )?;
                let due = statement
                    .query_map([now], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            OrgScope { org_id: row.get(1)? },
                            row.get(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, bool>(4)?,
                            row.get::<_, i64>(5)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (id, scope, page, public_id, withdrawn, at) in due {
                    if withdrawn {
                        queue(tx, scope, page, id, "cancellation", at, at + KEEP_FOR, now)?;
                        tx.execute(
                            "DELETE FROM page_subscriber_maintenance WHERE announcement_id = ?1",
                            [id],
                        )?;
                    } else {
                        match repo
                            .incidents
                            .published_maintenance_in(&scope, tx, page, &public_id, now)
                        {
                            Ok(event) => queue(
                                tx,
                                scope,
                                page,
                                id,
                                "reminder",
                                at,
                                (at + KEEP_FOR).min(event.window.starts_at),
                                now,
                            )?,
                            Err(Error::NotFound) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    tx.execute(
                        "UPDATE maintenance_announcement SET email_due_at = NULL WHERE id = ?1",
                        [id],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub(super) fn maintenance_envelope(
        &self,
        tx: &Transaction<'_>,
        page: &PublishedPage,
        subscriber: i64,
        id: i64,
        kind: &str,
        now: i64,
    ) -> Result<Option<Envelope>> {
        let scope = page.scope();
        let (public_id, name) = tx
            .query_row(
                "SELECT public_id, name FROM maintenance_announcement
                 WHERE org_id = ?1 AND page_id = ?2 AND id = ?3 AND withdrawn = ?4",
                params![scope.org_id, page.id(), id, kind == "cancellation"],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let mut link = page.canonical_url().to_owned();
        let event = if kind == "cancellation" {
            None
        } else {
            let event = self
                .pages
                .incidents
                .published_maintenance_in(&scope, tx, page.id(), &public_id, now)?;
            if event.window.starts_at <= now {
                return Ok(None);
            }
            link += &format!("incidents/{public_id}");
            Some(event)
        };
        let leave = self.leave_url(page, subscriber)?;
        Ok(Some(Envelope {
            recipient: self.recipient(tx, page, subscriber)?,
            message: message::maintenance(
                page.locale(),
                &title(tx, page)?,
                &name,
                kind,
                event.as_ref(),
                &link,
                &leave,
            ),
            leave: Some(leave),
        }))
    }
}
