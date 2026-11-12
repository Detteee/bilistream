use super::test_support::{
    artwork_fixture, design, execute, initialized, install_character, key,
    plugin_package as package, saved_artwork, saved_design, set_plugin_enabled, transfer,
};
use super::*;
use crate::notify::llm::{characters::profiles, knowledge, learning};
use crate::notify::{bot_profile, store, test_support::TestStore};
use std::collections::BTreeMap;

mod registry;
mod replication;
mod resources;
mod uninstall;
