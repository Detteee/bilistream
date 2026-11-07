//! Room-specific preferences; shared model/persona/source bodies stay in notify.
use crate::notify::config::{AssistantMode, KnowledgeSource, Talk};
use crate::storage::{Document, Store};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

pub(crate) const RECORD: &str = "bilibili-bot-policy-v1";
const MAX_DOCS: usize = 128;
const SCHEMA: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryLink {
    pub room_id: u64,
    pub group_local_id: u32,
    pub group_binding: String,
}

impl MemoryLink {
    fn validate(&self) -> io::Result<()> {
        if self.room_id == 0
            || self.group_local_id == 0
            || self.group_binding.len() != 64
            || !self
                .group_binding
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "关联群记忆的稳定身份无效",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub mode: Option<AssistantMode>,
    pub memory_link: Option<MemoryLink>,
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
            mode: None,
            memory_link: None,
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
    pub(crate) fn effective_mode(&self) -> AssistantMode {
        self.mode.unwrap_or(if self.enabled {
            AssistantMode::Participate
        } else {
            AssistantMode::Off
        })
    }

    pub(crate) fn learning_enabled(&self) -> bool {
        self.effective_mode().learning_enabled()
    }

    pub(crate) fn chat_enabled(&self) -> bool {
        self.effective_mode().chat_enabled()
    }

    fn canonicalized(mut self) -> Self {
        self.mode = Some(self.effective_mode());
        self.enabled = self.chat_enabled();
        self
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        if let Some(link) = &self.memory_link {
            link.validate()?;
        }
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

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Record {
    pub schema: u8,
    pub stamp: super::sync::Stamp,
    pub memory_link_generation: u64,
    pub policy: Policy,
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<Deserializer: serde::Deserializer<'de>>(
        deserializer: Deserializer,
    ) -> Result<Self, Deserializer::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            schema: u8,
            stamp: super::sync::Stamp,
            memory_link_generation: u64,
            policy: serde_json::Value,
        }
        let wire = Wire::deserialize(deserializer)?;
        if wire.policy.get("mode").is_none() || wire.policy.get("memory_link").is_none() {
            return Err(serde::de::Error::custom("弹幕助手设置字段缺失"));
        }
        let record = Self {
            schema: wire.schema,
            stamp: wire.stamp,
            memory_link_generation: wire.memory_link_generation,
            policy: serde_json::from_value(wire.policy).map_err(serde::de::Error::custom)?,
        };
        record.validate().map_err(serde::de::Error::custom)?;
        Ok(record)
    }
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            stamp: super::sync::Stamp::default(),
            memory_link_generation: 0,
            policy: Policy::default().canonicalized(),
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.schema != SCHEMA
            || self.policy.mode.is_none()
            || self.policy.enabled != self.policy.chat_enabled()
            || (self.policy.memory_link.is_some() && self.memory_link_generation == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "弹幕助手设置版本无效",
            ));
        }
        self.policy.validate()
    }
}

pub(crate) fn parse(doc: Option<Document>) -> io::Result<(Record, u64)> {
    match doc {
        None => Ok((Record::default(), 0)),
        Some(doc) if doc.value.is_null() => Ok((Record::default(), doc.revision)),
        Some(doc) => {
            let record: Record = if doc.value.get("schema").is_some() {
                serde_json::from_value(doc.value)
            } else {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Legacy {
                    stamp: super::sync::Stamp,
                    policy: Policy,
                }
                if doc.value.get("memory_link_generation").is_some()
                    || doc.value["policy"].get("mode").is_some()
                    || doc.value["policy"].get("memory_link").is_some()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "弹幕助手设置版本混合",
                    ));
                }
                serde_json::from_value::<Legacy>(doc.value).map(|legacy| Record {
                    stamp: legacy.stamp,
                    policy: legacy.policy.canonicalized(),
                    ..Record::default()
                })
            }
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "弹幕助手设置不可用"))?;
            record.validate()?;
            Ok((record, doc.revision))
        }
    }
}

pub(crate) fn load(store: &Store) -> io::Result<(Policy, u64)> {
    parse(store.read(RECORD)?).map(|(r, revision)| (r.policy, revision))
}

pub(crate) fn migrate(store: &Store, guard: super::account::WriterGuard) -> io::Result<bool> {
    let document = store.read(RECORD)?;
    if document
        .as_ref()
        .is_none_or(|document| document.value.is_null() || document.value.get("schema").is_some())
    {
        parse(document)?;
        return Ok(false);
    }
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    store.transaction(move |transaction| {
        guard.check(transaction)?;
        let document = transaction.read(RECORD)?;
        if document.as_ref().is_none_or(|document| {
            document.value.is_null() || document.value.get("schema").is_some()
        }) {
            parse(document)?;
            return Ok(false);
        }
        let (mut record, _) = parse(document)?;
        record.stamp = record.stamp.next(&guard.node)?;
        transaction.write(
            RECORD,
            serde_json::to_value(record).map_err(io::Error::other)?,
        )?;
        Ok(true)
    })
}

pub(crate) fn export(document: Document) -> io::Result<Record> {
    parse(Some(document)).map(|(record, _)| record)
}

