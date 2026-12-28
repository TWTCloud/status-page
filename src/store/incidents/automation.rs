//! Messages a page publishes without a person.
//!
//! The observer only opens and closes episodes. Everything visitors can read is
//! written by `advance`, from the rows of `incident_automation`. A person's
//! action on an incident deletes its rows in the same transaction, so that the
//! automation cannot speak after them.

use super::repo::{announce_again, incident_in, insert_update, rows, set_components, Draft, IncidentRepo};
use super::*;
use crate::engine::{Beat, Notify, Status};
use crate::http::admin::maintenance::active_in;
use crate::public_json::ComponentStatus as Shown;
use crate::store::engine::enqueue;
use crate::store::public_status::observe_in;
use crate::store::Store;
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;
use uuid::Uuid;

/// Services that fail within this time of each other share one incident. A
/// common cause is confirmed by each monitor at its own pace: with the usual
/// interval of 60 s, that leaves room for several retries.
const COMMON_FAILURE_S: i64 = 300;
/// How long a service must stay well before its incident is closed: ten checks
/// at the usual interval, and at least two for a monitor that runs less often.
const QUIET_S: i64 = 600;
/// How long to wait for another monitor of the same location to prove that the
/// location itself still reaches the network.
const LOCATION_PROOF_S: i64 = 90;
/// A monitor that has been down for longer than this says nothing about its location.
const WITNESS_S: i64 = 900;
/// A single slow answer is not a slowdown.
const SLOW_CHECKS: usize = 3;
const DELAYS_S: std::ops::RangeInclusive<u32> = 60..=86_400;
const DEFAULT_DELAY_S: u32 = 300;
const SERVICE: &str = "{service}";
const NAMES_SHOWN: usize = 5;
/// Each mention is replaced by up to five names, in a text that every visitor downloads.
const MAX_MENTIONS: usize = 10;
/// An unstable service would otherwise add two messages to its incident each time it comes back.
/// The number is odd because the last one before the closing must say that there is a problem.
const MAX_MESSAGES: i64 = 9;
/// When the rule in force lets the message of `incident_automation AS a` out, or NULL if it leaves
/// that to a person. It is never stored: a change of rule applies to the messages still waiting.
const PUBLISH_AT: &str = "(SELECT a.started_at + CASE coalesce(own.mode, rule.mode)
         WHEN 'immediate' THEN 0 WHEN 'delayed' THEN coalesce(own.delay_s, rule.delay_s) END
     FROM (SELECT 1)
     LEFT JOIN page_automation AS rule ON (rule.org_id, rule.page_id, rule.kind) = (a.org_id, a.page_id, a.kind)
     LEFT JOIN component_automation AS own
       ON (own.org_id, own.page_id, own.component_id, own.kind) = (a.org_id, a.page_id, a.component_id, a.kind))";

/* ------------------------------------------------------------------ Settings */

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageRule {
    pub mode: AutomationMode,
    #[serde(default = "default_delay")]
    pub delay_seconds: u32,
    /// Without a text of its own, the page uses the default one in its language.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body_markdown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRule {
    pub mode: AutomationMode,
    #[serde(default = "default_delay")]
    pub delay_seconds: u32,
}

/// A service that differs from its page, for one kind of event or for both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentRules {
    pub component_id: i64,
    #[serde(default)]
    pub outage: Option<ServiceRule>,
    #[serde(default)]
    pub slowdown: Option<ServiceRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomationSettings {
    pub outage: PageRule,
    pub slowdown: PageRule,
    #[serde(default)]
    pub components: Vec<ComponentRules>,
}

#[derive(Debug, Serialize)]
pub struct DefaultText {
    pub title: &'static str,
    pub body_markdown: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DefaultTexts {
    pub outage: DefaultText,
    pub slowdown: DefaultText,
}

#[derive(Debug, Serialize)]
pub struct AutomationView {
    #[serde(flatten)]
    pub settings: AutomationSettings,
    pub defaults: DefaultTexts,
}

fn default_delay() -> u32 {
    DEFAULT_DELAY_S
}

fn default_mode(kind: AutomationKind) -> AutomationMode {
    match kind {
        AutomationKind::Outage => AutomationMode::Manual,
        AutomationKind::Slowdown => AutomationMode::Off,
    }
}

/// Only what the monitoring knows: that a team is at work is for the team to say.
fn default_text(kind: AutomationKind, french: bool) -> DefaultText {
    let (title, body_markdown) = match (kind, french) {
        (AutomationKind::Outage, true) => (
            "Interruption : {service}",
            "Une interruption a été détectée sur {service}. Des nouvelles seront publiées sur cette page.",
        ),
        (AutomationKind::Outage, false) => (
            "Outage: {service}",
            "An outage was detected on {service}. News will be posted on this page.",
        ),
        (AutomationKind::Slowdown, true) => (
            "Ralentissement : {service}",
            "Un ralentissement a été détecté sur {service}. Des nouvelles seront publiées sur cette page.",
        ),
        (AutomationKind::Slowdown, false) => (
            "Slowdown: {service}",
            "A slowdown was detected on {service}. News will be posted on this page.",
        ),
    };
    DefaultText { title, body_markdown }
}

pub(crate) fn settings_in(scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<AutomationView> {
    let french = in_french(scope, conn, page_id)?;
    let page_rule = |kind| -> Result<PageRule> {
        Ok(conn
            .query_row(
                "SELECT mode, delay_s, title, body_markdown FROM page_automation
                 WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3",
                params![scope.org_id, page_id, kind],
                |row| {
                    Ok(PageRule {
                        mode: row.get(0)?,
                        delay_seconds: row.get(1)?,
                        title: row.get(2)?,
                        body_markdown: row.get(3)?,
                    })
                },
            )
            .optional()?
            .unwrap_or(PageRule {
                mode: default_mode(kind),
                delay_seconds: DEFAULT_DELAY_S,
                title: None,
                body_markdown: None,
            }))
    };
    let mut components: Vec<ComponentRules> = Vec::new();
    for (component_id, kind, rule) in rows(
        conn,
        "SELECT component_id, kind, mode, delay_s FROM component_automation
         WHERE org_id = ?1 AND page_id = ?2 ORDER BY component_id",
        params![scope.org_id, page_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, AutomationKind>(1)?,
                ServiceRule {
                    mode: row.get(2)?,
                    delay_seconds: row.get(3)?,
                },
            ))
        },
    )? {
        if components.last().is_none_or(|last| last.component_id != component_id) {
            components.push(ComponentRules {
                component_id,
                outage: None,
                slowdown: None,
            });
        }
        if let Some(last) = components.last_mut() {
            match kind {
                AutomationKind::Outage => last.outage = Some(rule),
                AutomationKind::Slowdown => last.slowdown = Some(rule),
            }
        }
    }
    Ok(AutomationView {
        settings: AutomationSettings {
            outage: page_rule(AutomationKind::Outage)?,
            slowdown: page_rule(AutomationKind::Slowdown)?,
            components,
        },
        defaults: DefaultTexts {
            outage: default_text(AutomationKind::Outage, french),
            slowdown: default_text(AutomationKind::Slowdown, french),
        },
    })
}

