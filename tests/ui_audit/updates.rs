use super::{Fixture, NOW, OWNER};
use axum::http::StatusCode;
use rusqlite::params;
use status_page::crypto::Key;
use status_page::http::admin::runtime::Runtime;
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::settings::Settings;
use status_page::store::Store;
use status_page::update_docker::{DockerAvailability, UpdateProgress, UpdateStage, OFFICIAL_IMAGE};
use status_page::updates::{CheckState, Release, UpdateService};
use std::sync::Arc;

const PATH: &str = "/app/platform/updates";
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

    for (id, check, docker, progress, expected) in [
        (
            "updates-docker",
            CheckState::Pending,
            with_docker(),
            None,
            "Ce conteneur contrôle Docker, donc toute la machine.",
        ),
        (
            "updates-available",
            checked(),
            with_docker(),
            None,
            "Confirmer la mise à jour",
        ),
        (
            "updates-check-failed",
            CheckState::Failed { at: NOW },
            DockerAvailability::default(),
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
            "L’ancien conteneur et sa base ont été restaurés.",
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
        let response = variant.get(PATH, Some(&fixture.sessions["owner"])).await;
        fixture
            .prepared(id, response, StatusCode::OK, |html| {
                assert!(html.contains(expected), "{id} did not render {expected}");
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

    store
        .write(move |tx| {
            tx.execute("UPDATE account SET locale = 'en' WHERE email = ?1", [OWNER])?;
            tx.execute("DELETE FROM location WHERE id = ?1", [collector])?;
            Ok(())
        })
        .await
        .unwrap();
}
