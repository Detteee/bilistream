use super::*;
use crate::notify::{bot_profile, test_support::TestStore};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NameReadStage {
    BeforeOpen,
    BeforePublish,
}

type NameReadPause = (
    NameReadStage,
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);

thread_local! {
    static NAME_READ_PAUSE: std::cell::RefCell<Option<NameReadPause>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn names_read_checkpoint(stage: NameReadStage) {
    let paused = NAME_READ_PAUSE.with(|pause| {
        let mut pause = pause.borrow_mut();
        if pause
            .as_ref()
            .is_some_and(|(expected, _, _)| *expected == stage)
        {
            pause.take()
        } else {
            None
        }
    });
    if let Some((_, entered, resume)) = paused {
        entered.send(()).unwrap();
        resume
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    }
}

fn operation(store: &Store, id: &str) -> learning::OperationKey {
    learning::OperationKey {
        epoch: learning::lifecycle_state(store)
            .unwrap()
            .unwrap()
            .operation_epoch,
        id: id.into(),
    }
}

fn initialize(store: &Arc<Store>) -> learning::OperationReceipt {
    bot_profile::activate_lifecycle(store, &|| true).unwrap();
    bot_profile::initialize_characters(store, &operation(store, "initialize_profiles"), &|| true)
        .unwrap()
}

fn save(store: &Store, profile: Profile, revision: u64, id: &str) -> learning::OperationReceipt {
    save_guarded(
        store,
        &SaveRequest {
            profile,
            expected_revision: revision,
            operation: operation(store, id),
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap()
}

fn delete(store: &Store, id: &str, revision: u64, key: &str) -> learning::OperationReceipt {
    let preview = delete_preview(
        store,
        &Target {
            id: id.into(),
            expected_revision: revision,
        },
    )
    .unwrap();
    delete_guarded(
        store,
        &DeleteRequest {
            id: id.into(),
            expected_revision: revision,
            impact_hash: preview.impact_hash,
            operation: operation(store, key),
        },
        &|| true,
    )
    .unwrap()
}

fn transfer(source: &Store, destination: &Store) {
    use knowledge::replication;
    let receipt = replication::receipt(source).unwrap();
    replication::begin(destination, &receipt).unwrap();
    let mut cursor = None;
    loop {
        let page = replication::manifest(source, &receipt, cursor.as_deref()).unwrap();
        for id in replication::stage_manifest(destination, &page).unwrap() {
            replication::stage_body(
                destination,
                &replication::body(source, &receipt, &id).unwrap(),
            )
            .unwrap();
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    replication::apply(destination, &receipt).unwrap();
}

#[test]
fn seed_import_is_lossless_atomic_and_keeps_default_identity() {
    let fixture = TestStore::new("profile-lossless");
    assert!(!initialized(&fixture.1).unwrap());
    assert_eq!(bot_profile::published_schema(&fixture.1).unwrap(), 3);
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    assert_eq!(bot_profile::published_schema(&fixture.1).unwrap(), 4);
    let state = learning::lifecycle_state(&fixture.1).unwrap().unwrap();
    assert!(serde_json::to_value(state)
        .unwrap()
        .get("characters_initialized")
        .is_none());
    let conn = knowledge::open(&fixture.1).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_profile_seed BEFORE INSERT ON learning_records WHEN NEW.kind='entry' AND NEW.topic='glm.fox' BEGIN SELECT RAISE(ABORT,'synthetic seed failure'); END;").unwrap();
    assert!(bot_profile::initialize_characters(
        &fixture.1,
        &operation(&fixture.1, "failed_seed"),
        &|| true
    )
    .is_err());
    assert!(!initialized(&fixture.1).unwrap());
    assert!(inventory_in(&conn).unwrap().is_empty());
    conn.execute_batch("DROP TRIGGER reject_profile_seed")
        .unwrap();
    let receipt = initialize(&fixture.1);
    assert!(initialized(&fixture.1).unwrap());
    assert_eq!(bot_profile::published_schema(&fixture.1).unwrap(), 5);
    assert_eq!(crate::danmaku_bot::protocol_version(&fixture.1).unwrap(), 5);
    for profile in seeds() {
        let row = lookup(&fixture.1, &profile.id).unwrap().unwrap();
        assert_eq!(row.profile, profile);
        assert_eq!(row.revision, 1);
        assert!(row.usable);
    }
    assert!(super::super::self_context(&fixture.1).contains("DeepSeek大肥鱼"));
    assert_eq!(
        bot_profile::initialize_characters(
            &fixture.1,
            &operation(&fixture.1, "initialize_profiles"),
            &|| true
        )
        .unwrap(),
        receipt
    );
}

#[test]
fn existing_disabled_persona_binding_survives_initialization() {
    let fixture = TestStore::new("profile-disabled-binding");
    super::super::save(
        &fixture.1,
        super::super::Association::Persona {
            persona_id: crate::notify::store::BUILTIN_CARD_ID.into(),
            character_id: "gemini.cat".into(),
        },
        learning::Audience::Global,
        0,
        "disabled_persona",
        false,
    )
    .unwrap();
    initialize(&fixture.1);
    let view = super::super::view(&fixture.1).unwrap();
    assert!(view["identity"].is_null());
    assert_eq!(view["associations"].as_array().unwrap().len(), 1);
    assert_eq!(
        view["associations"][0]["association"]["character_id"],
        "gemini.cat"
    );
}

#[test]
fn retired_persona_binding_cannot_be_recreated_by_seed_import() {
    let fixture = TestStore::new("profile-retired-persona");
    let entry = super::super::save(
        &fixture.1,
        super::super::Association::Persona {
            persona_id: crate::notify::store::BUILTIN_CARD_ID.into(),
            character_id: "gemini.cat".into(),
        },
        learning::Audience::Global,
        0,
        "former_persona",
        true,
    )
    .unwrap();
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    let targets = vec![learning::Target {
        id: entry.id.clone(),
        expected_revision: entry.revision,
    }];
    let preview = learning::delete_preview(&fixture.1, &targets).unwrap();
    learning::delete_entries(
        &fixture.1,
        &learning::DeleteRequest {
            operation: operation(&fixture.1, "retire_persona"),
            targets,
            impact_digest: preview.impact_digest,
        },
        &|| true,
    )
    .unwrap();
    knowledge::open(&fixture.1)
        .unwrap()
        .execute(
            "DELETE FROM learning_records WHERE kind='entry' AND target=?1",
            [&entry.id],
        )
        .unwrap();
    assert!(implicit_persona_in(&knowledge::open(&fixture.1).unwrap())
        .unwrap()
        .is_none());
    assert!(!initialized(&fixture.1).unwrap());
    assert!(super::super::view(&fixture.1).unwrap()["identity"].is_null());
    let snapshot = super::super::Snapshot::capture(
        &fixture.1,
        crate::notify::llm::memory::Scope::Direct,
        "你的角色形象",
    )
    .unwrap();
    assert!(!snapshot
        .self_context()
        .contains("当前选定角色形象：DeepSeek"));
    initialize(&fixture.1);
    assert!(learning::entry(&fixture.1, &entry.id).is_err());
    assert!(super::super::view(&fixture.1).unwrap()["identity"].is_null());
}

#[test]
fn initialization_rechecks_config_and_membership_after_seed_staging() {
    for membership in [false, true] {
        let fixture = TestStore::new("profile-initialize-revision-race");
        let mut config = crate::test_support::config("local", 0);
        config.cluster.enabled = false;
        fixture
            .1
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        let local =
            serde_json::to_value(crate::cluster::membership::LocalState::default()).unwrap();
        fixture
            .1
            .write(crate::cluster::membership::LOCAL_RECORD, local.clone())
            .unwrap();
        bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
        let key = operation(&fixture.1, "initialize_raced");
        let before = learning::lifecycle_state(&fixture.1).unwrap();
        let checks = std::cell::Cell::new(0usize);
        let result = bot_profile::initialize_characters(&fixture.1, &key, &|| {
            checks.set(checks.get() + 1);
            if checks.get() == 5 {
                if membership {
                    fixture
                        .1
                        .write(crate::cluster::membership::LOCAL_RECORD, local.clone())
                        .unwrap();
                } else {
                    config_revision_change(&fixture.1, &config);
                }
            }
            true
        });
        assert_eq!(checks.get(), 5);
        assert!(result.is_err());
        assert_eq!(learning::lifecycle_state(&fixture.1).unwrap(), before);
        assert!(inventory_in(&knowledge::open(&fixture.1).unwrap())
            .unwrap()
            .is_empty());
        assert!(matches!(
            learning::operation_receipt(&fixture.1, &key),
            Err(learning::Error::NotFound)
        ));
        assert_eq!(bot_profile::active_schema(&fixture.1).unwrap(), 4);
        assert!(crate::cluster::membership::execution_hold(&fixture.1)
            .unwrap()
            .is_none());
    }
}

fn config_revision_change(store: &Store, config: &crate::config::Config) {
    let mut config = config.clone();
    config.cluster.priority += 1;
    store
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
}

#[test]
fn publication_pending_refuses_new_profile_work_but_preserves_exact_receipts() {
    let fixture = TestStore::new("profile-pending-receipt");
    initialize(&fixture.1);
    let mut profile = lookup(&fixture.1, "gemini.cat").unwrap().unwrap().profile;
    profile.description.push_str("完整提交的新资料。");
    let request = SaveRequest {
        profile,
        expected_revision: 1,
        operation: operation(&fixture.1, "pending_save"),
        enabled: true,
        impact_hash: None,
    };
    let database = rusqlite::Connection::open(fixture.1.data_dir().join("bilistream.db")).unwrap();
    database.execute_batch("CREATE TABLE profile_edit_failpoint(writes INTEGER NOT NULL); INSERT INTO profile_edit_failpoint VALUES(0); CREATE TRIGGER fail_profile_edit_publication BEFORE UPDATE ON documents WHEN NEW.name='notify-bot-profile' BEGIN UPDATE profile_edit_failpoint SET writes=writes+1; SELECT CASE WHEN (SELECT writes FROM profile_edit_failpoint)>1 THEN RAISE(ABORT,'synthetic failure') END; END;").unwrap();
    assert!(matches!(
        save_guarded(&fixture.1, &request, &|| true),
        Err(learning::Error::Knowledge(
            knowledge::Error::PublicationPending
        ))
    ));
    let receipt = learning::operation_receipt(&fixture.1, &request.operation).unwrap();
    let committed = knowledge::replication::receipt(&fixture.1).unwrap();
    let profile_revision = fixture.1.revision(bot_profile::RECORD).unwrap();
    assert_eq!(
        save_guarded(&fixture.1, &request, &|| true).unwrap(),
        receipt
    );
    assert_eq!(
        fixture.1.revision(bot_profile::RECORD).unwrap(),
        profile_revision
    );
    let mut next = request.clone();
    next.expected_revision = 2;
    next.operation = operation(&fixture.1, "new_while_pending");
    assert_publication_refusal(save_guarded(&fixture.1, &next, &|| true).unwrap_err());
    let impact = delete_preview(
        &fixture.1,
        &Target {
            id: "gemini.cat".into(),
            expected_revision: 2,
        },
    )
    .unwrap();
    let deletion = DeleteRequest {
        id: "gemini.cat".into(),
        expected_revision: 2,
        impact_hash: impact.impact_hash,
        operation: operation(&fixture.1, "delete_while_pending"),
    };
    assert_publication_refusal(delete_guarded(&fixture.1, &deletion, &|| true).unwrap_err());
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        committed
    );
    assert_eq!(
        lookup(&fixture.1, "gemini.cat").unwrap().unwrap().revision,
        2
    );
    assert!(matches!(
        learning::operation_receipt(&fixture.1, &next.operation),
        Err(learning::Error::NotFound)
    ));
    database
        .execute_batch(
            "DROP TRIGGER fail_profile_edit_publication; DROP TABLE profile_edit_failpoint;",
        )
        .unwrap();
    bot_profile::repair_publication(&fixture.1).unwrap();
    save_guarded(&fixture.1, &next, &|| true).unwrap();
}

fn assert_publication_refusal(problem: learning::Error) {
    let learning::Error::Knowledge(knowledge::Error::Sync(problem)) = problem else {
        panic!("unexpected refusal: {problem:?}");
    };
    assert_eq!(
        bot_profile::refusal(&problem).unwrap().code(),
        "text_publication_pending"
    );
}

#[test]
fn profile_publication_preflight_observes_another_caller_after_lock_wait() {
    let fixture = TestStore::new("profile-pending-lock-race");
    initialize(&fixture.1);
    let row = lookup(&fixture.1, "gemini.cat").unwrap().unwrap();
    let request = SaveRequest {
        profile: row.profile,
        expected_revision: row.revision,
        operation: operation(&fixture.1, "waiting_profile_save"),
        enabled: true,
        impact_hash: None,
    };
    let expected = knowledge::replication::receipt(&fixture.1).unwrap();
    let publication = knowledge::replication::publication(&fixture.1).unwrap();
    let store = Arc::clone(&fixture.1);
    let (entered, waiting) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        let first = std::cell::Cell::new(true);
        save_guarded(&store, &request, &|| {
            if first.replace(false) {
                entered.send(()).unwrap();
            }
            true
        })
    });
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    bot_profile::begin_text_edit(&fixture.1, &expected).unwrap();
    drop(publication);
    assert_publication_refusal(worker.join().unwrap().unwrap_err());
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        expected
    );
    assert_eq!(
        lookup(&fixture.1, "gemini.cat").unwrap().unwrap().revision,
        1
    );
}

#[test]
fn blocked_name_read_does_not_block_another_store() {
    let blocked = TestStore::new("profile-blocked-names");
    let independent = TestStore::new("profile-independent-names");
    initialize(&blocked.1);
    initialize(&independent.1);
    let mut profile = lookup(&independent.1, "gemini.cat")
        .unwrap()
        .unwrap()
        .profile;
    profile.name = "独立目录中的猫系角色".into();
    save(&independent.1, profile, 1, "independent_name");
    let blocked_before = names_snapshot(&blocked.1).unwrap();
    let independent_before = names_snapshot(&independent.1).unwrap();
    assert_ne!(blocked_before.stamp, independent_before.stamp);

    let (entered, waiting) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    let blocked_store = Arc::clone(&blocked.1);
    let blocked_reader = std::thread::spawn(move || {
        NAME_READ_PAUSE.with(|pause| {
            *pause.borrow_mut() = Some((NameReadStage::BeforeOpen, entered, resume));
        });
        names_snapshot(&blocked_store).unwrap()
    });
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();

    let (completed, completion) = std::sync::mpsc::sync_channel(1);
    let independent_store = Arc::clone(&independent.1);
    let independent_reader = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let names = names_snapshot(&independent_store).unwrap();
        completed.send((names, started.elapsed())).unwrap();
    });
    let observed = completion.recv_timeout(std::time::Duration::from_secs(5));
    release.send(()).unwrap();
    let blocked_after = blocked_reader.join().unwrap();
    independent_reader.join().unwrap();
    assert_eq!(blocked_after.stamp, blocked_before.stamp);
    let (independent_after, elapsed) =
        observed.expect("an unrelated Store name lookup waited for the blocked database phase");
    assert_eq!(independent_after.stamp, independent_before.stamp);
    assert_eq!(
        independent_after
            .items
            .iter()
            .find(|name| name.id == "gemini.cat")
            .unwrap()
            .name,
        "独立目录中的猫系角色"
    );
    eprintln!("independent Store name lookup completed during blocked read in {elapsed:?}");
}