/// Replace every rule of the page. The caller has checked that the page is in this scope.
pub(crate) fn save_settings_in(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    settings: AutomationSettings,
) -> Result<()> {
    for table in ["page_automation", "component_automation"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE org_id = ?1 AND page_id = ?2"),
            params![scope.org_id, page_id],
        )?;
    }
    for (kind, rule) in [
        (AutomationKind::Outage, settings.outage),
        (AutomationKind::Slowdown, settings.slowdown),
    ] {
        check_rule(kind, rule.mode, rule.delay_seconds)?;
        let title = rule.title.filter(|text| !text.trim().is_empty());
        let body = rule.body_markdown.filter(|text| !text.trim().is_empty());
        if let Some(title) = &title {
            validate_name(title, "title")?;
        }
        if let Some(body) = &body {
            let text = plain_text::body(body)?;
            if [body, &text]
                .iter()
                .any(|text| text.matches(SERVICE).count() > MAX_MENTIONS)
            {
                return Err(invalid("body_markdown"));
            }
        }
        tx.execute(
            "INSERT INTO page_automation (org_id, page_id, kind, mode, delay_s, title, body_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![scope.org_id, page_id, kind, rule.mode, rule.delay_seconds, title, body],
        )?;
    }
    let mut seen = HashSet::new();
    for service in settings.components {
        let known: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND id = ?3)",
            params![scope.org_id, page_id, service.component_id],
            |row| row.get(0),
        )?;
        if !known || !seen.insert(service.component_id) {
            return Err(invalid("components"));
        }
        for (kind, rule) in [
            (AutomationKind::Outage, service.outage),
            (AutomationKind::Slowdown, service.slowdown),
        ] {
            let Some(rule) = rule else { continue };
            check_rule(kind, rule.mode, rule.delay_seconds)?;
            tx.execute(
                "INSERT INTO component_automation (org_id, page_id, component_id, kind, mode, delay_s)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    scope.org_id,
                    page_id,
                    service.component_id,
                    kind,
                    rule.mode,
                    rule.delay_seconds
                ],
            )?;
        }
    }
    Ok(())
}

fn check_rule(kind: AutomationKind, mode: AutomationMode, delay_s: u32) -> Result<()> {
    if kind == AutomationKind::Outage && mode == AutomationMode::Off {
        return Err(invalid("mode"));
    }
    if !DELAYS_S.contains(&delay_s) {
        return Err(invalid("delay_seconds"));
    }
    Ok(())
}

/// What applies to one service now.
struct Rule {
    mode: AutomationMode,
    title: Option<String>,
    body: Option<String>,
}

fn rule_in(scope: &OrgScope, conn: &Connection, page_id: i64, component_id: i64, kind: AutomationKind) -> Result<Rule> {
    Ok(conn.query_row(
        "SELECT coalesce(c.mode, p.mode, ?5), p.title, p.body_markdown
         FROM (SELECT 1) LEFT JOIN page_automation AS p ON (p.org_id, p.page_id, p.kind) = (?1, ?2, ?4)
         LEFT JOIN component_automation AS c ON (c.org_id, c.page_id, c.component_id, c.kind) = (?1, ?2, ?3, ?4)",
        params![scope.org_id, page_id, component_id, kind, default_mode(kind)],
        |row| {
            Ok(Rule {
                mode: row.get(0)?,
                title: row.get(1)?,
                body: row.get(2)?,
            })
        },
    )?)
}

fn in_french(scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<bool> {
    conn.query_row(
        "SELECT locale = 'fr' FROM status_page WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, page_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/* --------------------------------------------------------------------- Texts */

struct Message {
    title: String,
    markdown: String,
    text: String,
}

/// The names go into the plain text as they are: they are not Markdown.
fn message(kind: AutomationKind, rule: &Rule, names: &[&str], french: bool) -> Result<Message> {
    let default = default_text(kind, french);
    let names = joined(names, french);
    let body = rule.body.as_deref().unwrap_or(default.body_markdown);
    Ok(Message {
        title: title(rule.title.as_deref().unwrap_or(default.title), &names),
        markdown: body.replace(SERVICE, &names),
        text: plain_text::body(body)?.replace(SERVICE, &names),
    })
}

fn title(template: &str, names: &str) -> String {
    clip(template.replace(SERVICE, names))
}

fn clip(mut name: String) -> String {
    if name.len() > MAX_NAME_BYTES {
        let end = (0..=MAX_NAME_BYTES - '…'.len_utf8())
            .rev()
            .find(|end| name.is_char_boundary(*end))
            .unwrap_or(0);
        name.truncate(end);
        name.push('…');
    }
    name
}

fn joined(names: &[&str], french: bool) -> String {
    let clean = |name: &str| {
        let name = name.replace(char::is_control, " ");
        match name.trim() {
            "" => "service".to_owned(),
            // The names recorded before they had a limit have none.
            name => clip(name.to_owned()),
        }
    };
    let shown: Vec<_> = names.iter().take(NAMES_SHOWN).map(|name| clean(name)).collect();
    if names.len() > NAMES_SHOWN {
        return format!("{} (+{})", shown.join(", "), names.len() - NAMES_SHOWN);
    }
    match shown.as_slice() {
        [first @ .., last] if !first.is_empty() => {
            format!("{} {} {last}", first.join(", "), if french { "et" } else { "and" })
        }
        _ => shown.concat(),
    }
}

fn back_again(kind: AutomationKind, names: &[&str], french: bool) -> String {
    let names = joined(names, french);
    match (kind, french) {
        (AutomationKind::Outage, true) => format!("L’interruption a repris sur {names}."),
        (AutomationKind::Outage, false) => format!("The outage has resumed on {names}."),
        (AutomationKind::Slowdown, true) => format!("Le ralentissement a repris sur {names}."),
        (AutomationKind::Slowdown, false) => format!("The slowdown has resumed on {names}."),
    }
}

fn recovery(french: bool) -> &'static str {
    if french {
        "Le fonctionnement est redevenu normal. L’incident sera clos si la situation reste stable."
    } else {
        "Normal operation has resumed. This incident will be closed if the situation stays stable."
    }
}

/// The last message of an unstable service before the closing one.
fn unstable(french: bool) -> &'static str {
    if french {
        "La situation est instable. Les prochains changements ne seront pas annoncés un par un. Un message indiquera le retour à la normale."
    } else {
        "The situation is unstable. Further changes will not be announced one by one. A message will say when normal operation is back."
    }
}

fn closing(french: bool) -> &'static str {
    if french {
        "La situation est restée stable. L’incident est clos."
    } else {
        "The situation has stayed stable. This incident is closed."
    }
}

