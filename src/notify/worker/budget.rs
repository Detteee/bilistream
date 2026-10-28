//! The four per-hour budgets (query, `@`, auto chatter, direct chat) and the
//! short window that makes the bot trail off instead of stacking replies.

use std::collections::VecDeque;

/// A rolling-hour budget for one conversation: at most one reply every
/// `min_secs`, and at most `per_hour` inside any hour. One struct for the four
/// tables (查询 / 助手 @ / 自动搭话 / 私聊) because the arithmetic is identical
/// and four copies would drift apart.
#[derive(Debug, Default)]
pub(super) struct Budget {
    pub(super) window_start: u64,
    pub(super) count: u32,
    pub(super) last_at: u64,
}

impl Budget {
    pub(super) fn allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> bool {
        if now.saturating_sub(self.window_start) >= 3600 {
            self.window_start = now;
            self.count = 0;
        }
        if now.saturating_sub(self.last_at) < min_secs || self.count >= per_hour {
            return false;
        }
        self.count += 1;
        self.last_at = now;
        true
    }
}

/// How much a group has already heard from us inside the last few minutes.
///
/// [`Budget`] is a rate limit: it keeps the bot quiet on average but still lets
/// three answers land inside ninety seconds. This window looks at what we
/// actually sent, so a group in the middle of a conversation decays our
/// willingness to chime in instead of stacking on top of it.
pub(super) const DENSITY_WINDOW_SECS: u64 = 300;
/// Replies inside [`DENSITY_WINDOW_SECS`] at which we go quiet entirely.
pub(super) const DENSITY_MAX: usize = 3;
/// Enough history to answer [`permille`](Density::permille) after a busy hour.
const DENSITY_KEEP: usize = 16;

#[derive(Debug, Default)]
pub(super) struct Density {
    sent: VecDeque<u64>,
}

impl Density {
    /// Record that a reply in this conversation was let through at `now`.
    pub(super) fn note(&mut self, now: u64) {
        self.sent.push_back(now);
        while self.sent.len() > DENSITY_KEEP {
            self.sent.pop_front();
        }
    }

    /// Willingness in thousandths: 1000 when the group has not heard from us
    /// lately, sliding to 0 at [`DENSITY_MAX`] replies in the window.
    pub(super) fn permille(&mut self, now: u64) -> u16 {
        while self
            .sent
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= DENSITY_WINDOW_SECS)
        {
            self.sent.pop_front();
        }
        let recent = self.sent.len().min(DENSITY_MAX) as u32;
        (1000 - recent * 1000 / DENSITY_MAX as u32) as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_group_is_always_willing() {
        let mut density = Density::default();
        assert_eq!(density.permille(1_000), 1000);
    }

    #[test]
    fn every_reply_inside_the_window_costs_a_share_of_the_will() {
        let mut density = Density::default();
        density.note(1_000);
        assert_eq!(density.permille(1_000), 667);
        density.note(1_100);
        assert_eq!(density.permille(1_100), 334);
        density.note(1_200);
        assert_eq!(density.permille(1_200), 0);
    }

    #[test]
    fn the_window_forgets_replies_older_than_five_minutes() {
        let mut density = Density::default();
        density.note(1_000);
        density.note(1_100);
        density.note(1_200);
        assert_eq!(density.permille(1_200), 0);
        // Each reply leaves the window exactly five minutes after it was sent.
        assert_eq!(density.permille(1_000 + DENSITY_WINDOW_SECS), 334);
        assert_eq!(density.permille(1_100 + DENSITY_WINDOW_SECS), 667);
        assert_eq!(density.permille(1_200 + DENSITY_WINDOW_SECS), 1000);
    }

    #[test]
    fn the_history_stays_bounded_however_long_the_group_talks() {
        let mut density = Density::default();
        for step in 0..DENSITY_KEEP * 4 {
            density.note(1_000 + step as u64);
        }
        assert_eq!(density.sent.len(), DENSITY_KEEP);
        assert_eq!(density.permille(1_063), 0);
    }

    #[test]
    fn the_history_is_dropped_once_it_ages_out_of_the_window() {
        let mut density = Density::default();
        for step in 0..DENSITY_KEEP * 4 {
            density.note(1_000 + step as u64);
        }
        assert_eq!(density.permille(2_000), 1000);
        assert!(density.sent.is_empty());
    }
}
