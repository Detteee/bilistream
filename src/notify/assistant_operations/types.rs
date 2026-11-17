use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationKey {
    pub epoch: u64,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryVersion {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OperationResult {
    Entries {
        entries: Vec<EntryVersion>,
    },
    HistoryCleared {
        through_sequence: Option<u64>,
        removed_count: u64,
    },
    Reviewed {
        change_id: String,
    },
    Publication {
        document_id: String,
        revision: u64,
        body_sha256: String,
        block_ids: Vec<String>,
    },
    PluginChanged {
        plugin_id: String,
        revision: u64,
        generation: u64,
        affected_count: u64,
        outcome_digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        import: Option<Box<crate::notify::assistant_plugins::PluginImportReceipt>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationReceipt {
    pub epoch: u64,
    pub operation_id: String,
    pub request_digest: String,
    pub operation_kind: String,
    pub at: u64,
    pub result: OperationResult,
}
