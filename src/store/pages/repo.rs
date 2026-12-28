use super::{
    AdminLayout, AuditActor, Branding, BrandingImage, BrandingKind, Component, ComponentFields, ComponentOverride,
    GroupFields, LayoutSource, Lifecycle, Locale, Page, PageAudit, PageAuditEvent, PageFields, PageGroup,
    PublishedComponent, PublishedLayout, SupplierSelection, Visibility, OVERRIDE_REASON_MAX, STALE_LAYOUT,
};
use crate::crypto::Key;
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::monitor::Kind;
use crate::store::incidents::{
    save_settings_in, settings_in, stop_following, AutomationSettings, AutomationView, MAX_NAME_BYTES,
};
use crate::store::{monitors, quotas, OrgScope, Store};
use crate::supplier_status;
use rusqlite::{named_params, params, Connection, OptionalExtension, Params, Row, Transaction};
use serde::de::{value, DeserializeOwned};
use std::collections::HashSet;
use std::sync::Arc;
use url::Url;

const PAGE_SELECT: &str = "SELECT id, public_id, lifecycle, revision, updated_at, slug, title,
                                  description, visibility, locale, logo_url, favicon_url, accent_color, footer_links,
                                  (SELECT hash FROM page_branding AS b
                                   WHERE b.org_id = status_page.org_id AND b.page_id = status_page.id AND b.kind = 'logo'),
                                  (SELECT hash FROM page_branding AS b
                                   WHERE b.org_id = status_page.org_id AND b.page_id = status_page.id AND b.kind = 'favicon'),
                                  bar_style, layout, theme, powered_by, github_link
                           FROM status_page WHERE org_id = ?1";
const GROUP_SELECT: &str = "SELECT g.id, g.public_id, g.updated_at, g.name, g.description, g.position
                            FROM page_group AS g WHERE g.org_id = ?1 AND g.page_id = ?2";
const COMPONENT_SELECT: &str = "SELECT c.id, c.public_id, c.updated_at, c.operator_override, c.monitor_id,
                                       c.group_id, c.name, c.description, c.position, c.published,
                                       c.latency_threshold_ms, c.public_response_times, coalesce(m.kind = 'group', 0),
                                       c.supplier_url, c.supplier_component_id
                                FROM page_component AS c
                                LEFT JOIN monitor AS m ON m.org_id = c.org_id AND m.id = c.monitor_id
                                WHERE c.org_id = ?1 AND c.page_id = ?2";
const GROUP_ORDER: &str = " ORDER BY g.position, g.id";
const COMPONENT_ORDER: &str = " ORDER BY c.position, c.id";

#[derive(Clone)]
pub struct PageRepo {
    store: Store,
    key: Key,
    audit: Arc<dyn PageAudit>,
}

impl PageRepo {
    pub fn new(store: Store, key: Key, audit: Arc<dyn PageAudit>) -> Self {
        Self { store, key, audit }
    }

    pub async fn list(&self, scope: &OrgScope) -> Result<Vec<Page>> {
        let scope = *scope;
        self.store.read(move |conn| list_in(&scope, conn, "ORDER BY id")).await
    }

    pub async fn get(&self, scope: &OrgScope, id: i64) -> Result<Page> {
        let scope = *scope;
        self.store.read(move |conn| page_in(&scope, conn, id)).await
    }

    pub async fn create(&self, scope: &OrgScope, actor: AuditActor, fields: PageFields) -> Result<Page> {
        self.write(scope, actor, "page.create", move |_, scope, tx| {
            let page = Self::create_in(scope, tx, &fields)?;
            let id = page.id;
            Ok((page, id, None))
        })
        .await
    }

    pub(crate) fn create_in(scope: &OrgScope, tx: &Transaction<'_>, fields: &PageFields) -> Result<Page> {
        let id = save_page(scope, tx, None, fields)?;
        page_in(scope, tx, id)
    }

    pub async fn update(&self, scope: &OrgScope, actor: AuditActor, id: i64, fields: PageFields) -> Result<Page> {
        self.update_page(scope, actor, id, fields, false).await
    }

    /// Settings saves leave the legacy paths and independently managed uploads alone.
    pub(crate) async fn update_settings(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        id: i64,
        fields: PageFields,
    ) -> Result<Page> {
        self.update_page(scope, actor, id, fields, true).await
    }

