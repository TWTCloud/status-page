//! The overview with the response times of a service.

use super::page_copies::{copy, serve};
use super::{Fixture, Screen, NOW};
use axum::http::HeaderValue;
use serde_json::{json, Value};

const PAGE: &str = "/p/measured-services";
const HOUR: i64 = 3_600;
const DAY: i64 = 86_400;

pub(super) async fn prepare(fixture: &mut Fixture) {
    copy(
        fixture,
        PAGE,
        &["", "summary.json", "history.json"],
        |file, document| {
            if file == "summary.json" {
                document["page"]["response_times"] = true.into();
            }
        },
    )
    .await;
    // Nothing was measured for a few hours, so the line has a gap.
    let hourly: Vec<_> = (0..168_u32)
        .map(|hour| (!(155..158).contains(&hour)).then_some(180 + (hour * 37) % 90))
        .collect();
    let daily: Vec<_> = (0..90_u32).map(|day| 190 + (day * 23) % 60).collect();
    let charts = json!({
        "page_id": "p-example-services",
        "hourly_start": NOW - NOW % HOUR - 167 * HOUR,
        "daily_start": NOW - NOW % DAY - 89 * DAY,
        "components": { "c-customer-portal": { "hourly": hourly, "daily": daily } },
    });
    serve(
        fixture,
        &format!("{PAGE}/response-times.json"),
        HeaderValue::from_static("application/json"),
        Value::to_string(&charts).into_bytes(),
    );
    fixture.screens.push(
        Screen::new("public-response-times", format!("{PAGE}/"))
            .ready(".response-time")
            .open(".response-time"),
    );
}
