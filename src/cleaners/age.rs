//! The one owner of the strict age gate (strictly older than N days)
//! shared by the log, ai-agents and generic cleaners.
//!
//! Contract, pinned by this module's tests and relied on by every
//! consumer: an entry exactly `days` old is NOT a candidate (strict `>`,
//! second precision), and a future mtime never is. Centralizing the
//! comparison keeps the three call sites from drifting apart.
//!
//! Deliberately NOT unified here (recorded per the round-12 audit, C4):
//! the app-support cleaner judges leftover application directories with
//! a day-granular `>=` (`src/cleaners/app_support.rs`, `find_leftovers`:
//! `age.as_secs() / 86_400 >= recent_days`) — a leftover exactly
//! `recent_days` days old IS a leftover there. That is a different
//! meaning, not a stale copy of this gate: never "fix" it to strict `>`,
//! and never route it through this helper.

use std::time::{Duration, SystemTime};

pub(crate) const SECONDS_PER_DAY: u64 = 86_400;

/// Strictly older than `days` days as of `now`: an entry exactly `days`
/// old is NOT older, and neither is a future mtime. The single owner of
/// the strict-`>` judgment for the log, ai-agents and generic cleaners
/// (see the module docs for the deliberately excluded day-granular
/// app-support gate).
pub(crate) fn is_older_than(mtime: SystemTime, now: SystemTime, days: u32) -> bool {
    match now.duration_since(mtime) {
        Ok(age) => age > Duration::from_secs(u64::from(days) * SECONDS_PER_DAY),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed `now`, so the boundary arithmetic is exact and flake-free.
    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    #[test]
    fn exactly_days_old_is_not_older_strict_gt() {
        let exact = now() - Duration::from_secs(30 * SECONDS_PER_DAY);
        assert!(
            !is_older_than(exact, now(), 30),
            "exactly keep_days old is NOT a candidate (strict >)"
        );
    }

    #[test]
    fn one_second_past_the_boundary_is_older() {
        let older = now() - Duration::from_secs(30 * SECONDS_PER_DAY + 1);
        assert!(is_older_than(older, now(), 30));
    }

    #[test]
    fn a_future_mtime_is_never_older() {
        let future = now() + Duration::from_secs(3600);
        assert!(!is_older_than(future, now(), 30));
    }

    #[test]
    fn zero_days_accepts_any_positive_age() {
        // keep_days = 0 is the degenerate "everything older than now":
        // the strict > against a zero threshold accepts a 1-second age
        // and rejects an exact-zero age.
        assert!(is_older_than(now() - Duration::from_secs(1), now(), 0));
        assert!(!is_older_than(now(), now(), 0));
    }

    #[test]
    fn the_threshold_scales_with_days() {
        // 40 days old against keep_days = 30 is older, against 60 is not:
        // the days argument owns the threshold, not the call site.
        let mtime = now() - Duration::from_secs(40 * SECONDS_PER_DAY);
        assert!(is_older_than(mtime, now(), 30));
        assert!(!is_older_than(mtime, now(), 60));
    }
}
