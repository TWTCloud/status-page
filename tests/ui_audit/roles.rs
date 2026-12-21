use super::{Fixture, Screen, ADMIN, NOW, OWNER};
use axum::http::StatusCode;
use rusqlite::params;
use serde_json::json;
use status_page::http::admin::credential_digest;
use status_page::store::Store;

const SUPPORT: &str = "support@example.test";

pub(super) async fn prepare(fixture: &mut Fixture, store: &Store, password: &str) {
    let role = fixture
        .api(
            "/api/v1/roles",
            json!({
                "name": "Support",
                "description": "Updates incidents for Example Operations.",
                "permissions": [],
            }),
            StatusCode::CREATED,
        )
        .await;
    let key = role["key"].as_str().unwrap().to_owned();
    let updated = fixture
        .form(
            &format!("{ADMIN}/roles/{key}/edit"),
            &fixture.sessions["owner"],
            &[
                ("name", "Support"),
                ("description", "Updates incidents for Example Operations."),
                ("permissions", "manage_incidents"),
            ],
        )
        .await;
    assert_eq!(updated.status(), StatusCode::SEE_OTHER);
    let spare = fixture
        .api(
            &format!("/api/v1/roles/{key}/duplicate"),
            json!({"name": "Weekend support"}),
            StatusCode::CREATED,
        )
        .await;
    let spare = spare["key"].as_str().unwrap();
    let roles = format!("{ADMIN}/roles");
    fixture.screens.extend([
        Screen::admin("roles-empty", "/app/o/empty/roles"),
        Screen::admin("roles", &roles),
        Screen::admin("role-create", format!("{roles}/new")),
        Screen::admin("role-edit", format!("{roles}/{key}/edit")),
        Screen::new("role-edit-reauthenticate", format!("{roles}/{key}/edit")).session("admin"),
        Screen::admin("role-duplicate", format!("{roles}/editor/duplicate")),
        Screen::admin("role-delete", format!("{roles}/{spare}/delete")),
        Screen::admin("role-delete-in-use", format!("{roles}/{key}/delete")),
        Screen::new("support-incidents", format!("{ADMIN}/incidents")).session("support"),
    ]);

    let role_key = key.clone();
    let account = store
        .write(move |tx| {
            let account: i64 = tx.query_row(
                "INSERT INTO account (email, password_hash, created_at, email_verified_at)
                 SELECT ?1, password_hash, ?2, ?2 FROM account WHERE email = ?3 RETURNING id",
                params![SUPPORT, NOW, OWNER],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (1, ?1, 'viewer', ?2)",
                params![account, NOW],
            )?;
            tx.execute(
                "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at, role_name)
                 VALUES (1, 'new-support@example.test', ?1, ?2, ?3, ?4, 'Support')",
                params![
                    role_key,
                    credential_digest("ui-audit-support-invitation"),
                    NOW,
                    NOW + 7 * 86400
                ],
            )?;
            // Appearance preparation appends audit events with the wall clock.
            tx.execute("UPDATE audit_event SET occurred_at = ?1 - 120 + id", [NOW])?;
            Ok(account)
        })
        .await
        .unwrap();
    let assigned = fixture
        .form(
            &format!("{ADMIN}/members/role"),
            &fixture.sessions["owner"],
            &[("account_id", &account.to_string()), ("role", &key)],
        )
        .await;
    assert_eq!(assigned.status(), StatusCode::SEE_OTHER);
    fixture.sign_in("support", SUPPORT, password).await;
    fixture
        .screens
        .push(Screen::admin("roles-audit", format!("{ADMIN}/audit")));
}
