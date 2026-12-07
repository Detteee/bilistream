use super::{assistant_operations::hash_json, bot_profile, llm::knowledge::replication, store};
use crate::storage::Store;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

fn document_digest(store: &Store) -> String {
    hash_json(
        &store
            .snapshot()
            .unwrap()
            .into_iter()
            .collect::<BTreeMap<_, _>>(),
    )
}

fn corpus(store: &Store) -> Vec<(String, String, String)> {
    let receipt = replication::receipt(store).unwrap();
    let mut cursor = None;
    let mut records = Vec::new();
    loop {
        let page = replication::manifest(store, &receipt, cursor.as_deref()).unwrap();
        for entry in &page.entries {
            let body = replication::body(store, &receipt, &entry.meta.id).unwrap();
            records.push((entry.meta.id.clone(), entry.digest.clone(), body.body));
        }
        if page.complete {
            return records;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
}

fn copy_database(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination.join("data")).unwrap();
    for name in ["bilistream.db", "notify-knowledge.sqlite", "history.sqlite"] {
        std::fs::copy(
            source.join("data").join(name),
            destination.join("data").join(name),
        )
        .unwrap();
    }
    std::fs::copy(source.join("key"), destination.join("key")).unwrap();
}

#[test]
#[ignore = "requires private copied current data in an isolated network namespace"]
fn current_data_reopens_replicates_and_recovers() {
    let root =
        std::path::PathBuf::from(std::env::var_os("BILISTREAM_CURRENT_DATA_REHEARSAL").unwrap());
    verify_current_data(&root);
}

pub(super) fn verify_current_data(root: &Path) {
    assert!(root.join("rehearsal-only").is_file());
    let original = root.join("source");
    let recovery = root.join("recovery");
    copy_database(&original, &recovery);
    let source = Store::open(original.join("data"), original.join("key")).unwrap();
    let before = document_digest(&source);
    let records = corpus(&source);
    let receipt = replication::receipt(&source).unwrap();
    assert_eq!(
        bot_profile::active_schema(&source).unwrap(),
        bot_profile::SCHEMA
    );
    let profile = bot_profile::load(&source).unwrap().unwrap();
    assert_eq!(profile.schema, bot_profile::SCHEMA);
    assert_eq!(profile.knowledge_receipt, receipt);
    assert!(!profile.text_pending);
    store::load_settings(&source).unwrap();
    let copy = store::export_copy(&source).unwrap();
    let destination_path = root.join("receiver");
    let destination =
        Store::open(destination_path.join("data"), destination_path.join("key")).unwrap();
    assert!(store::accept_copy(&destination, &copy).unwrap().applied);
    let initial_receipt = replication::receipt(&destination).unwrap();
    replication::begin(&destination, &receipt).unwrap();
    let mut cursor = None;
    let mut deferred = None;
    loop {
        let page = replication::manifest(&source, &receipt, cursor.as_deref()).unwrap();
        for identity in replication::stage_manifest(&destination, &page).unwrap() {
            let body = replication::body(&source, &receipt, &identity).unwrap();
            if deferred.is_none() {
                deferred = Some(body);
            } else {
                replication::stage_body(&destination, &body).unwrap();
            }
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    assert!(deferred.is_some());
    assert!(replication::apply(&destination, &receipt).is_err());
    assert_eq!(replication::receipt(&destination).unwrap(), initial_receipt);
    drop(destination);
    let destination =
        Store::open(destination_path.join("data"), destination_path.join("key")).unwrap();
    replication::stage_body(&destination, &deferred.unwrap()).unwrap();
    assert!(replication::apply(&destination, &receipt).unwrap());
    assert!(bot_profile::finish_pending(&destination).unwrap());
    assert_eq!(hash_json(&corpus(&destination)), hash_json(&records));
    assert_eq!(replication::receipt(&destination).unwrap(), receipt);
    assert!(bot_profile::status(&destination).unwrap().text_data_current);
    store::accept_copy(&destination, &copy).unwrap();
    let copied_documents = document_digest(&destination);
    assert!(!store::accept_copy(&destination, &copy).unwrap().applied);
    assert_eq!(document_digest(&destination), copied_documents);
    assert!(!replication::apply(&destination, &receipt).unwrap());
    assert_eq!(document_digest(&source), before);
    drop(source);
    let source = Store::open(original.join("data"), original.join("key")).unwrap();
    assert_eq!(document_digest(&source), before);
    assert_eq!(hash_json(&corpus(&source)), hash_json(&records));
    let restored = Store::open(recovery.join("data"), recovery.join("key")).unwrap();
    assert_eq!(document_digest(&restored), before);
    assert_eq!(hash_json(&corpus(&restored)), hash_json(&records));
    assert_eq!(replication::receipt(&restored).unwrap(), receipt);
    store::load_settings(&restored).unwrap();
    let result = json!({
        "profile": profile.schema,
        "receipt": receipt,
        "canonical_records": records.len(),
        "source_unchanged": true,
        "reopened": true,
        "incomplete_copy_refused": true,
        "resumed_copy": true,
        "duplicate_copy_noop": true,
        "physical_restore": true,
        "documents_sha256": before,
        "corpus_sha256": hash_json(&records)
    });
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("result.json"))
        .unwrap();
    serde_json::to_writer_pretty(&mut report, &result).unwrap();
}
