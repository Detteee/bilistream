mod storage;
pub(crate) use storage::debug;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::knowledge;

pub(crate) use storage::catalogue::{catalogue, entry_detail, CataloguePage, CatalogueQuery, EntryDetail};
pub(crate) use storage::history::{
    change_contexts, clear_history, clear_preview, history_page, revert_managed, review_managed, ChangeContext, ClearRequest,
    HistoryPage, HistoryQuery, RevertRequest, ReviewRequest,
};
pub(crate) use storage::lifecycle::{
    activate_in, audit_snapshot, edit_entry, ensure_operation_capacity, entry_eligible_in,
    entry_in, entry_sources_in, lifecycle_baseline, lifecycle_state, lifecycle_state_in,
    operation_begin_in, operation_finish_in, operation_receipt, publication_in,
    publication_origin_in, publications_in, remove_publication_in, retirement_epoch,
    save_publication_in, validate_audit, validate_lifecycle_transition, ClearReceipt, EditRequest,
    LifecycleState, OperationKey, OperationReceipt, OperationResult, RetiredEntry, EntryVersion,
    initialize_characters_in, initialize_plugins_in,
};
pub(crate) use storage::record_usage;
pub(crate) use storage::{finish_unapplied_with_debug, finish_usage_with_debug};
pub(crate) use storage::retirement::{
    delete_entries, delete_preview, merge_entries, DeleteRequest, MergeRequest, Target, retire_character_in,
};
pub(crate) use storage::{
    apply_deletion, clear_head, compact_guarded, context_stamp,
    context_stamp_without_character_inventory, domain_entries, evidence,
    filter_current_sources, memory_entries, revert_fields_guarded, source_leaves,
    validate_clear_heads, validate_deletion, RevertField,
};
pub(crate) use storage::{
    batch, batches, behavior_index, changes, close_workflow, commit_guarded, comparison_candidates,
    entry, export_public, finish_usage, freeze_guarded, generation, kind_entries,
    mark_reviewed_guarded, pending, recall, recall_kinds, reserve_attempt_guarded, retained_batches,
    revert_guarded, revert_preview, rules, update_guarded, update_managed_guarded, AttemptKind,
    update_typed_in,
};
#[cfg(test)]
pub(crate) use storage::{
    commit, finish_unapplied, freeze, list, reject_source, reserve_attempt, revert, revoke_domain, update,
};
pub(crate) use storage::{initialize, restore, validate_replica};
pub(crate) use storage::{plugin_record_in, plugin_records_in, plugin_sources_in, save_plugin_in, remove_plugin_sources_in};

