use crate::http::admin::{Actor, AdminState, ApiProblem, BrowserForm, OrgRequest, Permission};
use crate::platform_control::PlatformControl;
use crate::platform_settings::setup_organisation_in;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Extension;
use serde::Deserialize;

const DISMISSED: &str = "getting_started_dismissed";

pub(super) struct Item {
    pub(super) label: &'static str,
    pub(super) href: String,
    done: bool,
}

fn eligible(actor: &Actor) -> bool {
    actor.allows(Permission::ManageMonitors) && actor.session().is_some_and(|identity| identity.platform_admin)
}

pub(super) async fn items(
    state: &AdminState,
    actor: &Actor,
    has_monitor: bool,
) -> Result<Option<Vec<Item>>, ApiProblem> {
    if !eligible(actor) {
        return Ok(None);
    }

    let org_id = actor.scope().org_id;
    let now = state.now();
    let progress = state
        .store
        .read(move |conn| {
            if setup_organisation_in(conn)? != Some(org_id) {
                return Ok(None);
            }
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM setting WHERE key = ?2),
                        EXISTS(SELECT 1 FROM status_page WHERE org_id = ?1 AND lifecycle = 'published'),
                        EXISTS(SELECT 1 FROM notification WHERE org_id = ?1 AND kind = 'telegram' AND enabled = 1),
                        EXISTS(SELECT 1 FROM location l
                               JOIN collector_contact c ON c.collector_id = l.id
                               JOIN api_token t ON t.agent_id = l.id AND t.org_id = l.org_id
                               WHERE l.org_id = ?1 AND l.kind = 'agent'
                                 AND t.scope = 'agent' AND t.monitor_id IS NULL AND t.revoked_at IS NULL
                                 AND (t.expires_at IS NULL OR t.expires_at > ?3)
                                 AND (t.created_at IS NULL OR c.last_contact_at >= t.created_at))",
                (org_id, DISMISSED, now),
                |row| {
                    if row.get(0)? {
                        Ok(None)
                    } else {
                        Ok(Some((row.get(1)?, row.get(2)?, row.get(3)?)))
                    }
                },
            )
            .map_err(Into::into)
        })
        .await?;
    let Some((has_page, has_telegram, has_collector)) = progress else {
        return Ok(None);
    };

    let root = format!("/app/o/{}", actor.organisation().slug);
    let items = [
        (true, Item {
            label: "monitors.getting_started.monitor",
            href: format!("{root}/monitors/new"),
            done: has_monitor,
        }),
        (actor.allows(Permission::ManageOrganisation) && actor.allows(Permission::IssueTokens), Item {
            label: "monitors.getting_started.collector",
            href: format!("{root}/collectors/new"),
            done: has_collector,
        }),
        (actor.allows(Permission::ManagePages), Item {
            label: "monitors.getting_started.page",
            href: format!("{root}/pages"),
            done: has_page,
        }),
        (true, Item {
            label: "monitors.getting_started.smtp",
            href: "/platform/settings#platform-smtp-heading".into(),
            done: state.smtp_configured,
        }),
        (actor.allows(Permission::ManageChannels), Item {
            label: "monitors.getting_started.telegram",
            href: format!("{root}/notifications#new-channel"),
            done: has_telegram,
        }),
        (true, Item {
            label: "monitors.getting_started.oidc",
            href: "/platform/settings#platform-oidc-heading".into(),
            done: state.oidc_configured,
        }),
    ]
    .into_iter()
    .filter_map(|(allowed, item)| allowed.then_some(item))
    .collect::<Vec<_>>();
    Ok(items.iter().any(|item| !item.done).then_some(items))
}

impl Item {
    pub(super) fn status(&self) -> &'static str {
        if self.done {
            "monitors.getting_started.done"
        } else {
            "monitors.getting_started.pending"
        }
    }

    pub(super) fn tone(&self) -> &'static str {
        if self.done {
            "up"
        } else {
            "paused"
        }
    }
}

#[derive(Deserialize)]
pub(super) struct DismissForm {}

pub(super) async fn dismiss(
    State(state): State<AdminState>,
    platform: Option<Extension<PlatformControl>>,
    BrowserForm { guard, .. }: BrowserForm<OrgRequest, DismissForm>,
) -> Result<Response, ApiProblem> {
    if platform.is_none() || !eligible(guard.actor()) {
        return Err(ApiProblem::forbidden());
    }
    let org_id = guard.actor().scope().org_id;
    let dismissed = state
        .store
        .write(move |tx| {
            if setup_organisation_in(tx)? != Some(org_id) {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO setting (key, value) VALUES (?1, '1') ON CONFLICT DO NOTHING",
                [DISMISSED],
            )?;
            Ok(true)
        })
        .await?;
    if !dismissed {
        return Err(ApiProblem::forbidden());
    }
    let slug = &guard.actor().organisation().slug;
    Ok(Redirect::to(&format!("/app/o/{slug}/monitors")).into_response())
}