/* ------------------------------------------------------------------ Episodes */

/// An outage or a slowdown the monitoring has just confirmed.
pub(super) struct Finding<'a> {
    pub page_id: i64,
    pub component_id: i64,
    pub kind: AutomationKind,
    /// The beat that confirmed it. It is reported once.
    pub identity: &'a str,
    pub at: i64,
}

impl IncidentRepo {
    /// Prepare the draft its rule asks for. Returns whether there is a new one.
    pub(super) fn report(&self, scope: &OrgScope, tx: &Transaction<'_>, found: &Finding<'_>) -> Result<bool> {
        let new = tx.execute(
            "INSERT INTO incident_episode (org_id, page_id, component_id, episode)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![scope.org_id, found.page_id, found.component_id, found.identity],
        )?;
        if new == 0 {
            return Ok(false);
        }
        let rule = rule_in(scope, tx, found.page_id, found.component_id, found.kind)?;
        let (incident_id, created) = match rule.mode {
            AutomationMode::Off => return Ok(false),
            AutomationMode::Manual => (self.prepare(scope, tx, found, &rule)?, true),
            AutomationMode::Delayed | AutomationMode::Immediate => self.follow(scope, tx, found, &rule)?,
        };
        tx.execute(
            "UPDATE incident_episode SET incident_id = ?5
             WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND episode = ?4",
            params![
                scope.org_id,
                found.page_id,
                found.component_id,
                found.identity,
                incident_id
            ],
        )?;
        Ok(created)
    }

    fn prepare(&self, scope: &OrgScope, tx: &Transaction<'_>, found: &Finding<'_>, rule: &Rule) -> Result<i64> {
        let french = in_french(scope, tx, found.page_id)?;
        let untouched = rule.title.is_none() && rule.body.is_none();
        let message = if found.kind == AutomationKind::Outage && rule.mode == AutomationMode::Manual && untouched {
            // A person reads this one before it goes out: it keeps the words it always had.
            let (title, text) = if french {
                (
                    "Perturbation du service",
                    "Nous enquêtons sur une perturbation du service.",
                )
            } else {
                ("Service disruption", "We are investigating a service disruption.")
            };
            Message {
                title: title.into(),
                markdown: text.into(),
                text: text.into(),
            }
        } else {
            let name = component_name(scope, tx, found.page_id, found.component_id)?;
            message(found.kind, rule, &[&name], french)?
        };
        let draft = self.insert_draft(
            scope,
            tx,
            Draft {
                page_id: found.page_id,
                name: &message.title,
                impact: match found.kind {
                    AutomationKind::Outage => Impact::Major,
                    AutomationKind::Slowdown => Impact::Minor,
                },
                markdown: &message.markdown,
                text: message.text,
                components: &[AffectedComponent {
                    id: found.component_id,
                    override_state: None,
                }],
                automatic: true,
                now: found.at,
            },
        )?;
        self.audit(scope, tx, "incident.draft.automatic", draft.id, found.at)?;
        Ok(draft.id)
    }

