//! The waits of the reconnect loop.

use std::{
    hash::{BuildHasher, RandomState},
    time::{Duration, Instant},
};

/// How far a wait may stray from the current interval, as a share of it, up
/// or down: clients that lost the same server then do not all come back at
/// once.
const RANDOMIZATION_FACTOR: f64 = 0.5;

/// Waits that grow by `multiplier` from `initial` up to `max_interval`, each
/// spread at random by [`RANDOMIZATION_FACTOR`]. Gives up once the time since
/// the start, or the last reset, is past `max_elapsed`, or the next wait would
/// end past it.
#[derive(Debug)]
pub(crate) struct ExponentialBackoff {
    initial: Duration,
    max_interval: Duration,
    multiplier: f64,
    max_elapsed: Option<Duration>,
    current: Duration,
    started: Instant,
}

impl ExponentialBackoff {
    pub(crate) fn new(
        initial: Duration,
        max_interval: Duration,
        multiplier: f64,
        max_elapsed: Option<Duration>,
    ) -> Self {
        Self {
            initial,
            max_interval,
            multiplier,
            max_elapsed,
            current: initial,
            started: Instant::now(),
        }
    }

    /// Starts over from the initial interval, with the time limit from now.
    pub(crate) fn reset(&mut self) {
        self.current = self.initial;
        self.started = Instant::now();
    }

    /// The next wait, or `None` when the time limit is up.
    pub(crate) fn next_backoff(&mut self) -> Option<Duration> {
        let elapsed = self.started.elapsed();
        if self.max_elapsed.is_some_and(|max| elapsed > max) {
            return None;
        }

        let wait = spread(self.current, random_fraction());
        self.current = grow(self.current, self.multiplier, self.max_interval);

        match self.max_elapsed {
            Some(max) if elapsed.checked_add(wait).is_none_or(|end| end > max) => None,
            _ => Some(wait),
        }
    }
}

/// `interval`, moved at random by up to [`RANDOMIZATION_FACTOR`] of it either
/// way. `random` is in [0, 1).
fn spread(interval: Duration, random: f64) -> Duration {
    let factor = 1.0 - RANDOMIZATION_FACTOR + 2.0 * RANDOMIZATION_FACTOR * random;
    Duration::try_from_secs_f64(interval.as_secs_f64() * factor).unwrap_or(Duration::MAX)
}

/// The interval after `current`: `multiplier` times as long, but no longer
/// than `max`. A multiplier that makes no interval, being negative or not a
/// number, makes `max`.
fn grow(current: Duration, multiplier: f64, max: Duration) -> Duration {
    Duration::try_from_secs_f64(current.as_secs_f64() * multiplier)
        .map_or(max, |next| next.min(max))
}

/// A number in [0, 1), random enough to keep clients apart, with no crate for
/// it: each `RandomState` hashes with keys of its own, drawn from the OS for
/// the thread and stepped for every new one.
fn random_fraction() -> f64 {
    let bits = RandomState::new().hash_one(());
    // The top 53 bits, as many as an f64 holds exactly, over 2^53.
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{ExponentialBackoff, grow, random_fraction, spread};

    const SECOND: Duration = Duration::from_secs(1);

    /// Whether `wait` is `interval` spread by at most half of it either way.
    fn spread_from(wait: Duration, interval: Duration) -> bool {
        interval / 2 <= wait && wait <= interval * 3 / 2
    }

    #[test]
    fn waits_grow_by_the_multiplier_up_to_the_max_interval() {
        let mut backoff = ExponentialBackoff::new(10 * SECOND, 60 * SECOND, 2.0, None);
        for interval in [10, 20, 40, 60, 60] {
            let wait = backoff.next_backoff().unwrap();
            assert!(spread_from(wait, interval * SECOND), "{wait:?}");
        }
    }

    #[test]
    fn a_reset_starts_over_from_the_initial_interval() {
        let mut backoff = ExponentialBackoff::new(10 * SECOND, 60 * SECOND, 2.0, None);
        for _ in 0..3 {
            backoff.next_backoff();
        }
        backoff.reset();
        let wait = backoff.next_backoff().unwrap();
        assert!(spread_from(wait, 10 * SECOND), "{wait:?}");
    }

    #[test]
    fn gives_up_once_the_next_wait_would_end_past_the_time_limit() {
        let mut backoff = ExponentialBackoff::new(SECOND, SECOND, 2.0, Some(SECOND / 4));
        assert_eq!(backoff.next_backoff(), None);

        let mut backoff = ExponentialBackoff::new(SECOND, SECOND, 2.0, Some(3600 * SECOND));
        assert!(backoff.next_backoff().is_some());
    }

    #[test]
    fn spreads_a_wait_by_up_to_half_either_way() {
        assert_eq!(spread(10 * SECOND, 0.0), 5 * SECOND);
        assert_eq!(spread(10 * SECOND, 0.5), 10 * SECOND);
        assert!(spread(10 * SECOND, 0.999_999) < 15 * SECOND);
    }

    #[test]
    fn draws_different_fractions_below_one() {
        let draws: Vec<f64> = (0..100).map(|_| random_fraction()).collect();
        assert!(
            draws.iter().all(|draw| (0.0..1.0).contains(draw)),
            "{draws:?}"
        );
        assert!(draws.windows(2).any(|pair| pair[0] != pair[1]), "{draws:?}");
    }

    #[test]
    fn odd_settings_do_not_panic() {
        let max = 60 * SECOND;
        for multiplier in [f64::NAN, -1.0, f64::INFINITY, f64::MAX] {
            assert_eq!(grow(10 * SECOND, multiplier, max), max, "{multiplier}");
        }
        assert_eq!(grow(10 * SECOND, 0.0, max), Duration::ZERO);

        // A wait past what a `Duration` holds, under a time limit.
        let huge = Duration::from_secs(u64::MAX);
        let mut backoff = ExponentialBackoff::new(huge, huge, 2.0, Some(SECOND));
        assert_eq!(backoff.next_backoff(), None);
    }
}
