use super::{Beat, Status};
use crate::clock::DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    Minute,
    Hour,
    Day,
}

impl Bucket {
    pub const ALL: [Self; 3] = [Self::Minute, Self::Hour, Self::Day];

    pub fn start(self, time: i64) -> i64 {
        let width = match self {
            Self::Minute => 60,
            Self::Hour => 3_600,
            Self::Day => DAY,
        };
        time - time.rem_euclid(width)
    }

    pub fn retention_seconds(self) -> i64 {
        match self {
            Self::Minute => DAY,
            Self::Hour => 30 * DAY,
            Self::Day => 365 * DAY,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stats {
    pub up: i64,
    pub down: i64,
    pub maintenance: i64,
    pub ping_avg: Option<f64>,
    pub ping_min: Option<u32>,
    pub ping_max: Option<u32>,
}

impl Stats {
    pub fn for_beat(beat: &Beat) -> Self {
        // Uptime Kuma's uptime-calculator.js counts PENDING as downtime and
        // tracks MAINTENANCE separately. Only UP contributes latency (default 0).
        match beat.status {
            Status::Up => {
                let ping = beat.ping_ms.unwrap_or_default();
                Self {
                    up: 1,
                    ping_avg: Some(f64::from(ping)),
                    ping_min: Some(ping),
                    ping_max: Some(ping),
                    ..Self::default()
                }
            }
            Status::Pending | Status::Down => Self {
                down: 1,
                ..Self::default()
            },
            Status::Maintenance => Self {
                maintenance: 1,
                ..Self::default()
            },
        }
    }

    pub fn uptime(self) -> Option<f64> {
        let total = self.up + self.down;
        (total != 0).then_some(self.up as f64 / total as f64)
    }
}
