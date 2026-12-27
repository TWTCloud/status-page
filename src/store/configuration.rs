use super::{monitors, pages, OrgScope, Store};
use crate::clock;
use crate::collector_contract::{eligibility, Capabilities, LocationKind, UnavailableReason};
use crate::crypto::Key;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::http::admin::collectors::repo::placement;
use crate::import::{ImportCounts, ImportDocument, NotificationInput, PageAppearance, SecretInput};
use crate::monitor::wire::WireKind;
use crate::monitor::{Kind, Monitor};
use crate::notify::channel::{self, Credentials, Field};
use aws_lc_rs::digest::{digest, SHA256};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(crate) async fn apply(store: &Store, key: &Key, doc: ImportDocument) -> Result<ImportCounts> {
    valid_slug(&doc.organization)?;
    unique_names(doc.notifications.iter().map(|row| row.name.as_str()), "notifications")?;
    unique_names(doc.monitors.iter().map(|row| row.name.as_str()), "monitors")?;
    unique_names(doc.pages.iter().map(|row| row.slug.as_str()), "pages")?;
    let key = key.clone();
    store
        .write(move |tx| {
            let scope = ensure_organization(tx, &doc.organization)?;
            apply_in(&scope, tx, &key, doc)
        })
        .await
}

fn valid_slug(slug: &str) -> Result<()> {
    if slug.is_empty()
        || slug.starts_with('-')
        || slug.ends_with('-')
        || !slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(invalid("organization"));
    }
    Ok(())
}

fn unique_names<'a>(names: impl Iterator<Item = &'a str>, field: &'static str) -> Result<()> {
    let mut seen = HashSet::new();
    if names
        .into_iter()
        .any(|name| name.trim().is_empty() || !seen.insert(name))
    {
        return Err(invalid(field));
    }
    Ok(())
}

fn ensure_organization(tx: &Transaction<'_>, slug: &str) -> Result<OrgScope> {
    tx.execute(
        "INSERT INTO organization (slug, name, created_at) VALUES (?1, ?1, ?2) ON CONFLICT(slug) DO NOTHING",
        params![slug, clock::now()],
    )?;
    let org_id = tx.query_row("SELECT id FROM organization WHERE slug = ?1", [slug], |r| r.get(0))?;
    Ok(OrgScope { org_id })
}

fn apply_in(scope: &OrgScope, tx: &Transaction<'_>, key: &Key, doc: ImportDocument) -> Result<ImportCounts> {
    let mut counts = ImportCounts::default();
    for row in doc.notifications {
        if save_notification(scope, tx, key, row)? {
            counts.notifications_updated += 1;
        } else {
            counts.notifications_created += 1;
        }
    }
    let local = local_location(tx)?;
    // Detach imported children before replacing group types. All changes remain in the
    // transaction and the final parents are attached once every name has an ID.
    let mut previous = HashMap::new();
    for row in &doc.monitors {
        if let Some(id) = monitors::find_id(scope, tx, &row.name)? {
            previous.insert(row.name.clone(), monitors::get_in(scope, tx, key, id)?);
            monitors::set_parent(scope, tx, id, None)?;
        }
    }

    let mut parents = Vec::new();
    for mut row in doc.monitors {
        let existing = previous.remove(&row.name);
        let notifications = match row.notifications.as_ref() {
            Some(names) => names
                .iter()
                .map(|name| notification_id(scope, tx, name))
                .collect::<Result<Vec<_>>>()?,
            None => existing
                .as_ref()
                .map_or_else(Vec::new, |monitor| monitor.notifications.clone()),
        };
        let parent = row.parent.take();
        let token = row.token.take();
        let remote = row.location.is_some();
        let assigned_location = match &row.location {
            Some(reference) => doc
                .locations
                .get(reference)
                .copied()
                .ok_or_else(|| invalid("location"))?,
            None if existing.as_ref().is_some_and(|monitor| monitor.location_id != local) => {
                return Err(invalid("location"));
            }
            None => local,
        };
        let monitor = row.into_monitor(scope, existing.as_ref(), assigned_location, local, notifications)?;
        validate_location(tx, *scope, &monitor, remote)?;
        let saved = monitors::save(scope, tx, key, monitor, existing.is_some())?;
        apply_push_token(scope, tx, &saved, token)?;
        if let Some(parent) = parent {
            parents.push((saved.id, parent));
        }
        if existing.is_some() {
            counts.monitors_updated += 1;
        } else {
            counts.monitors_created += 1;
        }
    }
    for (id, name) in parents {
        let parent = monitors::find_id(scope, tx, &name)?.ok_or_else(|| invalid("parent"))?;
        monitors::set_parent(scope, tx, id, Some(parent))?;
    }
    for row in doc.pages {
        if save_page_appearance(scope, tx, &row)? {
            counts.pages_updated += 1;
        } else {
            counts.pages_skipped.push(row.slug);
        }
    }
    Ok(counts)
}

