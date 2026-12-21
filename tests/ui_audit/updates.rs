use super::{Fixture, Screen, NOW, OWNER};
use axum::http::{header, StatusCode};
use rusqlite::params;
use status_page::crypto::Key;
use status_page::http::admin::runtime::Runtime;
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::settings::Settings;
use status_page::store::Store;
use status_page::update_docker::{DockerAvailability, UpdateProgress, UpdateStage, OFFICIAL_IMAGE};
use status_page::updates::{installed_version, CheckFailure, CheckState, Release, UpdateService};
use std::sync::Arc;

const PATH: &str = "/app/platform/updates";
const CHECK: &str = "/app/platform/updates/check";
const TARGET: &str = "1.3.0-test.42";
const NAME: &str = "status-page-demo";
const DATA_DIR: &str = "/var/lib/status-page";

fn checked() -> CheckState {
    CheckState::Checked {
        at: NOW - 60,
        release: Release {
            version: TARGET.into(),
            image: OFFICIAL_IMAGE.into(),
            digest: format!("sha256:{}", "a".repeat(64)),
            notes:
                "Affiche la version et le canal installés.\nAjoute un contrôle de santé lors des mises à jour Docker."
                    .into(),
            revision: None,
        },
    }
}

fn check_failed() -> CheckState {
    CheckState::Failed {
        at: NOW,
        reason: CheckFailure::Unavailable,
    }
}

pub(super) fn without_docker(store: &Store) -> UpdateService {
    UpdateService::new(store.clone(), DATA_DIR.into()).with_fixture(
        checked(),
        DockerAvailability {
            container_name: Some(NAME.into()),
            ..Default::default()
        },
        None,
    )
}

fn with_docker() -> DockerAvailability {
    DockerAvailability {
        container_name: Some(NAME.into()),
        image_ref: Some(format!("{OFFICIAL_IMAGE}:main")),
        image_id: Some(format!("sha256:{}", "b".repeat(64))),
        repo_digests: vec![format!("{OFFICIAL_IMAGE}@sha256:{}", "c".repeat(64))],
        swarm_service: None,
        socket_mounted: true,
        reason: None,
    }
}