#[test]
fn late_name_snapshot_publication_cannot_mask_current_edits_or_deletion() {
    let fixture = TestStore::new("profile-late-names");
    initialize(&fixture.1);
    let original = names_snapshot(&fixture.1).unwrap();
    let original_name = original
        .items
        .iter()
        .find(|name| name.id == "gemini.cat")
        .unwrap()
        .name
        .clone();
    let original_context = super::super::Snapshot::capture(
        &fixture.1,
        crate::notify::llm::memory::Scope::Direct,
        "Gemini猫系角色",
    )
    .unwrap();
    let mut profile = lookup(&fixture.1, "gemini.cat").unwrap().unwrap().profile;
    profile.name = "旧事务中的猫系角色".into();
    save(&fixture.1, profile.clone(), 1, "old_snapshot_name");
    let old_stamp = stamp(&fixture.1).unwrap();
    let (entered, waiting) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    let store = Arc::clone(&fixture.1);
    let old_reader = std::thread::spawn(move || {
        NAME_READ_PAUSE.with(|pause| {
            *pause.borrow_mut() = Some((NameReadStage::BeforePublish, entered, resume));
        });
        names_snapshot(&store).unwrap()
    });
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    profile.name = "当前事务中的猫系角色".into();
    save(&fixture.1, profile, 2, "current_snapshot_name");
    let current = names_snapshot(&fixture.1).unwrap();
    assert_ne!(current.stamp, old_stamp);
    release.send(()).unwrap();
    let late = old_reader.join().unwrap();
    assert_eq!(late.stamp, old_stamp);
    assert_eq!(
        late.items
            .iter()
            .find(|name| name.id == "gemini.cat")
            .unwrap()
            .name,
        "旧事务中的猫系角色"
    );
    let refreshed = names_snapshot(&fixture.1).unwrap();
    assert_eq!(refreshed.stamp, current.stamp);
    assert_eq!(
        refreshed
            .items
            .iter()
            .find(|name| name.id == "gemini.cat")
            .unwrap()
            .name,
        "当前事务中的猫系角色"
    );
    assert!(!original_context.is_current(&fixture.1));
    delete(&fixture.1, "gemini.cat", 3, "delete_after_late_snapshot");
    let deleted = names_snapshot(&fixture.1).unwrap();
    assert!(!deleted.items.iter().any(|name| name.id == "gemini.cat"));
    assert_ne!(deleted.stamp, refreshed.stamp);
    assert_eq!(
        original
            .items
            .iter()
            .find(|name| name.id == "gemini.cat")
            .unwrap()
            .name,
        original_name
    );
    assert!(late.items.iter().any(|name| name.id == "gemini.cat"));
    assert!(current.items.iter().any(|name| name.id == "gemini.cat"));
}