    /// Follow the service until its message can go out, in the incident of a
    /// common failure when there is one.
    fn follow(&self, scope: &OrgScope, tx: &Transaction<'_>, found: &Finding<'_>, rule: &Rule) -> Result<(i64, bool)> {
        let key = params![scope.org_id, found.page_id, found.component_id, found.kind];
        let known = tx
            .query_row(
                "SELECT a.incident_id, a.shown, a.recovered_at, m.interval
                 FROM incident_automation AS a
                 JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (a.org_id, a.page_id, a.component_id)
                 JOIN monitor AS m ON (m.org_id, m.id) = (c.org_id, c.monitor_id)
                 WHERE a.org_id = ?1 AND a.page_id = ?2 AND a.component_id = ?3 AND a.kind = ?4",
                key,
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        if let Some((incident_id, shown, recovered_at, interval)) = known {
            let over = !shown && recovered_at.is_some_and(|at| found.at.saturating_sub(at) >= quiet_period(interval));
            if !over {
                tx.execute(
                    "UPDATE incident_automation SET started_at = ?5, recovered_at = NULL
                     WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4",
                    params![scope.org_id, found.page_id, found.component_id, found.kind, found.at],
                )?;
                return Ok((incident_id, false));
            }
            tx.execute(
                "DELETE FROM incident_automation WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4",
                key,
            )?;
        }
        let common = tx
            .query_row(
                "SELECT i.id, i.published_at IS NULL FROM incident AS i
                 WHERE i.org_id = ?1 AND i.page_id = ?2 AND i.resolved_at IS NULL
                   AND i.created_at BETWEEN ?4 - ?5 AND ?4 + ?5
                   AND EXISTS (SELECT 1 FROM incident_automation AS a
                       WHERE (a.org_id, a.page_id, a.incident_id, a.kind) = (i.org_id, i.page_id, i.id, ?3))
                 ORDER BY i.id LIMIT 1",
                params![scope.org_id, found.page_id, found.kind, found.at, COMMON_FAILURE_S],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?;
        let (incident_id, joined_draft) = match common {
            Some(common) => common,
            None => (self.prepare(scope, tx, found, rule)?, false),
        };
        tx.execute(
            "INSERT INTO incident_automation (org_id, page_id, component_id, kind, incident_id, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                scope.org_id,
                found.page_id,
                found.component_id,
                found.kind,
                incident_id,
                found.at
            ],
        )?;
        if joined_draft {
            add_component(scope, tx, found.page_id, incident_id, found.component_id)?;
            let names: Vec<String> = rows(
                tx,
                "SELECT c.name FROM incident_automation AS a
                 JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (a.org_id, a.page_id, a.component_id)
                 WHERE a.org_id = ?1 AND a.page_id = ?2 AND a.incident_id = ?3 AND a.recovered_at IS NULL
                 ORDER BY c.position, c.id",
                params![scope.org_id, found.page_id, incident_id],
                |row| row.get(0),
            )?;
            let names: Vec<_> = names.iter().map(String::as_str).collect();
            let french = in_french(scope, tx, found.page_id)?;
            rewrite_draft(scope, tx, incident_id, &message(found.kind, rule, &names, french)?)?;
        }
        Ok((incident_id, common.is_none()))
    }

    fn audit(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        action: &'static str,
        resource_id: i64,
        time: i64,
    ) -> Result<()> {
        self.ports.audit.record(
            scope,
            tx,
            AuditEvent {
                actor: None,
                action,
                resource_id,
                time,
            },
        )
    }
}

/// The service answers again. Its message is cancelled if it was still waiting.
pub(super) fn recovered(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    component_id: i64,
    kind: AutomationKind,
    at: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE incident_automation SET recovered_at = ?5
         WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4 AND recovered_at IS NULL",
        params![scope.org_id, page_id, component_id, kind, at],
    )?;
    Ok(())
}

/// A person has the last word on an incident they have touched.
pub(super) fn take_over(scope: &OrgScope, tx: &Transaction<'_>, incident_id: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM incident_automation WHERE org_id = ?1 AND incident_id = ?2",
        params![scope.org_id, incident_id],
    )?;
    Ok(())
}

/// The component no longer shows a monitor. Its open incident stays, for a person to end.
pub(crate) fn stop_following(scope: &OrgScope, tx: &Transaction<'_>, page_id: i64, component_id: i64) -> Result<()> {
    for table in ["incident_automation", "incident_slowdown"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3"),
            params![scope.org_id, page_id, component_id],
        )?;
    }
    Ok(())
}

fn quiet_period(interval_s: i64) -> i64 {
    QUIET_S.max(interval_s.saturating_mul(2))
}

fn component_name(scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<String> {
    Ok(conn.query_row(
        "SELECT name FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
        params![scope.org_id, page_id, id],
        |row| row.get(0),
    )?)
}

fn add_component(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    incident_id: i64,
    component_id: i64,
) -> Result<()> {
    let added = tx.execute(
        "INSERT INTO incident_component (org_id, page_id, incident_id, component_id)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
        params![scope.org_id, page_id, incident_id, component_id],
    )?;
    if added == 1 {
        announce_again(scope, tx, incident_id)?;
    }
    Ok(())
}

/// Nobody has read this draft yet, or its rows would be gone.
fn rewrite_draft(scope: &OrgScope, tx: &Transaction<'_>, id: i64, message: &Message) -> Result<()> {
    tx.execute(
        "UPDATE incident SET name = ?3 WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id, message.title],
    )?;
    tx.execute(
        "UPDATE incident_update SET body_markdown = ?3, body_text = ?4 WHERE org_id = ?1 AND incident_id = ?2",
        params![scope.org_id, id, message.markdown, message.text],
    )?;
    Ok(())
}

/* --------------------------------------------------------------- Publication */

/// Why a message whose time has come is still a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    Maintenance,
    /// A person set the state of this service by hand.
    ForcedState,
    /// The last check is too old to say anything.
    NoData,
    /// Every monitor of the location fails, which points to the location itself.
    Location,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Publish,
    Wait,
    Hold(Hold),
}

/// What a person sees of the automation of an incident it still follows.
#[derive(Debug, Serialize)]
pub struct Automation {
    /// When the next message goes out. Absent once every service answers again.
    pub publish_at: Option<i64>,
    pub hold: Option<Hold>,
}

struct Followed {
    component_id: i64,
    incident_id: i64,
    kind: AutomationKind,
    started_at: i64,
    publish_at: Option<i64>,
    shown: bool,
    recovered_at: Option<i64>,
    name: String,
    visible: bool,
    forced: bool,
    monitor_id: i64,
    interval: i64,
}

impl Followed {
    fn waiting(&self) -> bool {
        !self.shown && self.recovered_at.is_none()
    }

    fn quiet(&self, now: i64) -> bool {
        self.recovered_at
            .is_some_and(|at| now.saturating_sub(at) >= quiet_period(self.interval))
    }
}

fn followed_in(scope: &OrgScope, conn: &Connection, page_id: i64, incident_id: Option<i64>) -> Result<Vec<Followed>> {
    rows(
        conn,
        &format!(
            "SELECT a.component_id, a.incident_id, a.kind, a.started_at, {PUBLISH_AT}, a.shown, a.recovered_at,
                    c.name, c.published, c.operator_override IS NOT NULL, m.id, m.interval
             FROM incident_automation AS a
             JOIN page_component AS c ON (c.org_id, c.page_id, c.id) = (a.org_id, a.page_id, a.component_id)
             JOIN monitor AS m ON (m.org_id, m.id) = (c.org_id, c.monitor_id)
             WHERE a.org_id = ?1 AND a.page_id = ?2 AND (?3 IS NULL OR a.incident_id = ?3)
             ORDER BY a.incident_id, c.position, c.id"
        ),
        params![scope.org_id, page_id, incident_id],
        |row| {
            Ok(Followed {
                component_id: row.get(0)?,
                incident_id: row.get(1)?,
                kind: row.get(2)?,
                started_at: row.get(3)?,
                publish_at: row.get(4)?,
                shown: row.get(5)?,
                recovered_at: row.get(6)?,
                name: row.get(7)?,
                visible: row.get(8)?,
                forced: row.get(9)?,
                monitor_id: row.get(10)?,
                interval: row.get(11)?,
            })
        },
    )
}