    async fn update_page(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        id: i64,
        mut fields: PageFields,
        preserve_paths: bool,
    ) -> Result<Page> {
        self.write(scope, actor, "page.update", move |_, scope, tx| {
            let page = page_in(scope, tx, id)?;
            if page.lifecycle == Lifecycle::Published {
                require_name("title", &fields.title)?;
            }
            if preserve_paths {
                fields.logo_url = page.fields.logo_url;
                fields.favicon_url = page.fields.favicon_url;
            }
            save_page(scope, tx, Some(id), &fields)?;
            Ok((page_in(scope, tx, id)?, id, None))
        })
        .await
    }

    pub(crate) async fn set_branding(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        id: i64,
        kind: BrandingKind,
        image: Option<BrandingImage>,
    ) -> Result<()> {
        self.write(scope, actor, "page.update", move |_, scope, tx| {
            let clear_path = match kind {
                BrandingKind::Logo => "UPDATE status_page SET logo_url = NULL WHERE org_id = ?1 AND id = ?2",
                BrandingKind::Favicon => "UPDATE status_page SET favicon_url = NULL WHERE org_id = ?1 AND id = ?2",
            };
            // Clearing the corresponding old path also advances the publication revision.
            require_changed(tx.execute(clear_path, params![scope.org_id, id])?)?;
            if let Some(image) = image {
                tx.execute(
                    "INSERT INTO page_branding (org_id, page_id, kind, hash, content_type, image) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(org_id, page_id, kind) DO UPDATE SET hash = excluded.hash, content_type = excluded.content_type, image = excluded.image",
                    params![scope.org_id, id, kind.as_str(), image.hash, image.content_type, image.bytes],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM page_branding WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3",
                    params![scope.org_id, id, kind.as_str()],
                )?;
            }
            Ok(((), id, None))
        }).await
    }

    pub(crate) async fn branding(
        &self,
        scope: &OrgScope,
        id: i64,
        kind: BrandingKind,
        hash: String,
    ) -> Result<(String, Vec<u8>)> {
        let scope = *scope;
        self.store
            .read(move |conn| Self::branding_in(&scope, conn, id, kind, &hash))
            .await
    }

