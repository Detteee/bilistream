//! The installed schema-3 input types used only during the one-time transition.
//! This module has no content writers, query API, activation or replication path.
//! Domain converters validate bounded source envelopes and retained records before
//! applying them; these types preserve the exact predecessor field meanings.
use crate::notify::assistant_operations::hash_json;
use crate::notify::scope::{Audience, Origin};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Source {
    Message {
        origin: Origin,
        generation: u64,
        message_id: String,
        speaker_key: Option<String>,
    },
    Web {
        url: String,
        query: String,
        provider: String,
        page: bool,
    },
    Runtime {
        reference: String,
        subject: String,
    },
    Stream {
        platform: String,
        stream_id: String,
        title_revision: String,
    },
    Knowledge {
        entry_id: String,
        revision: u64,
    },
    Projection {
        reviewed: bool,
        sources: Vec<String>,
        subject: String,
        category: String,
        claim: String,
    },
    Administrator {
        principal: String,
        operation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub id: String,
    pub source: Source,
    pub audience: Audience,
    pub public_topic: bool,
    pub observed_at: u64,
    pub occurred_at: Option<u64>,
    pub excerpt: String,
}

impl Evidence {
    pub(crate) fn source_id(&self) -> String {
        let mut source = self.source.clone();
        if let Source::Message { speaker_key, .. } = &mut source {
            *speaker_key = None;
        }
        format!("ls_{}", hash_json(&source))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Knowledge,
    Glossary,
    Episode,
    MemberNote,
    Style,
    CharacterAssociation,
    CharacterProfile,
    AdminRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Observed,
    UserConfirmed,
    PublicSource,
    Candidate,
    Disabled,
    Retracted,
}

impl Status {
    pub(crate) fn usable(self) -> bool {
        matches!(
            self,
            Self::Observed | Self::UserConfirmed | Self::PublicSource
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Author {
    Learning,
    Operator,
    Administrator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Value {
    pub kind: Kind,
    pub topic: String,
    pub predicate: String,
    pub text: String,
    pub context: String,
    pub audience: Audience,
    pub status: Status,
    pub evidence_ids: Vec<String>,
    pub valid_from: Option<u64>,
    pub expires_at: Option<u64>,
}

impl Value {
    pub(crate) fn identity(&self) -> String {
        format!(
            "le_{}",
            hash_json(&(self.kind, &self.topic, &self.predicate, &self.audience))
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub id: String,
    pub revision: u64,
    pub change_id: String,
    pub batch_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RevertField {
    Text,
    Context,
    Status,
    ValidFrom,
    ExpiresAt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub id: String,
    pub target_id: String,
    pub batch_id: String,
    pub at: u64,
    pub author: Author,
    pub before: Option<Entry>,
    pub after: Entry,
    pub reverts: Option<String>,
    pub reviewed_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revert_fields: Vec<RevertField>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetiredEntry {
    pub entry_id: String,
    pub identity_digest: String,
    pub retired_revision: u64,
    pub retirement_epoch: u64,
    pub retired_at: u64,
    pub blocked_leaves: Vec<String>,
    pub source_cut_complete: bool,
    pub reopened_revision: Option<u64>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Build the installed schema only for isolated conversion fixtures. Fresh runtime
/// databases do not create predecessor tables or accept predecessor writes.
#[cfg(test)]
pub(crate) fn initialize_fixture(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS learning_records (
        id TEXT PRIMARY KEY, kind TEXT NOT NULL, target TEXT NOT NULL, topic TEXT NOT NULL,
        audience TEXT NOT NULL, status TEXT NOT NULL, updated_at INTEGER NOT NULL,
        bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
    ); CREATE VIRTUAL TABLE IF NOT EXISTS learning_fts USING fts5(text,entry_id UNINDEXED,tokenize='trigram');")
}

/// Reproduce the installed corpus digest only while reviewing and converting its
/// rows. Current replication never includes this inventory.
pub(crate) fn receipt_in(conn: &rusqlite::Connection) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut statement = conn.prepare("SELECT doc_id,digest FROM knowledge_digests UNION ALL SELECT id,digest FROM learning_records UNION ALL SELECT id,digest FROM plugin_inventory UNION ALL SELECT id,digest FROM assistant_operation_inventory UNION ALL SELECT id,digest FROM assistant_rule_inventory UNION ALL SELECT id,digest FROM learned_inventory UNION ALL SELECT id,digest FROM publication_inventory UNION ALL SELECT id,digest FROM character_inventory UNION ALL SELECT id,digest FROM learning_run_inventory ORDER BY 1").map_err(std::io::Error::other)?;
    let mut rows = statement.query([]).map_err(std::io::Error::other)?;
    let mut digest = Sha256::new();
    digest.update(b"bilistream/knowledge/corpus/v1\0");
    while let Some(row) = rows.next().map_err(std::io::Error::other)? {
        let id: String = row.get(0).map_err(std::io::Error::other)?;
        let hash: String = row.get(1).map_err(std::io::Error::other)?;
        digest.update((id.len() as u64).to_be_bytes());
        digest.update(id.as_bytes());
        digest.update(hash.as_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}
