//! The one gate every reply passes through before QQ is asked to carry it.
//!
//! Three rules come from QQ's passive-reply model, not from taste:
//!
//! 1. One inbound message lends at most four passive replies — four in a group
//!    within five minutes, four in private chat within thirty minutes.
//! 2. While a cooldown is running nothing is sent at all: a 429 or one of the
//!    platform's busy codes means the next call makes the next wait longer.
//! 3. Past the passive window a message can only go out as an *active* push,
//!    and those are capped per day.
//!
//! Keeping this in one place is what stops the group, the auto-chat and the
//! admin chat from each inventing their own idea of "one more is fine".

use std::collections::{HashMap, VecDeque};

/// How many passive replies one inbound message may carry.
///
/// QQ documents five for a group and four for private chat; four is the number
/// both windows honour, so the same budget is used everywhere.
pub(crate) const PASSIVE_MAX: u32 = 4;

/// The group passive window, in seconds.
pub(crate) const PASSIVE_WINDOW_GROUP: u64 = 300;

/// The private-chat passive window, in seconds.
///
/// QQ allows an hour to answer a private message, which is also the window the
/// notification ledger quotes to the admin in its 额度 reply.
pub(crate) const PASSIVE_WINDOW_C2C: u64 = 3600;

/// How many recent inbound messages a chat keeps as reply candidates.
pub(crate) const TARGET_CACHE: usize = 10;

/// Active pushes per chat per day.
///
/// This is a local guard, not a platform figure: it exists so a reply loop
/// cannot turn into an unsolicited broadcast while nobody is watching.
pub(crate) const ACTIVE_DAILY_MAX: u32 = 200;

/// How long a cooldown lasts when QQ gives no hint.
pub(crate) const COOLDOWN_DEFAULT: u64 = 60;

/// A cooldown longer than this is treated as this long: past an hour the
/// settings, not the clock, are the likely problem.
pub(crate) const COOLDOWN_MAX: u64 = 3600;

const DAY: u64 = 86_400;

/// Busy / throttled answers that mean "stop for a while", not "try the other
/// delivery mode". Codes come from the platform's public error list.
const COOLDOWN_CODES: &[i64] = &[
    100001, 40034100, 20028, 304045, 304049, 304050, 304052, 503004, 610013, 620006, 1100100,
    1100308,
];

/// Which passive window a chat uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Chat {
    Group,
    C2c,
}

impl Chat {
    fn window(self) -> u64 {
        match self {
            Chat::Group => PASSIVE_WINDOW_GROUP,
            Chat::C2c => PASSIVE_WINDOW_C2C,
        }
    }
}

/// One inbound message that can still lend a passive reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) msg_id: String,
    pub(crate) at: u64,
    pub(crate) used: u32,
}

impl Target {
    fn usable(&self, now: u64, window: u64) -> bool {
        !self.msg_id.is_empty() && self.used < PASSIVE_MAX && now.saturating_sub(self.at) < window
    }
}

/// Permission to send once: which inbound message this answers, and which
/// reply number inside that window it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub(crate) msg_id: String,
    pub(crate) seq: u32,
}

/// What one reply is allowed to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Answer this inbound message, as its `seq`-th passive reply.
    Passive(Ticket),
    /// No passive window is left: push without answering anything.
    Active,
}

/// Why a send was not allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Denied {
    /// Nothing may be sent for `wait` more seconds.
    Cooldown { wait: u64 },
    /// The passive replies of every candidate are spent.
    Quota,
    /// No candidate is still inside its window.
    Window,
}

#[derive(Default)]
pub(crate) struct Gate {
    cooldown_until: u64,
    day: u64,
    /// Chat key → active pushes sent today.
    active: HashMap<String, u32>,
    /// (chat, chat key) → recent inbound messages, newest first.
    targets: HashMap<(Chat, String), VecDeque<Target>>,
}

