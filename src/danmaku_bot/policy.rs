//! Room-specific preferences; shared model/persona/source bodies stay in notify.
use crate::notify::config::{KnowledgeSource, Talk};
use crate::storage::{Document, Store};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

pub(crate) const RECORD: &str = "bilibili-bot-policy-v1";
const MAX_DOCS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Policy {
    pub enabled: bool,
    /// Retain sparse recent relay-cache frames; sampling never invokes a model.
    pub live_view: bool,
    pub talk: Talk,
    pub task_limit: Option<u32>,
    pub judge_limit: Option<u32>,
    pub episodic: bool,
    pub members: bool,
    pub knowledge_docs: BTreeMap<String, KnowledgeSource>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: false,
            live_view: false,
            talk: Talk::default(),
            task_limit: None,
            judge_limit: Some(60),
            episodic: true,
            members: true,
            knowledge_docs: BTreeMap::new(),
        }
    }
}

impl Policy {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if [self.task_limit, self.judge_limit]
            .into_iter()
            .flatten()
            .any(|n| !(1..=1200).contains(&n))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "模型调用上限需为 1–1200，或关闭上限",
            ));
        }
        if self.knowledge_docs.len() > MAX_DOCS
            || self.knowledge_docs.keys().any(|id| {
                id.is_empty()
                    || id.len() > 80
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "知识来源选择无效",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub stamp: super::sync::Stamp,
    pub policy: Policy,
}

pub(crate) fn parse(doc: Option<Document>) -> io::Result<(Record, u64)> {
    match doc {
        None => Ok((Record::default(), 0)),
        Some(doc) if doc.value.is_null() => Ok((Record::default(), doc.revision)),
        Some(doc) => {
            let record: Record = serde_json::from_value(doc.value)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "弹幕助手设置不可用"))?;
            record.policy.validate()?;
            Ok((record, doc.revision))
        }
    }
}

pub(crate) fn load(store: &Store) -> io::Result<(Policy, u64)> {
    parse(store.read(RECORD)?).map(|(r, revision)| (r.policy, revision))
}

pub(crate) fn save(
    store: &Store,
    expected: u64,
    policy: Policy,
    guard: super::account::WriterGuard,
) -> io::Result<u64> {
    policy.validate()?;
    store.transaction(move |tx| {
        guard.check(tx)?;
        if (policy.enabled || policy.live_view)
            && !crate::cluster::danmaku_bot::takeover_ready(guard.config())
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "请先升级全部候选节点，再启用直播间聊天",
            ));
        }
        let (mut record, revision) = parse(tx.read(RECORD)?)?;
        super::account::check_revision(expected, revision)?;
        record.stamp = record.stamp.next(&guard.node)?;
        record.policy = policy;
        tx.write(
            RECORD,
            serde_json::to_value(record).map_err(io::Error::other)?,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_do_not_expose_qq_sources_or_enable_ai() {
        let p = Policy::default();
        assert!(!p.enabled);
        assert!(!p.live_view);
        assert!(p.knowledge_docs.is_empty());
        assert_eq!(p.task_limit, None);
        assert_eq!(p.judge_limit, Some(60));
        assert!(serde_json::from_value::<Policy>(serde_json::json!({"talk":101})).is_err());
        assert!(Policy {
            task_limit: Some(0),
            ..p
        }
        .validate()
        .is_err());
    }

    #[test]
    fn existing_policy_keeps_viewing_off_and_roundtrip_preserves_explicit_opt_in() {
        let legacy: Policy = serde_json::from_value(serde_json::json!({"enabled":true,"talk":37})).unwrap();
        assert!(!legacy.live_view);
        let viewing = Policy { live_view:true, ..legacy };
        let serialized = serde_json::to_value(&viewing).unwrap();
        assert_eq!(serialized["live_view"],true);
        assert_eq!(serde_json::from_value::<Policy>(serialized).unwrap(),viewing);
    }
}