#[test]
fn empty_catalogue_stays_empty_after_restart_replication_and_reinitialize() {
    let mut fixture = TestStore::new("profile-empty-restart");
    let replica = TestStore::new("profile-empty-replica");
    initialize(&fixture.1);
    for (index, profile) in seeds().into_iter().enumerate() {
        delete(&fixture.1, &profile.id, 1, &format!("delete_seed_{index}"));
    }
    assert!(names_snapshot(&fixture.1).unwrap().items.is_empty());
    let root = fixture.0.clone();
    let data = fixture.1.data_dir().to_path_buf();
    let key = root.join("keys/master.key");
    let held = std::mem::replace(&mut fixture.1, Arc::clone(&replica.1));
    drop(held);
    fixture.1 = Store::open(data, key).unwrap();
    assert!(initialized(&fixture.1).unwrap());
    assert!(names_snapshot(&fixture.1).unwrap().items.is_empty());
    transfer(&fixture.1, &replica.1);
    assert!(names_snapshot(&replica.1).unwrap().items.is_empty());
    bot_profile::initialize_characters(
        &fixture.1,
        &operation(&fixture.1, "empty_reinitialize"),
        &|| true,
    )
    .unwrap();
    assert!(names_snapshot(&fixture.1).unwrap().items.is_empty());
    assert!(lookup(&fixture.1, "deepseek.whale")
        .unwrap()
        .is_some_and(|record| !record.usable));
}

