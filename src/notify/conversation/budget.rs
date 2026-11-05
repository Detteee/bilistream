//! Rolling attempt budgets for query, group reply tasks, private chat and Jev.

use std::collections::VecDeque;

/// Why a budget let a call through, or did not.
///
/// The reason is part of the API because the caller logs it. Folding "too
/// soon" and "this hour is spent" into one `false` is what made the production
/// log claim an exhausted hour after a five-second gap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Allowed {
    Ok,
    TooSoon,
    Hourly,
}

/// A rolling-hour budget for one conversation: at most one reply every
/// `min_secs`, and optionally at most `per_hour` inside a rolling hour.
/// Group replies check first and commit only after lease/owner/outbound admission;
/// a task that later fails still counts. Query/private policies stay independent.
#[derive(Clone, Debug, Default)]
pub(crate) struct Budget {
    sent: VecDeque<u64>,
}

impl Budget {
    pub(crate) fn control(&self, now: u64) -> Vec<u64> {
        self.sent
            .iter()
            .copied()
            .filter(|at| *at <= now && now.saturating_sub(*at) < crate::notify::bot_control::HOUR)
            .collect()
    }

    /// Merge checkpoint debits at their original time, without double charging
    /// the same checkpoint when the sync queue retries it.
    pub(crate) fn restore_control(&mut self, times: &[u64], now: u64) {
        let mut held = self.control(now);
        crate::notify::bot_control::merge_hour(&mut held, times, now);
        self.sent = held.into();
    }

    /// Check without booking. Pair with commit only at actual admission.
    pub(crate) fn try_allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> Allowed {
        self.try_allow_optional(now, min_secs, Some(per_hour))
    }

    pub(crate) fn try_allow_optional(
        &mut self,
        now: u64,
        min_secs: u64,
        per_hour: Option<u32>,
    ) -> Allowed {
        self.prune(now);
        if per_hour.is_some_and(|limit| self.sent.len() >= limit as usize) {
            return Allowed::Hourly;
        }
        if self
            .sent
            .back()
            .is_some_and(|at| now.saturating_sub(*at) < min_secs)
        {
            return Allowed::TooSoon;
        }
        Allowed::Ok
    }

    /// Book one admitted task/call. A later model or send failure does not refund it.
    pub(crate) fn commit(&mut self, now: u64) {
        self.prune(now);
        self.sent.push_back(now);
        while self.sent.len() > crate::notify::bot_control::MAX_ROLLING {
            self.sent.pop_front();
        }
    }

    /// Check and book in one step. Prefer for judge/query; reply tails use
    /// try+commit so lease/outbound failure leaves no false Hourly/TooSoon.
    pub(crate) fn allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> Allowed {
        match self.try_allow(now, min_secs, per_hour) {
            Allowed::Ok => {
                self.commit(now);
                Allowed::Ok
            }
            other => other,
        }
    }

    pub(crate) fn allow_optional(
        &mut self,
        now: u64,
        min_secs: u64,
        per_hour: Option<u32>,
    ) -> Allowed {
        match self.try_allow_optional(now, min_secs, per_hour) {
            Allowed::Ok => {
                self.commit(now);
                Allowed::Ok
            }
            other => other,
        }
    }

    pub(crate) fn next_at(&self, now: u64, min_secs: u64, per_hour: Option<u32>) -> Option<u64> {
        let held: Vec<_> = self
            .sent
            .iter()
            .copied()
            .filter(|at| now.saturating_sub(*at) < 3600)
            .collect();
        let gap = held.last().copied().map(|at| at.saturating_add(min_secs));
        let hourly = per_hour
            .filter(|cap| held.len() >= *cap as usize)
            .and_then(|cap| held.get(held.len().saturating_sub(cap as usize)).copied())
            .map(|at| at.saturating_add(3600));
        gap.into_iter().chain(hourly).filter(|at| *at > now).max()
    }

