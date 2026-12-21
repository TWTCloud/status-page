use crate::http::admin::{embedded_asset, AdminState, AppShell};
use askama::Template;
use axum::{routing::get, Router};

#[derive(Template)]
#[template(path = "admin/platform/updates.html")]
pub struct Screen<'a> {
    pub shell: AppShell<'a>,
    pub updates: ViewModel,
}

pub struct ViewModel {
    pub installed_version: String,
    pub channel_key: &'static str,
    pub latest: Option<ReleaseView>,
    pub check_state_key: &'static str,
    pub last_check: Option<String>,
    pub checking_enabled: bool,
    pub checking_locked: bool,
    pub can_apply: bool,
    pub docker_access: bool,
    pub docker_reason_key: Option<&'static str>,
    pub manual_command: String,
    pub operation: Option<OperationView>,
    pub collectors: Vec<CollectorView>,
    pub feedback_key: Option<&'static str>,
}

pub struct ReleaseView {
    pub version: String,
    pub digest: String,
    pub notes: String,
    pub update_available: bool,
}

pub struct OperationView {
    pub status_key: &'static str,
    pub in_progress: bool,
}

pub struct CollectorView {
    pub name: String,
    pub version: String,
    pub command: String,
}

impl Screen<'_> {
    fn applicable_release(&self) -> Option<&ReleaseView> {
        self.updates
            .latest
            .as_ref()
            .filter(|release| self.updates.can_apply && release.update_available)
    }

    fn check_tone(&self) -> &'static str {
        match self.updates.check_state_key {
            "updates.check.available" => "maintenance",
            "updates.check.current" => "up",
            "updates.check.failed" => "down",
            _ => "paused",
        }
    }

    fn feedback_role(&self) -> &'static str {
        if self.updates.feedback_key == Some("updates.feedback.saved") {
            "status"
        } else {
            "alert"
        }
    }

    fn disabled_reason(&self) -> &'static str {
        self.updates.docker_reason_key.unwrap_or_else(|| {
            if self.updates.operation.as_ref().is_some_and(|op| op.in_progress) {
                "updates.docker.in_progress"
            } else {
                "updates.docker.no_update"
            }
        })
    }
}

pub(super) fn asset_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/assets/admin/updates.css",
            get(|| async {
                embedded_asset(
                    "text/css; charset=utf-8",
                    include_bytes!("../../../assets/admin/updates.css"),
                )
            }),
        )
        .route(
            "/assets/admin/updates.js",
            get(|| async {
                embedded_asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../../../assets/admin/updates.js"),
                )
            }),
        )
}