    pub(crate) fn branding_in(
        scope: &OrgScope,
        conn: &Connection,
        id: i64,
        kind: BrandingKind,
        hash: &str,
    ) -> Result<(String, Vec<u8>)> {
        conn.query_row(
            "SELECT content_type, image FROM page_branding WHERE org_id = ?1 AND page_id = ?2 AND kind = ?3 AND hash = ?4",
            params![scope.org_id, id, kind.as_str(), hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?.ok_or(Error::NotFound)
    }

    pub async fn publish(&self, scope: &OrgScope, actor: AuditActor, id: i64) -> Result<Page> {
        self.write(scope, actor, "page.publish", move |key, scope, tx| {
            Self::publish_in(scope, tx, key, id).map(|page| (page, id, None))
        })
        .await
    }

    pub(crate) fn publish_in(scope: &OrgScope, tx: &Transaction<'_>, key: &Key, id: i64) -> Result<Page> {
        let page = page_in(scope, tx, id)?;
        require_name("title", &page.fields.title)?;
        let layout = visible_layout(scope, tx, page)?;
        for entry in layout.components {
            require_name("component.name", &entry.component.fields.name)?;
            if let Some(monitor) = entry.component.fields.monitor_id {
                monitors::get_in(scope, tx, key, monitor)?;
            }
        }
        for group in layout.groups {
            require_name("group.name", &group.fields.name)?;
        }
        tx.execute(
            "UPDATE status_page SET lifecycle = 'published' WHERE org_id = ?1 AND id = ?2 AND lifecycle = 'draft'",
            params![scope.org_id, id],
        )
        .map_err(slug_conflict)?;
        page_in(scope, tx, id)
    }

    pub async fn unpublish(&self, scope: &OrgScope, actor: AuditActor, id: i64) -> Result<Page> {
        self.write(scope, actor, "page.unpublish", move |_, scope, tx| {
            tx.execute(
                "UPDATE status_page SET lifecycle = 'draft' WHERE org_id = ?1 AND id = ?2 AND lifecycle = 'published'",
                params![scope.org_id, id],
            )?;
            Ok((page_in(scope, tx, id)?, id, None))
        })
        .await
    }

    pub async fn delete(&self, scope: &OrgScope, actor: AuditActor, id: i64) -> Result<()> {
        self.write(scope, actor, "page.delete", move |_, scope, tx| {
            require_changed(tx.execute(
                "DELETE FROM status_page WHERE org_id = ?1 AND id = ?2",
                params![scope.org_id, id],
            )?)?;
            Ok(((), id, None))
        })
        .await
    }

    pub async fn list_groups(&self, scope: &OrgScope, page_id: i64) -> Result<Vec<PageGroup>> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                page_in(&scope, &tx, page_id)?;
                groups_in(&scope, &tx, page_id)
            })
            .await
    }

    pub async fn get_group(&self, scope: &OrgScope, page_id: i64, id: i64) -> Result<PageGroup> {
        let scope = *scope;
        self.store.read(move |conn| group_in(&scope, conn, page_id, id)).await
    }

    pub async fn create_group(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        fields: GroupFields,
    ) -> Result<PageGroup> {
        self.write(scope, actor, "page.group.create", move |_, scope, tx| {
            page_in(scope, tx, page_id)?;
            let id = tx.query_row(
                "INSERT INTO page_group (org_id, page_id, name, description, position) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id",
                params![scope.org_id, page_id, fields.name, fields.description, fields.position],
                |row| row.get(0),
            )?;
            Ok((group_in(scope, tx, page_id, id)?, page_id, Some(id)))
        }).await
    }

    pub async fn update_group(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        id: i64,
        fields: GroupFields,
    ) -> Result<PageGroup> {
        self.update_group_at_revision(scope, actor, page_id, id, fields, None)
            .await
    }

    pub async fn update_group_at_revision(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        id: i64,
        fields: GroupFields,
        revision: Option<i64>,
    ) -> Result<PageGroup> {
        self.write(scope, actor, "page.group.update", move |_, scope, tx| {
            let page = page_in(scope, tx, page_id)?;
            if revision.is_some() {
                group_in(scope, tx, page_id, id)?;
                require_revision(&page, revision)?;
            }
            require_changed(tx.execute(
                "UPDATE page_group SET name = ?4, description = ?5, position = ?6, updated_at = unixepoch()
                 WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![
                    scope.org_id,
                    page_id,
                    id,
                    fields.name,
                    fields.description,
                    fields.position
                ],
            )?)?;
            if page.lifecycle == Lifecycle::Published && group_has_visible_members(scope, tx, page_id, id)? {
                require_name("group.name", &fields.name)?;
            }
            Ok((group_in(scope, tx, page_id, id)?, page_id, Some(id)))
        })
        .await
    }

    pub async fn delete_group(&self, scope: &OrgScope, actor: AuditActor, page_id: i64, id: i64) -> Result<()> {
        self.write(scope, actor, "page.group.delete", move |_, scope, tx| {
            require_changed(tx.execute(
                "DELETE FROM page_group WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page_id, id],
            )?)?;
            Ok(((), page_id, Some(id)))
        })
        .await
    }

    pub async fn list_components(&self, scope: &OrgScope, page_id: i64) -> Result<Vec<Component>> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                page_in(&scope, &tx, page_id)?;
                components_in(&scope, &tx, page_id)
            })
            .await
    }

    pub async fn get_component(&self, scope: &OrgScope, page_id: i64, id: i64) -> Result<Component> {
        let scope = *scope;
        self.store
            .read(move |conn| component_in(&scope, conn, page_id, id))
            .await
    }

    pub async fn create_component(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        fields: ComponentFields,
    ) -> Result<Component> {
        self.write(scope, actor, "page.component.create", move |key, scope, tx| {
            let page = page_in(scope, tx, page_id)?;
            let component = Self::create_component_in(scope, tx, key, &page, fields)?;
            let id = component.id;
            Ok((component, page_id, Some(id)))
        })
        .await
    }

    pub(crate) fn create_component_in(
        scope: &OrgScope,
        tx: &Transaction<'_>,
        key: &Key,
        page: &Page,
        mut fields: ComponentFields,
    ) -> Result<Component> {
        validate_component(scope, tx, key, page, None, &mut fields)?;
        let id = save_component(scope, tx, page.id, None, &fields)?;
        component_in(scope, tx, page.id, id)
    }

    pub async fn update_component(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        id: i64,
        fields: ComponentFields,
    ) -> Result<Component> {
        self.update_component_at_revision(scope, actor, page_id, id, fields, None)
            .await
    }

    pub async fn update_component_at_revision(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        id: i64,
        mut fields: ComponentFields,
        revision: Option<i64>,
    ) -> Result<Component> {
        self.write(scope, actor, "page.component.update", move |key, scope, tx| {
            let page = page_in(scope, tx, page_id)?;
            let current = component_in(scope, tx, page_id, id)?.fields;
            if fields.public_response_times.is_none() && current.monitor_id == fields.monitor_id {
                fields.public_response_times = current.public_response_times;
            }
            validate_component(scope, tx, key, &page, Some(id), &mut fields)?;
            require_revision(&page, revision)?;
            if current.monitor_id.is_some() && fields.monitor_id.is_none() {
                stop_following(scope, tx, page_id, id)?;
            }
            save_component(scope, tx, page_id, Some(id), &fields)?;
            Ok((component_in(scope, tx, page_id, id)?, page_id, Some(id)))
        })
        .await
    }

    pub async fn delete_component(&self, scope: &OrgScope, actor: AuditActor, page_id: i64, id: i64) -> Result<()> {
        self.write(scope, actor, "page.component.delete", move |_, scope, tx| {
            require_changed(tx.execute(
                "DELETE FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
                params![scope.org_id, page_id, id],
            )?)?;
            Ok(((), page_id, Some(id)))
        })
        .await
    }

    /// Replace the order of every display group on this page.
    pub async fn reorder_groups(&self, scope: &OrgScope, actor: AuditActor, page_id: i64, ids: Vec<i64>) -> Result<()> {
        self.reorder_groups_at_revision(scope, actor, page_id, ids, None).await
    }

    pub async fn reorder_groups_at_revision(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        ids: Vec<i64>,
        revision: Option<i64>,
    ) -> Result<()> {
        self.write(scope, actor, "page.group.reorder", move |_, scope, tx| {
            reorder(scope, tx, "page_group", page_id, ids, revision)?;
            Ok(((), page_id, None))
        })
        .await
    }

    /// Replace the order of every component on this page, including hidden ones.
    pub async fn reorder_components(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        ids: Vec<i64>,
    ) -> Result<()> {
        self.reorder_components_at_revision(scope, actor, page_id, ids, None)
            .await
    }

    pub async fn reorder_components_at_revision(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        ids: Vec<i64>,
        revision: Option<i64>,
    ) -> Result<()> {
        self.write(scope, actor, "page.component.reorder", move |_, scope, tx| {
            reorder(scope, tx, "page_component", page_id, ids, revision)?;
            Ok(((), page_id, None))
        })
        .await
    }

    /// Fetch only the source metadata used by the browser layout editor.
    pub async fn require_layout_source(&self, scope: &OrgScope, monitor_id: i64) -> Result<()> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                conn.query_row(
                    "SELECT 1 FROM monitor WHERE org_id = ?1 AND id = ?2 AND kind <> 'domain'",
                    params![scope.org_id, monitor_id],
                    |_| Ok(()),
                )
                .optional()?
                .ok_or(Error::NotFound)
            })
            .await
    }

    pub async fn admin_layout(&self, scope: &OrgScope, page_id: i64) -> Result<AdminLayout> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                let page = page_in(&scope, &tx, page_id)?;
                let groups = groups_in(&scope, &tx, page_id)?;
                let components = components_in(&scope, &tx, page_id)?;
                let sources = query_list(
                    &tx,
                    "SELECT id, name, kind FROM monitor WHERE org_id = ?1 AND kind <> 'domain' ORDER BY name, id",
                    [scope.org_id],
                    |row| {
                        Ok(LayoutSource {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            kind: row.get(2)?,
                        })
                    },
                )?;
                let override_reasons = query_list(
                &tx,
                "SELECT component_id, reason FROM page_component_override_reason WHERE org_id = ?1 AND page_id = ?2",
                params![scope.org_id, page_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?.into_iter().collect();
                Ok(AdminLayout {
                    page,
                    groups,
                    components,
                    sources,
                    override_reasons,
                })
            })
            .await
    }

    pub async fn override_components(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        changes: Vec<ComponentOverride>,
    ) -> Result<()> {
        self.write(scope, actor, "page.component.override", move |_, scope, tx| {
            page_in(scope, tx, page_id)?;
            let mut seen = HashSet::new();
            let mut statement = tx.prepare(
                "UPDATE page_component SET operator_override = ?4, updated_at = unixepoch()
                 WHERE org_id = ?1 AND page_id = ?2 AND id = ?3",
            )?;
            for change in changes {
                require_changed(statement.execute(params![
                    scope.org_id,
                    page_id,
                    change.component_id,
                    change.status.map(|s| s.as_str())
                ])?)?;
                if !seen.insert(change.component_id) {
                    return Err(invalid("overrides"));
                }
                let reason = change.reason.as_deref().map(str::trim).filter(|text| !text.is_empty());
                if let Some(reason) = reason.filter(|_| change.status.is_some()) {
                    if reason.chars().count() > OVERRIDE_REASON_MAX || reason.chars().any(char::is_control) {
                        return Err(invalid("reason"));
                    }
                    tx.execute(
                        "INSERT INTO page_component_override_reason (org_id, page_id, component_id, reason)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (org_id, page_id, component_id) DO UPDATE SET reason = excluded.reason",
                        params![scope.org_id, page_id, change.component_id, reason],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM page_component_override_reason WHERE org_id = ?1 AND page_id = ?2 AND component_id = ?3",
                        params![scope.org_id, page_id, change.component_id],
                    )?;
                }
            }
            Ok(((), page_id, None))
        })
        .await
    }

    /// Read publication state and membership in the caller's projection transaction.
    /// The caller resolves the page from a trusted host/path binding first.
    pub fn published_layout_in(scope: &OrgScope, tx: &Transaction<'_>, page_id: i64) -> Result<PublishedLayout> {
        let page = tx
            .query_row(
                &format!(
                    "{PAGE_SELECT} AND id = ?2 AND lifecycle = 'published'
                      AND EXISTS (SELECT 1 FROM organization WHERE id = ?1 AND suspended_at IS NULL)"
                ),
                params![scope.org_id, page_id],
                decode_page,
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        visible_layout(scope, tx, page)
    }

    pub async fn automation(&self, scope: &OrgScope, page_id: i64) -> Result<AutomationView> {
        let scope = *scope;
        self.store
            .read(move |conn| {
                let tx = conn.unchecked_transaction()?;
                settings_in(&scope, &tx, page_id)
            })
            .await
    }

    pub async fn set_automation(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        page_id: i64,
        settings: AutomationSettings,
    ) -> Result<AutomationView> {
        self.write(scope, actor, "page.automation.update", move |_, scope, tx| {
            page_in(scope, tx, page_id)?;
            save_settings_in(scope, tx, page_id, settings)?;
            Ok((settings_in(scope, tx, page_id)?, page_id, None))
        })
        .await
    }

    pub(super) fn store(&self) -> &Store {
        &self.store
    }

    pub(super) fn key(&self) -> &Key {
        &self.key
    }

    pub(super) async fn write<T: Send + 'static>(
        &self,
        scope: &OrgScope,
        actor: AuditActor,
        action: &'static str,
        edit: impl FnOnce(&Key, &OrgScope, &Transaction<'_>) -> Result<(T, i64, Option<i64>)> + Send + 'static,
    ) -> Result<T> {
        let (scope, key, audit) = (*scope, self.key.clone(), self.audit.clone());
        self.store
            .write(move |tx| {
                let (value, page_id, subject_id) = edit(&key, &scope, tx)?;
                audit.record(
                    &scope,
                    tx,
                    actor,
                    PageAuditEvent {
                        action,
                        page_id,
                        subject_id,
                    },
                )?;
                Ok(value)
            })
            .await
    }
}