#[test]
fn delete_keeps_references_repairable_and_never_reseeds_after_copy() {
    let source = TestStore::new("profile-delete-source");
    let replica = TestStore::new("profile-delete-replica");
    initialize(&source.1);
    let original = lookup(&source.1, "deepseek.whale").unwrap().unwrap();
    let impact = delete_preview(
        &source.1,
        &Target {
            id: original.profile.id.clone(),
            expected_revision: original.revision,
        },
    )
    .unwrap();
    assert_eq!(impact.references.len(), 1);
    delete(
        &source.1,
        &original.profile.id,
        original.revision,
        "delete_whale",
    );
    assert!(!lookup(&source.1, "deepseek.whale").unwrap().unwrap().usable);
    assert!(!super::super::self_context(&source.1).contains("当前选定角色形象：DeepSeek"));
    let view = super::super::view(&source.1).unwrap();
    assert_eq!(view["identity"], "deepseek.whale");
    assert_eq!(view["references"][0]["status"], "retracted");
    let association = &view["associations"][0];
    let revision = association["entry"]["revision"].as_u64().unwrap();
    let binding = serde_json::from_value(association["association"].clone()).unwrap();
    super::super::save_managed_guarded(
        &source.1,
        binding,
        learning::Audience::Global,
        revision,
        &operation(&source.1, "disable_missing"),
        false,
        &|| true,
    )
    .unwrap();
    transfer(&source.1, &replica.1);
    assert!(initialized(&replica.1).unwrap());
    assert!(
        !lookup(&replica.1, "deepseek.whale")
            .unwrap()
            .unwrap()
            .usable
    );
    bot_profile::initialize_characters(
        &source.1,
        &operation(&source.1, "again_initialize"),
        &|| true,
    )
    .unwrap();
    assert!(!lookup(&source.1, "deepseek.whale").unwrap().unwrap().usable);
    let mut recreated = original.profile;
    recreated.description.push_str(" explicit attempt");
    assert!(save_guarded(
        &source.1,
        &SaveRequest {
            profile: recreated,
            expected_revision: 2,
            operation: operation(&source.1, "reuse_retired_id"),
            enabled: true,
            impact_hash: None
        },
        &|| true
    )
    .is_err());
}

