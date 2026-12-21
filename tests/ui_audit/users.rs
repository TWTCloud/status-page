use super::{Fixture, Screen, ADMINISTRATOR, NOW};
use axum::http::{header, StatusCode};
use rusqlite::params;
use status_page::store::Store;

const USERS: &str = "/platform/users";
const ORGANISATIONS: &str = "/app/organisations";

pub(super) async fn prepare(fixture: &mut Fixture, store: &Store) {
    let disabled_id: i64 = store
        .write(|tx| {
            tx.execute(
                "UPDATE account SET can_create_organisations = 1 WHERE email = ?1",
                [ADMINISTRATOR],
            )?;
            Ok(tx.query_row(
                "INSERT INTO account (email, password_hash, created_at, email_verified_at)
                 VALUES (?1, '', ?2, ?2) RETURNING id",
                params!["disabled@example.test", NOW],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    let disabled = fixture
        .form(
            &format!("{USERS}/{disabled_id}/disable"),
            &fixture.sessions["owner"],
            &[],
        )
        .await;
    assert_eq!(disabled.status(), StatusCode::SEE_OTHER);
    let disabled_path = disabled.headers()[header::LOCATION].to_str().unwrap();

    let response = fixture
        .form(
            "/platform/users/invitations",
            &fixture.sessions["owner"],
            &[("email", "new-user@example.test")],
        )
        .await;
    fixture
        .prepared("platform-users-invitation", response, StatusCode::CREATED, |html| {
            let (_, code) = html.split_once("<code id=\"platform-invite-code\">").unwrap();
            let (code, _) = code.split_once("</code>").unwrap();
            assert!(!code.is_empty());
            html.replace(code, "fixture-platform-invitation-code")
        })
        .await;

    fixture.screens.extend([
        Screen::admin("platform-users", USERS).ready("#platform-users"),
        Screen::admin("platform-users-disabled", disabled_path).ready("#platform-users"),
        Screen::new("organisations-with-create", ORGANISATIONS).session("admin"),
        Screen::new("organisations-without-create", ORGANISATIONS).session("viewer"),
        Screen::new("organisation-create", "/app/organisations/new")
            .session("admin")
            .ready("#org-name"),
    ]);
}
