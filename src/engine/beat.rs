use crate::monitor::{Kind, Monitor};
use crate::probe::{ProbeResult, Verdict};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Status {
    Down = 0,
    Up = 1,
    Pending = 2,
    Maintenance = 3,
}

impl TryFrom<u8> for Status {
    type Error = crate::error::Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Down),
            1 => Ok(Self::Up),
            2 => Ok(Self::Pending),
            3 => Ok(Self::Maintenance),
            _ => Err(crate::error::Error::Code("invalid heartbeat status")),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorState {
    /// Last non-pending status, used to identify important transitions.
    pub status: Option<Status>,
    pub retries: u8,
    pub down_count: u32,
    pub last_important_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beat {
    pub uuid: Uuid,
    pub org_id: i64,
    pub monitor_id: i64,
    pub time: i64,
    pub status: Status,
    pub msg: String,
    pub ping_ms: Option<u32>,
    pub important: bool,
    pub duration_s: i64,
    pub retries: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Notify {
    Down,
    Up,
    Reminder { count: u32 },
    Certificate { not_after: i64 },
    Slow { threshold_ms: u32 },
}

/// Apply the beat rules without IO. The caller assigns a UUID before recording the beat.
pub fn apply(
    state: &mut MonitorState,
    monitor: &Monitor,
    result: Option<ProbeResult>,
    in_maintenance: bool,
    now: i64,
) -> (Beat, Option<Notify>, Duration) {
    let (status, msg, ping_ms) = if in_maintenance {
        state.retries = 0;
        (Status::Maintenance, "Maintenance".into(), None)
    } else if matches!(monitor.kind, Kind::Push) && result.is_none() {
        state.retries = monitor.timing.max_retries;
        (Status::Down, "No heartbeat in the time window".into(), None)
    } else {
        let result = result.unwrap_or_else(|| ProbeResult {
            verdict: Verdict::Down,
            msg: "No probe result".into(),
            ping_ms: None,
            tls: None,
        });
        let success = (result.verdict == Verdict::Up) ^ monitor.upside_down;
        let status = if success {
            state.retries = state.retries.saturating_sub(1);
            Status::Up
        } else if state.retries < monitor.timing.max_retries {
            state.retries += 1;
            Status::Pending
        } else {
            Status::Down
        };
        (status, result.msg, result.ping_ms)
    };

    finish(state, monitor, status, msg, ping_ms, now)
}

pub(super) fn apply_group(
    state: &mut MonitorState,
    monitor: &Monitor,
    status: Status,
    now: i64,
) -> (Beat, Option<Notify>, Duration) {
    state.retries = 0;
    let msg = match status {
        Status::Up => "Child monitors are up",
        Status::Down => "A child monitor is down",
        Status::Pending => "A child monitor is pending",
        Status::Maintenance => "All child monitors are in maintenance",
    };
    let status = match (status, monitor.upside_down) {
        (Status::Down, true) => Status::Up,
        (Status::Up, true) => Status::Down,
        _ => status,
    };
    finish(state, monitor, status, msg.into(), None, now)
}

fn finish(
    state: &mut MonitorState,
    monitor: &Monitor,
    status: Status,
    msg: String,
    ping_ms: Option<u32>,
    now: i64,
) -> (Beat, Option<Notify>, Duration) {
    let previous = state.status;
    let important = status != Status::Pending && previous != Some(status);
    let duration_s = state
        .last_important_at
        .map_or(0, |time| now.saturating_sub(time).max(0));
    if status != Status::Pending {
        state.status = Some(status);
    }
    if important {
        state.last_important_at = Some(now);
    }

    state.down_count = if status == Status::Down {
        state.down_count.saturating_add(1)
    } else {
        0
    };
    let resend = monitor.timing.resend_interval;
    let notify = match status {
        Status::Up if important && previous.is_some() => Some(Notify::Up),
        Status::Down if important => Some(Notify::Down),
        Status::Down if resend != 0 && state.down_count > 1 && (state.down_count - 1).is_multiple_of(resend) => {
            Some(Notify::Reminder {
                count: state.down_count,
            })
        }
        _ => None,
    };
    let delay = match status {
        Status::Down | Status::Pending => monitor.timing.retry_interval,
        Status::Up | Status::Maintenance => monitor.timing.interval,
    };

    let beat = Beat {
        uuid: Uuid::nil(),
        org_id: monitor.org_id,
        monitor_id: monitor.id,
        time: now,
        status,
        msg: msg.chars().take(200).collect(),
        ping_ms,
        important,
        duration_s,
        retries: state.retries,
    };
    (beat, notify, Duration::from_secs(u64::from(delay)))
}
