use super::super::contract::{Membership, Role};
use super::super::{append_audit, append_audit_detail, append_audit_for, AuditAction, AuditDetail, AuditResource};
use super::lookup::{account_roles, combined, membership, read_organisation, require_current, scoped, Access};
use super::random_secret;
use super::roles::require_recent;
use crate::error::{invalid, Error, Result};
use crate::http::admin::platform::permissions;
use crate::http::admin::status_admin::{StatusNavigation, StatusSection};
use crate::http::admin::{
    credential_digest, Actor, ActorId, AdminState, ApiProblem, Locale, Permission, SessionRequest, Zone,
};
use crate::store::{quotas, OrgScope, Store};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::{sync::watch, time};

#[derive(Serialize)]
pub(super) struct Settings {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub time_zone: String,
    pub audit_retention_days: i64,
    pub default_channel_id: Option<i64>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    pub name: String,
    pub slug: String,
    pub time_zone: String,
}

pub(super) async fn can_create(state: &AdminState, session: &SessionRequest) -> super::CommandResult<bool> {
    let session = session.clone();
    let now = state.now();
    state
        .store
        .read(move |conn| Ok(permissions::current(conn, &session, now).map(|rights| rights.can_create_organisations())))
        .await?
}

pub(super) async fn create(
    state: &AdminState,
    session: SessionRequest,
    input: Create,
) -> super::CommandResult<Settings> {
    let now = state.now();
    state
        .store
        .write_with(move |tx| {
            if !permissions::current(tx, &session, now)?.can_create_organisations() {
                return Err(ApiProblem::forbidden());
            }
            let name = label(input.name, "name")?;
            validate_slug(&input.slug)?;
            let time_zone = input.time_zone.parse::<Zone>().map_err(|_| invalid("time_zone"))?;
            let scope = insert(tx, session.identity.account_id, &name, &input.slug, time_zone, now)?
                .ok_or_else(|| ApiProblem::conflict("slug_in_use"))?;
            Ok(settings(tx, scope)?)
        })
        .await
}

/// The organisation of an account that has just signed up, under a free address taken from its name.
pub(crate) fn create_for_sign_up(tx: &Transaction<'_>, account_id: i64, name: String, now: i64) -> Result<OrgScope> {
    let name = label(name, "organisation")?;
    let base = slug_from(&name);
    if let Some(scope) = insert(tx, account_id, &name, &base, Zone::UTC, now)? {
        return Ok(scope);
    }
    // Eight random bytes do not collide in practice; a failure rolls the sign-up back.
    let suffix = random_secret("")?;
    let digest = credential_digest(suffix.expose());
    let suffix: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    insert(tx, account_id, &name, &format!("{base}-{suffix}"), Zone::UTC, now)?
        .ok_or(Error::Code("no free organisation address"))
}

/// At most 40 characters, so that a suffix still fits in the 64 allowed.
fn slug_from(name: &str) -> String {
    let mut slug = String::new();
    for character in name.chars() {
        if slug.len() >= 40 {
            break;
        }
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "organisation" } else { slug }.to_owned()
}