fn verdict(scope: &OrgScope, conn: &Connection, service: &Followed, now: i64) -> Result<Verdict> {
    if service.forced {
        return Ok(Verdict::Hold(Hold::ForcedState));
    }
    if active_in(conn, *scope, service.monitor_id, now)? {
        return Ok(Verdict::Hold(Hold::Maintenance));
    }
    let seen = observe_in(conn, scope, service.monitor_id, None, now)?;
    if seen.delayed || seen.status == Shown::Unknown {
        return Ok(Verdict::Hold(Hold::NoData));
    }
    match (service.kind, seen.status) {
        (_, Shown::UnderMaintenance) => Ok(Verdict::Hold(Hold::Maintenance)),
        (AutomationKind::Outage, Shown::MajorOutage | Shown::PartialOutage) => {
            location_verdict(scope, conn, service, now)
        }
        // The episode says it is still slow, and it is not down instead.
        (AutomationKind::Slowdown, Shown::Operational) => Ok(Verdict::Publish),
        _ => Ok(Verdict::Wait),
    }
}

/// A location that loses its network makes every service it checks look down.
/// The other monitors of the same location are the witnesses.
fn location_verdict(scope: &OrgScope, conn: &Connection, service: &Followed, now: i64) -> Result<Verdict> {
    let (places, witnesses, proofs, well): (i64, i64, i64, i64) = conn.query_row(
        "WITH RECURSIVE own (id) AS (
             SELECT ?2 UNION
             SELECT m.id FROM monitor AS m JOIN own ON m.parent = own.id WHERE m.org_id = ?1 AND m.active = 1
         ), place (id) AS (
             SELECT DISTINCT location_id FROM monitor
             WHERE org_id = ?1 AND id IN own AND kind NOT IN ('group', 'push')
         )
         SELECT (SELECT count(*) FROM place), count(*), coalesce(sum(proof), 0), coalesce(sum(last = ?5), 0) FROM (
             SELECT (SELECT h.status FROM heartbeat AS h
                     WHERE h.org_id = m.org_id AND h.monitor_id = m.id AND h.incident_eligible = 1
                       AND h.assignment_generation = m.assignment_generation
                     ORDER BY h.time DESC, h.rowid DESC LIMIT 1) AS last,
                    EXISTS (SELECT 1 FROM heartbeat AS h
                     WHERE h.org_id = m.org_id AND h.monitor_id = m.id AND h.incident_eligible = 1
                       AND h.assignment_generation = m.assignment_generation
                       AND h.time >= ?3 AND h.status = ?5) AS proof,
                    EXISTS (SELECT 1 FROM heartbeat AS h
                     WHERE h.org_id = m.org_id AND h.monitor_id = m.id AND h.incident_eligible = 1
                       AND h.assignment_generation = m.assignment_generation
                       AND h.time >= ?3 - ?4 AND h.status = ?5) AS recent
             FROM monitor AS m
             WHERE m.org_id = ?1 AND m.active = 1 AND m.kind NOT IN ('group', 'push')
               AND m.location_id IN place AND m.id NOT IN own
         ) WHERE last = ?5 OR recent",
        params![
            scope.org_id,
            service.monitor_id,
            service.started_at,
            WITNESS_S,
            Status::Up as u8
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    // A pushed heartbeat does not depend on a location, and two locations do not fail together.
    Ok(if places != 1 || witnesses == 0 || proofs > 0 {
        Verdict::Publish
    } else if well == 0 {
        Verdict::Hold(Hold::Location)
    } else if now.saturating_sub(service.started_at) < LOCATION_PROOF_S {
        Verdict::Wait
    } else {
        // The witnesses are only checked less often.
        Verdict::Publish
    })
}

/// A person already tells visitors about this service.
fn told_by_a_person(scope: &OrgScope, conn: &Connection, page_id: i64, component_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM incident_component AS link
             JOIN incident AS i ON (i.org_id, i.page_id, i.id) = (link.org_id, link.page_id, link.incident_id)
             WHERE link.org_id = ?1 AND link.page_id = ?2 AND link.component_id = ?3
               AND i.published_at IS NOT NULL AND i.resolved_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM incident_automation AS a
                   WHERE (a.org_id, a.page_id, a.incident_id) = (i.org_id, i.page_id, i.id)))",
        params![scope.org_id, page_id, component_id],
        |row| row.get(0),
    )?)
}

pub(super) fn automation_in(
    scope: &OrgScope,
    conn: &Connection,
    incident: &Incident,
    now: i64,
) -> Result<Option<Automation>> {
    let followed = followed_in(scope, conn, incident.page_id, Some(incident.id))?;
    if followed.is_empty() {
        return Ok(None);
    }
    let next = followed
        .iter()
        .filter(|service| service.waiting() && service.publish_at.is_some())
        .min_by_key(|service| service.publish_at);
    let hold = match next.map(|service| verdict(scope, conn, service, now)).transpose()? {
        Some(Verdict::Hold(hold)) => Some(hold),
        _ => None,
    };
    Ok(Some(Automation {
        publish_at: next.and_then(|service| service.publish_at),
        hold,
    }))
}

impl IncidentRepo {
    /// The pages with an incident the automation still follows.
    pub async fn automated_pages(&self) -> Result<Vec<(OrgScope, i64)>> {
        self.store
            .read(|conn| {
                rows(
                    conn,
                    "SELECT DISTINCT org_id, page_id FROM incident_automation",
                    [],
                    |row| Ok((OrgScope { org_id: row.get(0)? }, row.get(1)?)),
                )
            })
            .await
    }