pub(super) fn page_in(scope: &OrgScope, conn: &Connection, id: i64) -> Result<Page> {
    conn.query_row(
        &format!("{PAGE_SELECT} AND id = ?2"),
        params![scope.org_id, id],
        decode_page,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn groups_in(scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<Vec<PageGroup>> {
    query_list(
        conn,
        &format!("{GROUP_SELECT}{GROUP_ORDER}"),
        params![scope.org_id, page_id],
        decode_group,
    )
}

fn components_in(scope: &OrgScope, conn: &Connection, page_id: i64) -> Result<Vec<Component>> {
    query_list(
        conn,
        &format!("{COMPONENT_SELECT}{COMPONENT_ORDER}"),
        params![scope.org_id, page_id],
        decode_component,
    )
}

fn group_in(scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<PageGroup> {
    conn.query_row(
        &format!("{GROUP_SELECT} AND g.id = ?3"),
        params![scope.org_id, page_id, id],
        decode_group,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

fn component_in(scope: &OrgScope, conn: &Connection, page_id: i64, id: i64) -> Result<Component> {
    conn.query_row(
        &format!("{COMPONENT_SELECT} AND c.id = ?3"),
        params![scope.org_id, page_id, id],
        decode_component,
    )
    .optional()?
    .ok_or(Error::NotFound)
}

pub(crate) fn list_in(scope: &OrgScope, conn: &Connection, order: &str) -> Result<Vec<Page>> {
    query_list(conn, &format!("{PAGE_SELECT} {order}"), [scope.org_id], decode_page)
}

fn save_page(scope: &OrgScope, tx: &Transaction<'_>, id: Option<i64>, fields: &PageFields) -> Result<i64> {
    validate_page_fields(fields)?;
    if id.is_none() {
        quotas::check_new_page(tx, *scope)?;
    }
    let visibility = match fields.visibility {
        Visibility::Public => "public",
        Visibility::Unlisted => "unlisted",
    };
    let locale = match fields.locale {
        Locale::En => "en",
        Locale::Fr => "fr",
    };
    let footer = serde_json::to_string(&fields.footer_links).or_code("cannot encode footer links")?;
    let sql = if id.is_some() {
        "UPDATE status_page SET slug = :slug, visibility = :visibility, title = :title, description = :description,
                                locale = :locale, logo_url = :logo, favicon_url = :favicon, accent_color = :color,
                                footer_links = :footer, bar_style = :bar_style, layout = :layout,
                                theme = :theme, powered_by = :powered_by, github_link = :github_link
         WHERE org_id = :org AND id = :id RETURNING id"
    } else {
        "INSERT INTO status_page (id, org_id, slug, visibility, title, description, locale, logo_url, favicon_url,
                                  accent_color, footer_links, bar_style, layout, theme, powered_by, github_link)
         VALUES (:id, :org, :slug, :visibility, :title, :description, :locale, :logo, :favicon, :color, :footer,
                 :bar_style, :layout, :theme, :powered_by, :github_link) RETURNING id"
    };
    tx.query_row(sql, named_params! {
        ":id": id, ":org": scope.org_id, ":slug": fields.slug, ":visibility": visibility, ":title": fields.title,
        ":description": fields.description, ":locale": locale, ":logo": fields.logo_url, ":favicon": fields.favicon_url,
        ":color": fields.accent_color, ":footer": footer, ":bar_style": fields.bar_style.as_str(),
        ":layout": fields.layout.as_str(), ":theme": fields.theme.as_str(), ":powered_by": fields.powered_by,
        ":github_link": fields.github_link,
    }, |row| row.get(0)).map_err(slug_conflict)
}

fn save_component(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    page_id: i64,
    id: Option<i64>,
    fields: &ComponentFields,
) -> Result<i64> {
    let sql = if id.is_some() {
        "UPDATE page_component SET group_id = :group, monitor_id = :monitor, name = :name, description = :description,
                                   position = :position, published = :published, latency_threshold_ms = :latency,
                                   public_response_times = :response_times, updated_at = unixepoch(),
                                   supplier_url = :supplier, supplier_component_id = :supplier_component
         WHERE org_id = :org AND page_id = :page AND id = :id RETURNING id"
    } else {
        "INSERT INTO page_component (id, org_id, page_id, group_id, monitor_id, name, description,
                                     position, published, latency_threshold_ms, public_response_times,
                                     supplier_url, supplier_component_id)
         VALUES (:id, :org, :page, :group, :monitor, :name, :description, :position, :published, :latency,
                 :response_times, :supplier, :supplier_component)
         RETURNING id"
    };
    Ok(tx.query_row(sql, named_params! {
        ":id": id, ":org": scope.org_id, ":page": page_id, ":group": fields.group_id, ":monitor": fields.monitor_id,
        ":name": fields.name, ":description": fields.description, ":position": fields.position, ":published": fields.published,
        ":latency": fields.latency_threshold_ms, ":response_times": fields.public_response_times.unwrap_or_default(),
        ":supplier": fields.supplier.as_ref().map(|supplier| &supplier.url),
        ":supplier_component": fields.supplier.as_ref().map(|supplier| &supplier.component_id),
    }, |row| row.get(0))?)
}

fn validate_component(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    key: &Key,
    page: &Page,
    current: Option<i64>,
    fields: &mut ComponentFields,
) -> Result<()> {
    let group = fields.group_id.map(|id| group_in(scope, tx, page.id, id)).transpose()?;
    match (fields.monitor_id, fields.supplier.as_mut()) {
        (Some(id), None) => {
            let monitor = monitors::get_in(scope, tx, key, id)?;
            if matches!(monitor.kind, Kind::Domain(_)) {
                return Err(invalid("monitor_id"));
            }
            if fields.public_response_times == Some(true) && matches!(monitor.kind, Kind::Group) {
                return Err(invalid("public_response_times"));
            }
        }
        (None, Some(supplier)) => {
            supplier.url = supplier_status::address(&supplier.url).ok_or_else(|| invalid("supplier.url"))?;
            if !supplier_status::valid_component_id(&supplier.component_id) {
                return Err(invalid("supplier.component_id"));
            }
            let others: i64 = tx.query_row(
                "SELECT count(DISTINCT supplier_url) FROM page_component
                 WHERE org_id = ?1 AND supplier_url <> ?2 AND id IS NOT ?3",
                params![scope.org_id, supplier.url, current],
                |row| row.get(0),
            )?;
            if others >= supplier_status::MAX_ADDRESSES_PER_ORGANIZATION {
                return Err(quotas::refused("suppliers_reached"));
            }
            if fields.latency_threshold_ms.is_some() {
                return Err(invalid("latency_threshold_ms"));
            }
            if fields.public_response_times == Some(true) {
                return Err(invalid("public_response_times"));
            }
        }
        (Some(_), Some(_)) => return Err(invalid("supplier")),
        (None, None) => return Err(invalid("monitor_id")),
    }
    if fields.latency_threshold_ms == Some(0) {
        return Err(invalid("latency_threshold_ms"));
    }
    if fields.name.len() > MAX_NAME_BYTES {
        return Err(invalid("component.name"));
    }
    if page.lifecycle == Lifecycle::Published && fields.published {
        require_name("component.name", &fields.name)?;
        if let Some(group) = group {
            require_name("group.name", &group.fields.name)?;
        }
    }
    Ok(())
}

fn validate_page_fields(fields: &PageFields) -> Result<()> {
    let slug = fields.slug.as_bytes();
    let slug_character = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if slug.len() > 63
        || !slug.first().is_some_and(slug_character)
        || !slug.last().is_some_and(slug_character)
        || !slug.iter().all(|b| slug_character(b) || *b == b'-')
    {
        return Err(invalid("slug"));
    }
    for (field, path) in [("logo_url", &fields.logo_url), ("favicon_url", &fields.favicon_url)] {
        if path.as_deref().is_some_and(|path| !is_asset_path(path)) {
            return Err(invalid(field));
        }
    }
    if fields.accent_color.as_deref().is_some_and(|color| {
        !color
            .strip_prefix('#')
            .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    }) {
        return Err(invalid("accent_color"));
    }
    for link in &fields.footer_links {
        let ok = (link.url.starts_with("https://") || link.url.starts_with("http://"))
            && !link
                .url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
            && Url::parse(&link.url)
                .is_ok_and(|url| url.has_host() && url.username().is_empty() && url.password().is_none());
        if link.label.trim().is_empty() || !ok {
            return Err(invalid("footer_links"));
        }
    }
    Ok(())
}

pub(crate) fn is_asset_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| {
        rest.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
    })
}

fn require_name(field: &'static str, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(invalid(field));
    }
    Ok(())
}

pub(super) fn require_changed(rows: usize) -> Result<()> {
    if rows == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

fn slug_conflict(error: rusqlite::Error) -> Error {
    if matches!(&error, rusqlite::Error::SqliteFailure(code, _) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
    {
        return Error::Validation(vec![FieldError {
            field: "slug",
            code: "taken",
        }]);
    }
    error.into()
}

fn require_revision(page: &Page, revision: Option<i64>) -> Result<()> {
    if revision.is_some_and(|expected| page.revision != expected) {
        return Err(STALE_LAYOUT);
    }
    Ok(())
}

fn reorder(
    scope: &OrgScope,
    tx: &Transaction<'_>,
    table: &str,
    page_id: i64,
    ids: Vec<i64>,
    revision: Option<i64>,
) -> Result<()> {
    require_revision(&page_in(scope, tx, page_id)?, revision)?;
    let mut statement = tx.prepare(&format!(
        "UPDATE {table} SET position = ?4, updated_at = unixepoch() WHERE org_id = ?1 AND page_id = ?2 AND id = ?3"
    ))?;
    let mut seen = HashSet::new();
    for (position, id) in ids.into_iter().enumerate() {
        let position = u32::try_from(position).map_err(|_| invalid("ids"))?;
        require_changed(statement.execute(params![scope.org_id, page_id, id, position])?)?;
        if !seen.insert(id) {
            return Err(invalid("ids"));
        }
    }
    let count: i64 = tx.query_row(
        &format!("SELECT count(*) FROM {table} WHERE org_id = ?1 AND page_id = ?2"),
        params![scope.org_id, page_id],
        |row| row.get(0),
    )?;
    if seen.len() as i64 != count {
        return Err(invalid("ids"));
    }
    Ok(())
}

fn group_has_visible_members(scope: &OrgScope, conn: &Connection, page_id: i64, group_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM page_component WHERE org_id = ?1 AND page_id = ?2 AND group_id = ?3 AND published = 1)",
        params![scope.org_id, page_id, group_id], |row| row.get(0),
    )?)
}