/// Creates an organisation and its owner, or nothing when the address is taken.
fn insert(
    tx: &Transaction<'_>,
    account_id: i64,
    name: &str,
    slug: &str,
    time_zone: Zone,
    now: i64,
) -> Result<Option<OrgScope>> {
    let created = tx
        .query_row(
            "INSERT INTO organization (slug, name, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(slug) DO NOTHING RETURNING id",
            params![slug, name, now],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    let Some(org_id) = created else { return Ok(None) };
    let role = Role::Owner.key();
    tx.execute(
        "INSERT INTO organization_preference (org_id, time_zone) VALUES (?1, ?2)",
        params![org_id, time_zone.name()],
    )?;
    tx.execute(
        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![org_id, account_id, role, now],
    )?;
    let scope = OrgScope { org_id };
    let actor = ActorId::Account(account_id);
    append_audit_for(
        tx,
        scope,
        actor,
        AuditResource::Organisation,
        Some(org_id),
        AuditAction::Created,
        now,
    )?;
    append_audit_detail(
        tx,
        scope,
        actor,
        (AuditResource::Membership, Some(account_id)),
        AuditAction::Created,
        now,
        AuditDetail::RoleAssigned {
            before: None,
            after: Some(role),
            before_name: None,
            after_name: None,
        },
    )?;
    Ok(Some(scope))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateSettings {
    pub slug: Option<String>,
    pub name: Option<String>,
    pub time_zone: Option<String>,
    pub audit_retention_days: Option<i64>,
    #[serde(default, deserialize_with = "present")]
    pub default_channel_id: Option<Option<i64>>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(d).map(Some)
}

pub(super) fn settings(conn: &Connection, scope: OrgScope) -> Result<Settings> {
    scoped(conn.query_row(
        "SELECT o.id, o.slug, o.name, coalesce(p.time_zone, 'UTC'), coalesce(p.audit_retention_days, 365),
                (SELECT min(id) FROM notification WHERE org_id = o.id AND is_default = 1 HAVING count(*) = 1)
         FROM organization o LEFT JOIN organization_preference p ON p.org_id = o.id WHERE o.id = ?1",
        [scope.org_id],
        |row| {
            Ok(Settings {
                id: row.get(0)?,
                slug: row.get(1)?,
                name: row.get(2)?,
                time_zone: row.get(3)?,
                audit_retention_days: row.get(4)?,
                default_channel_id: row.get(5)?,
            })
        },
    ))
}

/// What deleting the organisation takes away, counted for its confirmation.
#[derive(Serialize)]
pub(super) struct Losses {
    pub monitors: i64,
    pub pages: i64,
    /// Accounts that lose access, whether their role is direct or held through a user group.
    pub members: i64,
    pub incidents: i64,
}

pub(super) fn losses(conn: &Connection, scope: OrgScope) -> Result<Losses> {
    Ok(conn.query_row(
        "SELECT (SELECT count(*) FROM monitor WHERE org_id = ?1),
                (SELECT count(*) FROM status_page WHERE org_id = ?1),
                (SELECT count(DISTINCT account_id) FROM account_access WHERE org_id = ?1),
                (SELECT count(*) FROM incident WHERE org_id = ?1)",
        [scope.org_id],
        |row| {
            Ok(Losses {
                monitors: row.get(0)?,
                pages: row.get(1)?,
                members: row.get(2)?,
                incidents: row.get(3)?,
            })
        },
    )?)
}

pub(super) fn channel(conn: &Connection, scope: OrgScope, id: i64) -> Result<()> {
    scoped(conn.query_row(
        "SELECT 1 FROM notification WHERE org_id = ?1 AND id = ?2",
        params![scope.org_id, id],
        |_| Ok(()),
    ))
}

pub(super) fn validate_scope(conn: &Connection, scope: OrgScope, input: &UpdateSettings) -> Result<()> {
    if let Some(Some(id)) = input.default_channel_id {
        channel(conn, scope, id)?;
    }
    Ok(())
}

pub(super) fn update(
    tx: &Transaction<'_>,
    actor: &Actor,
    input: UpdateSettings,
    now: i64,
) -> std::result::Result<Settings, ApiProblem> {
    let scope = actor.scope();
    validate_scope(tx, scope, &input)?;
    require_current(tx, actor, Permission::ManageOrganisation, now)?;
    let mut current = settings(tx, scope)?;
    let previous_zone = current.time_zone.clone();
    if let Some(name) = input.name {
        current.name = label(name, "name")?;
    }
    if let Some(slug) = input.slug {
        validate_slug(&slug)?;
        current.slug = slug;
    }
    if let Some(zone) = input.time_zone {
        current.time_zone = zone.parse::<Zone>().map_err(|_| invalid("time_zone"))?.name().into();
    }
    if let Some(days) = input.audit_retention_days {
        if days <= 0 {
            return Err(invalid("audit_retention_days").into());
        }
        current.audit_retention_days = days;
    }
    if !write_name(tx, scope, &current.name, &current.slug)? {
        return Err(ApiProblem::conflict("slug_in_use"));
    }
    tx.execute(
        "INSERT INTO organization_preference (org_id, time_zone, audit_retention_days) VALUES (?1, ?2, ?3)
         ON CONFLICT(org_id) DO UPDATE SET time_zone = excluded.time_zone,
                                           audit_retention_days = excluded.audit_retention_days",
        params![scope.org_id, current.time_zone, current.audit_retention_days],
    )
    .map_err(Error::from)?;
    if previous_zone != current.time_zone {
        let previous = previous_zone
            .parse()
            .map_err(|_| Error::Code("invalid organisation time zone"))?;
        let zone = current
            .time_zone
            .parse()
            .map_err(|_| Error::Code("invalid organisation time zone"))?;
        super::super::maintenance::reschedule_in_zone(tx, scope, previous, zone, now)?;
    }
    if let Some(default) = input.default_channel_id {
        tx.execute(
            "UPDATE notification SET is_default = CASE WHEN id = ?2 THEN 1 ELSE 0 END WHERE org_id = ?1",
            params![scope.org_id, default],
        )
        .map_err(Error::from)?;
        current.default_channel_id = default;
    }
    append_audit(
        tx,
        actor,
        AuditResource::Organisation,
        Some(scope.org_id),
        AuditAction::Updated,
        now,
    )?;
    Ok(current)
}

fn write_name(tx: &Transaction<'_>, scope: OrgScope, name: &str, slug: &str) -> Result<bool> {
    Ok(tx.execute(
        "UPDATE organization SET name = ?2, slug = ?3 WHERE id = ?1
         AND NOT EXISTS (SELECT 1 FROM organization WHERE slug = ?3 AND id <> ?1)",
        params![scope.org_id, name, slug],
    )? == 1)
}

pub(crate) fn prepare_initial_organisation(name: &str) -> Result<String> {
    label(name.to_owned(), "organisation")
}

pub(crate) fn rename_initial_organisation(
    tx: &Transaction<'_>,
    scope: OrgScope,
    account_id: i64,
    name: &str,
    now: i64,
) -> Result<()> {
    if !write_name(tx, scope, name, "default")? {
        return Err(Error::Code("cannot name the first organisation"));
    }
    append_audit_for(
        tx,
        scope,
        ActorId::Account(account_id),
        AuditResource::Organisation,
        Some(scope.org_id),
        AuditAction::Updated,
        now,
    )
}

pub(super) fn label(value: String, field: &'static str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 128 || value.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(value.to_owned())
}

fn validate_slug(slug: &str) -> Result<()> {
    if slug.is_empty()
        || slug.len() > 64
        || slug.starts_with('-')
        || slug.ends_with('-')
        || !slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(invalid("slug"));
    }
    Ok(())
}

pub(super) async fn delete(
    store: &Store,
    actor: Actor,
    confirm: String,
    now: i64,
) -> std::result::Result<Vec<i64>, ApiProblem> {
    store
        .write_with(move |tx| {
            require_current(tx, &actor, Permission::DeleteOrganisation, now)?;
            require_recent(tx, &actor, now)?;
            let scope = actor.scope();
            if settings(tx, scope)?.name != confirm {
                return Err(invalid("confirm").into());
            }
            let mut query = tx
                .prepare("SELECT id FROM monitor WHERE org_id = ?1")
                .map_err(Error::from)?;
            let monitors = query
                .query_map([scope.org_id], |row| row.get(0))
                .map_err(Error::from)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Error::from)?;
            // The Phase 1 parent rows are restrictive foreign keys. Their children
            // cascade, including pending notifications, statistics and monitor tags.
            tx.execute("DELETE FROM api_token WHERE org_id = ?1", [scope.org_id])
                .map_err(Error::from)?;
            tx.execute("DELETE FROM monitor WHERE org_id = ?1", [scope.org_id])
                .map_err(Error::from)?;
            tx.execute("DELETE FROM notification WHERE org_id = ?1", [scope.org_id])
                .map_err(Error::from)?;
            tx.execute("DELETE FROM location WHERE org_id = ?1", [scope.org_id])
                .map_err(Error::from)?;
            quotas::forget(tx, scope)?;
            // Preferences, memberships, invitations, scoped mail and audit cascade.
            // Preferred organisation is nulled on surviving account sessions.
            tx.execute("DELETE FROM organization WHERE id = ?1", [scope.org_id])
                .map_err(Error::from)?;
            Ok(monitors)
        })
        .await
}