#[test]
fn profile_changes_revoke_context_while_history_accounting_does_not() {
    let fixture = TestStore::new("profile-context-stamp");
    initialize(&fixture.1);
    let original = lookup(&fixture.1, "gemini.cat").unwrap().unwrap();
    let before = learning::context_stamp(&fixture.1, &learning::Audience::Global).unwrap();
    let unchanged = stamp(&fixture.1).unwrap();
    knowledge::replication::edit_accounting_with(&fixture.1, |_| Ok::<_, learning::Error>(()))
        .unwrap();
    assert_eq!(
        before,
        learning::context_stamp(&fixture.1, &learning::Audience::Global).unwrap()
    );
    assert_eq!(unchanged, stamp(&fixture.1).unwrap());
    let mut profile = original.profile.clone();
    profile.description.push_str("新增经过审核的描述。");
    save(&fixture.1, profile, 1, "edit_gemini");
    assert_ne!(
        before,
        learning::context_stamp(&fixture.1, &learning::Audience::Global).unwrap()
    );
    assert!(!qualifications_current(&fixture.1, &[original]).unwrap());
    let (_, reads) = measure_reads(|| {
        for _ in 0..4 {
            learning::context_stamp(&fixture.1, &learning::Audience::Global).unwrap();
        }
    });
    assert_eq!(reads.cold_profile_rows + reads.selected_profile_rows, 0);
    assert!(learning::recall(
        &fixture.1,
        "Gemini",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .iter()
    .all(|entry| entry.value.kind != learning::Kind::CharacterProfile));
    assert!(!learning::export_public(&fixture.1)
        .unwrap()
        .contains("Gemini"));
}

#[test]
fn typed_profile_validation_rejects_identity_unknown_source_and_unbounded_names() {
    let mut profile = seeds().remove(0);
    profile.validate().unwrap();
    profile.variants.push(Variant {
        id: "alternate".into(),
        name: "other".into(),
        description: String::new(),
        source_ids: vec!["missing".into()],
        reference: None,
    });
    assert!(profile.validate().is_err());
    profile.variants.clear();
    profile.aliases = vec!["x".repeat(64); 32];
    assert!(profile.validate().is_err());
    profile.aliases.clear();
    profile.id = "bad id".into();
    assert!(profile.validate().is_err());
    assert!(serde_json::from_value::<Profile>(json!({"id":"x","name":"x","aliases":[],"context_aliases":[],"description":"x","sources":[],"variants":[],"revision":2})).is_err());
}

#[test]
fn catalogue_pagination_and_stale_cursors_do_not_hide_aliases() {
    let fixture = TestStore::new("profile-pages");
    initialize(&fixture.1);
    let first = catalogue(
        &fixture.1,
        &CatalogueQuery {
            limit: Some(2),
            ..Default::default()
        },
        "original-writer",
    )
    .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["total"], 9);
    let next = CatalogueQuery {
        limit: Some(2),
        cursor: Some(first["next_cursor"].as_str().unwrap().into()),
        ..Default::default()
    };
    let page = catalogue(&fixture.1, &next, "original-writer").unwrap();
    assert_ne!(first["items"][0]["id"], page["items"][0]["id"]);
    assert!(matches!(
        catalogue(&fixture.1, &next, "replacement-writer"),
        Err(learning::Error::CatalogueChanged)
    ));
    let alias = catalogue(
        &fixture.1,
        &CatalogueQuery {
            query: "hnn".into(),
            ..Default::default()
        },
        "original-writer",
    )
    .unwrap();
    assert_eq!(alias["total"], 1);
    assert_eq!(alias["items"][0]["id"], "vspo:tachibana_hinano");
    let mut profile = lookup(&fixture.1, "gemini.cat").unwrap().unwrap().profile;
    profile.name = "更名角色".into();
    save(&fixture.1, profile, 1, "rename_profile");
    assert!(catalogue(&fixture.1, &next, "original-writer").is_err());
}

