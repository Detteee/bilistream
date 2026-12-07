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
    bot_profile::active_schema(store).map(|_| ())
}

pub(crate) fn initialize_fresh(store: &Store) -> io::Result<()> {
    let mut conn = knowledge::open(store).map_err(domain)?;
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
    tx.commit().map_err(domain)
}

fn domain(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use serde_json::json;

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
