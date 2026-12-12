use super::Message;
use crate::engine::Status;
use crate::error::{Context, Result};
use crate::store::OutboxEvent;
use serde::Serialize;

#[derive(Serialize)]
struct Webhook<'a> {
    version: u8,
    event: &'static str,
    monitor: Monitor<'a>,
    status: Status,
    msg: &'a str,
    time: i64,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    days: Option<u64>,
}

#[derive(Serialize)]
struct Monitor<'a> {
    id: i64,
    name: &'a str,
}

pub(super) fn body(event: &OutboxEvent, name: &str, message: &Message) -> Result<Vec<u8>> {
    serde_json::to_vec(&Webhook {
        version: 1,
        event: message.event,
        monitor: Monitor {
            id: event.beat.monitor_id,
            name,
        },
        status: event.beat.status,
        msg: &event.beat.msg,
        time: event.beat.time,
        text: &message.text,
        days: message.days,
    })
    .or_code("cannot encode webhook payload")
}

pub(super) fn collector_body(event: &crate::store::collectors::CollectorEvent, message: &Message) -> Result<Vec<u8>> {
    serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "event": message.event,
        "collector": { "id": event.collector_id, "name": event.name },
        "time": event.occurred_at,
        "text": message.text
    }))
    .or_code("cannot encode collector webhook payload")
}