    /// Say what has to be said on one page now. Safe to call at any time and after a restart.
    pub async fn advance(&self, scope: &OrgScope, page_id: i64, now: i64) -> Result<bool> {
        let repo = self.clone();
        let scope = *scope;
        let revision = self
            .store
            .write(move |tx| {
                if !repo.ports.pages.published(&scope, tx, page_id)? {
                    return Ok(None);
                }
                let french = in_french(&scope, tx, page_id)?;
                let mut changed = false;
                for services in followed_in(&scope, tx, page_id, None)?.chunk_by(|a, b| a.incident_id == b.incident_id)
                {
                    changed |= repo.advance_incident(&scope, tx, page_id, services, french, now)?;
                }
                changed
                    .then(|| repo.ports.snapshots.mark_dirty_in(&scope, tx, page_id))
                    .transpose()
            })
            .await?;
        if let Some(revision) = revision {
            self.ports.snapshots.refresh_after_commit(&scope, page_id, revision);
        }
        Ok(revision.is_some())
    }

    fn advance_incident(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        page_id: i64,
        services: &[Followed],
        french: bool,
        now: i64,
    ) -> Result<bool> {
        let Some(first) = services.first() else {
            return Ok(false);
        };
        let kind = first.kind;
        let incident = incident_in(scope, tx, first.incident_id)?;
        let (mut shown, mut due, mut back, mut waiting) = (vec![], vec![], vec![], vec![]);
        for service in services {
            let given_up = !service.visible
                || service.recovered_at.is_some() && !service.shown && service.quiet(now)
                || service.waiting()
                    && (service.publish_at.is_none() || told_by_a_person(scope, tx, page_id, service.component_id)?);
            if given_up {
                tx.execute(
                    "DELETE FROM incident_automation
                     WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4",
                    params![scope.org_id, page_id, service.component_id, kind],
                )?;
                continue;
            }
            if service.shown {
                shown.push(service);
                if incident.status == IncidentStatus::Monitoring
                    && service.recovered_at.is_none()
                    && verdict(scope, tx, service, now)? == Verdict::Publish
                {
                    back.push(service);
                }
            } else if service.waiting() {
                if service.publish_at.is_some_and(|at| at <= now)
                    && verdict(scope, tx, service, now)? == Verdict::Publish
                {
                    due.push(service);
                } else {
                    waiting.push(service);
                }
            }
        }

        let names = |services: &[&Followed]| services.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        if !due.is_empty() {
            let rule = rule_in(scope, tx, page_id, due[0].component_id, kind)?;
            if incident.published_at.is_none() {
                let affected: Vec<_> = due
                    .iter()
                    .map(|service| AffectedComponent {
                        id: service.component_id,
                        override_state: None,
                    })
                    .collect();
                set_components(scope, tx, page_id, incident.id, &affected)?;
                let names = names(&due);
                let names: Vec<_> = names.iter().map(String::as_str).collect();
                rewrite_draft(scope, tx, incident.id, &message(kind, &rule, &names, french)?)?;
                tx.execute(
                    "UPDATE incident_update SET automatic = 1, display_at = max(display_at, ?3)
                     WHERE org_id = ?1 AND incident_id = ?2",
                    params![scope.org_id, incident.id, now],
                )?;
                self.publish(scope, tx, incident.id, now)?;
                self.audit(scope, tx, "incident.publish.automatic", incident.id, now)?;
            } else {
                for service in &due {
                    add_component(scope, tx, page_id, incident.id, service.component_id)?;
                }
                // Named as the page lists them, whichever failed first.
                let told: Vec<_> = services
                    .iter()
                    .filter(|service| {
                        let same = |other: &&Followed| other.component_id == service.component_id;
                        shown.iter().any(same) || due.iter().any(same)
                    })
                    .collect();
                let names = names(&told);
                let names: Vec<_> = names.iter().map(String::as_str).collect();
                // No new message for each service of a common failure: the list and the title say it.
                tx.execute(
                    "UPDATE incident SET name = ?3, updated_at = max(updated_at, ?4) WHERE org_id = ?1 AND id = ?2",
                    params![
                        scope.org_id,
                        incident.id,
                        message(kind, &rule, &names, french)?.title,
                        now
                    ],
                )?;
                self.audit(scope, tx, "incident.component.automatic", incident.id, now)?;
            }
            for service in &due {
                tx.execute(
                    "UPDATE incident_automation SET shown = 1
                     WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4",
                    params![scope.org_id, page_id, service.component_id, kind],
                )?;
            }
        }
        if incident.published_at.is_none() {
            return Ok(!due.is_empty());
        }

        let well = due.is_empty() && !shown.is_empty() && shown.iter().all(|service| service.recovered_at.is_some());
        let messages: i64 = tx.query_row(
            "SELECT count(*) FROM incident_update WHERE org_id = ?1 AND incident_id = ?2",
            params![scope.org_id, incident.id],
            |row| row.get(0),
        )?;
        match incident.status {
            IncidentStatus::Monitoring if !(back.is_empty() && due.is_empty()) => {
                let rule = rule_in(scope, tx, page_id, first.component_id, kind)?;
                let new = !due.is_empty();
                back.extend(due);
                let names = names(&back);
                let names: Vec<_> = names.iter().map(String::as_str).collect();
                let (mut markdown, mut text) = if new {
                    let message = message(kind, &rule, &names, french)?;
                    (message.markdown, message.text)
                } else {
                    let text = back_again(kind, &names, french);
                    (text.clone(), text)
                };
                if messages + 1 >= MAX_MESSAGES {
                    for body in [&mut markdown, &mut text] {
                        body.push_str("\n\n");
                        body.push_str(unstable(french));
                    }
                }
                self.speak(
                    scope,
                    tx,
                    &incident,
                    IncidentStatus::Investigating,
                    (&markdown, &text),
                    now,
                )?;
                self.audit(scope, tx, "incident.reopen.automatic", incident.id, now)?;
                Ok(true)
            }
            IncidentStatus::Investigating if well && messages < MAX_MESSAGES => {
                self.speak(
                    scope,
                    tx,
                    &incident,
                    IncidentStatus::Monitoring,
                    (recovery(french), recovery(french)),
                    now,
                )?;
                self.audit(scope, tx, "incident.recovery.automatic", incident.id, now)?;
                Ok(true)
            }
            IncidentStatus::Investigating | IncidentStatus::Monitoring if well => {
                for service in &shown {
                    let seen = observe_in(tx, scope, service.monitor_id, None, now)?;
                    if !service.quiet(now) || seen.delayed || seen.status != Shown::Operational {
                        return Ok(false);
                    }
                }
                self.speak(
                    scope,
                    tx,
                    &incident,
                    IncidentStatus::Resolved,
                    (closing(french), closing(french)),
                    now,
                )?;
                self.audit(scope, tx, "incident.resolve.automatic", incident.id, now)?;
                for service in waiting {
                    // Still down, with a longer delay than the incident lasted: it gets its own.
                    let found = Finding {
                        page_id,
                        component_id: service.component_id,
                        kind,
                        identity: "",
                        at: service.started_at,
                    };
                    let rule = rule_in(scope, tx, page_id, service.component_id, kind)?;
                    let draft = self.prepare(scope, tx, &found, &rule)?;
                    tx.execute(
                        "UPDATE incident_automation SET incident_id = ?5
                         WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND kind = ?4",
                        params![scope.org_id, page_id, service.component_id, kind, draft],
                    )?;
                    tx.execute(
                        "UPDATE incident_episode SET incident_id = ?5
                         WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3 AND incident_id = ?4",
                        params![scope.org_id, page_id, service.component_id, incident.id, draft],
                    )?;
                }
                take_over(scope, tx, incident.id)?;
                Ok(true)
            }
            _ => Ok(!due.is_empty()),
        }
    }

