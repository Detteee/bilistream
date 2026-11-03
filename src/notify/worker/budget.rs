//! The per-hour budgets (query, `@`, auto chatter, direct chat, judge calls).

use std::collections::VecDeque;

/// Why a budget let a call through, or did not.
///
/// The reason is part of the API because the caller logs it. Folding "too
/// soon" and "this hour is spent" into one `false` is what made the production
/// log claim an exhausted hour after a five-second gap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Allowed {
    Ok,
    TooSoon,
    Hourly,
}

/// A rolling-hour budget for one conversation: at most one reply every
/// `min_secs`, and at most `per_hour` inside any hour. One struct for the four
/// tables (查询 / 助手 @ / 自动搭话 / 私聊) because the arithmetic is identical
/// and four copies would drift apart.
///
/// Reply paths use [`Self::try_allow`] then [`Self::commit`] only on a real
/// send (H3). Judge / query / direct still use [`Self::allow`] (check+commit
/// at the call site) so a storm of judge spawns still pays the gap.
#[derive(Clone, Debug, Default)]
pub(super) struct Budget {
    sent: VecDeque<u64>,
}

impl Budget {
    pub(super) fn control(&self, now: u64) -> Vec<u64> {
        self.sent
            .iter()
            .copied()
            .filter(|at| *at <= now && now.saturating_sub(*at) < crate::notify::bot_control::HOUR)
            .collect()
    }

    /// Merge checkpoint debits at their original time, without double charging
    /// the same checkpoint when the sync queue retries it.
    pub(super) fn restore_control(&mut self, times: &[u64], now: u64) {
        let mut held = self.control(now);
        crate::notify::bot_control::merge_hour(&mut held, times, now);
        self.sent = held.into();
    }

    /// Check without booking. Pair with [`Self::commit`] on real send.
    pub(super) fn try_allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> Allowed {
        self.prune(now);
        if self.sent.len() >= per_hour as usize {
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

    /// Book one use after a real send (or after a judge spawn — see callers).
    pub(super) fn commit(&mut self, now: u64) {
        self.prune(now);
        self.sent.push_back(now);
    }

    /// Check and book in one step. Prefer for judge/query; reply tails use
    /// try+commit so lease/outbound failure leaves no false Hourly/TooSoon.
    pub(super) fn allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> Allowed {
        match self.try_allow(now, min_secs, per_hour) {
            Allowed::Ok => {
                self.commit(now);
                Allowed::Ok
            }
            other => other,
        }
    }

    /// Undo a same-`now` booking if a later gate failed before spawn/send.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn rollback(&mut self, now: u64) {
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
    pub(super) fn last_at(&self) -> Option<u64> {
        self.sent.back().copied()
    }

    /// How many replies are inside the current rolling hour, for diagnostics.
    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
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
}
