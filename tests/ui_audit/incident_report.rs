//! A resolved incident with its published report.

use super::page_copies::copy;
use super::{Fixture, Screen};
use serde_json::json;

const PAGE: &str = "/p/explained-services";
const INCIDENT: &str = "incidents/i-portal-recovered";

pub(super) async fn prepare(fixture: &mut Fixture) {
    let files = [INCIDENT, &format!("{INCIDENT}.json")];
    copy(fixture, PAGE, &files, |_, document| {
        let resolved_at = document["incident"]["resolved_at"].clone();
        document["incident"]["report"] = json!({
            "what_happened": "A configuration change limited the number of connections to the database.\nThe customer portal then refused some sign-ins.",
            "impact": "About one sign-in out of five failed. No data was lost.",
            "cause": "The new limit had been tested with less traffic than on a weekday morning.",
            "follow_up": "Limits are now tested with the traffic of the busiest hour.",
            "duration_seconds": 5_520,
            "published_at": resolved_at,
            "updated_at": resolved_at,
        });
    })
    .await;
    fixture
        .screens
        .push(Screen::new("public-incident-report", format!("{PAGE}/{INCIDENT}")).ready(".event-report"));
}
