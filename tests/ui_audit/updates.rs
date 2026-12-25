use super::{accounts, body, Fixture, Screen, NOW, OWNER};
use axum::http::{header, StatusCode};
use rusqlite::params;
use serde_json::json;
use status_page::apt;
use status_page::crypto::Key;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::Locale;
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::settings::Settings;
use status_page::store::Store;
use status_page::update_docker::{DockerAvailability, FailureReason, UpdateProgress, UpdateStage, OFFICIAL_IMAGE};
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

fn assert_no_docker_warning(html: &str) {
    for warning in [
        "update-docker-warning",
        "updates.docker_warning",
        "Ce conteneur contrôle Docker, donc toute la machine.",
        "This container controls Docker and therefore the entire machine.",
    ] {
        assert!(!html.contains(warning), "rendered obsolete warning: {warning}");
    }
}

#[tokio::test]
async fn renders_localized_docker_update_help() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&[13; 32]);
    let password = uuid::Uuid::new_v4().to_string();
    accounts(&store, &key, &password).await;
    let origin = "http://status.example.test";
    let settings = serde_json::from_value::<Settings>(json!({
        "listen": "127.0.0.1:0", "public_url": origin, "data_dir": data,
        "secret_key_file": temp.path().join("key"), "auth": {},
    }))
    .unwrap();
    let runtime = || Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, Arc::new(|| NOW));
    let mut fixture = Fixture {
        app: runtime().await.unwrap().router(),
        origin: origin.into(),
        sessions: Default::default(),
        screens: Vec::new(),
        prepared: axum::Router::new(),
    };
    fixture.sign_in("owner", OWNER, &password).await;

    let blockers = [
        ("disabled", "disabled"),
        ("no_socket", "missing"),
        ("socket_read_only", "read_only"),
        ("socket_unavailable", "unreachable"),
        ("swarm", "swarm"),
        ("kubernetes", "kubernetes"),
        ("not_docker", "podman"),
        ("container_unknown", "container_unknown"),
        ("data_not_mounted", "data_not_mounted"),
        ("unsupported_container", "unsupported"),
    ];
    let states = [
        (None, false, None, "no_update"),
        (None, true, Some(UpdateStage::Pulling), "in_progress"),
        (
            Some("no_socket"),
            true,
            Some(UpdateStage::RollbackFailed),
            "recovery_needed",
        ),
        (None, true, None, "available"),
    ];
    let cases = blockers
        .into_iter()
        .map(|(reason, key)| (Some(reason), true, None, key, true))
        .chain(
            states
                .into_iter()
                .map(|(reason, checked, stage, key)| (reason, checked, stage, key, false)),
        );

    for (reason, has_release, stage, expected, has_help) in cases {
        let docker = DockerAvailability {
            socket_mounted: !matches!(reason, Some("disabled" | "no_socket")),
            reason,
            ..with_docker()
        };
        let check = if has_release { checked() } else { CheckState::Pending };
        let progress = stage.map(|stage| UpdateProgress {
            stage,
            target: TARGET.into(),
            reason: None,
        });
        let updates = UpdateService::new(store.clone(), data.clone()).with_fixture(check, docker, progress);
        fixture.app = runtime().await.unwrap().with_updates(updates).router();

        for (locale, apply, guide_label, guide_path) in [
            (
                Locale::En,
                "Update",
                "Docker updates",
                "onboarding.en.md#docker-updates",
            ),
            (
                Locale::Fr,
                "Mettre à jour",
                "Mises à jour Docker",
                "onboarding.fr.md#mises-%C3%A0-jour-docker",
            ),
        ] {
            store
                .write(move |tx| {
                    tx.execute(
                        "UPDATE account SET locale = ?1 WHERE email = ?2",
                        [locale.code(), OWNER],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let response = fixture.get(PATH, Some(&fixture.sessions["owner"])).await;
            assert_eq!(response.status(), StatusCode::OK, "{locale:?} {expected}");
            let html = String::from_utf8(body(response).await.to_vec()).unwrap();
            assert_no_docker_warning(&html);
            assert!(!locale.messages().contains_key("updates.docker_warning"));

            if expected == "available" {
                assert!(html.contains(&format!(r#"<summary class="btn primary">{apply}</summary>"#)));
                assert!(!html.contains("update-docker-reason"));
                assert!(!html.contains("docs/operations/onboarding."));
                continue;
            }

            let disabled = format!(r#" disabled aria-describedby="update-docker-reason">{apply}</button>"#);
            assert!(
                html.contains(&disabled),
                "{locale:?} {expected}: missing described disabled button"
            );
            let (_, description) = html.split_once(r#"id="update-docker-reason""#).unwrap();
            let (description, _) = description.split_once("</div>").unwrap();
            let reason_key = format!("updates.docker.{expected}");
            let reason = match (locale, expected) {
                (Locale::En, "no_update") => "No verified update is available.",
                (Locale::Fr, "no_update") => "Aucune mise à jour vérifiée n’est disponible.",
                (Locale::En, "in_progress") => "An update is already in progress.",
                (Locale::Fr, "in_progress") => "Une mise à jour est déjà en cours.",
                (Locale::En, "recovery_needed") => {
                    "Finish recovering the previous update on the Docker host before trying again."
                }
                (Locale::Fr, "recovery_needed") => {
                    "Terminez la restauration précédente sur l’hôte Docker avant de réessayer."
                }
                _ => &locale.messages()[&reason_key],
            };
            assert!(
                description.contains(&format!("<p>{reason}</p>")),
                "{locale:?} {expected}: missing reason"
            );
            if has_help {
                let action = &locale.messages()[&format!("{reason_key}.action")];
                assert!(
                    description.contains(&format!("<p>{action}</p>")),
                    "{locale:?} {expected}: missing action"
                );
                let link = format!(
                    r#"<a href="https://github.com/TWTCloud/status-page/blob/main/docs/operations/{guide_path}" target="_blank" rel="noopener">{guide_label}</a>"#
                );
                assert!(description.contains(&link), "{locale:?} {expected}: missing guide link");
            } else {
                assert_eq!(description.matches("<p>").count(), 1, "{locale:?} {expected}");
                assert!(!html.contains("docs/operations/onboarding."), "{locale:?} {expected}");
            }
        }
    }
}

#[tokio::test]
async fn a_packaged_server_offers_apt_and_no_docker_command() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let store = Store::open(&data).await.unwrap();
    let key = Key::from_bytes(&[13; 32]);
    let password = uuid::Uuid::new_v4().to_string();
    accounts(&store, &key, &password).await;
    store
        .write(|tx| {
            tx.execute("UPDATE account SET locale = 'fr' WHERE email = ?1", [OWNER])?;
            Ok(())
        })
        .await
        .unwrap();
    let origin = "http://status.example.test";
    let settings = serde_json::from_value::<Settings>(json!({
        "listen": "127.0.0.1:0", "public_url": origin, "data_dir": data,
        "secret_key_file": temp.path().join("key"), "auth": {},
    }))
    .unwrap();
    let runtime = || Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, Arc::new(|| NOW));
    let mut fixture = Fixture {
        app: runtime().await.unwrap().router(),
        origin: origin.into(),
        sessions: Default::default(),
        screens: Vec::new(),
        prepared: axum::Router::new(),
    };
    fixture.sign_in("owner", OWNER, &password).await;

    let paths = apt::Paths {
        source: temp.path().join("status-page.sources"),
        keyring: "/etc/apt/keyrings/status-page.gpg".into(),
        request: temp.path().join("update-request.json"),
        reports: temp.path().join("reports"),
    };
    let CheckState::Checked { at, mut release } = checked() else {
        unreachable!();
    };
    release.digest = "1.3.0~test.42".into();
    // The shared fixture's notes are about Docker, which this page must not mention.
    release.notes = String::new();

    for source in [true, false] {
        if source {
            std::fs::write(
                &paths.source,
                "Types: deb\nURIs: https://packages.example.com/apt\nSuites: test\nComponents: main\n\
                 Signed-By: /etc/apt/keyrings/status-page.gpg\n",
            )
            .unwrap();
            std::fs::set_permissions(&paths.source, std::fs::Permissions::from_mode(0o644)).unwrap();
        } else {
            std::fs::remove_file(&paths.source).unwrap();
        }
        let check = CheckState::Checked {
            at,
            release: release.clone(),
        };
        let updates = UpdateService::new(store.clone(), data.clone())
            .with_apt(paths.clone())
            .with_fixture(check, DockerAvailability::default(), None);
        fixture.app = runtime().await.unwrap().with_updates(updates).router();
        let response = fixture.get(PATH, Some(&fixture.sessions["owner"])).await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = String::from_utf8(body(response).await.to_vec()).unwrap();
        assert!(html.contains("apt-get install --only-upgrade status-page"));
        assert!(!html.contains("Docker"), "a package installation was told about Docker");
        if source {
            assert!(html.contains(r#"<input type="hidden" name="digest" value="1.3.0~test.42">"#));
            assert!(html.contains("APT met à jour le paquet"));
        } else {
            assert!(!html.contains(r#"<details class="update-confirm">"#));
            assert!(html.contains("demande la source APT de Status Page"));
            assert!(html.contains("docs/operations/debian.fr.md#mises-%C3%A0-jour"));
        }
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
            assert_no_docker_warning(&html);
            assert!(html.contains(Locale::Fr.text("updates.docker.disabled")));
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
            "Aucune mise à jour vérifiée n’est disponible.",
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
                reason: Some(FailureReason::Timeout),
            }),
            None,
            "Cause : le nouveau serveur n’a pas réussi le contrôle de santé en 60 secondes.",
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
                assert_no_docker_warning(&html);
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
