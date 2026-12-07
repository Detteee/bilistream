use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Rejection {
    Shape,
    Sources,
    Quote,
    MissingContext,
    NoNewEvidence,
    Alias,
    Replacement,
    Expiry,
    InvalidProposal,
    DocAuthority,
    SourceWindowEmpty,
    SourceWindowKind,
    SourceWindowBinding,
    SourceWindowInvalid,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LookupOutcome {
    #[default]
    NotRequested,
    InvalidRequest,
    OutputFull,
    Disabled,
    Unauthorized,
    Budget,
    Unavailable,
    SearchFailed,
    NoEvidence,
    NoDefinition,
    ModelFailed,
    InvalidDefinition,
    Proposed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StorageSkip {
    Existing,
    Duplicate,
    Denied,
    Expired,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Diagnostics {
    pub candidates: u8,
    pub validated: u8,
    pub rejected: BTreeMap<Rejection, u8>,
    pub lookup: LookupOutcome,
    pub skipped: BTreeMap<StorageSkip, u8>,
    pub proposed: u8,
}

impl Diagnostics {
    pub(super) fn rejected_count(&self) -> u16 {
        self.rejected.values().map(|count| u16::from(*count)).sum()
    }

    pub(super) fn write_candidates(&self) -> u16 {
        u16::from(self.validated) + u16::from(self.lookup == LookupOutcome::Proposed)
    }

    pub(super) fn valid_extraction(&self) -> bool {
        self.candidates <= 8
            && self.rejected.values().all(|count| *count > 0)
            && self.rejected_count() + u16::from(self.validated) == u16::from(self.candidates)
            && self.write_candidates() <= 8
    }

    pub(super) fn valid(&self) -> bool {
        self.valid_extraction()
            && self.skipped.values().all(|count| *count > 0)
            && self
                .skipped
                .values()
                .map(|count| u16::from(*count))
                .sum::<u16>()
                + u16::from(self.proposed)
                == self.write_candidates()
    }
}
