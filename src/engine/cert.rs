use crate::clock::DAY;

pub(crate) fn remaining_days(not_after: i64, now: i64) -> u64 {
    let seconds = not_after.saturating_sub(now).max(0) as u64;
    seconds.div_ceil(DAY as u64)
}

pub(crate) fn due_thresholds(not_after: i64, now: i64, mut thresholds: Vec<u16>) -> impl Iterator<Item = u16> {
    let remaining = remaining_days(not_after, now);
    // If several thresholds were crossed between checks, report the oldest first.
    thresholds.sort_unstable_by(|a, b| b.cmp(a));
    thresholds.dedup();
    thresholds
        .into_iter()
        .filter(move |&days| remaining != 0 && remaining <= u64::from(days))
}
