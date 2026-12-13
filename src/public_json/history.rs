use super::policy::{sample_status, Cadence, Sample};
use super::{ComponentStatus as State, HistoryDay, HistoryEvent};
use crate::clock::{self, DAY};
use crate::engine::{stats::Stats, Status};

pub(crate) const DAYS: usize = 90;

pub(crate) fn first_day(now: i64) -> i64 {
    clock::day_start(now) - (DAYS as i64 - 1) * DAY
}

pub(crate) fn percent(stats: Stats) -> Option<f64> {
    stats.uptime().map(|ratio| ratio * 100.0)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct DayEvidence {
    beats: Stats,
    down: bool,
    degraded: bool,
    outage_seconds: i64,
}

impl DayEvidence {
    pub fn project(self, time: i64, stats: Stats, incidents: Vec<HistoryEvent>) -> HistoryDay {
        let missing_beats =
            stats.up > self.beats.up || stats.down > self.beats.down || stats.maintenance > self.beats.maintenance;
        let observed = self.beats.up + self.beats.down + self.beats.maintenance;
        let downtime_minutes = if !missing_beats && (observed > 0 || self.outage_seconds > 0) {
            Some((self.outage_seconds / 60) as u16)
        } else {
            None
        };
        let had_down = self.down || self.outage_seconds > 0 || stats.down > self.beats.down;
        let had_up = stats.up > 0 || self.beats.up > 0;
        let status = match (had_down, had_up) {
            (true, true) => State::PartialOutage,
            (true, false) => State::MajorOutage,
            (false, _) if self.degraded => State::DegradedPerformance,
            (false, _) if stats.maintenance > 0 || self.beats.maintenance > 0 => State::UnderMaintenance,
            (false, true) => State::Operational,
            (false, false) => State::Unknown,
        };
        HistoryDay {
            date: clock::date(time),
            status,
            uptime_percent: percent(stats),
            downtime_minutes,
            incidents,
        }
    }
}

pub(crate) struct ObservedHistory {
    days: [DayEvidence; DAYS],
    start: i64,
    previous: Option<Sample>,
    down: bool,
    cadence: Cadence,
    threshold: Option<u32>,
}

impl ObservedHistory {
    pub fn new(start: i64, cadence: Cadence, threshold: Option<u32>) -> Self {
        Self {
            days: [DayEvidence::default(); DAYS],
            start,
            previous: None,
            down: false,
            cadence,
            threshold,
        }
    }

    pub fn observe(&mut self, current: Sample) {
        if let Some(previous) = self.previous {
            if current.time - previous.time > self.cadence.gap_after(previous.status) {
                self.down = false;
            } else if self.down {
                self.add_interval(previous.time, current.time);
            }
        }
        self.down = current.status == Status::Down || (current.status == Status::Pending && self.down);
        self.previous = Some(current);
        let degraded = sample_status(current, self.threshold) == State::DegradedPerformance;
        if let Some(day) = self.day_mut(current.time) {
            match current.status {
                Status::Up => day.beats.up += 1,
                Status::Down | Status::Pending => day.beats.down += 1,
                Status::Maintenance => day.beats.maintenance += 1,
            }
            day.down |= current.status == Status::Down;
            day.degraded |= degraded;
        }
    }

    /// End the inferred interval while retaining the evidence already observed.
    pub fn break_interval(&mut self) {
        self.previous = None;
        self.down = false;
    }

    pub fn finish(mut self, now: i64, active: bool) -> [DayEvidence; DAYS] {
        if let Some(last) = self.previous {
            if self.down && active && now - last.time <= self.cadence.gap_after(last.status) {
                self.add_interval(last.time, now);
            }
        }
        self.days
    }

    fn day_mut(&mut self, time: i64) -> Option<&mut DayEvidence> {
        let index = usize::try_from((time - self.start).div_euclid(DAY)).ok()?;
        self.days.get_mut(index)
    }

    fn add_interval(&mut self, from: i64, to: i64) {
        let mut from = from.max(self.start);
        let to = to.min(self.start + DAYS as i64 * DAY);
        while from < to {
            let end = to.min(clock::day_start(from) + DAY);
            let day = self.day_mut(from).expect("interval clipped to history");
            day.outage_seconds += end - from;
            from = end;
        }
    }
}
