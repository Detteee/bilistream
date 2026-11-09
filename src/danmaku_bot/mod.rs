//! Bilibili room transport and its independent account binding.
//!
//! Conversation generation lives in `notify::bilibili`; stream ownership and
//! QQ assistant ownership keep their existing authority and failover rules.

pub(crate) const PROTOCOL_VERSION: u8 = 4;
pub(crate) const SUPPORTED_PROTOCOL_VERSION: u8 = 5;

pub(crate) fn protocol_version(store: &crate::storage::Store) -> std::io::Result<u8> {
    crate::notify::bot_profile::published_schema(store).map(protocol_for_profile)
}

pub(crate) fn runtime_protocol_version() -> u8 {
    protocol_for_profile(crate::notify::bot_profile::runtime_schema())
}

pub(crate) fn protocol_for_profile(schema: u8) -> u8 {
    if schema >= crate::notify::bot_profile::LIFECYCLE_SCHEMA {
        SUPPORTED_PROTOCOL_VERSION
    } else {
        PROTOCOL_VERSION
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn character_reader_keeps_existing_lifecycle_bili_protocol() {
        assert_eq!(super::protocol_for_profile(3), 4);
        assert_eq!(super::protocol_for_profile(4), 5);
        assert_eq!(super::protocol_for_profile(5), 5);
        assert_eq!(super::protocol_for_profile(6), 5);
    }
}

pub(crate) mod account;
pub(crate) mod events;
pub(crate) mod notices;
pub(crate) mod policy;
pub(crate) mod sync;
pub(crate) mod text;
pub(crate) mod transport;