fn visible_layout(scope: &OrgScope, conn: &Connection, page: Page) -> Result<PublishedLayout> {
    let keys = params![scope.org_id, page.id];
    let groups = query_list(
        conn,
        &format!(
            "{GROUP_SELECT} AND EXISTS (SELECT 1 FROM page_component AS c WHERE c.org_id = g.org_id
                                            AND c.page_id = g.page_id AND c.group_id = g.id AND c.published = 1)
                  ORDER BY g.position, g.id"
        ),
        keys,
        decode_group,
    )?;
    let components = query_list(
        conn,
        &format!("{COMPONENT_SELECT} AND c.published = 1 ORDER BY c.position, c.id"),
        keys,
        |row| {
            Ok(PublishedComponent {
                component: decode_component(row)?,
                monitor_is_group: row.get(12)?,
            })
        },
    )?;
    Ok(PublishedLayout {
        page,
        groups,
        components,
    })
}

fn query_list<T>(
    conn: &Connection,
    sql: &str,
    keys: impl Params,
    decode: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(keys, decode)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn decode_page(row: &Row<'_>) -> rusqlite::Result<Page> {
    Ok(Page {
        id: row.get(0)?,
        public_id: row.get(1)?,
        lifecycle: decode_enum(&row.get::<_, String>(2)?, 2)?,
        revision: row.get(3)?,
        updated_at: row.get(4)?,
        branding: Branding {
            logo: row.get(14)?,
            favicon: row.get(15)?,
        },
        fields: PageFields {
            slug: row.get(5)?,
            title: row.get(6)?,
            description: row.get(7)?,
            visibility: decode_enum(&row.get::<_, String>(8)?, 8)?,
            locale: decode_enum(&row.get::<_, String>(9)?, 9)?,
            logo_url: row.get(10)?,
            favicon_url: row.get(11)?,
            accent_color: row.get(12)?,
            footer_links: serde_json::from_str(&row.get::<_, String>(13)?).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(13, rusqlite::types::Type::Text, Box::new(error))
            })?,
            bar_style: decode_enum(&row.get::<_, String>(16)?, 16)?,
            layout: decode_enum(&row.get::<_, String>(17)?, 17)?,
            theme: decode_enum(&row.get::<_, String>(18)?, 18)?,
            powered_by: row.get(19)?,
            github_link: row.get(20)?,
        },
    })
}

