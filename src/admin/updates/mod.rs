//! Platform administrator's update dashboard.

mod api;
pub mod view;

use super::collectors::{collector_container_name, shell_arg};
use super::status_admin::{DisplayDate, StatusSection};
use super::{AdminState, AppShell, NavigationLink, Shell, Zone};
use crate::apt::{self, InstallReport, Problem, Stage};
use crate::error::Error;
use crate::http::admin::{identity, ApiProblem, BrowserForm, OpenApiOperation, SessionRequest};
use crate::store::collectors::{
    outdated_collectors_in, request_collector_updates_in, OutdatedCollector, UpdateRequest,
};
use crate::update_docker::{FailureReason, UpdateProgress, UpdateStage, INVALID_CONFIGURATION, UNSUPPORTED_CONTAINER};
use crate::updates::{
    build_version, installed_version, Channel, CheckFailure, CheckState, Release, UpdateService, OFFICIAL_IMAGE,
};
use askama::Template;
use axum::extract::{DefaultBodyLimit, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use std::path::Path;
use view::{CollectorView, OperationView, ReleaseView, Screen, ViewModel};

const WEB: &str = "/app/platform/updates";
const CHECKED_QUERY: &str = "checked=1";
type Reply = Result<Response, ApiProblem>;

enum Feedback {
    Notice(&'static str),
    Check,
    Unconfirmed,
}

pub fn routes() -> Router<AdminState> {
    Router::new()
        .route(WEB, get(show))
        .route("/app/platform/updates/check", post(check))
        .route("/app/platform/updates/settings", post(save_settings))
        .route("/app/platform/updates/apply", post(apply))
        .route("/app/platform/updates/collectors", post(update_collectors))
        .merge(api::routes())
        .layer(DefaultBodyLimit::max(4096))
        .merge(view::asset_routes())
}

pub fn openapi() -> Vec<OpenApiOperation> {
    api::openapi()
}

fn service<'a>(state: &'a AdminState, session: &SessionRequest) -> Result<&'a UpdateService, ApiProblem> {
    if !session.identity.platform_admin {
        return Err(ApiProblem::forbidden());
    }
    state.updates.as_ref().ok_or_else(ApiProblem::not_found)
}

async fn show(State(state): State<AdminState>, session: SessionRequest, RawQuery(query): RawQuery) -> Reply {
    let updates = service(&state, &session)?;
    let feedback = (query.as_deref() == Some(CHECKED_QUERY)).then_some(Feedback::Check);
    render(&state, &session, updates, StatusCode::OK, feedback).await
}

#[derive(Deserialize)]
struct CheckForm {}

async fn check(
    State(state): State<AdminState>,
    BrowserForm { guard, .. }: BrowserForm<SessionRequest, CheckForm>,
) -> Reply {
    service(&state, &guard)?.check().await?;
    Ok(Redirect::to(&format!("{WEB}?{CHECKED_QUERY}")).into_response())
}

#[derive(Deserialize)]
struct SettingsForm {
    enabled: bool,
}

async fn save_settings(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, SettingsForm>,
) -> Reply {
    let updates = service(&state, &guard)?;
    set_checking(updates, form.enabled).await?;
    render(
        &state,
        &guard,
        updates,
        StatusCode::OK,
        Some(Feedback::Notice("updates.feedback.saved")),
    )
    .await
}

async fn set_checking(updates: &UpdateService, enabled: bool) -> Result<(), ApiProblem> {
    if updates.checking_locked() {
        return Err(ApiProblem::forbidden());
    }
    Ok(updates.set_checking(enabled).await?)
}

#[derive(Deserialize)]
struct ApplyForm {
    confirm: bool,
    digest: String,
}

async fn apply(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, ApplyForm>,
) -> Reply {
    let updates = service(&state, &guard)?;
    match install(updates, &form).await {
        Ok(()) => Ok(Redirect::to(WEB).into_response()),
        Err(problem) if problem.status() == StatusCode::CONFLICT => {
            let notice = match problem.code() {
                "update_release_changed" => "updates.feedback.release_changed",
                "update_unsupported_configuration" => "updates.docker.unsupported",
                _ => "updates.feedback.start_failed",
            };
            let feedback = Some(Feedback::Notice(notice));
            render(&state, &guard, updates, StatusCode::CONFLICT, feedback).await
        }
        Err(problem) => Err(problem),
    }
}

