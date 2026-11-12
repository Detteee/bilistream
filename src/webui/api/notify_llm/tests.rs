use super::*;
use crate::notify::test_support::TestStore;

// Keep the original test paths and private access while grouping cases by responsibility.
include!("tests/readback.rs");
include!("tests/decide.rs");
include!("tests/stickers.rs");
include!("tests/personas.rs");
include!("tests/providers.rs");
include!("tests/memory.rs");