fn decode_group(row: &Row<'_>) -> rusqlite::Result<PageGroup> {
    Ok(PageGroup {
        id: row.get(0)?,
        public_id: row.get(1)?,
        updated_at: row.get(2)?,
        fields: GroupFields {
            name: row.get(3)?,
            description: row.get(4)?,
            position: row.get(5)?,
        },
    })
}

fn decode_component(row: &Row<'_>) -> rusqlite::Result<Component> {
    let status: Option<String> = row.get(3)?;
    let supplier = if let Some(url) = row.get(13)? {
        Some(SupplierSelection {
            url,
            component_id: row.get(14)?,
        })
    } else {
        None
    };
    Ok(Component {
        id: row.get(0)?,
        public_id: row.get(1)?,
        updated_at: row.get(2)?,
        operator_override: status.as_deref().map(|text| decode_enum(text, 3)).transpose()?,
        fields: ComponentFields {
            monitor_id: row.get(4)?,
            supplier,
            group_id: row.get(5)?,
            name: row.get(6)?,
            description: row.get(7)?,
            position: row.get(8)?,
            published: row.get(9)?,
            latency_threshold_ms: row.get(10)?,
            public_response_times: Some(row.get(11)?),
        },
    })
}

pub(crate) fn decode_enum<T: DeserializeOwned>(text: &str, index: usize) -> rusqlite::Result<T> {
    T::deserialize(value::StrDeserializer::<value::Error>::new(text))
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(error)))
}