/// Starts the replacement of the server with the confirmed release.
async fn install(updates: &UpdateService, form: &ApplyForm) -> Result<(), ApiProblem> {
    if !form.confirm {
        return Err(ApiProblem::bad_request("update_confirmation_required"));
    }
    updates.apply(&form.digest).await.map_err(|error| {
        ApiProblem::conflict(match error {
            Error::Code("update release changed") => "update_release_changed",
            INVALID_CONFIGURATION => "update_unsupported_configuration",
            _ => "update_start_failed",
        })
    })
}

#[derive(Deserialize)]
struct CollectorsForm {
    /// Every collector that can be asked, when none is named.
    collector: Option<i64>,
}

async fn update_collectors(
    State(state): State<AdminState>,
    BrowserForm { guard, form }: BrowserForm<SessionRequest, CollectorsForm>,
) -> Reply {
    let updates = service(&state, &guard)?;
    let requested = request_collectors(&state, &guard, form.collector).await;
    let (status, feedback) = match requested {
        Ok(0) => (StatusCode::CONFLICT, Feedback::Notice("updates.collector.none")),
        Ok(_) => return Ok(Redirect::to(WEB).into_response()),
        Err(problem) if problem.code() == "reauthentication_required" => (StatusCode::FORBIDDEN, Feedback::Unconfirmed),
        Err(problem) => return Err(problem),
    };
    render(&state, &guard, updates, status, Some(feedback)).await
}

/// Asks the named collector, or every collector that can be asked, to update. Returns how many were.
async fn request_collectors(
    state: &AdminState,
    session: &SessionRequest,
    collector: Option<i64>,
) -> Result<usize, ApiProblem> {
    let now = state.now();
    let session = session.clone();
    state
        .store
        .write_with(move |tx| -> Result<usize, ApiProblem> {
            // A collector will replace its own container on this word: the session must still
            // be allowed to give it when it is written, not only when the request arrived.
            let current = identity::session_in(tx, session.credential_digest(), now)?
                .filter(|current| current.platform_admin)
                .ok_or_else(ApiProblem::forbidden)?;
            current.require_recent_reauthentication(now)?;
            let version = installed_version();
            Ok(request_collector_updates_in(
                tx,
                collector,
                version,
                build_version(),
                current.account_id,
                now,
            )?)
        })
        .await
}

/// What the screen and the API both report.
struct Overview {
    checking_enabled: bool,
    /// `Pending` while checking is turned off.
    check: CheckState,
    platform: Installation,
    can_apply: bool,
    /// Each outdated collector, with the command to run when it cannot be asked from here.
    collectors: Vec<(OutdatedCollector, String)>,
}

async fn overview(state: &AdminState, updates: &UpdateService) -> Result<Overview, ApiProblem> {
    let checking_enabled = updates.checking_enabled().await?;
    let check = if checking_enabled {
        updates.check_state().await
    } else {
        CheckState::Pending
    };
    let release = match &check {
        CheckState::Checked { release, .. } => Some(release),
        _ => None,
    };
    let platform = match updates.apt() {
        Some(paths) => packaged_installation(paths),
        None => container_installation(updates, release).await,
    };
    let can_apply = checking_enabled
        && platform.blocker.is_none()
        && !platform.recovery_needed
        && platform
            .operation
            .as_ref()
            .is_none_or(|operation| !operation.is_active());
    let channel = updates.channel();
    let collectors = state
        .store
        .read(|db| outdated_collectors_in(db, installed_version(), build_version()))
        .await?
        .into_iter()
        .map(|collector| {
            let command = if collector.updatable || collector.ahead {
                String::new()
            } else {
                collector_command(collector.id, channel)
            };
            (collector, command)
        })
        .collect();
    Ok(Overview {
        checking_enabled,
        check,
        platform,
        can_apply,
        collectors,
    })
}

