//! Bilibili room transport and its independent account binding.
//!
//! Conversation generation lives in `notify::bilibili`; stream ownership and
//! QQ assistant ownership keep their existing authority and failover rules.

pub(crate) const PROTOCOL_VERSION: u8 = 5;

pub(crate) mod account;
pub(crate) mod events;
pub(crate) mod notices;
pub(crate) mod policy;
pub(crate) mod sync;
pub(crate) mod text;
pub(crate) mod transport;
