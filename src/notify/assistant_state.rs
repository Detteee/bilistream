use crate::notify::llm::{characters, knowledge, learner};
use crate::notify::{assistant_operations, assistant_plugins, bot_profile};
use crate::storage::Store;
use std::io;

pub(crate) fn validate_existing(store: &Store) -> io::Result<()> {
    if let Some(profile) = store.read(bot_profile::RECORD)? {
        if profile
            .value
            .get("schema")
            .and_then(serde_json::Value::as_u64)
            != Some(u64::from(bot_profile::SCHEMA))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "assistant_profile_unsupported",
            ));
        }
        bot_profile::parse_meta(Some(profile))?;
    }
    if let Some(checkpoint) = store.read("assistant-redesign-transition")? {
        if checkpoint
            .value
            .get("phase")
            .and_then(serde_json::Value::as_str)
            != Some("complete")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "assistant_conversion_incomplete",
            ));
        }
    }
    let conn = knowledge::initialize(store, false).map_err(domain)?;
    bot_profile::active_schema(store)?;
    store.retain_knowledge_connection(conn);
    Ok(())
}

pub(crate) fn initialize_fresh(store: &Store) -> io::Result<()> {
    let mut conn = knowledge::initialize(store, true).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(domain)?;
    let occupied: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM docs UNION ALL SELECT 1 FROM plugin_inventory UNION ALL SELECT 1 FROM assistant_rule_inventory UNION ALL SELECT 1 FROM learned_inventory UNION ALL SELECT 1 FROM assistant_operation_inventory UNION ALL SELECT 1 FROM publication_inventory UNION ALL SELECT 1 FROM character_inventory UNION ALL SELECT 1 FROM learning_run_inventory)", [], |row| row.get(0)).map_err(domain)?;
    if occupied {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "assistant_fresh_not_empty",
        ));
    }
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(domain)?;
    let origin = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assistant_operations::initialize_in(&tx, &origin).map_err(domain)?;
    assistant_plugins::initialize_fresh_in(&tx).map_err(domain)?;
    characters::storage::initialize_fresh_in(&tx).map_err(domain)?;
    learner::storage::initialize_fresh_in(&tx).map_err(domain)?;
    knowledge::retrieval::rebuild_in(&tx).map_err(domain)?;
    knowledge::replication::refresh_receipt(&tx).map_err(domain)?;
    tx.commit().map_err(domain)?;
    store.retain_knowledge_connection(conn);
    Ok(())
}