async fn render(
    state: &AdminState,
    session: &SessionRequest,
    updates: &UpdateService,
    status: StatusCode,
    feedback: Option<Feedback>,
) -> Reply {
    let locale = session.identity.locale;
    let zone = session.identity.time_zone.parse().unwrap_or(Zone::UTC);
    let csrf = session.csrf_token();
    let navigation = super::access::workspace_navigation(
        state,
        session.identity.account_id,
        session.credential_digest(),
        true,
        locale,
        Some(StatusSection::PlatformUpdates),
    )
    .await?;
    let title = locale.text("nav.platform_updates");
    let breadcrumbs = [NavigationLink {
        href: WEB,
        label: title,
        current: true,
    }];
    let shell = AppShell {
        page: Shell {
            locale,
            title,
            home_href: "/app/organisations",
            csrf_token: Some(csrf.expose()),
        },
        navigation: &navigation,
        breadcrumbs: &breadcrumbs,
        account: Some(NavigationLink {
            href: "/app/account",
            label: locale.text("nav.account"),
            current: false,
        }),
        sign_out: Some("/app/sign-out"),
    };
    let Overview {
        checking_enabled,
        check,
        platform,
        can_apply,
        collectors,
    } = overview(state, updates).await?;
    let (release, check_state_key, at, failure_key) = match (checking_enabled, check) {
        (false, _) => (None, "updates.check.disabled", None, "updates.check.disabled"),
        (true, CheckState::Pending) => (None, "updates.check.pending", None, "updates.check.unavailable"),
        (true, CheckState::Failed { at, reason }) => {
            let reason = match reason {
                CheckFailure::Unavailable => "updates.check.unavailable",
                CheckFailure::Invalid => "updates.check.invalid",
                CheckFailure::Source => "updates.check.source",
                CheckFailure::Held => "updates.check.held",
            };
            (None, "updates.check.failed", Some(at), reason)
        }
        (true, CheckState::Checked { at, release }) => {
            let label = if release.is_newer() {
                "updates.check.available"
            } else {
                "updates.check.current"
            };
            (Some(release), label, Some(at), "")
        }
    };
    let check_feedback = matches!(feedback, Some(Feedback::Check)).then(|| match &release {
        Some(release) => {
            let version = if release.is_newer() {
                &release.version
            } else {
                installed_version()
            };
            format!("{} · {version}", locale.text(check_state_key))
        }
        None => format!("{}. {}", locale.text("updates.check.failed"), locale.text(failure_key)),
    });
    let latest = release.map(|release| ReleaseView {
        update_available: release.is_newer(),
        version: release.version,
        digest: release.digest,
        notes: release.notes,
    });
    let collectors: Vec<_> = collectors
        .into_iter()
        .map(|(collector, command)| CollectorView {
            id: collector.id,
            command,
            name: collector.name,
            version: collector.version,
            updatable: collector.updatable,
            ahead: collector.ahead,
            pending: collector.request == UpdateRequest::Pending,
            failed: matches!(collector.request, UpdateRequest::Failed(_)),
            failure_key: match collector.request {
                UpdateRequest::Failed(reason) => reason.map(collector_failure_key),
                _ => None,
            },
        })
        .collect();
    let updates = ViewModel {
        installed_version: installed_version().into(),
        channel_key: match updates.channel() {
            Channel::Test => "updates.channel.test",
            Channel::Stable => "updates.channel.stable",
        },
        latest,
        check_state_key,
        last_check: at.and_then(|at| DisplayDate::new(locale, zone, at)),
        checking_enabled,
        checking_locked: updates.checking_locked(),
        can_apply,
        apt: updates.apt().is_some(),
        docker_reason_key: platform.reason_key,
        docker_action_key: platform
            .blocker
            .filter(|_| !platform.recovery_needed)
            .map(|(_, action)| action),
        manual_command: platform.manual_command,
        operation: platform.operation.as_ref().map(InstallationOperation::view),
        update_all: collectors.iter().filter(|collector| collector.updatable).count() > 1,
        collectors,
        unconfirmed: matches!(feedback, Some(Feedback::Unconfirmed)),
        feedback_key: match feedback {
            Some(Feedback::Notice(key)) if Some(key) != platform.reason_key => Some(key),
            _ => None,
        },
        check_feedback,
    };
    let html = Screen { shell, updates }
        .render()
        .map_err(|_| ApiProblem::unavailable())?;
    Ok((status, Html(html)).into_response())
}

/// What depends on how this server was installed.
struct Installation {
    operation: Option<InstallationOperation>,
    blocker_code: Option<&'static str>,
    recovery_needed: bool,
    /// Why nothing can be installed from here, and what to do about it.
    blocker: Option<(&'static str, &'static str)>,
    reason_key: Option<&'static str>,
    manual_command: String,
}