/// Drafts can share a slug. The published page comes first, then the oldest,
/// for both the export and the import.
const PAGE_ORDER: &str = "ORDER BY lifecycle = 'published' DESC, id";

fn save_page_appearance(scope: &OrgScope, tx: &Transaction<'_>, row: &PageAppearance) -> Result<bool> {
    let changed = tx.execute(
        &format!(
            "UPDATE status_page SET bar_style = ?3, layout = ?4, theme = ?5, powered_by = ?6, github_link = ?7
             WHERE id = (SELECT id FROM status_page WHERE org_id = ?1 AND slug = ?2 {PAGE_ORDER} LIMIT 1)"
        ),
        params![
            scope.org_id,
            row.slug,
            row.bar_style.as_str(),
            row.layout.as_str(),
            row.theme.as_str(),
            row.powered_by,
            row.github_link
        ],
    )?;
    Ok(changed == 1)
}

/// The pages that differ from the default appearance.
fn page_appearances(scope: &OrgScope, conn: &Connection) -> Result<Vec<PageAppearance>> {
    // An export also reads databases from before these settings.
    if !conn
        .prepare("SELECT 1 FROM pragma_table_info('status_page') WHERE name = 'github_link'")?
        .exists([])?
    {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    let mut appearances = Vec::new();
    for page in pages::list_in(scope, conn, PAGE_ORDER)? {
        let fields = page.fields;
        let appearance = PageAppearance {
            slug: fields.slug,
            bar_style: fields.bar_style,
            layout: fields.layout,
            theme: fields.theme,
            powered_by: fields.powered_by,
            github_link: fields.github_link,
        };
        let default = PageAppearance {
            slug: appearance.slug.clone(),
            powered_by: true,
            github_link: true,
            ..PageAppearance::default()
        };
        if seen.insert(appearance.slug.clone()) && appearance != default {
            appearances.push(appearance);
        }
    }
    appearances.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(appearances)
}

fn validate_location(conn: &Connection, scope: OrgScope, monitor: &Monitor, explicit_remote: bool) -> Result<()> {
    if !explicit_remote {
        // The local location is resolved above. Its capability check is independent
        // of the agent contact schema, including when importing into old snapshots.
        return match eligibility(
            &LocationKind::Local,
            Capabilities::for_this_build(),
            monitor.kind.name(),
            monitor.kind.transport(),
        ) {
            Ok(()) | Err(UnavailableReason::UnsupportedKind | UnavailableReason::UnsupportedTransport) => Ok(()),
            Err(_) => Err(invalid("location")),
        };
    }
    let chosen = placement(conn, scope, monitor.location_id).map_err(|error| match error {
        Error::NotFound => invalid("location"),
        other => other,
    })?;
    if chosen.is_local() {
        return Err(invalid("location"));
    }
    if let Some(code) = chosen.check(monitor.kind.name(), monitor.kind.transport())? {
        return Err(Error::Validation(vec![FieldError {
            field: "location",
            code,
        }]));
    }
    Ok(())
}

fn local_location(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT id FROM location WHERE org_id IS NULL AND kind = 'local'",
        [],
        |row| row.get(0),
    )?)
}