pub(crate) fn save(
    store: &Store,
    expected: u64,
    policy: Policy,
    guard: super::account::WriterGuard,
) -> io::Result<u64> {
    let policy = policy.canonicalized();
    policy.validate()?;
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    store.transaction(move |tx| {
        guard.check(tx)?;
        if (policy.learning_enabled() || policy.live_view || policy.memory_link.is_some())
            && !crate::cluster::danmaku_bot::takeover_ready(guard.config())
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "请先升级全部候选节点，再启用直播间聊天",
            ));
        }
        let (mut record, revision) = parse(tx.read(RECORD)?)?;
        super::account::check_revision(expected, revision)?;
        if record.policy.memory_link != policy.memory_link {
            if let Some(link) = &policy.memory_link {
                crate::notify::llm::memory_binding::validate_link_tx(tx, link, guard.config())?;
            }
            record.memory_link_generation = record
                .memory_link_generation
                .checked_add(1)
                .ok_or_else(|| io::Error::other("关联记忆版本已达上限"))?;
        }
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
    use crate::notify::test_support::TestStore;

    fn config() -> crate::config::Config {
        let mut config = crate::test_support::config("policy-test", 1);
        config.cluster.enabled = false;
        config.bililive.room = 77;
        config
    }

    #[test]
    fn silent_mode_is_persisted_without_legacy_chat_permission() {
        let temporary = TestStore::new("bili-learning-mode");
        let config = config();
        let revision = save(
            &temporary.1,
            0,
            Policy {
                mode: Some(AssistantMode::Learn),
                ..Policy::default()
            },
            super::super::account::WriterGuard::capture(&temporary.1, &config).unwrap(),
        )
        .unwrap();
        let (policy, loaded_revision) = load(&temporary.1).unwrap();
        assert_eq!(loaded_revision, revision);
        assert!(policy.learning_enabled());
        assert!(!policy.chat_enabled());
        assert!(!policy.enabled);
        let failed = save(
            &temporary.1,
            0,
            Policy::default(),
            super::super::account::WriterGuard::capture(&temporary.1, &config).unwrap(),
        )
        .unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(load(&temporary.1).unwrap().0, policy);
    }

    #[test]
    fn legacy_projection_is_read_only_then_writer_migration_happens_once() {
        for enabled in [false, true] {
            let temporary = TestStore::new("bili-policy-upgrade");
            let config = config();
            let legacy = serde_json::json!({
                "stamp":{"sequence":4,"writer":"old-active"},
                "policy":{"enabled":enabled,"talk":37}
            });
            let revision = temporary.1.write(RECORD, legacy.clone()).unwrap();
            let (policy, _) = load(&temporary.1).unwrap();
            assert_eq!(policy.learning_enabled(), enabled);
            assert_eq!(policy.chat_enabled(), enabled);
            assert_eq!(temporary.1.read(RECORD).unwrap().unwrap().value, legacy);
            let projected = super::super::sync::export(&temporary.1).unwrap();
            assert_eq!(projected.version, super::super::PROTOCOL_VERSION);
            let wire = serde_json::to_value(&projected).unwrap();
            let received: super::super::sync::Copy = serde_json::from_value(wire).unwrap();
            let copied = received.policy.unwrap();
            assert_eq!(copied.stamp.sequence, 4);
            assert!(copied.policy.memory_link.is_none());
            assert_eq!(copied.memory_link_generation, 0);
            assert_eq!(temporary.1.revision(RECORD).unwrap(), Some(revision));
            let refused = super::super::account::WriterGuard::capture(&temporary.1, &config)
                .unwrap()
                .with_admission(std::sync::Arc::new(|| false));
            assert_eq!(
                migrate(&temporary.1, refused).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(temporary.1.read(RECORD).unwrap().unwrap().value, legacy);
            assert!(migrate(
                &temporary.1,
                super::super::account::WriterGuard::capture(&temporary.1, &config).unwrap(),
            )
            .unwrap());
            let (converted, converted_revision) = parse(temporary.1.read(RECORD).unwrap()).unwrap();
            assert_eq!(converted.stamp.sequence, 5);
            assert_eq!(converted.policy, policy);
            assert!(!migrate(
                &temporary.1,
                super::super::account::WriterGuard::capture(&temporary.1, &config).unwrap(),
            )
            .unwrap());
            assert_eq!(
                temporary.1.revision(RECORD).unwrap(),
                Some(converted_revision)
            );
        }
    }

    #[test]
    fn strict_current_wire_rejects_missing_and_mixed_policy_fields() {
        let canonical = serde_json::to_value(Record::default()).unwrap();
        for field in ["schema", "memory_link_generation"] {
            let mut value = canonical.clone();
            value.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<Record>(value).is_err());
        }
        for field in ["mode", "memory_link"] {
            let mut value = canonical.clone();
            value["policy"].as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<Record>(value).is_err());
        }
        let temporary = TestStore::new("bili-policy-invalid");
        let mixed = serde_json::json!({
            "stamp":{"sequence":1,"writer":"old-active"},
            "policy":{"enabled":true,"mode":"learn"}
        });
        temporary.1.write(RECORD, mixed.clone()).unwrap();
        assert!(load(&temporary.1).is_err());
        assert!(super::super::sync::export(&temporary.1).is_err());
        assert_eq!(temporary.1.read(RECORD).unwrap().unwrap().value, mixed);
        let mut unknown = canonical;
        unknown["schema"] = serde_json::json!(99);
        assert!(serde_json::from_value::<Record>(unknown).is_err());
    }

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