enum InstallationOperation {
    Package(InstallReport),
    Container(UpdateProgress),
}

impl InstallationOperation {
    fn is_active(&self) -> bool {
        match self {
            Self::Package(report) => report.stage.is_active(),
            Self::Container(progress) => progress.stage.is_active(),
        }
    }

    fn view(&self) -> OperationView {
        match self {
            Self::Package(report) => package_operation(report),
            Self::Container(progress) => operation_view(progress),
        }
    }
}

fn packaged_installation(paths: &apt::Paths) -> Installation {
    let blocker = paths
        .read_source()
        .is_none()
        .then_some(("updates.apt.no_source", "updates.apt.no_source.action"));
    Installation {
        operation: paths.install_report().map(InstallationOperation::Package),
        blocker_code: blocker.map(|_| "apt_no_source"),
        recovery_needed: false,
        blocker,
        reason_key: blocker.map(|(reason, _)| reason),
        manual_command: format!(
            "sudo apt-get update &&\nsudo apt-get install --only-upgrade {}",
            apt::SERVER_PACKAGE
        ),
    }
}

async fn container_installation(updates: &UpdateService, release: Option<&Release>) -> Installation {
    let (docker, progress) = updates.docker_status().await;
    let recovery_needed = progress
        .as_ref()
        .is_some_and(|progress| progress.stage == UpdateStage::RollbackFailed);
    let blocker = docker.reason.filter(|_| !recovery_needed).map(docker_reason);
    let container_name = docker
        .container_name
        .or_else(|| std::env::var("STATUS_PAGE_CONTAINER_NAME").ok())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "status-page".to_owned());
    let manual_command = server_command(
        &container_name,
        updates.channel(),
        release,
        updates.data_dir(),
        docker.reason,
        docker.swarm_service.as_deref(),
    );
    Installation {
        operation: progress.map(InstallationOperation::Container),
        blocker_code: if recovery_needed {
            Some("recovery_needed")
        } else {
            docker.reason
        },
        recovery_needed,
        blocker: docker.reason.map(docker_reason),
        reason_key: if recovery_needed {
            Some("updates.docker.recovery_needed")
        } else {
            blocker.map(|(reason, _)| reason)
        },
        manual_command,
    }
}

fn package_operation(report: &InstallReport) -> OperationView {
    OperationView {
        status_key: match report.stage {
            Stage::Preparing => "updates.operation.preparing",
            Stage::Installing => "updates.apt.operation.installing",
            Stage::CheckingHealth => "updates.operation.checking_health",
            Stage::Succeeded => "updates.operation.succeeded",
            Stage::Failed => "updates.apt.operation.failed",
        },
        reason_key: report.problem.map(|problem| match problem {
            Problem::Source => "updates.check.source",
            Problem::Refresh => "updates.apt.failure.refresh",
            Problem::Held => "updates.check.held",
            Problem::Changed => "updates.feedback.release_changed",
            Problem::Install => "updates.apt.failure.install",
            Problem::Health => "updates.apt.failure.health",
            Problem::Interrupted => "updates.apt.failure.interrupted",
        }),
        in_progress: report.stage.is_active(),
    }
}

fn docker_reason(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "disabled" => ("updates.docker.disabled", "updates.docker.disabled.action"),
        "no_socket" => ("updates.docker.missing", "updates.docker.missing.action"),
        "socket_read_only" => ("updates.docker.read_only", "updates.docker.read_only.action"),
        "socket_unavailable" => ("updates.docker.unreachable", "updates.docker.unreachable.action"),
        "swarm" => ("updates.docker.swarm", "updates.docker.swarm.action"),
        "kubernetes" => ("updates.docker.kubernetes", "updates.docker.kubernetes.action"),
        "not_docker" => ("updates.docker.podman", "updates.docker.podman.action"),
        "container_unknown" => (
            "updates.docker.container_unknown",
            "updates.docker.container_unknown.action",
        ),
        "data_not_mounted" => (
            "updates.docker.data_not_mounted",
            "updates.docker.data_not_mounted.action",
        ),
        _ => ("updates.docker.unsupported", "updates.docker.unsupported.action"),
    }
}

