use super::automation::{automation_in, take_over};
use super::*;
use crate::store::Store;
use aws_lc_rs::digest::{digest, SHA256};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Clone)]
pub struct IncidentRepo {
    pub(super) store: Store,
    pub(super) ports: Ports,
}

pub(super) struct Draft<'a> {
    pub page_id: i64,
    pub name: &'a str,
    pub impact: Impact,
    pub markdown: &'a str,
    pub text: String,
    pub components: &'a [AffectedComponent],
    pub automatic: bool,
    pub now: i64,
}

pub(super) struct Change {
    pub response: Value,
    pub resource_id: i64,
    pub refresh_page: Option<i64>,
}

impl Change {
    pub(super) fn new(response: impl Serialize, resource_id: i64, refresh_page: Option<i64>) -> Result<Self> {
        Ok(Self {
            response: serde_json::to_value(response).map_err(|_| Error::Code("cannot encode incident result"))?,
            resource_id,
            refresh_page,
        })
    }
}

pub(super) const INCIDENT_FIELDS: &str =
    "id, page_id, public_id, name, impact, status, automatic, created_at, updated_at, published_at, resolved_at";

impl IncidentRepo {
    pub fn new(store: Store, ports: Ports) -> Self {
        Self { store, ports }
    }

    pub async fn execute(
        &self,
        scope: &OrgScope,
        actor: &Actor,
        command: Command,
        key: Option<&str>,
        now: i64,
    ) -> Result<Value> {
        self.execute_command(scope, actor, command, key, None, move || now)
            .await
    }

    pub(crate) async fn execute_reviewed_announcement(
        &self,
        scope: &OrgScope,
        actor: &Actor,
        command: Command,
        key: &str,
        review: ReviewedAnnouncement,
        now: impl FnOnce() -> i64 + Send + 'static,
    ) -> Result<Value> {
        self.execute_command(scope, actor, command, Some(key), Some(review), now)
            .await
    }

    async fn execute_command(
        &self,
        scope: &OrgScope,
        actor: &Actor,
        command: Command,
        key: Option<&str>,
        review: Option<ReviewedAnnouncement>,
        now: impl FnOnce() -> i64 + Send + 'static,
    ) -> Result<Value> {
        actor.authority.require_write()?;
        let request = key.map(|key| RequestKey::new(key, &command)).transpose()?;
        let scope = *scope;
        let actor = actor.clone();
        let repo = self.clone();
        let (response, refresh) = self
            .store
            .write(move |tx| {
                repo.authorize(&scope, tx, &actor.authority, &command)?;
                if let Some(key) = &request {
                    if let Some(response) = key.replay(&scope, tx, &actor)? {
                        return Ok((response, None));
                    }
                }

                let now = now();
                let action = command.action();
                let change = repo.mutate(&scope, tx, command, review, now)?;
                repo.ports.audit.record(
                    &scope,
                    tx,
                    AuditEvent {
                        actor: Some(&actor.id),
                        action,
                        resource_id: change.resource_id,
                        time: now,
                    },
                )?;
                let refresh = change
                    .refresh_page
                    .map(|page| {
                        repo.ports
                            .snapshots
                            .mark_dirty_in(&scope, tx, page)
                            .map(|rev| (page, rev))
                    })
                    .transpose()?;
                if let Some(key) = &request {
                    key.remember(&scope, tx, &actor, &change.response, now)?;
                }
                Ok((change.response, refresh))
            })
            .await?;

        if let Some((page_id, revision)) = refresh {
            self.ports.snapshots.refresh_after_commit(&scope, page_id, revision);
        }
        Ok(response)
    }