fn domain(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn fresh_installation_has_neutral_identity_and_no_character_content() {
        let fixture = TestStore::new("neutral-installation");
        let (personas, _) = crate::notify::persona::load_personas(&fixture.1).unwrap();
        let card = personas.selected().unwrap();
        assert_eq!(card.name, "助手");
        assert_eq!(card.aliases, ["小助手"]);
        assert!(card.depiction.is_none());
        let conn = knowledge::open(&fixture.1).unwrap();
        assert!(characters::storage::state_in(&conn).unwrap().is_some());
        assert!(characters::profiles::inventory_in(&conn)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn reopening_current_data_keeps_saved_persona_profiles_and_denials() {
        let mut fixture = TestStore::with_characters("retained-current-content");
        let (mut personas, revision) = crate::notify::persona::load_personas(&fixture.1).unwrap();
        personas.cards[0].name = "自定义名称".into();
        personas.cards[0].content = "保留这份已保存的人格文本".into();
        personas.cards[0].aliases = vec!["自定义称呼".into()];
        personas.cards[0].depiction = Some(crate::notify::persona::PersonaDepiction {
            character_id: "gpt.dragon".into(),
            enabled: false,
        });
        crate::notify::persona::save_personas(&fixture.1, &personas, revision, "operator", 2)
            .unwrap();
        let profile = characters::profiles::lookup(&fixture.1, "glm.fox")
            .unwrap()
            .unwrap();
        let preview = characters::profiles::delete_preview(
            &fixture.1,
            &characters::profiles::Target {
                id: profile.profile.id.clone(),
                expected_revision: profile.revision,
            },
        )
        .unwrap();
        characters::profiles::delete_guarded(
            &fixture.1,
            &characters::profiles::DeleteRequest {
                id: profile.profile.id,
                expected_revision: profile.revision,
                impact_hash: preview.impact_hash,
                operation: assistant_operations::OperationKey {
                    epoch: assistant_operations::epoch_in(&knowledge::open(&fixture.1).unwrap())
                        .unwrap(),
                    id: "delete_before_reopen".into(),
                },
            },
            &|| true,
        )
        .unwrap();
        let persona_before = fixture
            .1
            .read(crate::notify::persona::PERSONA_RECORD)
            .unwrap()
            .unwrap();
        let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
        let inventory =
            characters::profiles::inventory_in(&knowledge::open(&fixture.1).unwrap()).unwrap();
        let empty = TestStore::new("empty-reopen-holder");
        let held = std::mem::replace(&mut fixture.1, Arc::clone(&empty.1));
        drop(held);
        fixture.1 = Store::open(fixture.0.join("data"), fixture.0.join("keys/master.key")).unwrap();
        let persona_after = fixture
            .1
            .read(crate::notify::persona::PERSONA_RECORD)
            .unwrap()
            .unwrap();
        assert_eq!(persona_after.value, persona_before.value);
        assert_eq!(persona_after.revision, persona_before.revision);
        assert_eq!(
            knowledge::replication::receipt(&fixture.1).unwrap(),
            receipt
        );
        assert_eq!(
            characters::profiles::inventory_in(&knowledge::open(&fixture.1).unwrap()).unwrap(),
            inventory
        );
        assert!(
            !characters::profiles::lookup(&fixture.1, "glm.fox")
                .unwrap()
                .unwrap()
                .usable
        );
        let receiver = TestStore::new("new-replica-receives-retained-content");
        crate::notify::test_support::transfer_text(&fixture.1, &receiver.1);
        assert_eq!(
            knowledge::replication::receipt(&receiver.1).unwrap(),
            receipt
        );
    }

    #[test]
    #[ignore = "requires a private disposable copy of a current installation"]
    fn copied_current_installation_opens_without_changing_saved_content() {
        use sha2::{Digest, Sha256};
        let root = std::path::PathBuf::from(
            std::env::var("BILISTREAM_RETAINED_FIXTURE").expect("copied fixture directory"),
        );
        let key = std::path::PathBuf::from(
            std::env::var("BILISTREAM_RETAINED_KEY").expect("copied fixture key"),
        );
        let fingerprint = || {
            let mut digest = Sha256::new();
            for (file, query) in [
                (
                    "bilistream.db",
                    "SELECT name,hex(payload),revision,updated_at FROM documents ORDER BY name",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT id,meta_json,digest,body FROM character_inventory ORDER BY id",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT id,meta_json,digest,body FROM plugin_inventory UNION ALL SELECT id,meta_json,digest,body FROM assistant_operation_inventory UNION ALL SELECT id,meta_json,digest,body FROM assistant_rule_inventory UNION ALL SELECT id,meta_json,digest,body FROM learned_inventory UNION ALL SELECT id,meta_json,digest,body FROM publication_inventory UNION ALL SELECT id,meta_json,digest,body FROM learning_run_inventory ORDER BY id",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT * FROM docs ORDER BY id",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT * FROM knowledge_digests ORDER BY doc_id",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT * FROM knowledge_staging ORDER BY id",
                ),
                (
                    "notify-knowledge.sqlite",
                    "SELECT name,value FROM knowledge_meta ORDER BY name",
                ),
            ] {
                let conn = rusqlite::Connection::open_with_flags(
                    root.join(file),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                let mut statement = conn.prepare(query).unwrap();
                let width = statement.column_count();
                let rows = statement
                    .query_map([], |row| {
                        (0..width)
                            .map(|index| row.get::<_, rusqlite::types::Value>(index))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .unwrap();
                for row in rows {
                    digest.update(format!("{:?}", row.unwrap()));
                }
            }
            format!("{:x}", digest.finalize())
        };
        let before = fingerprint();
        for _ in 0..2 {
            let store = Store::open(root.clone(), key.clone()).unwrap();
            assert_eq!(
                bot_profile::active_schema(&store).unwrap(),
                bot_profile::SCHEMA
            );
            assert!(crate::notify::persona::load_personas(&store)
                .unwrap()
                .0
                .selected()
                .is_ok());
            characters::storage::validate_inventory_in(&knowledge::open(&store).unwrap()).unwrap();
            drop(store);
            assert_eq!(fingerprint(), before);
        }
    }

    fn reopen_failure(record: &str, value: serde_json::Value, expected: &str) {
        let directory = TestStore::new("unsupported-current-data");
        let root = directory.0.join("reopen");
        let original = Store::open(root.join("data"), root.join("key")).unwrap();
        original.write(record, value).unwrap();
        drop(original);
        match Store::open(root.join("data"), root.join("key")) {
            Ok(_) => panic!("unsupported data reopened"),
            Err(error) => assert_eq!(error.to_string(), expected),
        }
    }

    #[test]
    fn reopening_rejects_unsupported_profiles_and_unfinished_conversion() {
        for document in [
            json!({"schema": bot_profile::SCHEMA - 1}),
            json!({"schema":bot_profile::SCHEMA + 1}),
        ] {
            reopen_failure(
                bot_profile::RECORD,
                document.clone(),
                "assistant_profile_unsupported",
            );
            let fixture = TestStore::new("unsupported-profile");
            fixture
                .1
                .write(bot_profile::RECORD, document.clone())
                .unwrap();
            assert!(validate_existing(&fixture.1).is_err());
            assert!(fixture.1.read(bot_profile::RECORD).unwrap().unwrap().value == document);
        }
        for phase in ["prepared", "store_committed", "published", "unknown"] {
            reopen_failure(
                "assistant-redesign-transition",
                json!({"phase":phase}),
                "assistant_conversion_incomplete",
            );
            let fixture = TestStore::new("unfinished-conversion");
            fixture
                .1
                .write("assistant-redesign-transition", json!({"phase":phase}))
                .unwrap();
            assert!(validate_existing(&fixture.1).is_err());
        }
    }

    #[test]
    fn current_profile_does_not_mask_an_invalid_persona() {
        reopen_failure(
            bot_profile::RECORD,
            json!({"schema":bot_profile::SCHEMA}),
            "机器人同步内容无效",
        );
        reopen_failure(
            crate::notify::persona::PERSONA_RECORD,
            json!({}),
            "群助人人格卡无法读取",
        );
    }

    #[test]
    fn completed_checkpoint_is_retained_without_decoding_old_plan() {
        let fixture = TestStore::new("completed-conversion");
        let historical = json!({"phase":"complete","plan":{"historical":"preserved"}});
        fixture
            .1
            .write("assistant-redesign-transition", historical.clone())
            .unwrap();
        validate_existing(&fixture.1).unwrap();
        assert!(
            fixture
                .1
                .read("assistant-redesign-transition")
                .unwrap()
                .unwrap()
                .value
                == historical
        );
        assert_eq!(
            bot_profile::active_schema(&fixture.1).unwrap(),
            bot_profile::SCHEMA
        );
        assert!(initialize_fresh(&fixture.1).is_err());
    }
}