fn operation_view(progress: &UpdateProgress) -> OperationView {
    let status_key = match progress.stage {
        UpdateStage::Pulling => "updates.operation.pulling",
        UpdateStage::Preparing => "updates.operation.preparing",
        UpdateStage::Stopping => "updates.operation.stopping",
        UpdateStage::BackingUp => "updates.operation.backing_up",
        UpdateStage::Recreating => "updates.operation.recreating",
        UpdateStage::CheckingHealth => "updates.operation.checking_health",
        UpdateStage::RollingBack => "updates.operation.rolling_back",
        UpdateStage::Succeeded => "updates.operation.succeeded",
        UpdateStage::RolledBack => "updates.operation.rolled_back",
        UpdateStage::Failed => "updates.operation.failed",
        UpdateStage::RollbackFailed => "updates.operation.rollback_failed",
    };
    OperationView {
        status_key,
        reason_key: progress.reason.map(failure_key),
        in_progress: progress.stage.is_active(),
    }
}

fn failure_key(reason: FailureReason) -> &'static str {
    match reason {
        FailureReason::Stop => "updates.failure.stop",
        FailureReason::Backup => "updates.failure.backup",
        FailureReason::Create => "updates.failure.create",
        FailureReason::Start => "updates.failure.start",
        FailureReason::Exited => "updates.failure.exited",
        FailureReason::Timeout => "updates.failure.timeout",
        FailureReason::HealthCheck => "updates.failure.health_check",
    }
}

/// As `failure_key`, for the causes whose wording names the server.
fn collector_failure_key(reason: FailureReason) -> &'static str {
    match reason {
        FailureReason::Stop => "updates.collector.failure.stop",
        FailureReason::Exited => "updates.collector.failure.exited",
        FailureReason::HealthCheck => "updates.collector.failure.health_check",
        _ => failure_key(reason),
    }
}

fn server_command(
    name: &str,
    channel: Channel,
    release: Option<&Release>,
    data_dir: &Path,
    reason: Option<&str>,
    swarm_service: Option<&str>,
) -> String {
    let image = format!("{OFFICIAL_IMAGE}:{}", channel.tag());
    let target = release.map_or_else(|| shell_arg(&image), |release| shell_arg(&release.image_ref()));
    let name = shell_arg(name);
    match reason {
        Some(UNSUPPORTED_CONTAINER) => String::new(),
        Some("swarm") => {
            let service = swarm_service.map_or_else(
                || "\"${STATUS_PAGE_SWARM_SERVICE:?Set the Swarm service name}\"".into(),
                shell_arg,
            );
            format!("docker service update --image {target} {service}")
        }
        Some("kubernetes") => format!("kubectl set image \"${{STATUS_PAGE_KUBE_WORKLOAD:?Set the Kubernetes workload}}\" {name}={target}"),
        Some("not_docker") => format!("podman pull {target} &&\npodman stop {name} &&\npodman rename {name} {name}-before-update &&\npodman container clone --run {name}-before-update {name} {target}"),
        _ => docker_command(&name, &target, &shell_arg(&data_dir.to_string_lossy()), release.is_some()),
    }
}

fn collector_command(id: i64, channel: Channel) -> String {
    let container = collector_container_name(id);
    let version = installed_version();
    let image = if channel == Channel::Stable || version.contains("-test.") {
        format!("{OFFICIAL_IMAGE}:{version}")
    } else {
        format!("{OFFICIAL_IMAGE}:{}", channel.tag())
    };
    docker_command(&container, &shell_arg(&image), "/var/lib/status-page", false)
}

fn docker_command(name: &str, target: &str, data_dir: &str, pinned: bool) -> String {
    let (resolve, reference) = if pinned {
        (String::new(), target)
    } else {
        (
            format!("docker pull {target} &&\nref=$(docker image inspect --format '{{{{range .RepoDigests}}}}{{{{println .}}}}{{{{end}}}}' {target} |\n  sed -n '/^ghcr\\.io\\/twtcloud\\/status-page@sha256:/{{p;q;}}') &&\ntest -n \"$ref\" &&\n"),
            "\"$ref\"",
        )
    };
    format!("{resolve}docker run --rm --user 0:0 \\\n  --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \\\n  {reference} docker-update-container {name} {reference} {data_dir}")
}