    /// Undo a same-`now` booking if a later gate failed before spawn/send.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn rollback(&mut self, now: u64) {
        if self.sent.back().copied() == Some(now) {
            self.sent.pop_back();
        }
    }

    fn prune(&mut self, now: u64) {
        while self
            .sent
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= 3600)
        {
            self.sent.pop_front();
        }
    }

    /// When the last reply was let through, for tests and diagnostics.
    #[cfg(test)]
    pub(crate) fn last_at(&self) -> Option<u64> {
        self.sent.back().copied()
    }

    /// How many replies are inside the current rolling hour, for diagnostics.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.sent.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_budget_always_passes() {
        let mut budget = Budget::default();
        assert_eq!(budget.allow(1_000, 3, 20), Allowed::Ok);
        assert_eq!(budget.last_at(), Some(1_000));
    }

    #[test]
    fn a_second_reply_too_soon_says_so_instead_of_claiming_an_empty_hour() {
        let mut budget = Budget::default();
        assert_eq!(budget.allow(1_000, 45, 10), Allowed::Ok);
        assert_eq!(budget.allow(1_010, 45, 10), Allowed::TooSoon);
        assert_eq!(budget.allow(1_045, 45, 10), Allowed::Ok);
        assert_eq!(budget.allow(1_046, 45, 10), Allowed::TooSoon);
    }

    #[test]
    fn the_hour_is_rolling_not_a_fixed_window() {
        let mut budget = Budget::default();
        // Three calls inside one hour, then the first one ages out and frees
        // exactly one slot.
        assert_eq!(budget.allow(1_000, 0, 3), Allowed::Ok);
        assert_eq!(budget.allow(2_000, 0, 3), Allowed::Ok);
        assert_eq!(budget.allow(3_000, 0, 3), Allowed::Ok);
        assert_eq!(budget.allow(3_100, 0, 3), Allowed::Hourly);
        assert_eq!(budget.allow(4_001, 0, 3), Allowed::Hourly);
        assert_eq!(budget.allow(4_601, 0, 3), Allowed::Ok);
    }

    #[test]
    fn try_allow_does_not_book_until_commit() {
        let mut budget = Budget::default();
        assert_eq!(budget.try_allow(1_000, 45, 10), Allowed::Ok);
        assert_eq!(budget.count(), 0);
        assert_eq!(budget.try_allow(1_000, 45, 10), Allowed::Ok);
        budget.commit(1_000);
        assert_eq!(budget.count(), 1);
        assert_eq!(budget.try_allow(1_010, 45, 10), Allowed::TooSoon);
    }

    #[test]
    fn rollback_clears_a_same_instant_booking() {
        let mut budget = Budget::default();
        assert_eq!(budget.allow(1_000, 45, 10), Allowed::Ok);
        budget.rollback(1_000);
        assert_eq!(budget.count(), 0);
        assert_eq!(budget.allow(1_000, 45, 10), Allowed::Ok);
    }

    #[test]
    fn takeover_retains_spent_hour_without_duplicate_debits_or_new_expiry() {
        let mut source = Budget::default();
        source.commit(1000);
        source.commit(1100);
        let checkpoint = source.control(1100);
        let mut target = Budget::default();
        target.restore_control(&checkpoint, 1200);
        target.restore_control(&checkpoint, 1300);
        assert_eq!(target.count(), 2);
        assert_eq!(target.try_allow(1300, 3, 2), Allowed::Hourly);
        assert_eq!(target.try_allow(4600, 3, 2), Allowed::Ok);
        assert_eq!(target.count(), 1);
    }
    #[test]
    fn optional_task_limit_retains_failed_starts_while_disabled_and_reenabled() {
        let mut budget = Budget::default();
        assert_eq!(budget.allow_optional(1000, 3, None), Allowed::Ok);
        assert_eq!(budget.try_allow_optional(1001, 3, None), Allowed::TooSoon);
        assert_eq!(budget.next_at(1001, 3, None), Some(1003));
        assert_eq!(budget.try_allow_optional(1010, 3, Some(1)), Allowed::Hourly);
        assert_eq!(budget.next_at(1010, 3, Some(1)), Some(4600));
        // A model failure after startup never rolls this timestamp back.
        assert_eq!(budget.count(), 1);
        assert_eq!(budget.try_allow_optional(4600, 3, Some(1)), Allowed::Ok);
    }

    #[test]
    fn an_unlimited_hour_remains_bounded_and_does_not_refill_when_limit_enabled() {
        let mut budget = Budget::default();
        for step in 0..1200 {
            assert_eq!(budget.allow_optional(1000 + step * 3, 3, None), Allowed::Ok);
        }
        assert_eq!(budget.control(4597).len(), 1200);
        assert_eq!(
            budget.try_allow_optional(4599, 3, Some(600)),
            Allowed::Hourly
        );
        let checkpoint = budget.control(4599);
        let mut backup = Budget::default();
        backup.restore_control(&checkpoint, 4599);
        assert_eq!(
            backup.try_allow_optional(4599, 3, Some(600)),
            Allowed::Hourly
        );
        assert_eq!(backup.next_at(4599, 3, Some(600)), Some(6400));
    }
}