pub(crate) const MAX_ENTRIES: usize = 4096;
pub(crate) const MAX_CONTENT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TOPIC_ENTRIES: usize = 256;
pub(crate) const MAX_EVIDENCE: usize = 8192;
pub(crate) const MAX_EVIDENCE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_CHANGES: usize = 2000;
pub(crate) const MAX_CHANGE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TARGET_CHANGES: usize = 20;
pub(crate) const MAX_BATCHES: usize = 2;
pub(crate) const MAX_BATCH_BYTES: usize = 32 * 1024;
pub(crate) const BATCH_LIFETIME: u64 = 24 * 60 * 60;
const MAX_ENTRY_BYTES: usize = 8192;
const MAX_REFERENCES: usize = 8;
const MAX_BATCH_CHANGES: usize = 8;
const MAX_BATCH_EVIDENCE: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Domain {
    QqGroup { local_id: u32, binding: String },
    BiliRoom { room_id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Origin {
    QqGroup { local_id: u32, binding: String },
    BiliRoom { room_id: u64, binding: String },
    Direct { binding: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Audience {
    Global,
    Community {
        domain: Domain,
    },
    Member {
        domain: Domain,
        origin: Origin,
        key: String,
    },
    Conversation {
        origin: Origin,
    },
}

impl Audience {
    pub(crate) fn permits(&self, requested: &Audience) -> bool {
        self == requested
            || matches!(self, Self::Global)
            || matches!((self, requested),
                (Self::Community { domain }, Self::Member { domain: other, .. }) if domain == other)
    }

    pub(crate) fn domain(&self) -> Option<&Domain> {
        match self {
            Self::Community { domain } | Self::Member { domain, .. } => Some(domain),
            _ => None,
        }
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub target_id: Option<String>,
    pub expected_revision: u64,
    pub before: Option<Entry>,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Guard {
    pub domain: Domain,
    pub deletion_generation: u64,
    pub memory_generation: u64,
    pub source: Origin,
    pub link_generation: u64,
    pub permission_generation: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub retirement_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DeleteSelection {
    Domain,
    Origin {
        origin: Origin,
    },
    Entries {
        targets: Vec<String>,
        sources: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deletion {
    pub id: String,
    pub domain: Domain,
    pub memory_generation: u64,
    pub at: u64,
    pub selection: DeleteSelection,
    pub previous_head: Option<ClearHead>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClearHead {
    pub domain: Domain,
    pub memory_generation: u64,
    pub deletion_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Usage {
    pub model_attempts: u32,
    pub search_requests: u32,
    pub page_requests: u32,
    pub cache_hits: u32,
    pub received: u32,
    pub retained: u32,
    pub processed: u32,
    pub lost: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchDraft {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_batch_id: Option<String>,
    pub captured_at: u64,
    pub guard: Guard,
    pub cursor: u64,
    pub evidence: Vec<Evidence>,
    pub candidates: Vec<Candidate>,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StepResult {
    Pending,
    Applied { revision: u64 },
    Unchanged { revision: u64 },
    Conflict { current_revision: u64 },
    Rejected { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Batch {
    pub draft: BatchDraft,
    pub revision: u64,
    pub results: Vec<StepResult>,
    pub finished_at: Option<u64>,
    pub usage: Usage,
    pub usage_complete: bool,
}

impl Batch {
    pub(crate) fn unfinished(&self) -> bool {
        !self.complete()
            || (!self.usage_complete
                && self.draft.evidence.iter().any(|evidence| {
                    matches!(
                        evidence.source,
                        Source::Projection {
                            reviewed: false,
                            ..
                        }
                    )
                }))
    }
    pub(crate) fn complete(&self) -> bool {
        self.results
            .iter()
            .all(|step| !matches!(step, StepResult::Pending))
    }

    pub(crate) fn change_id(&self, index: usize) -> String {
        format!("lc_{}", hash_json(&(&self.draft.id, index)))
    }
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

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ChangeView {
    pub change: Change,
    pub evidence: Vec<Evidence>,
    pub current: Option<Entry>,
    pub can_revert: bool,
    pub reversible_fields: Vec<RevertField>,
    pub conflicting_fields: Vec<RevertField>,
}

#[derive(Debug)]
pub(crate) enum Error {
    Knowledge(knowledge::Error),
    Invalid(&'static str),
    Capacity(&'static str),
    NotFound,
    Conflict(u64),
    Revoked,
    Expired,
    LifecycleInactive,
    OperationEpochChanged,
    ReceiptExpired,
    OperationReused,
    HistoryPruned,
    CatalogueChanged,
    ImpactChanged,
}

impl Error {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Knowledge(error) => error.code(),
            Self::Invalid(_) => "learning_invalid",
            Self::Capacity(_) => "learning_capacity",
            Self::NotFound => "learning_not_found",
            Self::Conflict(_) => "revision_conflict",
            Self::Revoked => "learning_revoked",
            Self::Expired => "learning_expired",
            Self::LifecycleInactive => "learning_lifecycle_inactive",
            Self::OperationEpochChanged => "operation_epoch_changed",
            Self::ReceiptExpired => "receipt_expired",
            Self::OperationReused => "operation_reused",
            Self::HistoryPruned => "history_pruned",
            Self::CatalogueChanged => "catalogue_changed",
            Self::ImpactChanged => "impact_changed",
        }
    }
}

impl From<knowledge::Error> for Error {
    fn from(value: knowledge::Error) -> Self {
        match value {
            knowledge::Error::Revoked => Self::Revoked,
            value => Self::Knowledge(value),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Knowledge(knowledge::Error::Db(value))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Knowledge(error) => write!(formatter, "{error}"),
            Self::Invalid(reason) => write!(formatter, "学习内容无效：{reason}"),
            Self::Capacity(reason) => write!(formatter, "学习容量已满：{reason}"),
            Self::NotFound => write!(formatter, "学习条目或可恢复修订不存在"),
            Self::Conflict(_) => write!(formatter, "学习条目已变更，请重新读取后操作"),
            Self::Revoked => write!(formatter, "来源、记忆绑定或授权已改变"),
            Self::Expired => write!(formatter, "学习批次已过期"),
            Self::LifecycleInactive => write!(formatter, "内容管理新版本尚未完成集群激活"),
            Self::OperationEpochChanged => {
                write!(formatter, "操作凭据已更新，请读取核对后重新操作")
            }
            Self::ReceiptExpired => write!(
                formatter,
                "原操作回执已回收，请核对当前内容；不能据此判断未提交"
            ),
            Self::OperationReused => write!(formatter, "此操作标识已用于不同内容"),
            Self::HistoryPruned => write!(formatter, "该次变更记录已清理，当前内容仍可管理"),
            Self::CatalogueChanged => write!(formatter, "内容目录已变化，请保留草稿并刷新列表"),
            Self::ImpactChanged => write!(formatter, "关联内容已变化，请重新核对影响"),
        }
    }
}

impl std::error::Error for Error {}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub(crate) fn batch_id(guard: &Guard, cursor: u64, source_ids: &[String]) -> String {
    format!("lb_{}", hash_json(&(guard, cursor, source_ids)))
}

pub(crate) fn public_review_batch_id(local: &str) -> String {
    format!("lb_{}", hash_json(&(local, "public_review")))
}

pub(crate) fn hash_json(value: &(impl Serialize + ?Sized)) -> String {
    let bytes = serde_json::to_vec(value).expect("learning types serialize to JSON");
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn valid_domain(domain: &Domain) -> bool {
    match domain {
        Domain::QqGroup { local_id, binding } => {
            *local_id > 0 && knowledge::replication::valid_receipt(binding)
        }
        Domain::BiliRoom { room_id } => *room_id > 0,
    }
}

fn valid_origin(origin: &Origin) -> bool {
    match origin {
        Origin::QqGroup { local_id, binding } => {
            *local_id > 0 && knowledge::replication::valid_receipt(binding)
        }
        Origin::BiliRoom { room_id, binding } => *room_id > 0 && valid_id(binding),
        Origin::Direct { binding } => valid_id(binding),
    }
}

fn valid_audience(audience: &Audience) -> bool {
    match audience {
        Audience::Global => true,
        Audience::Community { domain } => valid_domain(domain),
        Audience::Member {
            domain,
            origin,
            key,
        } => valid_domain(domain) && valid_origin(origin) && valid_id(key),
        Audience::Conversation { origin } => valid_origin(origin),
    }
}

fn validate_evidence(evidence: &Evidence) -> Result<(), Error> {
    if !valid_id(&evidence.id)
        || !valid_audience(&evidence.audience)
        || evidence.observed_at == 0
        || evidence.observed_at > i64::MAX as u64
        || evidence.occurred_at.is_some_and(|at| at > i64::MAX as u64)
        || evidence.excerpt.trim().is_empty()
        || evidence.excerpt.len() > 1600
        || evidence.excerpt.chars().count() > 400
        || (evidence.public_topic
            && matches!(
                evidence.audience,
                Audience::Member { .. }
                    | Audience::Conversation {
                        origin: Origin::Direct { .. }
                    }
            ))
    {
        return Err(Error::Invalid("evidence"));
    }
    let valid_source = match &evidence.source {
        Source::Message {
            origin,
            generation,
            message_id,
            speaker_key,
        } => {
            valid_origin(origin)
                && *generation > 0
                && !message_id.trim().is_empty()
                && message_id.len() <= 256
                && speaker_key.as_ref().is_none_or(|key| valid_id(key))
                && !matches!(origin, Origin::Direct { .. })
        }
        Source::Web {
            url,
            query,
            provider,
            ..
        } => {
            url.len() <= 2048
                && query.len() <= 256
                && valid_id(provider)
                && reqwest::Url::parse(url).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
                && evidence.public_topic
                && evidence.audience == Audience::Global
        }
        Source::Runtime { reference, subject } => {
            !reference.trim().is_empty()
                && reference.len() <= 256
                && !reference.chars().any(char::is_control)
                && valid_id(subject)
        }
        Source::Stream {
            platform,
            stream_id,
            title_revision,
        } => {
            valid_id(platform)
                && valid_id(stream_id)
                && knowledge::replication::valid_receipt(title_revision)
        }
        Source::Knowledge { entry_id, revision } => valid_id(entry_id) && *revision > 0,
        Source::Projection {
            sources,
            subject,
            category,
            claim,
            ..
        } => {
            !sources.is_empty()
                && sources.len() <= 8
                && sources.iter().all(|id| valid_id(id))
                && BTreeSet::from_iter(sources.iter()).len() == sources.len()
                && !subject.trim().is_empty()
                && subject.len() <= 256
                && matches!(
                    category.as_str(),
                    "public_person" | "character" | "game" | "term" | "runtime" | "style"
                )
                && claim.len() == 64
                && claim.bytes().all(|byte| byte.is_ascii_hexdigit())
        }
        Source::Administrator {
            principal,
            operation_id,
        } => valid_id(principal) && valid_id(operation_id),
    };
    if !valid_source {
        return Err(Error::Invalid("source"));
    }
    Ok(())
}

pub(crate) fn validate_value(value: &Value) -> Result<(), Error> {
    if value.topic.trim().is_empty()
        || value.topic.len() > 256
        || value.predicate.trim().is_empty()
        || value.predicate.len() > 192
        || value.text.trim().is_empty()
        || value.text.len() > MAX_ENTRY_BYTES
        || (value.kind == Kind::MemberNote
            && value.text.chars().count() > super::memory::MEMBER_FACTS_CHARS)
        || value.context.len() > 1024
        || !valid_audience(&value.audience)
        || value.evidence_ids.is_empty()
        || value.evidence_ids.len() > MAX_REFERENCES
        || value.evidence_ids.iter().any(|id| !valid_id(id))
        || value.evidence_ids.iter().collect::<BTreeSet<_>>().len() != value.evidence_ids.len()
        || value.valid_from.is_some_and(|at| at > i64::MAX as u64)
        || value.expires_at.is_some_and(|at| {
            at > i64::MAX as u64 || value.valid_from.is_some_and(|start| at <= start)
        })
    {
        return Err(Error::Invalid("entry"));
    }
    if matches!(value.kind, Kind::Episode) && !matches!(value.audience, Audience::Community { .. })
        || matches!(value.kind, Kind::MemberNote)
            && !matches!(value.audience, Audience::Member { .. })
        || matches!(value.kind, Kind::AdminRule)
            && matches!(value.audience, Audience::Community { .. })
    {
        return Err(Error::Invalid("entry_audience"));
    }
    if value.predicate == super::expression::PREDICATE
        && (value.kind != Kind::Style
            || !matches!(value.audience, Audience::Conversation { .. })
            || super::expression::parse(&value.text).is_none())
    {
        return Err(Error::Invalid("expression_sample"));
    }
    if value.kind == Kind::CharacterProfile {
        super::characters::profiles::validate_value(value)?;
    }
    Ok(())
}