    fn speak(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        incident: &Incident,
        status: IncidentStatus,
        body: (&str, &str),
        now: i64,
    ) -> Result<()> {
        let now = now.max(incident.updated_at);
        insert_update(scope, tx, incident.id, status, body, now, true)?;
        tx.execute(
            "UPDATE incident SET status = ?3, updated_at = ?4, resolved_at = ?5 WHERE org_id = ?1 AND id = ?2",
            params![
                scope.org_id,
                incident.id,
                status,
                now,
                (status == IncidentStatus::Resolved).then_some(now)
            ],
        )?;
        Ok(())
    }
}

/* ----------------------------------------------------------------- Slowdowns */

struct Speed {
    monitor_id: i64,
    threshold_ms: u32,
    slow: bool,
}

/// The last checks of a service, when they show that a slowdown starts or ends.
fn change_of_speed(scope: &OrgScope, conn: &Connection, speed: &Speed) -> Result<Option<Beat>> {
    let checks = rows(
        conn,
        "SELECT h.uuid, h.time, h.msg, h.ping_ms, h.duration_s FROM heartbeat AS h
         JOIN monitor AS m ON (m.org_id, m.id) = (h.org_id, h.monitor_id)
         WHERE h.org_id = ?1 AND h.monitor_id = ?2 AND h.incident_eligible = 1 AND h.status = ?4
           AND h.assignment_generation = m.assignment_generation AND m.active = 1
           AND h.rowid IN (SELECT rowid FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND incident_eligible = 1
                           ORDER BY time DESC, rowid DESC LIMIT ?3)
         ORDER BY h.time DESC, h.rowid DESC",
        params![scope.org_id, speed.monitor_id, SLOW_CHECKS as i64, Status::Up as u8],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                Beat {
                    uuid: Uuid::nil(),
                    org_id: scope.org_id,
                    monitor_id: speed.monitor_id,
                    time: row.get(1)?,
                    status: Status::Up,
                    msg: row.get(2)?,
                    ping_ms: row.get(3)?,
                    important: false,
                    duration_s: row.get(4)?,
                    retries: 0,
                },
            ))
        },
    )?;
    let slow = |beat: &Beat| beat.ping_ms.is_some_and(|ping| ping > speed.threshold_ms);
    if checks.len() < SLOW_CHECKS || checks.iter().any(|(_, beat)| slow(beat) == speed.slow) {
        return Ok(None);
    }
    let Some((uuid, mut beat)) = checks.into_iter().next() else {
        return Ok(None);
    };
    beat.uuid = Uuid::parse_str(&uuid).map_err(|_| Error::Code("invalid heartbeat UUID"))?;
    Ok(Some(beat))
}

fn speed_in(scope: &OrgScope, conn: &Connection, page_id: i64, component_id: i64) -> Result<Option<Speed>> {
    Ok(conn
        .query_row(
            "SELECT c.monitor_id, coalesce(c.latency_threshold_ms, ?4),
                    EXISTS (SELECT 1 FROM incident_slowdown AS s
                        WHERE (s.org_id, s.page_id, s.component_id) = (c.org_id, c.page_id, c.id))
             FROM page_component AS c
             WHERE c.org_id = ?1 AND c.page_id = ?2 AND c.id = ?3 AND c.published = 1 AND c.monitor_id IS NOT NULL",
            // Without a threshold any more, a slowdown ends at the next checks.
            params![scope.org_id, page_id, component_id, u32::MAX],
            |row| {
                Ok(Speed {
                    monitor_id: row.get(0)?,
                    threshold_ms: row.get(1)?,
                    slow: row.get(2)?,
                })
            },
        )
        .optional()?)
}

