use super::{Fixture, Screen};
use axum::http::StatusCode;

const ORGANISATIONS: &str = "/platform/organisations";

pub(super) async fn prepare(fixture: &mut Fixture) {
    let path = format!("{ORGANISATIONS}/1");
    // No shortest interval: it would add a note to the monitor screens.
    let limits = [
        ("max_monitors", "50"),
        ("max_pages", "20"),
        ("max_collectors", ""),
        ("min_interval_s", ""),
        ("max_emails_per_day", ""),
    ];
    let saved = fixture
        .form(&format!("{path}/quota"), &fixture.sessions["owner"], &limits)
        .await;
    assert_eq!(saved.status(), StatusCode::SEE_OTHER);
    fixture.screens.extend([
        Screen::admin("platform-organisations", ORGANISATIONS).ready("#sign-up"),
        Screen::admin("platform-organisation", path).ready("#organisation-quota"),
    ]);
}
