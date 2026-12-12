use super::{ComponentStatus as State, Impact, Indicator, Locale, OverallStatus};
use crate::engine::Status;

#[derive(Clone, Copy)]
pub(crate) struct Cadence {
    pub interval: i64,
    pub retry_interval: i64,
    pub timeout: i64,
}

impl Cadence {
    pub fn gap_after(self, status: Status) -> i64 {
        let wait = match status {
            Status::Down | Status::Pending => self.retry_interval,
            Status::Up | Status::Maintenance => self.interval,
        };
        // The engine waits after recording a beat, then runs the next probe.
        wait + self.timeout
    }

    pub fn lookback(self) -> i64 {
        self.interval.max(self.retry_interval) + self.timeout
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub time: i64,
    pub status: Status,
    pub ping_ms: Option<u32>,
}

pub(crate) struct Observation {
    pub status: State,
    pub time: Option<i64>,
    pub delayed: bool,
    pub response_time_ms: Option<u32>,
}

impl Observation {
    pub fn unknown() -> Self {
        Self {
            status: State::Unknown,
            time: None,
            delayed: false,
            response_time_ms: None,
        }
    }

    pub fn from_sample(sample: Sample, cadence: Cadence, latency_threshold: Option<u32>, now: i64) -> Self {
        let age = now.saturating_sub(sample.time);
        let expected = cadence.gap_after(sample.status).max(90);
        let delayed = age > expected;
        // Long-interval monitors get their scheduled interval before ageing out.
        let status = if age >= expected + (600 - 90) {
            State::Unknown
        } else {
            sample_status(sample, latency_threshold)
        };
        let response_time_ms = if sample.status == Status::Up && !delayed {
            sample.ping_ms
        } else {
            None
        };
        Self {
            status,
            time: Some(sample.time),
            delayed,
            response_time_ms,
        }
    }
}

pub(crate) fn sample_status(sample: Sample, latency_threshold: Option<u32>) -> State {
    match sample.status {
        Status::Up
            if sample
                .ping_ms
                .zip(latency_threshold)
                .is_some_and(|(ping, limit)| ping > limit) =>
        {
            State::DegradedPerformance
        }
        Status::Up => State::Operational,
        Status::Down => State::MajorOutage,
        Status::Pending => State::DegradedPerformance,
        Status::Maintenance => State::UnderMaintenance,
    }
}

pub(crate) fn indicator(state: State) -> Indicator {
    match state {
        State::Operational => Indicator::None,
        State::DegradedPerformance => Indicator::Minor,
        State::PartialOutage => Indicator::Major,
        State::MajorOutage => Indicator::Critical,
        State::UnderMaintenance => Indicator::Maintenance,
        State::Unknown => Indicator::Unknown,
    }
}

pub(crate) fn aggregate(states: impl IntoIterator<Item = State>) -> State {
    let mut worst = None;
    let mut all_down = true;
    let mut all_in_maintenance = true;
    for state in states {
        all_down &= state == State::MajorOutage;
        all_in_maintenance &= state == State::UnderMaintenance;
        let rank = if state == State::UnderMaintenance {
            Indicator::None
        } else {
            indicator(state)
        };
        worst = Some(worst.map_or(rank, |previous: Indicator| previous.max(rank)));
    }
    match worst {
        None => State::Unknown,
        Some(_) if all_down => State::MajorOutage,
        Some(_) if all_in_maintenance => State::UnderMaintenance,
        Some(Indicator::Critical | Indicator::Major) => State::PartialOutage,
        Some(Indicator::Minor) => State::DegradedPerformance,
        Some(Indicator::Unknown) => State::Unknown,
        Some(_) => State::Operational,
    }
}

pub(crate) fn impact_indicator(impact: Impact) -> Indicator {
    match impact {
        Impact::None => Indicator::None,
        Impact::Minor => Indicator::Minor,
        Impact::Major => Indicator::Major,
        Impact::Critical => Indicator::Critical,
    }
}

pub(crate) fn overall(indicator: Indicator, locale: Locale) -> OverallStatus {
    let description = match indicator {
        Indicator::None => match locale {
            Locale::En => "All systems operational",
            Locale::Fr => "Tous les systèmes sont opérationnels",
        },
        Indicator::Minor => badge(State::DegradedPerformance, locale).0,
        Indicator::Major => badge(State::PartialOutage, locale).0,
        Indicator::Critical => badge(State::MajorOutage, locale).0,
        Indicator::Maintenance => badge(State::UnderMaintenance, locale).0,
        Indicator::Unknown => badge(State::Unknown, locale).0,
    };
    OverallStatus {
        indicator,
        description: description.into(),
    }
}

pub(crate) fn badge(state: State, locale: Locale) -> (&'static str, &'static str) {
    let (en, fr, color) = match state {
        State::Operational => ("Operational", "Opérationnel", "#3a8b64"),
        State::DegradedPerformance => ("Degraded performance", "Performances dégradées", "#a76013"),
        State::PartialOutage => ("Partial outage", "Panne partielle", "#b16a43"),
        State::MajorOutage => ("Major outage", "Panne majeure", "#bc5264"),
        State::UnderMaintenance => ("Under maintenance", "En maintenance", "#687f9b"),
        State::Unknown => ("Status unknown", "Données manquantes", "#858b85"),
    };
    (if locale == Locale::Fr { fr } else { en }, color)
}
