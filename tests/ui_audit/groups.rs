use super::{Fixture, Screen, NOW};
use axum::http::StatusCode;
use rusqlite::params;
use serde_json::json;
use status_page::store::Store;

// An account without a session: joining a group signs members out.
const MEMBER: &str = "group-member@example.test";
const GROUPS: &str = "/platform/groups";

pub(super) async fn prepare(fixture: &mut Fixture, store: &Store) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO account (email, password_hash, created_at, email_verified_at) VALUES (?1, '', ?2, ?2)",
                params![MEMBER, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let group = fixture
        .api(
            "/api/v1/platform/groups",
            json!({"name": "Support team"}),
            StatusCode::CREATED,
        )
        .await;
    let path = format!("{GROUPS}/{}", group["id"]);
    for (form, field, value) in [("members", "email", MEMBER), ("organisations", "grant", "1:editor")] {
        let response = fixture
            .form(&format!("{path}/{form}"), &fixture.sessions["owner"], &[(field, value)])
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{form}");
    }
    fixture.screens.extend([
        Screen::admin("platform-groups", GROUPS).ready("#platform-groups"),
        Screen::admin("platform-group", path).ready("#group-members"),
    ]);
}