pub(super) struct Choice {
    pub membership: Membership,
    /// The direct role and the roles given by groups, to name them.
    pub roles: Vec<(Role, Option<String>)>,
    pub preferred: bool,
}

pub(super) async fn choices(store: &Store, session: &SessionRequest) -> Result<Vec<Choice>> {
    live_choices(store, session.identity.account_id, session.credential_digest()).await
}

async fn live_choices(store: &Store, id: i64, digest: [u8; 32]) -> Result<Vec<Choice>> {
    store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            let mut query = snapshot.prepare(
                "SELECT o.id, o.slug, o.name, coalesce(o.id = s.preferred_org_id, 0)
             FROM organization o
             JOIN account a ON a.id = ?1 AND a.disabled_at IS NULL
             LEFT JOIN account_session s ON s.account_id = a.id AND s.token_hash = ?2 AND s.revoked_at IS NULL
             WHERE o.suspended_at IS NULL
               AND EXISTS (SELECT 1 FROM account_access x WHERE x.org_id = o.id AND x.account_id = a.id)
             ORDER BY 4 DESC, o.name COLLATE NOCASE, o.id",
            )?;
            let organisations = query
                .query_map(params![id, digest.as_slice()], |row| {
                    Ok((read_organisation(row)?, row.get::<_, bool>(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut choices = Vec::with_capacity(organisations.len());
            for (organisation, preferred) in organisations {
                let roles = account_roles(&snapshot, organisation.scope.org_id, id)?;
                if let Some(permissions) = combined(&roles) {
                    choices.push(Choice {
                        membership: Membership {
                            organisation,
                            permissions,
                        },
                        roles,
                        preferred,
                    });
                }
            }
            Ok(choices)
        })
        .await
}

pub(super) fn selected_navigation(
    state: &AdminState,
    choices: &[Choice],
    platform_admin: bool,
    locale: Locale,
    current: Option<StatusSection>,
) -> StatusNavigation {
    let membership = choices
        .first()
        .filter(|choice| choice.preferred || choices.len() == 1)
        .map(|choice| &choice.membership);
    StatusNavigation::for_account(state, membership, platform_admin, locale, current)
}

pub(in super::super) async fn workspace_navigation(
    state: &AdminState,
    account_id: i64,
    digest: [u8; 32],
    platform_admin: bool,
    locale: Locale,
    current: Option<StatusSection>,
) -> Result<StatusNavigation> {
    let choices = live_choices(&state.store, account_id, digest).await?;
    Ok(selected_navigation(state, &choices, platform_admin, locale, current))
}

pub(super) async fn select(store: &Store, session: &SessionRequest, slug: String) -> Result<()> {
    validate_slug(&slug).map_err(|_| Error::NotFound)?;
    let id = session.identity.account_id;
    let digest = session.credential_digest();
    store
        .write(move |tx| {
            let membership = membership(tx, id, &slug)?.ok_or(Error::NotFound)?;
            let updated = tx.execute(
                "UPDATE account_session SET preferred_org_id = ?3
             WHERE account_id = ?1 AND token_hash = ?2 AND revoked_at IS NULL",
                params![id, digest.as_slice(), membership.organisation.scope.org_id],
            )?;
            if updated == 0 {
                return Err(Error::NotFound);
            }
            Ok(())
        })
        .await
}

pub(super) async fn channels(store: &Store, scope: OrgScope) -> Result<Vec<(i64, String)>> {
    store
        .read(move |conn| {
            let mut query = conn.prepare("SELECT id, name FROM notification WHERE org_id = ?1 ORDER BY name, id")?;
            let rows = query.query_map([scope.org_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
}

/// Name every role that gives an account its rights in an organisation.
pub(super) fn role_labels(locale: Locale, roles: &[(Role, Option<String>)]) -> String {
    let mut labels: Vec<&str> = Vec::new();
    for (role, name) in roles {
        let label = role_label(locale, *role, name.as_deref());
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels.join(", ")
}

pub(in super::super) fn role_label(locale: Locale, role: Role, name: Option<&str>) -> &str {
    name.unwrap_or_else(|| {
        locale.text(match role {
            Role::Owner => "access.role.owner",
            Role::Admin => "access.role.admin",
            Role::Editor => "access.role.editor",
            Role::Viewer => "access.role.viewer",
            Role::Custom { .. } => "access.role.deleted",
        })
    })
}

impl Access {
    /// Prune one organisation using the retention policy current in the writer.
    pub async fn prune_audit(&self, scope: OrgScope, now: i64) -> Result<usize> {
        self.store
            .write(move |tx| {
                let days = tx
                    .query_row(
                        "SELECT coalesce(p.audit_retention_days, 365) FROM organization o
                 LEFT JOIN organization_preference p ON p.org_id = o.id WHERE o.id = ?1",
                        [scope.org_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?;
                let Some(days) = days else { return Ok(0) };
                let before = now.saturating_sub(days.saturating_mul(86_400));
                Ok(tx.execute(
                    "DELETE FROM audit_event WHERE org_id = ?1 AND occurred_at < ?2",
                    params![scope.org_id, before],
                )?)
            })
            .await
    }

    /// Start with the runtime's other background workers and stop with them.
    pub async fn run_audit_retention(self, mut stop: watch::Receiver<bool>) {
        let mut ticks = time::interval(std::time::Duration::from_secs(3_600));
        ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|requested| *requested) => return,
                _ = ticks.tick() => {}
            }
            if self.prune_all(crate::clock::now(), &stop).await.is_err() {
                tracing::warn!(event = "audit_retention_failed");
            }
        }
    }

    async fn prune_all(&self, now: i64, stop: &watch::Receiver<bool>) -> Result<()> {
        let scopes = self
            .store
            .read(|conn| {
                let mut query = conn.prepare("SELECT id FROM organization ORDER BY id")?;
                let rows = query.query_map([], |row| Ok(OrgScope { org_id: row.get(0)? }))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        for scope in scopes {
            if *stop.borrow() {
                break;
            }
            self.prune_audit(scope, now).await?;
        }
        Ok(())
    }
}
