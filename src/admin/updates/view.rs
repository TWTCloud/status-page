use crate::http::admin::status_admin::DisplayDate;
use crate::http::admin::{embedded_asset, AdminState, AppShell, Locale};
use askama::Template;
use axum::{routing::get, Router};

#[derive(Template)]
#[template(path = "admin/platform/updates.html")]
pub(super) struct Screen<'a> {
    pub(super) shell: AppShell<'a>,
    pub(super) updates: ViewModel,
}

pub(super) struct ViewModel {
    pub(super) installed_version: String,
    pub(super) channel_key: &'static str,
    pub(super) latest: Option<ReleaseView>,
    pub(super) check_state_key: &'static str,
    pub(super) last_check: Option<DisplayDate>,
    pub(super) checking_enabled: bool,
    pub(super) checking_locked: bool,
    pub(super) can_apply: bool,
    /// Installed from a Debian package rather than run from the image.
    pub(super) apt: bool,
    pub(super) docker_reason_key: Option<&'static str>,
    pub(super) docker_action_key: Option<&'static str>,
    pub(super) manual_command: String,
    pub(super) operation: Option<OperationView>,
    pub(super) collectors: Vec<CollectorView>,
    pub(super) update_all: bool,
    pub(super) unconfirmed: bool,
    pub(super) feedback_key: Option<&'static str>,
    pub(super) check_feedback: Option<String>,
}

pub(super) struct ReleaseView {
    pub(super) version: String,
    pub(super) digest: String,
    pub(super) notes: String,
    pub(super) update_available: bool,
}

pub(super) struct OperationView {
    pub(super) status_key: &'static str,
    pub(super) reason_key: Option<&'static str>,
    pub(super) in_progress: bool,
}

pub(super) struct CollectorView {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) version: String,
    /// Empty for a collector that can be asked from here, or that the server's release would take back.
    pub(super) command: String,
    pub(super) updatable: bool,
    pub(super) ahead: bool,
    pub(super) pending: bool,
    pub(super) failed: bool,
    pub(super) failure_key: Option<&'static str>,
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

    fn guide_url(&self) -> &'static str {
        match (self.updates.apt, self.shell.page.locale) {
            (false, Locale::En) => "https://github.com/TWTCloud/status-page/blob/main/docs/operations/onboarding.en.md#docker-updates",
            (false, Locale::Fr) => "https://github.com/TWTCloud/status-page/blob/main/docs/operations/onboarding.fr.md#mises-%C3%A0-jour-docker",
            (true, Locale::En) => "https://github.com/TWTCloud/status-page/blob/main/docs/operations/debian.en.md#updates",
            (true, Locale::Fr) => "https://github.com/TWTCloud/status-page/blob/main/docs/operations/debian.fr.md#mises-%C3%A0-jour",
        }
    }

    fn guide_key(&self) -> &'static str {
        self.wording("updates.apt.guide", "updates.docker.guide")
    }

    fn channel_help_key(&self) -> &'static str {
        self.wording("updates.apt.channel_help", "updates.channel_switch_help")
    }

    fn confirm_help_key(&self) -> &'static str {
        self.wording("updates.apt.confirm_help", "updates.confirm_help")
    }

    fn collectors_help_key(&self) -> &'static str {
        self.wording("updates.apt.collectors_help", "updates.collectors_help")
    }

    fn manual_help_key(&self) -> &'static str {
        self.wording("updates.apt.manual_help", "updates.manual_help")
    }

    fn wording(&self, package: &'static str, container: &'static str) -> &'static str {
        if self.updates.apt {
            package
        } else {
            container
        }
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
