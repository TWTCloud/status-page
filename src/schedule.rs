//! Repeated collection passes for hosts without a timer (containers).

use crate::error::{fail, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MIN_INTERVAL: u64 = 10;
pub const MAX_INTERVAL: u64 = 3600;
/// Longest uninterrupted sleep, so that a stop request is seen quickly.
const SLICE: Duration = Duration::from_millis(250);

static STOP: AtomicBool = AtomicBool::new(false);

pub fn interval(raw: &str) -> Result<u64> {
    match raw.parse::<u64>() {
        Ok(seconds) if (MIN_INTERVAL..=MAX_INTERVAL).contains(&seconds) => Ok(seconds),
        _ => fail("invalid interval"),
    }
}

/// Next multiple of the interval on the wall clock, strictly after `now_ms`.
/// Slots missed by a long pass are skipped rather than run back to back.
pub fn next_tick(now_ms: u64, interval: u64) -> u64 {
    let step = interval * 1000;
    (now_ms / step + 1) * step
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

extern "C" fn request_stop(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

extern "C" fn exit_now(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe.
    unsafe { libc::_exit(0) }
}

fn install(handler: extern "C" fn(libc::c_int)) {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handlers only store an atomic or call _exit.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}

/// SIGTERM and SIGINT end the loop after the current pass. Without a
/// handler, a process running as PID 1 in a container ignores SIGTERM.
pub fn stop_after_pass() -> &'static AtomicBool {
    install(request_stop);
    &STOP
}

/// For `serve`, which holds no state worth finishing.
pub fn exit_on_signal() {
    install(exit_now);
}

/// Runs `pass` at once, then on every interval boundary, until `stop` is
/// set. A pass in progress always completes.
pub fn repeat(
    interval: u64,
    stop: &AtomicBool,
    clock: &dyn Fn() -> u64,
    sleep: &dyn Fn(Duration),
    pass: &mut dyn FnMut(),
) {
    while !stop.load(Ordering::SeqCst) {
        pass();
        let due = next_tick(clock(), interval);
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let now = clock();
            if now >= due {
                break;
            }
            sleep(SLICE.min(Duration::from_millis(due - now)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn intervals_are_bounded() {
        assert_eq!(interval("60").unwrap(), 60);
        assert_eq!(interval("10").unwrap(), 10);
        assert_eq!(interval("3600").unwrap(), 3600);
        for bad in ["9", "3601", "0", "-1", "1e3", "", "sixty"] {
            assert_eq!(interval(bad).unwrap_err().code, "invalid interval", "{bad}");
        }
    }

    #[test]
    fn ticks_follow_the_clock_not_the_pass_duration() {
        assert_eq!(next_tick(0, 60), 60_000);
        assert_eq!(next_tick(59_999, 60), 60_000);
        assert_eq!(next_tick(60_000, 60), 120_000);
        // A 12.5 s pass started at 120 s still leads to 180 s, not 192.5 s.
        assert_eq!(next_tick(132_500, 60), 180_000);
        // A pass longer than the interval skips the missed slot.
        assert_eq!(next_tick(250_000, 60), 300_000);
    }

    /// Fake clock: sleeping advances it; each pass takes `cost` ms.
    fn simulate(start: u64, cost: u64, stop_at_pass: usize) -> (Vec<u64>, u64) {
        let stop = AtomicBool::new(false);
        let time = Cell::new(start);
        let starts = RefCell::new(Vec::new());
        let clock = || time.get();
        let sleep = |d: Duration| time.set(time.get() + d.as_millis() as u64);
        let mut pass = || {
            starts.borrow_mut().push(time.get());
            time.set(time.get() + cost);
            if starts.borrow().len() == stop_at_pass {
                stop.store(true, Ordering::SeqCst);
            }
        };
        repeat(60, &stop, &clock, &sleep, &mut pass);
        (starts.into_inner(), time.get())
    }

    #[test]
    fn passes_start_on_interval_boundaries() {
        let (starts, _) = simulate(1_000_030_500, 7_000, 4);
        assert_eq!(starts, [1_000_030_500, 1_000_080_000, 1_000_140_000, 1_000_200_000]);
    }

    #[test]
    fn a_slow_pass_skips_the_slots_it_overran() {
        let (starts, _) = simulate(0, 70_000, 3);
        assert_eq!(starts, [0, 120_000, 240_000]);
    }

    #[test]
    fn a_stop_request_finishes_the_current_pass_and_ends_the_loop() {
        let (starts, end) = simulate(5_000, 2_000, 1);
        assert_eq!(starts, [5_000]);
        assert_eq!(end, 7_000, "no sleep after the stop request");
    }

    #[test]
    fn a_stop_request_during_the_wait_is_seen_within_a_slice() {
        let stop = AtomicBool::new(false);
        let time = Cell::new(0u64);
        let passes = Cell::new(0);
        let sleep = |d: Duration| {
            assert!(d <= SLICE);
            time.set(time.get() + d.as_millis() as u64);
            if time.get() >= 10_000 {
                stop.store(true, Ordering::SeqCst);
            }
        };
        repeat(60, &stop, &|| time.get(), &sleep, &mut || passes.set(passes.get() + 1));
        assert_eq!(passes.get(), 1);
        assert!(time.get() < 10_000 + SLICE.as_millis() as u64);
    }

    #[test]
    fn a_stop_request_before_the_start_runs_nothing() {
        let stop = AtomicBool::new(true);
        let mut ran = false;
        repeat(60, &stop, &|| 0, &|_| unreachable!(), &mut || ran = true);
        assert!(!ran);
    }

    #[test]
    fn sigterm_sets_the_stop_flag() {
        let stop = stop_after_pass();
        // SAFETY: raising a signal whose handler only stores an atomic.
        unsafe { libc::raise(libc::SIGTERM) };
        assert!(stop.load(Ordering::SeqCst));
        STOP.store(false, Ordering::SeqCst);
        // SAFETY: restoring the default disposition for other tests.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_DFL) };
    }
}