pub(super) async fn prepare(
    fixture: &mut Fixture,
    settings: &Settings,
    store: &Store,
    key: &Key,
    phase3: &Phase3,
    platform: &PlatformControl,
) {
    // Change the locale and add a fictitious outdated collector only while
    // rendering these variants. Other screens keep their ordinary seed data.
    let collector = store
        .write(|tx| {
            tx.execute("UPDATE account SET locale = 'fr' WHERE email = ?1", [OWNER])?;
            let collector: i64 = tx.query_row(
                "INSERT INTO location (name, kind, region) VALUES ('Collecteur de démonstration', 'agent', 'Région de test') RETURNING id",
                [],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO collector_contact (collector_id, last_contact_at, binary_version) VALUES (?1, ?2, '1.1.0')",
                params![collector, NOW],
            )?;
            Ok(collector)
        })
        .await
        .unwrap();

    let no_docker = fixture.get(PATH, Some(&fixture.sessions["owner"])).await;
    fixture
        .prepared("updates-no-docker", no_docker, StatusCode::OK, |html| {
            assert!(html.contains("La mise à jour depuis l’interface est désactivée."));
            assert!(html.contains(NAME));
            assert!(html.contains("Collecteur de démonstration"));
            html
        })
        .await;

    for (id, check, docker, progress, result_detail, expected) in [
        (
            "updates-docker",
            CheckState::Pending,
            with_docker(),
            None,
            None,
            "Ce conteneur contrôle Docker, donc toute la machine.",
        ),
        (
            "updates-available",
            checked(),
            with_docker(),
            None,
            None,
            "Confirmer la mise à jour",
        ),
        (
            "updates-check-failed",
            check_failed(),
            DockerAvailability::default(),
            None,
            None,
            "Impossible de vérifier les mises à jour",
        ),
        (
            "updates-unsupported-docker",
            checked(),
            DockerAvailability {
                reason: Some("unsupported_container"),
                ..with_docker()
            },
            None,
            None,
            "Cette configuration Docker ne permet pas la mise à jour depuis l’interface.",
        ),
        (
            "updates-rollback",
            checked(),
            with_docker(),
            Some(UpdateProgress {
                stage: UpdateStage::RolledBack,
                target: TARGET.into(),
            }),
            None,
            "L’ancien conteneur et sa base ont été restaurés.",
        ),
        (
            "updates-result-current",
            CheckState::Checked {
                at: NOW,
                release: Release {
                    version: installed_version().into(),
                    image: OFFICIAL_IMAGE.into(),
                    digest: format!("sha256:{}", "a".repeat(64)),
                    notes: String::new(),
                    revision: None,
                },
            },
            DockerAvailability::default(),
            None,
            Some(installed_version()),
            "À jour",
        ),
        (
            "updates-result-available",
            checked(),
            DockerAvailability::default(),
            None,
            Some(TARGET),
            "Mise à jour disponible",
        ),
        (
            "updates-result-error",
            check_failed(),
            DockerAvailability::default(),
            None,
            Some("Le canal de mise à jour est inaccessible."),
            "Impossible de vérifier les mises à jour",
        ),
    ] {
        let service = UpdateService::new(store.clone(), DATA_DIR.into()).with_fixture(check, docker, progress);
        let variant = Fixture {
            app: Runtime::new_with_clock(store.clone(), key.clone(), settings, None, Arc::new(|| NOW))
                .await
                .unwrap()
                .with_platform_control(platform.clone())
                .with_updates(service)
                .router_with_phase3(phase3)
                .unwrap(),
            origin: fixture.origin.clone(),
            sessions: Default::default(),
            screens: Vec::new(),
            prepared: axum::Router::new(),
        };
        let owner = &fixture.sessions["owner"];
        let response = if result_detail.is_some() {
            let submission = variant.form(CHECK, owner, &[]).await;
            assert_eq!(submission.status(), StatusCode::SEE_OTHER, "submit {id}");
            let location = submission.headers()[header::LOCATION].to_str().unwrap();
            variant.get(location, Some(owner)).await
        } else {
            variant.get(PATH, Some(owner)).await
        };
        fixture
            .prepared(id, response, StatusCode::OK, |html| {
                if let Some(detail) = result_detail {
                    let (_, feedback) = html.split_once("id=\"update-check-feedback\"").unwrap();
                    let (message, _) = feedback.split_once("</p>").unwrap();
                    assert!(message.contains(expected), "{id} did not render {expected}: {message}");
                    assert!(message.contains(detail), "{id} did not render {detail}: {message}");
                    assert!(html.contains("-05:00"), "{id} did not use the account time zone");
                } else {
                    assert!(html.contains(expected), "{id} did not render {expected}");
                }
                if id == "updates-unsupported-docker" {
                    assert!(!html.contains("server-update-command"));
                    assert!(!html.contains("<details class=\"update-confirm\">"));
                }
                if id == "updates-available" {
                    assert!(html.contains("<details class=\"update-confirm\">"));
                    html.replace(
                        "<details class=\"update-confirm\">",
                        "<details class=\"update-confirm\" open>",
                    )
                } else {
                    html
                }
            })
            .await;
    }
    fixture.screens.push(
        Screen::admin("updates-check-pending", "/_ui-audit/updates-docker")
            .pending_submit("[data-update-check] button[type=submit]"),
    );

    store
        .write(move |tx| {
            tx.execute("UPDATE account SET locale = 'en' WHERE email = ?1", [OWNER])?;
            tx.execute("DELETE FROM location WHERE id = ?1", [collector])?;
            Ok(())
        })
        .await
        .unwrap();
}