fn notification_id(scope: &OrgScope, conn: &Connection, name: &str) -> Result<i64> {
    conn.query_row(
        "SELECT id FROM notification WHERE org_id = ?1 AND name = ?2",
        params![scope.org_id, name],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| invalid("notifications"))
}

fn save_notification(scope: &OrgScope, tx: &Transaction<'_>, key: &Key, input: NotificationInput) -> Result<bool> {
    let existing: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT kind, config FROM notification WHERE org_id = ?1 AND name = ?2",
            params![scope.org_id, input.name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let kind = input.kind;
    let mut secrets = input.secrets;
    if let Some(url) = input.url {
        if secrets.insert(Field::Url, url).is_some() {
            return Err(invalid("url"));
        }
    }
    let previous = match &existing {
        Some((code, config)) if code == kind.code() && secrets.values().any(SecretInput::retains_existing) => {
            Credentials::open(kind, *scope, key, config)?
        }
        _ => Credentials::default(),
    };
    let mut credentials = Credentials::default();
    let mut kept = Vec::new();
    for (field, value) in secrets {
        if value.retains_existing() {
            kept.push(field);
        }
        let value = value.resolve(previous.get(field), field.code())?;
        if !kind.fields().contains(&field) || !field.valid(&value) {
            return Err(invalid(field.code()));
        }
        credentials.0.insert(field, value);
    }
    if !credentials.same_server(&previous) {
        if let Some(field) = kept.iter().find(|field| **field != Field::Server) {
            return Err(invalid(field.code()));
        }
    }
    let mut required = kind.fields().iter().filter(|field| field.required());
    if let Some(field) = required.find(|field| credentials.get(**field).is_none()) {
        return Err(invalid(field.code()));
    }
    let ciphertext = credentials.seal(kind, *scope, key)?;
    tx.execute(
        "INSERT INTO notification (org_id, name, kind, config, is_default) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(org_id, name) DO UPDATE SET kind = excluded.kind, config = excluded.config, is_default = excluded.is_default",
        params![scope.org_id, input.name, kind.code(), ciphertext, input.is_default],
    )?;
    Ok(existing.is_some())
}

fn has_push_token(scope: &OrgScope, conn: &Connection, monitor_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM api_token WHERE org_id = ?1 AND monitor_id = ?2 AND scope = 'push')",
        params![scope.org_id, monitor_id],
        |row| row.get(0),
    )?)
}

fn apply_push_token(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    monitor: &Monitor,
    token: Option<SecretInput>,
) -> Result<()> {
    match (matches!(monitor.kind, Kind::Push), token) {
        (false, None) => Ok(()),
        (false, Some(_)) => Err(invalid("token")),
        (true, Some(SecretInput::Plain(value))) => {
            let suffix = value.expose().strip_prefix("sp_").ok_or_else(|| invalid("token"))?;
            if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(invalid("token"));
            }
            let hash = digest(&SHA256, value.expose().as_bytes());
            // A different secret is a new grant. Keep metadata on unchanged imports,
            // including revocation, and give replacements fresh legacy credentials.
            tx.execute(
                "DELETE FROM api_token WHERE org_id = ?1 AND monitor_id = ?2 AND scope = 'push' AND hash <> ?3",
                params![scope.org_id, monitor.id, hash.as_ref()],
            )?;
            let update = tx.execute(
                "INSERT INTO api_token (org_id, monitor_id, hash, name, scope) VALUES (?1, ?2, ?3, ?4, 'push')
                 ON CONFLICT(org_id, monitor_id) WHERE scope = 'push' DO UPDATE SET name = excluded.name",
                params![scope.org_id, monitor.id, hash.as_ref(), monitor.name],
            );
            match update {
                Err(rusqlite::Error::SqliteFailure(code, _))
                    if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
                {
                    Err(invalid("token"))
                }
                result => {
                    result?;
                    Ok(())
                }
            }
        }
        (true, maybe_marker) => {
            let retains_existing = maybe_marker.as_ref().is_none_or(SecretInput::retains_existing);
            if retains_existing && has_push_token(scope, tx, monitor.id)? {
                Ok(())
            } else {
                Err(invalid("token"))
            }
        }
    }
}