#[test]
fn marker_is_required_even_when_every_profile_is_retracted() {
    let fixture = TestStore::new("profile-marker-required");
    initialize(&fixture.1);
    for (index, profile) in seeds().into_iter().enumerate() {
        delete(&fixture.1, &profile.id, 1, &format!("retire_{index}"));
    }
    let conn = knowledge::open(&fixture.1).unwrap();
    conn.execute("UPDATE learning_records SET body=json_set(body,'$.value.data.characters_initialized',json('false')) WHERE kind='lifecycle'",[]).unwrap();
    assert!(matches!(
        validate_inventory_in(&conn),
        Err(learning::Error::Invalid("characters_not_initialized"))
    ));
}

#[test]
fn disable_uses_current_impact_and_generic_edit_cannot_bypass_profile_editor() {
    let fixture = TestStore::new("profile-impact");
    initialize(&fixture.1);
    let profile = lookup(&fixture.1, "deepseek.whale").unwrap().unwrap();
    let impact = delete_preview(
        &fixture.1,
        &Target {
            id: profile.profile.id.clone(),
            expected_revision: 1,
        },
    )
    .unwrap();
    super::super::save_managed_guarded(
        &fixture.1,
        super::super::Association::Persona {
            persona_id: "extra".into(),
            character_id: "deepseek.whale".into(),
        },
        learning::Audience::Global,
        0,
        &operation(&fixture.1, "associate_extra"),
        true,
        &|| true,
    )
    .unwrap();
    let mut request = SaveRequest {
        profile: profile.profile,
        expected_revision: 1,
        operation: operation(&fixture.1, "disable_profile"),
        enabled: false,
        impact_hash: Some(impact.impact_hash),
    };
    assert!(matches!(
        save_guarded(&fixture.1, &request, &|| true),
        Err(learning::Error::ImpactChanged)
    ));
    request.impact_hash = Some(
        delete_preview(
            &fixture.1,
            &Target {
                id: request.profile.id.clone(),
                expected_revision: 1,
            },
        )
        .unwrap()
        .impact_hash,
    );
    save_guarded(&fixture.1, &request, &|| true).unwrap();
    assert!(
        !lookup(&fixture.1, &request.profile.id)
            .unwrap()
            .unwrap()
            .usable
    );
    assert!(learning::edit_entry(
        &fixture.1,
        &learning::EditRequest {
            operation: operation(&fixture.1, "generic_edit"),
            id: profile.entry_id,
            expected_revision: 2,
            text: "{}".into(),
            context: String::new(),
            status: learning::Status::UserConfirmed,
            valid_from: None,
            expires_at: None
        },
        &|| true
    )
    .is_err());
}