impl Gate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Passive tickets never cross an owner boundary, including tickets held
    /// locally from a previous period of ownership.
    pub(crate) fn retire_targets(&mut self) {
        self.targets.clear();
    }

    pub(crate) fn control(
        &self,
        roster: &crate::notify::groups::Roster,
        now: u64,
    ) -> crate::notify::bot_control::Outbound {
        let active = if self.day == now / DAY {
            roster
                .groups
                .iter()
                .filter_map(|group| {
                    self.active
                        .get(&group.openid)
                        .map(|used| (group.local_id, *used))
                })
                .collect()
        } else {
            Default::default()
        };
        crate::notify::bot_control::Outbound {
            cooldown_until: self.cooldown_until,
            day: now / DAY,
            active,
        }
    }

    pub(crate) fn restore_control(
        &mut self,
        control: &crate::notify::bot_control::Outbound,
        roster: &crate::notify::groups::Roster,
        now: u64,
    ) {
        self.cooldown_until = self.cooldown_until.max(control.cooldown_until);
        self.roll_day(now);
        if control.day == self.day {
            for group in &roster.groups {
                if let Some(used) = control.active.get(&group.local_id) {
                    self.active
                        .entry(group.openid.clone())
                        .and_modify(|held| *held = (*held).max(*used))
                        .or_insert(*used);
                }
            }
        }
    }

    /// Remember that `msg_id` arrived, so it can lend a passive reply later.
    ///
    /// Re-recording the same id keeps the first arrival time: a duplicate
    /// frame must not restart someone else's window.
    pub(crate) fn record(&mut self, now: u64, chat: Chat, session: &str, msg_id: &str) {
        if msg_id.is_empty() {
            return;
        }
        let pool = self.targets.entry((chat, session.to_string())).or_default();
        if pool.iter().any(|target| target.msg_id == msg_id) {
            return;
        }
        pool.push_front(Target {
            msg_id: msg_id.to_string(),
            at: now,
            used: 0,
        });
        pool.truncate(TARGET_CACHE);
    }

    /// Seconds left on the cooldown, if one is running.
    pub(crate) fn cooldown(&self, now: u64) -> Option<u64> {
        (self.cooldown_until > now).then(|| self.cooldown_until - now)
    }

    /// The window of the message actually chosen by admission, including time
    /// already spent in the participation/judge path. Reading it spends nothing.
    pub(crate) fn remaining_window(
        &self,
        now: u64,
        chat: Chat,
        session: &str,
        ticket: &Ticket,
    ) -> u64 {
        self.targets
            .get(&(chat, session.to_string()))
            .and_then(|targets| targets.iter().find(|target| target.msg_id == ticket.msg_id))
            .map_or(0, |target| {
                chat.window().saturating_sub(now.saturating_sub(target.at))
            })
    }

    /// Ask to answer passively.
    ///
    /// `explicit` is the message the caller meant to answer; when it cannot
    /// lend a reply any more the pool is searched newest-first, because a
    /// slightly older message still inside its window is a better answer than
    /// dropping the reply entirely.
    pub(crate) fn admit_passive(
        &mut self,
        now: u64,
        chat: Chat,
        session: &str,
        explicit: Option<&str>,
    ) -> Result<Ticket, Denied> {
        if let Some(wait) = self.cooldown(now) {
            return Err(Denied::Cooldown { wait });
        }
        let window = chat.window();
        let Some(pool) = self.targets.get_mut(&(chat, session.to_string())) else {
            return Err(Denied::Window);
        };
        let pick = explicit
            .and_then(|id| {
                pool.iter()
                    .position(|target| target.msg_id == id && target.usable(now, window))
            })
            .or_else(|| pool.iter().position(|target| target.usable(now, window)));
        match pick {
            Some(index) => {
                let target = &mut pool[index];
                target.used += 1;
                Ok(Ticket {
                    msg_id: target.msg_id.clone(),
                    seq: target.used,
                })
            }
            None if pool.iter().any(|target| target.used >= PASSIVE_MAX) => Err(Denied::Quota),
            None => Err(Denied::Window),
        }
    }

    /// Ask to send an active push (no passive window to spend).
    pub(crate) fn admit_active(&mut self, now: u64, session: &str) -> Result<(), Denied> {
        if let Some(wait) = self.cooldown(now) {
            return Err(Denied::Cooldown { wait });
        }
        self.roll_day(now);
        let sent = self.active.entry(session.to_string()).or_default();
        if *sent >= ACTIVE_DAILY_MAX {
            return Err(Denied::Quota);
        }
        *sent += 1;
        Ok(())
    }

    /// Report what a send produced, so a throttled platform can slow us down.
    ///
    /// `retry_after` is the value the caller read from the response header, if
    /// the transport exposed one. QQ's own figure wins when present; otherwise
    /// the platform was busy for reasons it did not explain and
    /// [`COOLDOWN_DEFAULT`] is used.
    pub(crate) fn observe(
        &mut self,
        now: u64,
        code: Option<i64>,
        http: u16,
        retry_after: Option<u64>,
    ) {
        let throttled = http == 429 || code.is_some_and(|code| COOLDOWN_CODES.contains(&code));
        if !throttled {
            return;
        }
        let wait = retry_after
            .filter(|wait| *wait > 0)
            .unwrap_or(COOLDOWN_DEFAULT)
            .min(COOLDOWN_MAX);
        self.cooldown_until = self.cooldown_until.max(now + wait);
    }

    fn roll_day(&mut self, now: u64) {
        let day = now / DAY;
        if day != self.day {
            self.day = day;
            self.active.clear();
        }
    }
}

#[cfg(test)]
#[path = "outbound_tests.rs"]
mod tests;