impl IncidentRepo {
    /// The services whose last checks show that a slowdown starts or ends.
    pub async fn changes_of_speed(&self) -> Result<Vec<(OrgScope, i64, i64)>> {
        self.store
            .read(|conn| {
                let watched = rows(
                    conn,
                    "SELECT c.org_id, c.page_id, c.id FROM page_component AS c
                     JOIN status_page AS p ON (p.org_id, p.id) = (c.org_id, c.page_id) AND p.lifecycle = 'published'
                     JOIN organization AS o ON o.id = c.org_id AND o.suspended_at IS NULL
                     LEFT JOIN page_automation AS r
                       ON (r.org_id, r.page_id, r.kind) = (c.org_id, c.page_id, 'slowdown')
                     LEFT JOIN component_automation AS own
                       ON (own.org_id, own.page_id, own.component_id, own.kind) = (c.org_id, c.page_id, c.id, 'slowdown')
                     WHERE c.published = 1
                       AND (c.latency_threshold_ms IS NOT NULL AND coalesce(own.mode, r.mode, 'off') <> 'off'
                            OR EXISTS (SELECT 1 FROM incident_slowdown AS s
                                WHERE (s.org_id, s.page_id, s.component_id) = (c.org_id, c.page_id, c.id)))",
                    [],
                    |row| Ok((OrgScope { org_id: row.get(0)? }, row.get(1)?, row.get(2)?)),
                )?;
                let mut changed = Vec::new();
                for (scope, page_id, component_id) in watched {
                    if let Some(speed) = speed_in(&scope, conn, page_id, component_id)? {
                        if change_of_speed(&scope, conn, &speed)?.is_some() {
                            changed.push((scope, page_id, component_id));
                        }
                    }
                }
                Ok(changed)
            })
            .await
    }

    pub async fn reconcile_speed(&self, scope: &OrgScope, page_id: i64, component_id: i64, now: i64) -> Result<()> {
        let repo = self.clone();
        let scope = *scope;
        self.store
            .write(move |tx| {
                let Some(speed) = speed_in(&scope, tx, page_id, component_id)? else {
                    return Ok(());
                };
                let Some(beat) = change_of_speed(&scope, tx, &speed)? else {
                    return Ok(());
                };
                tx.execute(
                    "DELETE FROM incident_slowdown WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3",
                    params![scope.org_id, page_id, component_id],
                )?;
                if speed.slow {
                    return recovered(&scope, tx, page_id, component_id, AutomationKind::Slowdown, beat.time);
                }
                tx.execute(
                    "INSERT INTO incident_slowdown (org_id, page_id, component_id) VALUES (?1, ?2, ?3)",
                    params![scope.org_id, page_id, component_id],
                )?;
                let identity = beat.uuid.to_string();
                let found = Finding {
                    page_id,
                    component_id,
                    kind: AutomationKind::Slowdown,
                    identity: &identity,
                    at: beat.time,
                };
                repo.report(&scope, tx, &found)?;
                // An outage already has its alert. Nothing else tells the team about a slowdown.
                let notify = Notify::Slow {
                    threshold_ms: speed.threshold_ms,
                };
                enqueue(&scope, tx, &beat, notify, now)
            })
            .await
    }
}

/* -------------------------------------------------------------------- Alerts */

/// What the team's alert says about the page.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IncidentNotice {
    pub organisation: String,
    pub page: String,
    pub incident_id: i64,
    pub state: NoticeState,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoticeState {
    Draft,
    Scheduled(i64),
    Published,
}

/// The incidents that follow from this alert, or nothing while the observer has
/// not read the beat yet.
pub(crate) async fn notices(
    store: &Store,
    scope: OrgScope,
    beat: &Beat,
    notify: Notify,
) -> Result<Option<Vec<IncidentNotice>>> {
    let (monitor_id, identity) = (beat.monitor_id, beat.uuid.to_string());
    store
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let (kind, episodes) = match notify {
                Notify::Slow { .. } => (AutomationKind::Slowdown, "e.episode = ?3"),
                Notify::Down | Notify::Reminder { .. } => (
                    AutomationKind::Outage,
                    "EXISTS (SELECT 1 FROM incident_observer AS seen
                         WHERE (seen.org_id, seen.page_id, seen.component_id, seen.monitor_id, seen.episode)
                             = (e.org_id, e.page_id, e.component_id, c.monitor_id, e.episode))",
                ),
                Notify::Up | Notify::Certificate { .. } => return Ok(Some(vec![])),
            };
            if notify == Notify::Down {
                let unread: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM page_component AS c
                         JOIN status_page AS p ON (p.org_id, p.id) = (c.org_id, c.page_id) AND p.lifecycle = 'published'
                         JOIN incident_important_beat AS b ON (b.org_id, b.monitor_id) = (c.org_id, c.monitor_id)
                         WHERE c.org_id = ?1 AND c.monitor_id = ?2 AND c.published = 1
                           AND b.position > coalesce((SELECT seen.position FROM incident_observer AS seen
                               WHERE (seen.org_id, seen.page_id, seen.component_id, seen.monitor_id)
                                   = (c.org_id, c.page_id, c.id, c.monitor_id)), 0))",
                    params![scope.org_id, monitor_id],
                    |row| row.get(0),
                )?;
                if unread {
                    return Ok(None);
                }
            }
            let notices = rows(
                &tx,
                &format!(
                    "SELECT DISTINCT o.slug, coalesce(nullif(p.title, ''), p.slug), i.id, i.published_at IS NOT NULL,
                            CASE WHEN a.shown = 0 AND a.recovered_at IS NULL THEN {PUBLISH_AT} END
                     FROM page_component AS c
                     JOIN incident_episode AS e ON (e.org_id, e.page_id, e.component_id) = (c.org_id, c.page_id, c.id)
                     JOIN incident AS i ON (i.org_id, i.id) = (e.org_id, e.incident_id) AND i.resolved_at IS NULL
                     JOIN status_page AS p ON (p.org_id, p.id) = (c.org_id, c.page_id)
                     JOIN organization AS o ON o.id = c.org_id
                     LEFT JOIN incident_automation AS a
                       ON (a.org_id, a.page_id, a.component_id, a.incident_id, a.kind)
                        = (c.org_id, c.page_id, c.id, i.id, ?4)
                     WHERE c.org_id = ?1 AND c.monitor_id = ?2 AND ?3 IS NOT NULL AND {episodes}
                     ORDER BY i.id"
                ),
                params![scope.org_id, monitor_id, identity, kind],
                |row| {
                    let publish_at: Option<i64> = row.get(4)?;
                    Ok(IncidentNotice {
                        organisation: row.get(0)?,
                        page: row.get(1)?,
                        incident_id: row.get(2)?,
                        state: match publish_at {
                            Some(at) => NoticeState::Scheduled(at),
                            None if row.get(3)? => NoticeState::Published,
                            None => NoticeState::Draft,
                        },
                    })
                },
            )?;
            Ok(Some(notices))
        })
        .await
}