pub(crate) async fn export(scope: &OrgScope, store: &Store, key: &Key) -> Result<Value> {
    let (scope, key) = (*scope, key.clone());
    store
        .read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            export_in(&scope, &snapshot, &key)
        })
        .await
}

fn export_in(scope: &OrgScope, conn: &Connection, key: &Key) -> Result<Value> {
    let organization: String = conn
        .query_row("SELECT slug FROM organization WHERE id = ?1", [scope.org_id], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or(Error::NotFound)?;
    let mut statement =
        conn.prepare("SELECT id, name, kind, is_default, config FROM notification WHERE org_id = ?1 ORDER BY name")?;
    let rows = statement.query_map([scope.org_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
            row.get::<_, Vec<u8>>(4)?,
        ))
    })?;
    let mut notifications = Vec::new();
    let mut notification_names = HashMap::new();
    for row in rows {
        let (id, name, code, is_default, config) = row?;
        let kind = channel::Kind::from_code(&code)?;
        let mut document = json!({"name": name, "type": kind, "default": is_default});
        if kind.fields() == [Field::Url] {
            document["url"] = json!({"set": true});
        } else {
            let credentials = Credentials::open(kind, *scope, key, &config)?;
            let secrets = credentials
                .0
                .keys()
                .map(|field| (field.code().to_owned(), json!({"set": true})));
            document["secrets"] = Value::Object(secrets.collect());
        }
        notifications.push(document);
        notification_names.insert(id, name);
    }
    let monitors = monitors::list_in(scope, conn, key)?;
    let local = local_location(conn)?;
    let mut location_refs = HashMap::new();
    let names = monitors
        .iter()
        .map(|row| (row.id, row.name.as_str()))
        .collect::<HashMap<_, _>>();
    let mut output = Vec::new();
    for row in &monitors {
        let parent = row
            .parent
            .map(|id| names.get(&id).ok_or_else(|| invalid("parent")))
            .transpose()?;
        let notifications = row
            .notifications
            .iter()
            .map(|id| notification_names.get(id).ok_or_else(|| invalid("notifications")))
            .collect::<Result<Vec<_>>>()?;
        let kind = serde_json::to_value(WireKind::from(row.kind.clone())).or_code("cannot export monitor settings")?;
        let mut document = json!({
            "name": row.name,
            "description": row.description,
            "active": row.active,
            "kind": kind,
            "parent": parent,
            "notifications": notifications,
            "interval": row.timing.interval,
            "retry_interval": row.timing.retry_interval,
            "max_retries": row.timing.max_retries,
            "timeout": row.timing.timeout,
            "resend_interval": row.timing.resend_interval,
            "upside_down": row.upside_down,
            "expiry_notification": row.expiry_notification
        });
        if matches!(row.kind, Kind::Push) && has_push_token(scope, conn, row.id)? {
            document["token"] = json!({"set": true});
        }
        if row.location_id != local {
            // These references are meaningful only within this document.
            let next = location_refs.len() + 1;
            let reference = location_refs
                .entry(row.location_id)
                .or_insert_with(|| format!("collector-{next}"));
            document["location"] = json!(reference);
        }
        output.push(document);
    }
    let mut document = json!({"organization": organization, "notifications": notifications, "monitors": output});
    let pages = page_appearances(scope, conn)?;
    if !pages.is_empty() {
        document["pages"] = json!(pages);
    }
    Ok(document)
}
