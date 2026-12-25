//! Organisation and platform collector management.

mod api;
pub(crate) mod repo;
mod web;

use super::contract::SessionIdentity;
use super::{fingerprint, AdminState, Locale};
use crate::collector_contract::{
    CollectorAdminActor, CollectorChange, CollectorCommand, CollectorRequestKey, CollectorSummary, LocationKind,
    OFFLINE_AFTER_S,
};
use crate::crypto::Secret;
use crate::http::admin::{ApiProblem, OrgRequest, Permission, SessionRequest};
use crate::store::OrgScope;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path};
use axum::http::request::Parts;
use axum::Router;
use std::collections::HashMap;

const PLATFORM_WEB: &str = "/platform/collectors";
const PLATFORM_API: &str = "/api/v1/platform/collectors";

pub use api::openapi;
pub(super) use web::{collector_container_name, shell_arg};

pub fn routes() -> Router<AdminState> {
    api::routes()
        .merge(web::routes())
        .layer(DefaultBodyLimit::max(16 * 1024))
}

enum Caller {
    Organisation(OrgRequest),
    Platform(SessionRequest),
}

impl Caller {
    fn platform(session: SessionRequest) -> Result<Self, ApiProblem> {
        if !session.identity.platform_admin {
            return Err(ApiProblem::forbidden());
        }
        Ok(Self::Platform(session))
    }

    fn actor(&self) -> CollectorAdminActor<'_> {
        match self {
            Self::Organisation(org) => CollectorAdminActor::Organisation(org.actor()),
            Self::Platform(session) => CollectorAdminActor::Platform(session),
        }
    }

    fn scope(&self) -> Option<OrgScope> {
        match self {
            Self::Organisation(org) => Some(org.actor().scope()),
            Self::Platform(_) => None,
        }
    }

    fn organisation(&self) -> Option<&super::contract::Organisation> {
        match self {
            Self::Organisation(org) => Some(org.actor().organisation()),
            Self::Platform(_) => None,
        }
    }

    fn identity(&self) -> Result<&SessionIdentity, ApiProblem> {
        match self {
            Self::Organisation(org) => org.actor().session().ok_or_else(ApiProblem::unauthorized),
            Self::Platform(session) => Ok(&session.identity),
        }
    }

    fn csrf(&self) -> Result<Secret, ApiProblem> {
        match self {
            Self::Organisation(org) => org.csrf_token().ok_or_else(ApiProblem::unauthorized),
            Self::Platform(session) => Ok(session.csrf_token()),
        }
    }

    fn allows(&self, permission: Permission) -> bool {
        match self {
            Self::Organisation(org) => org.actor().allows(permission),
            Self::Platform(_) => true,
        }
    }

    fn can_create_and_pair(&self) -> bool {
        self.allows(Permission::ManageOrganisation) && self.allows(Permission::IssueTokens)
    }

    async fn get(&self, state: &AdminState, id: i64) -> Result<CollectorSummary, ApiProblem> {
        state.collectors.get(self.actor(), id, state.now()).await
    }

    async fn list(&self, state: &AdminState) -> Result<Vec<CollectorSummary>, ApiProblem> {
        state.collectors.list(self.actor(), state.now()).await
    }

    async fn apply(
        &self,
        state: &AdminState,
        command: CollectorCommand,
        request: Option<CollectorRequestKey>,
    ) -> Result<CollectorChange, ApiProblem> {
        match request {
            Some(request) => {
                state
                    .collectors
                    .apply_once(self.actor(), command, request, state.now())
                    .await
            }
            None => state.collectors.apply(self.actor(), command, state.now()).await,
        }
    }

    fn can_see_telemetry(&self, summary: &CollectorSummary) -> bool {
        self.scope().is_none() || matches!(summary.location.kind, LocationKind::Private { .. })
    }
}

impl FromRequestParts<AdminState> for Caller {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        if !state.collectors.is_available() {
            return Err(ApiProblem::not_found());
        }
        if is_platform(parts.uri.path()) {
            Self::platform(SessionRequest::from_request_parts(parts, state).await?)
        } else {
            Ok(Self::Organisation(OrgRequest::from_request_parts(parts, state).await?))
        }
    }
}

fn is_platform(path: &str) -> bool {
    path.starts_with(PLATFORM_WEB) || path.starts_with(PLATFORM_API)
}

struct Resource {
    id: i64,
    action: Option<String>,
}

impl FromRequestParts<AdminState> for Resource {
    type Rejection = ApiProblem;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self, ApiProblem> {
        let Path(mut keys) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiProblem::not_found())?;
        let id = keys
            .remove("id")
            .and_then(|id| id.parse().ok())
            .filter(|&id| id > 0)
            .ok_or_else(ApiProblem::not_found)?;
        Ok(Self {
            id,
            action: keys.remove("action"),
        })
    }
}

fn credential_request(path: &str, key: &str, command: &CollectorCommand) -> Result<CollectorRequestKey, ApiProblem> {
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ApiProblem::bad_request("invalid_idempotency_key"));
    }
    let body = serde_json::to_vec(command).map_err(|_| ApiProblem::internal())?;
    Ok(CollectorRequestKey {
        endpoint_key: fingerprint(&[path.as_bytes(), key.as_bytes()]),
        command_digest: fingerprint(&[&body]),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateCode {
    Local,
    Waiting,
    Online,
    Offline,
    Suspended,
}

impl StateCode {
    fn remote(summary: &CollectorSummary, now: i64) -> Self {
        if summary.suspended {
            return Self::Suspended;
        }
        match summary.last_contact_at {
            None => Self::Waiting,
            Some(last) if now.saturating_sub(last) >= OFFLINE_AFTER_S => Self::Offline,
            Some(_) => Self::Online,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Local => "available",
            Self::Waiting => "waiting",
            Self::Online => "online",
            Self::Offline => "offline",
            Self::Suspended => "suspended",
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Local | Self::Online => "up",
            Self::Waiting => "pending",
            Self::Offline => "down",
            Self::Suspended => "paused",
        }
    }

    fn label(self, locale: &Locale) -> String {
        locale.text(&format!("collectors.state.{}", self.code())).into()
    }
}