#[test]
fn initialization_publication_failure_recovers_original_receipt_without_reimport() {
    let fixture = TestStore::new("profile-publication-failure");
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    let database = rusqlite::Connection::open(fixture.1.data_dir().join("bilistream.db")).unwrap();
    database.execute_batch("CREATE TABLE character_failpoint(writes INTEGER NOT NULL); INSERT INTO character_failpoint VALUES(0); CREATE TRIGGER fail_character_publish BEFORE UPDATE ON documents WHEN NEW.name='notify-bot-profile' BEGIN UPDATE character_failpoint SET writes=writes+1; SELECT CASE WHEN (SELECT writes FROM character_failpoint)>1 THEN RAISE(ABORT,'synthetic failure') END; END;").unwrap();
    let key = operation(&fixture.1, "commit_characters");
    assert!(bot_profile::initialize_characters(&fixture.1, &key, &|| true).is_err());
    assert!(initialized(&fixture.1).unwrap());
    assert_eq!(bot_profile::published_schema(&fixture.1).unwrap(), 4);
    assert!(bot_profile::load(&fixture.1).unwrap().unwrap().text_pending);
    let receipt = learning::operation_receipt(&fixture.1, &key).unwrap();
    database
        .execute_batch("DROP TRIGGER fail_character_publish; DROP TABLE character_failpoint;")
        .unwrap();
    assert_eq!(
        bot_profile::initialize_characters(&fixture.1, &key, &|| true).unwrap(),
        receipt
    );
    assert_eq!(bot_profile::published_schema(&fixture.1).unwrap(), 5);
    assert_eq!(
        lookup(&fixture.1, "deepseek.whale")
            .unwrap()
            .unwrap()
            .revision,
        1
    );
}

#[test]
#[ignore = "bounded 256-profile persistence and decode pressure check"]
fn bounded_large_catalogue_full_alias_search_guard_and_capacity() {
    let fixture = TestStore::new("profile-large-catalogue");
    initialize(&fixture.1);
    for index in 9..256 {
        let mut profile = seeds().remove(0);
        profile.id = format!("test:{index:03}");
        profile.name = format!("角色 {index:03}");
        profile.aliases = vec![format!("Alias{index:03}"), format!("别名{index:03}")];
        profile.description = "详细的人物资料与明确身份边界。".repeat(160);
        let key = format!("large_profile_{index}");
        let mut request = SaveRequest {
            profile,
            expected_revision: 0,
            operation: operation(&fixture.1, &key),
            enabled: true,
            impact_hash: None,
        };
        match save_guarded(&fixture.1, &request, &|| true) {
            Err(learning::Error::OperationEpochChanged) => {
                request.operation = operation(&fixture.1, &key);
                save_guarded(&fixture.1, &request, &|| true).unwrap();
            }
            result => {
                result.unwrap();
            }
        }
    }
    *NAMES.lock().unwrap_or_else(|error| error.into_inner()) = None;
    let started = std::time::Instant::now();
    let (names, cold) = measure_reads(|| names_snapshot(&fixture.1).unwrap());
    let cold_elapsed = started.elapsed();
    assert_eq!(names.items.len(), 256);
    assert_eq!(cold.cold_profile_rows, 256);
    assert!(cold.cold_payload_bytes <= 2 * 1024 * 1024);
    let encoded = serde_json::to_vec(&names.items).unwrap().len();
    assert!(encoded <= MAX_NAMES_BYTES);
    let started = std::time::Instant::now();
    let (selected, warm) = measure_reads(|| {
        (170..178)
            .map(|index| {
                lookup(&fixture.1, &format!("test:{index:03}"))
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>()
    });
    let warm_elapsed = started.elapsed();
    assert_eq!(warm.selected_profile_rows, 8);
    assert!(warm.selected_payload_bytes <= 64 * 1024);
    let (_, guards) = measure_reads(|| {
        for _ in 0..20 {
            assert!(qualifications_current(&fixture.1, &selected).unwrap());
            stamp(&fixture.1).unwrap();
        }
    });
    assert_eq!(guards.selected_profile_rows + guards.cold_profile_rows, 0);
    let page = catalogue(
        &fixture.1,
        &CatalogueQuery {
            query: "Alias173".into(),
            ..Default::default()
        },
        "pressure-writer",
    )
    .unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["id"], "test:173");
    let conn = knowledge::open(&fixture.1).unwrap();
    let plan = conn.prepare("EXPLAIN QUERY PLAN SELECT id,digest FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_profile' AND status!='\"retracted\"' ORDER BY id LIMIT 257").unwrap().query_map([],|row| row.get::<_,String>(3)).unwrap().collect::<Result<Vec<_>,_>>().unwrap().join("\n");
    assert!(plan.contains("learning_typed_entry"), "{plan}");
    let statement = "SELECT body FROM learning_records INDEXED BY learning_typed_entry WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')!='character_profile' LIMIT 4096";
    let instructions = conn
        .prepare(&format!("EXPLAIN {statement}"))
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, Option<String>>(5)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        !instructions.iter().any(|(opcode, _)| opcode == "Function"),
        "{instructions:?}"
    );
    let mut overflow = seeds().remove(0);
    overflow.id = "test:overflow".into();
    assert!(save_guarded(
        &fixture.1,
        &SaveRequest {
            profile: overflow,
            expected_revision: 0,
            operation: operation(&fixture.1, "overflow"),
            enabled: false,
            impact_hash: None
        },
        &|| true
    )
    .is_err());
    eprintln!("character pressure cold={cold:?} warm={warm:?} names_bytes={encoded} cold_elapsed={cold_elapsed:?} warm_elapsed={warm_elapsed:?} plan={plan}");
}

