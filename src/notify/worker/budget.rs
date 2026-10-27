//! The four per-hour budgets (query, `@`, auto chatter, direct chat).
//!
//! One struct because the arithmetic is identical and four copies would
//! drift apart.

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