    pub async fn get(&self, scope: &OrgScope, authority: &Authority, id: i64, now: i64) -> Result<Incident> {
        let scope = *scope;
        let authority = authority.clone();
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let mut record = incident_in(&scope, &tx, id)?;
                repo.authorize_page(&scope, &tx, &authority, record.page_id)?;
                record.automation = automation_in(&scope, &tx, &record, now)?;
                Ok(record)
            })
            .await
    }

    pub async fn list(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        page_id: i64,
        cursor: Cursor,
    ) -> Result<PageOf<Incident>> {
        self.list_by_phase(scope, authority, Some(page_id), None, cursor).await
    }

    pub(crate) async fn list_by_phase(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        page_id: Option<i64>,
        phase: Option<IncidentPhase>,
        cursor: Cursor,
    ) -> Result<PageOf<Incident>> {
        let scope = *scope;
        let authority = authority.clone();
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let page_filter = if let Some(page_id) = page_id {
                    repo.authorize_page(&scope, &tx, &authority, page_id)?;
                    "AND page_id = ?2"
                } else {
                    authority.require_org_access()?;
                    require_active_org(&scope, &tx)?;
                    ""
                };
                let phase_filter = phase.map_or("1 = 1", IncidentPhase::condition);
                let records = rows(
                    &tx,
                    &format!(
                        "SELECT {INCIDENT_FIELDS} FROM incident
                         WHERE org_id = ?1 {page_filter} AND (?3 IS NULL OR id < ?3) AND ({phase_filter})
                         ORDER BY id DESC LIMIT ?4"
                    ),
                    params![scope.org_id, page_id, cursor.before, cursor.limit() + 1],
                    read_incident,
                )?;
                let records = records
                    .into_iter()
                    .map(|record| with_components(&scope, &tx, record))
                    .collect::<Result<_>>()?;
                Ok(cursor.finish(records, |record| record.id))
            })
            .await
    }

    pub async fn updates(
        &self,
        scope: &OrgScope,
        authority: &Authority,
        id: i64,
        cursor: Cursor,
    ) -> Result<PageOf<AdminUpdate>> {
        let scope = *scope;
        let authority = authority.clone();
        let repo = self.clone();
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let incident = incident_in(&scope, &tx, id)?;
                repo.authorize_page(&scope, &tx, &authority, incident.page_id)?;
                let updates = rows(
                    &tx,
                    "SELECT id, public_id, status, body_markdown, display_at, automatic FROM incident_update
                 WHERE org_id = ?1 AND incident_id = ?2 AND (?3 IS NULL OR id < ?3)
                 ORDER BY id DESC LIMIT ?4",
                    params![scope.org_id, id, cursor.before, cursor.limit() + 1],
                    read_update,
                )?;
                Ok(cursor.finish(updates, |update| update.id))
            })
            .await
    }

    pub async fn templates(&self, scope: &OrgScope, authority: &Authority, cursor: Cursor) -> Result<PageOf<Template>> {
        authority.require_org_access()?;
        let scope = *scope;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                require_active_org(&scope, &tx)?;
                let templates = rows(
                    &tx,
                    "SELECT id, name, title, impact, body_markdown FROM incident_template
                 WHERE org_id = ?1 AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
                    params![scope.org_id, cursor.before, cursor.limit() + 1],
                    read_template,
                )?;
                Ok(cursor.finish(templates, |template| template.id))
            })
            .await
    }

    pub(super) fn authorize_page(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        authority: &Authority,
        page_id: i64,
    ) -> Result<bool> {
        authority.require_page(page_id)?;
        self.ports.pages.published(scope, conn, page_id)
    }

    fn authorize(&self, scope: &OrgScope, conn: &Connection, authority: &Authority, command: &Command) -> Result<()> {
        let page_id = match command {
            Command::Create(input) => {
                if input.template_id.is_some() {
                    authority.require_org_access()?;
                }
                input.page_id
            }
            Command::Announce(_, input) => input.page_id,
            Command::Withdraw(rule, id) => super::maintenance::announcement_page(scope, conn, *rule, *id)?,
            Command::CreateTemplate(_) | Command::EditTemplate(..) => {
                authority.require_org_access()?;
                return require_active_org(scope, conn);
            }
            Command::Edit(id, _)
            | Command::PostUpdate(id, _)
            | Command::Publish(id)
            | Command::Resolve(id, _)
            | Command::TakeOver(id)
            | Command::Report(id, _) => {
                let record = incident_in(scope, conn, *id)?;
                self.authorize_page(scope, conn, authority, record.page_id)?;
                if matches!(command, Command::Publish(_))
                    && record.automatic
                    && !matches!(
                        authority,
                        Authority::Session {
                            can_edit: true,
                            csrf_verified: true
                        }
                    )
                {
                    return Err(FORBIDDEN);
                }
                return Ok(());
            }
        };
        self.authorize_page(scope, conn, authority, page_id)?;
        Ok(())
    }

    fn mutate(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        command: Command,
        review: Option<ReviewedAnnouncement>,
        now: i64,
    ) -> Result<Change> {
        if let Command::Edit(id, _)
        | Command::PostUpdate(id, _)
        | Command::Publish(id)
        | Command::Resolve(id, _)
        | Command::TakeOver(id) = &command
        {
            take_over(scope, tx, *id)?;
        }
        match command {
            Command::Create(input) => self.create(scope, tx, input, now),
            Command::Edit(id, input) => self.edit(scope, tx, id, input, now),
            Command::PostUpdate(id, input) => self.append(scope, tx, id, input, now),
            Command::Publish(id) => self.publish(scope, tx, id, now),
            Command::Resolve(id, markdown) => self.resolve(scope, tx, id, markdown, now),
            Command::TakeOver(id) => Change::new(incident_in(scope, tx, id)?, id, None),
            Command::Report(id, action) => self.change_report(scope, tx, id, action, now),
            Command::CreateTemplate(fields) => save_template(scope, tx, None, fields),
            Command::EditTemplate(id, fields) => save_template(scope, tx, Some(id), fields),
            Command::Announce(rule, input) => self.announce(scope, tx, rule, input, review, now),
            Command::Withdraw(rule, id) => self.withdraw(scope, tx, rule, id, now),
        }
    }

    fn create(&self, scope: &OrgScope, tx: &Transaction<'_>, input: CreateIncident, now: i64) -> Result<Change> {
        let template_fields = input
            .template_id
            .map(|id| template_in(scope, tx, id))
            .transpose()?
            .map(|t| t.fields);
        let (name, impact, markdown) = match template_fields {
            Some(fields) => (
                input.name.unwrap_or(fields.title),
                input.impact.unwrap_or(fields.impact),
                input.body_markdown.unwrap_or(fields.body_markdown),
            ),
            None => (
                input.name.ok_or_else(|| invalid("name"))?,
                input.impact.ok_or_else(|| invalid("impact"))?,
                input.body_markdown.ok_or_else(|| invalid("body_markdown"))?,
            ),
        };
        let record = self.insert_draft(
            scope,
            tx,
            Draft {
                page_id: input.page_id,
                name: &name,
                impact,
                markdown: &markdown,
                text: plain_text::body(&markdown)?,
                components: &input.components,
                automatic: false,
                now,
            },
        )?;
        let id = record.id;
        Change::new(record, id, None)
    }

    pub(super) fn insert_draft(&self, scope: &OrgScope, tx: &Transaction<'_>, draft: Draft<'_>) -> Result<Incident> {
        validate_name(draft.name, "name")?;
        self.validate_components(scope, tx, draft.page_id, draft.components.iter().map(|c| c.id), false)?;
        let id = tx.query_row(
            "INSERT INTO incident (org_id, page_id, name, impact, status, automatic, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'investigating', ?5, ?6, ?6) RETURNING id",
            params![
                scope.org_id,
                draft.page_id,
                draft.name,
                draft.impact,
                draft.automatic,
                draft.now
            ],
            |row| row.get(0),
        )?;
        insert_update(
            scope,
            tx,
            id,
            IncidentStatus::Investigating,
            (draft.markdown, &draft.text),
            draft.now,
            false,
        )?;
        set_components(scope, tx, draft.page_id, id, draft.components)?;
        incident_in(scope, tx, id)
    }

    fn edit(&self, scope: &OrgScope, tx: &Transaction<'_>, id: i64, input: EditIncident, now: i64) -> Result<Change> {
        let record = incident_in(scope, tx, id)?;
        if record.status == IncidentStatus::Resolved {
            return Err(invalid("status"));
        }
        let name = input.name.as_deref().unwrap_or(&record.name);
        validate_name(name, "name")?;
        if let Some(components) = &input.components {
            self.validate_components(
                scope,
                tx,
                record.page_id,
                components.iter().map(|c| c.id),
                record.published_at.is_some(),
            )?;
            set_components(scope, tx, record.page_id, id, components)?;
        }
        tx.execute(
            "UPDATE incident SET name = ?3, impact = ?4, updated_at = max(updated_at, ?5) WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, name, input.impact.unwrap_or(record.impact), now],
        )?;
        Change::new(
            incident_in(scope, tx, id)?,
            id,
            record.published_at.map(|_| record.page_id),
        )
    }

    fn append(&self, scope: &OrgScope, tx: &Transaction<'_>, id: i64, input: AddUpdate, now: i64) -> Result<Change> {
        use IncidentStatus::*;
        let record = incident_in(scope, tx, id)?;
        if matches!(
            (record.status, input.status),
            (Resolved, _) | (_, Resolved) | (Identified, Investigating) | (Monitoring, Investigating | Identified)
        ) {
            return Err(invalid("status"));
        }
        let now = now.max(record.updated_at);
        let update = write_update(scope, tx, id, input.status, &input.body_markdown, now)?;
        tx.execute(
            "UPDATE incident SET status = ?3, updated_at = ?4 WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, input.status, now],
        )?;
        Change::new(update, id, record.published_at.map(|_| record.page_id))
    }

    pub(super) fn publish(&self, scope: &OrgScope, tx: &Transaction<'_>, id: i64, now: i64) -> Result<Change> {
        let record = incident_in(scope, tx, id)?;
        if record.published_at.is_some() {
            return Err(invalid("published_at"));
        }
        self.require_published_page(scope, tx, record.page_id)?;
        self.validate_components(scope, tx, record.page_id, record.components.iter().map(|c| c.id), true)?;
        tx.execute(
            "UPDATE incident SET published_at = max(updated_at, ?3), updated_at = max(updated_at, ?3)
             WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, now],
        )?;
        Change::new(incident_in(scope, tx, id)?, id, Some(record.page_id))
    }

    fn resolve(&self, scope: &OrgScope, tx: &Transaction<'_>, id: i64, markdown: String, now: i64) -> Result<Change> {
        let record = incident_in(scope, tx, id)?;
        if record.status == IncidentStatus::Resolved || record.published_at.is_none() {
            return Err(invalid("status"));
        }
        let now = now.max(record.updated_at);
        write_update(scope, tx, id, IncidentStatus::Resolved, &markdown, now)?;
        tx.execute(
            "UPDATE incident SET status = 'resolved', resolved_at = ?3, updated_at = ?3 WHERE org_id = ?1 AND id = ?2",
            params![scope.org_id, id, now],
        )?;
        tx.execute(
            "UPDATE incident_component SET override_state = NULL WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3",
            params![scope.org_id, record.page_id, id],
        )?;
        Change::new(incident_in(scope, tx, id)?, id, Some(record.page_id))
    }

    pub(super) fn validate_components(
        &self,
        scope: &OrgScope,
        conn: &Connection,
        page_id: i64,
        ids: impl Iterator<Item = i64>,
        published: bool,
    ) -> Result<Vec<Component>> {
        let mut unique = HashSet::new();
        ids.map(|id| {
            if !unique.insert(id) {
                return Err(invalid("components"));
            }
            let component = self.ports.pages.component(scope, conn, page_id, id)?;
            if published && !component.published {
                return Err(Error::NotFound);
            }
            Ok(component)
        })
        .collect()
    }

    pub(super) fn require_published_page(&self, scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<()> {
        if self.ports.pages.published(scope, conn, page_id)? {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }
}

pub(super) fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = conn.prepare(sql)?;
    let records = statement.query_map(params, map)?;
    Ok(records.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn require_active_org(scope: &OrgScope, conn: &Connection) -> Result<()> {
    conn.query_row(
        "SELECT id FROM organization WHERE id = ?1 AND suspended_at IS NULL",
        [scope.org_id],
        |_| Ok(()),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

pub(super) fn incident_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Incident> {
    let record = conn
        .query_row(
            &format!("SELECT {INCIDENT_FIELDS} FROM incident WHERE org_id = ?1 AND id = ?2"),
            params![scope.org_id, id],
            read_incident,
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    with_components(scope, conn, record)
}

pub(super) fn read_incident(row: &Row<'_>) -> rusqlite::Result<Incident> {
    Ok(Incident {
        id: row.get(0)?,
        page_id: row.get(1)?,
        public_id: row.get(2)?,
        name: row.get(3)?,
        impact: row.get(4)?,
        status: row.get(5)?,
        automatic: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        published_at: row.get(9)?,
        resolved_at: row.get(10)?,
        components: vec![],
        automation: None,
    })
}

fn with_components(scope: &OrgScope, conn: &Connection, mut record: Incident) -> Result<Incident> {
    record.components = rows(
        conn,
        "SELECT component_id, override_state FROM incident_component
         WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3 ORDER BY component_id",
        params![scope.org_id, record.page_id, record.id],
        |row| {
            Ok(AffectedComponent {
                id: row.get(0)?,
                override_state: row.get(1)?,
            })
        },
    )?;
    Ok(record)
}

fn read_update(row: &Row<'_>) -> rusqlite::Result<AdminUpdate> {
    Ok(AdminUpdate {
        id: row.get(0)?,
        public_id: row.get(1)?,
        status: row.get(2)?,
        body_markdown: row.get(3)?,
        display_at: row.get(4)?,
        automatic: row.get(5)?,
    })
}

fn write_update(
    scope: &OrgScope,
    conn: &Connection,
    id: i64,
    status: IncidentStatus,
    markdown: &str,
    now: i64,
) -> Result<AdminUpdate> {
    let text = plain_text::body(markdown)?;
    insert_update(scope, conn, id, status, (markdown, &text), now, false)
}

/// The text visitors read is given beside its Markdown source.
pub(super) fn insert_update(
    scope: &OrgScope,
    conn: &Connection,
    id: i64,
    status: IncidentStatus,
    (markdown, text): (&str, &str),
    now: i64,
    automatic: bool,
) -> Result<AdminUpdate> {
    Ok(conn.query_row(
        "INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at, automatic)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id, public_id, status, body_markdown, display_at, automatic",
        params![scope.org_id, id, status, markdown, text, now, automatic],
        read_update,
    )?)
}

pub(super) fn set_components(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    id: i64,
    components: &[AffectedComponent],
) -> Result<()> {
    let before: Vec<i64> = rows(
        tx,
        "SELECT component_id FROM incident_component WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3",
        params![scope.org_id, page_id, id],
        |row| row.get(0),
    )?;
    tx.execute(
        "DELETE FROM incident_component WHERE org_id = ?1 AND page_id = ?2 AND incident_id = ?3",
        params![scope.org_id, page_id, id],
    )?;
    for component in components {
        tx.execute(
            "INSERT INTO incident_component (org_id, page_id, incident_id, component_id, override_state)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![scope.org_id, page_id, id, component.id, component.override_state],
        )?;
    }
    if components.iter().any(|component| !before.contains(&component.id)) {
        announce_again(scope, tx, id)?;
    }
    Ok(())
}

/// The latest message starts the incident for those who only follow a service that has just joined
/// it. Nobody receives the same message twice.
pub(super) fn announce_again(scope: &OrgScope, tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute(
        "UPDATE incident_update SET announced = 0
         WHERE id = (SELECT max(id) FROM incident_update WHERE org_id = ?1 AND incident_id = ?2)",
        params![scope.org_id, id],
    )?;
    Ok(())
}

fn read_template(row: &Row<'_>) -> rusqlite::Result<Template> {
    Ok(Template {
        id: row.get(0)?,
        fields: TemplateFields {
            name: row.get(1)?,
            title: row.get(2)?,
            impact: row.get(3)?,
            body_markdown: row.get(4)?,
        },
    })
}

pub(super) fn template_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Template> {
    conn.query_row(
        "SELECT id, name, title, impact, body_markdown FROM incident_template WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id],
        read_template,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn save_template(scope: &OrgScope, tx: &Transaction<'_>, id: Option<i64>, fields: TemplateFields) -> Result<Change> {
    validate_name(&fields.name, "name")?;
    validate_name(&fields.title, "title")?;
    plain_text::body(&fields.body_markdown)?;
    let id = match id {
        Some(id) => tx
            .query_row(
                "UPDATE incident_template SET name = ?2, title = ?3, impact = ?4, body_markdown = ?5
             WHERE org_id = ?1 AND id = ?6 RETURNING id",
                params![
                    scope.org_id,
                    fields.name,
                    fields.title,
                    fields.impact,
                    fields.body_markdown,
                    id
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::NotFound)?,
        None => tx.query_row(
            "INSERT INTO incident_template (org_id, name, title, impact, body_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
            params![
                scope.org_id,
                fields.name,
                fields.title,
                fields.impact,
                fields.body_markdown
            ],
            |row| row.get(0),
        )?,
    };
    Change::new(Template { id, fields }, id, None)
}

impl Command {
    fn action(&self) -> &'static str {
        match self {
            Self::Create(_) => "incident.create",
            Self::Edit(..) => "incident.edit",
            Self::PostUpdate(..) => "incident.update.create",
            Self::Publish(_) => "incident.publish",
            Self::Resolve(..) => "incident.resolve",
            Self::TakeOver(_) => "incident.take_over",
            Self::Report(_, ReportAction::Save(_)) => "incident.report.save",
            Self::Report(_, ReportAction::Publish(_)) => "incident.report.publish",
            Self::Report(_, ReportAction::Withdraw) => "incident.report.withdraw",
            Self::CreateTemplate(_) => "incident.template.create",
            Self::EditTemplate(..) => "incident.template.edit",
            Self::Announce(..) => "maintenance.announce",
            Self::Withdraw(..) => "maintenance.withdraw",
        }
    }

    fn operation(&self) -> String {
        let action = self.action();
        match self {
            Self::Create(_) | Self::CreateTemplate(_) => action.to_owned(),
            Self::Edit(id, _)
            | Self::PostUpdate(id, _)
            | Self::Publish(id)
            | Self::Resolve(id, _)
            | Self::TakeOver(id)
            | Self::Report(id, _)
            | Self::EditTemplate(id, _)
            | Self::Announce(id, _) => format!("{action}/{id}"),
            Self::Withdraw(rule, id) => format!("{action}/{rule}/{id}"),
        }
    }
}

struct RequestKey {
    operation: String,
    key: aws_lc_rs::digest::Digest,
    fingerprint: aws_lc_rs::digest::Digest,
}

impl RequestKey {
    fn new(key: &str, command: &Command) -> Result<Self> {
        if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("Idempotency-Key"));
        }
        let payload = serde_json::to_vec(command).map_err(|_| Error::Code("cannot fingerprint incident request"))?;
        Ok(Self {
            operation: command.operation(),
            key: digest(&SHA256, key.as_bytes()),
            fingerprint: digest(&SHA256, &payload),
        })
    }

    fn replay(&self, scope: &OrgScope, tx: &Transaction<'_>, actor: &Actor) -> Result<Option<Value>> {
        let previous = tx
            .query_row(
                "SELECT fingerprint, response FROM incident_request
             WHERE org_id = ?1 AND actor_kind = ?2 AND actor = ?3 AND operation = ?4 AND key_digest = ?5",
                params![
                    scope.org_id,
                    actor.authority.kind(),
                    actor.id,
                    self.operation,
                    self.key.as_ref()
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        match previous {
            Some((digest, _)) if digest != self.fingerprint.as_ref() => Err(KEY_CONFLICT),
            Some((_, response)) => serde_json::from_str(&response)
                .map(Some)
                .map_err(|_| Error::Code("cannot replay incident result")),
            None => Ok(None),
        }
    }

    fn remember(
        &self,
        scope: &OrgScope,
        tx: &Transaction<'_>,
        actor: &Actor,
        response: &Value,
        now: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO incident_request (org_id, actor_kind, actor, operation, key_digest, fingerprint, response, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![scope.org_id, actor.authority.kind(), actor.id, self.operation,
                self.key.as_ref(), self.fingerprint.as_ref(), response.to_string(), now],
        )?;
        Ok(())
    }
}