#[test]
#[ignore = "bounded encoded-name aggregate capacity and transaction rollback check"]
fn encoded_name_capacity_refuses_and_rolls_back_profile_save() {
    let fixture = TestStore::new("profile-encoded-name-capacity");
    initialize(&fixture.1);
    for index in 0..MAX_PROFILES {
        let profile = Profile {
            id: format!("capacity_{index:03}_{}", "a".repeat(115)),
            name: "\"".repeat(128),
            aliases: vec!["\"".repeat(60); 32],
            context_aliases: Vec::new(),
            description: "角色".repeat(60),
            sources: vec![Source {
                id: "original".into(),
                url: "https://example.com/source".into(),
                version: "capacity-fixture".into(),
            }],
            variants: (0..8)
                .map(|variant| Variant {
                    id: format!("variant_{variant}"),
                    name: format!("Variant {variant}"),
                    description: String::new(),
                    source_ids: vec!["original".into()],
                    reference: Some(Reference {
                        url: "https://example.com/reference".into(),
                        sha256: format!("{variant:064x}"),
                    }),
                })
                .collect(),
        };
        profile.validate().unwrap();
        let mut request = SaveRequest {
            profile,
            expected_revision: 0,
            operation: operation(&fixture.1, &format!("encoded_names_{index}")),
            enabled: false,
            impact_hash: None,
        };
        loop {
            let before = knowledge::replication::receipt(&fixture.1).unwrap();
            match save_guarded(&fixture.1, &request, &|| true) {
                Ok(_) => break,
                Err(learning::Error::OperationEpochChanged) => {
                    request.operation = operation(&fixture.1, &request.operation.id)
                }
                Err(learning::Error::Capacity("character_names")) => {
                    assert_eq!(knowledge::replication::receipt(&fixture.1).unwrap(), before);
                    assert!(lookup(&fixture.1, &request.profile.id).unwrap().is_none());
                    assert!(matches!(
                        learning::operation_receipt(&fixture.1, &request.operation),
                        Err(learning::Error::NotFound)
                    ));
                    let names = names_snapshot(&fixture.1).unwrap();
                    let mut attempted = names.items.clone();
                    attempted.push(name(
                        &request.profile,
                        1,
                        learning::Status::Disabled,
                        "a".repeat(64),
                    ));
                    let held_bytes = serde_json::to_vec(&names.items).unwrap().len();
                    let attempted_bytes = serde_json::to_vec(&attempted).unwrap().len();
                    assert!(held_bytes <= MAX_NAMES_BYTES);
                    assert!(attempted_bytes > MAX_NAMES_BYTES);
                    assert!(attempted.len() <= MAX_PROFILES);
                    eprintln!("character names refused rows={} held_bytes={held_bytes} attempted_bytes={attempted_bytes}",attempted.len());
                    return;
                }
                result => panic!("unexpected aggregate capacity result: {result:?}"),
            }
        }
    }
    panic!("encoded-name aggregate limit did not reject the bounded fixture");
}
