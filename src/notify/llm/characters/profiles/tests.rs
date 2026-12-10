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

fn operation(store: &Store, id: &str) -> receipts::OperationKey {
    receipts::OperationKey {
        epoch: receipts::epoch_in(&knowledge::open(store).unwrap()).unwrap(),
        id: id.into(),
    }
}

fn save(store: &Store, profile: Profile, revision: u64, id: &str) -> receipts::OperationReceipt {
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

fn delete(store: &Store, id: &str, revision: u64, key: &str) -> receipts::OperationReceipt {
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
fn imported_profiles_are_lossless_and_fresh_initialization_is_empty() {
    let fixture = TestStore::with_characters("profile-initialization");
    assert!(initialized(&fixture.1).unwrap());
    for profile in super::super::fixtures::profiles() {
        let record = lookup(&fixture.1, &profile.id).unwrap().unwrap();
        assert_eq!(record.profile, profile);
        assert_eq!(record.revision, 1);
        assert!(record.usable);
    }
    assert!(crate::notify::store::load_personas(&fixture.1)
        .unwrap()
        .0
        .selected()
        .unwrap()
        .depiction
        .is_none());
    let before = inventory_in(&knowledge::open(&fixture.1).unwrap()).unwrap();
    names_snapshot(&fixture.1).unwrap();
    assert_eq!(
        inventory_in(&knowledge::open(&fixture.1).unwrap()).unwrap(),
        before
    );
    let mut conn = knowledge::open(&fixture.1).unwrap();
    conn.execute_batch("DELETE FROM character_profiles;DELETE FROM character_state;CREATE TRIGGER reject_character_state BEFORE INSERT ON character_state BEGIN SELECT RAISE(ABORT,'synthetic initializer failure'); END;").unwrap();
    assert!(names_snapshot(&fixture.1).unwrap().items.is_empty());
    let tx = conn.transaction().unwrap();
    assert!(storage::initialize_fresh_in(&tx).is_err());
    tx.rollback().unwrap();
    assert!(storage::state_in(&conn).unwrap().is_none());
    assert!(inventory_in(&conn).unwrap().is_empty());
    conn.execute_batch("DROP TRIGGER reject_character_state")
        .unwrap();
    let tx = conn.transaction().unwrap();
    storage::initialize_fresh_in(&tx).unwrap();
    tx.commit().unwrap();
    assert!(storage::state_in(&conn).unwrap().is_some());
    assert!(inventory_in(&conn).unwrap().is_empty());
}

#[test]
fn disabled_persona_depiction_survives_unrelated_profile_edit() {
    let fixture = TestStore::with_characters("profile-disabled-depiction");
    let (mut personas, revision) = crate::notify::store::load_personas(&fixture.1).unwrap();
    personas.cards[0].depiction = Some(crate::notify::store::PersonaDepiction {
        character_id: "gemini.cat".into(),
        enabled: false,
    });
    crate::notify::store::save_personas(
        &fixture.1,
        &personas,
        revision,
        "test",
        crate::storage::now(),
    )
    .unwrap();
    let before = crate::notify::store::load_personas(&fixture.1).unwrap();
    let mut profile = lookup(&fixture.1, "gpt.dragon").unwrap().unwrap().profile;
    profile.description.push_str("其他角色的新资料。");
    save(&fixture.1, profile, 1, "edit_other_character");
    assert_eq!(
        crate::notify::store::load_personas(&fixture.1).unwrap(),
        before
    );
    assert!(!super::super::self_context(&fixture.1).contains("当前选定角色形象："));
}

#[test]
fn retired_character_identity_stays_denied_without_profile_payload() {
    let fixture = TestStore::with_characters("profile-retired-identity");
    let profile = super::super::fixtures::profiles().remove(0);
    delete(&fixture.1, &profile.id, 1, "delete_original");
    let conn = knowledge::open(&fixture.1).unwrap();
    conn.execute(
        "DELETE FROM character_profiles WHERE character_id=?1",
        [&profile.id],
    )
    .unwrap();
    assert!(storage::denied_in(&conn, &entry_id(&profile.id)).unwrap());
    assert!(matches!(
        save_guarded(
            &fixture.1,
            &SaveRequest {
                profile,
                expected_revision: 0,
                operation: operation(&fixture.1, "recreate_retired"),
                enabled: true,
                impact_hash: None
            },
            &|| true
        ),
        Err(Error::Revoked)
    ));
}

#[test]
fn revoked_authority_rolls_back_character_mutation_and_receipt() {
    let fixture = TestStore::with_characters("profile-revoked-write");
    let mut profile = super::super::fixtures::profiles().remove(0);
    profile.description = "不得提交".into();
    let key = operation(&fixture.1, "revoked_save");
    let calls = std::cell::Cell::new(0usize);
    let before = lookup(&fixture.1, &profile.id).unwrap().unwrap().digest;
    let result = save_guarded(
        &fixture.1,
        &SaveRequest {
            profile: profile.clone(),
            expected_revision: 1,
            operation: key.clone(),
            enabled: true,
            impact_hash: None,
        },
        &|| {
            let count = calls.get();
            calls.set(count + 1);
            count < 2
        },
    );
    assert!(result.is_err());
    assert_eq!(
        lookup(&fixture.1, &profile.id).unwrap().unwrap().digest,
        before
    );
    assert!(matches!(
        receipts::operation_receipt(&fixture.1, &key),
        Err(Error::NotFound)
    ));
}

#[test]
fn publication_pending_refuses_new_profile_work_but_preserves_exact_receipts() {
    let fixture = TestStore::with_characters("profile-pending-receipt");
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
        Err(Error::Knowledge(knowledge::Error::PublicationPending))
    ));
    let receipt = receipts::operation_receipt(&fixture.1, &request.operation).unwrap();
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
        receipts::operation_receipt(&fixture.1, &next.operation),
        Err(Error::NotFound)
    ));
    database
        .execute_batch(
            "DROP TRIGGER fail_profile_edit_publication; DROP TABLE profile_edit_failpoint;",
        )
        .unwrap();
    bot_profile::repair_publication(&fixture.1).unwrap();
    save_guarded(&fixture.1, &next, &|| true).unwrap();
}

fn assert_publication_refusal(problem: Error) {
    let Error::Knowledge(knowledge::Error::Sync(problem)) = problem else {
        panic!("unexpected refusal: {problem:?}");
    };
    assert_eq!(
        bot_profile::refusal(&problem).unwrap().code(),
        "text_publication_pending"
    );
}

#[test]
fn profile_publication_preflight_observes_another_caller_after_lock_wait() {
    let fixture = TestStore::with_characters("profile-pending-lock-race");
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
    let blocked = TestStore::with_characters("profile-blocked-names");
    let independent = TestStore::with_characters("profile-independent-names");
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
    let fixture = TestStore::with_characters("profile-late-names");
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
fn empty_catalogue_stays_empty_after_restart_replication_and_reads() {
    let mut fixture = TestStore::with_characters("profile-empty-restart");
    let replica = TestStore::new("profile-empty-replica");
    for (index, profile) in super::super::fixtures::profiles().into_iter().enumerate() {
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
    assert!(names_snapshot(&fixture.1).unwrap().items.is_empty());
    assert!(lookup(&fixture.1, "deepseek.whale")
        .unwrap()
        .is_some_and(|record| !record.usable));
}

#[test]
fn delete_keeps_references_repairable_and_never_reseeds_after_copy() {
    let source = TestStore::with_characters("profile-delete-source");
    let replica = TestStore::new("profile-delete-replica");
    let (mut personas, revision) = crate::notify::store::load_personas(&source.1).unwrap();
    personas.cards[0].depiction = Some(crate::notify::store::PersonaDepiction {
        character_id: "deepseek.whale".into(),
        enabled: true,
    });
    crate::notify::store::save_personas(
        &source.1,
        &personas,
        revision,
        "test",
        crate::storage::now(),
    )
    .unwrap();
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
    let (mut personas, revision) = crate::notify::store::load_personas(&source.1).unwrap();
    personas.cards[0].depiction.as_mut().unwrap().enabled = false;
    crate::notify::store::save_personas(
        &source.1,
        &personas,
        revision,
        "test",
        crate::storage::now(),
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
    let fixture = TestStore::with_characters("profile-context-stamp");
    let original = lookup(&fixture.1, "gemini.cat").unwrap().unwrap();
    let before = stamp(&fixture.1).unwrap();
    let unchanged = stamp(&fixture.1).unwrap();
    knowledge::replication::edit_accounting_with(&fixture.1, |_| Ok::<_, Error>(())).unwrap();
    assert_eq!(before, stamp(&fixture.1).unwrap());
    assert_eq!(unchanged, stamp(&fixture.1).unwrap());
    let mut profile = original.profile.clone();
    profile.description.push_str("新增经过审核的描述。");
    save(&fixture.1, profile, 1, "edit_gemini");
    assert_ne!(before, stamp(&fixture.1).unwrap());
    assert!(!qualifications_current(
        &fixture.1,
        &BTreeMap::from([(original.profile.id.clone(), Some(original.qualification())),])
    )
    .unwrap());
    let (_, reads) = measure_reads(|| {
        for _ in 0..4 {
            stamp(&fixture.1).unwrap();
        }
    });
    assert_eq!(reads.cold_profile_rows + reads.selected_profile_rows, 0);
}

#[test]
fn typed_profile_validation_rejects_identity_unknown_source_and_unbounded_names() {
    let mut profile = super::super::fixtures::profiles().remove(0);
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
    let fixture = TestStore::with_characters("profile-pages");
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
        Err(Error::CatalogueChanged)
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
    let fixture = TestStore::with_characters("profile-marker-required");
    for (index, profile) in super::super::fixtures::profiles().into_iter().enumerate() {
        delete(&fixture.1, &profile.id, 1, &format!("retire_{index}"));
    }
    let conn = knowledge::open(&fixture.1).unwrap();
    conn.execute("DELETE FROM character_state", []).unwrap();
    assert!(matches!(
        validate_inventory_in(&conn),
        Err(Error::Invalid("characters_not_initialized"))
    ));
}

#[test]
fn disable_uses_current_impact_and_generic_edit_cannot_bypass_profile_editor() {
    let fixture = TestStore::with_characters("profile-impact");
    let profile = lookup(&fixture.1, "deepseek.whale").unwrap().unwrap();
    let impact = delete_preview(
        &fixture.1,
        &Target {
            id: profile.profile.id.clone(),
            expected_revision: 1,
        },
    )
    .unwrap();
    let (mut personas, revision) = crate::notify::store::load_personas(&fixture.1).unwrap();
    personas.cards[0].depiction = Some(crate::notify::store::PersonaDepiction {
        character_id: "deepseek.whale".into(),
        enabled: true,
    });
    crate::notify::store::save_personas(
        &fixture.1,
        &personas,
        revision,
        "test",
        crate::storage::now(),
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
        Err(Error::ImpactChanged)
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
}

#[test]
#[ignore = "bounded 256-profile persistence and decode pressure check"]
fn bounded_large_catalogue_full_alias_search_guard_and_capacity() {
    let fixture = TestStore::with_characters("profile-large-catalogue");
    for index in 9..256 {
        let mut profile = super::super::fixtures::profiles().remove(0);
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
            Err(Error::OperationEpochChanged) => {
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
            assert!(qualifications_current(
                &fixture.1,
                &selected
                    .iter()
                    .map(|record| { (record.profile.id.clone(), Some(record.qualification())) })
                    .collect()
            )
            .unwrap());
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
    let plan=conn.prepare("EXPLAIN QUERY PLAN SELECT id,digest FROM character_profiles WHERE character_id='test:173'").unwrap().query_map([],|row|row.get::<_,String>(3)).unwrap().collect::<Result<Vec<_>,_>>().unwrap().join("\n");
    assert!(plan.contains("INDEX"), "{plan}");
    let mut overflow = super::super::fixtures::profiles().remove(0);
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
    let fixture = TestStore::with_characters("profile-encoded-name-capacity");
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
                Err(Error::OperationEpochChanged) => {
                    request.operation = operation(&fixture.1, &request.operation.id)
                }
                Err(Error::Capacity("character_names")) => {
                    assert_eq!(knowledge::replication::receipt(&fixture.1).unwrap(), before);
                    assert!(lookup(&fixture.1, &request.profile.id).unwrap().is_none());
                    assert!(matches!(
                        receipts::operation_receipt(&fixture.1, &request.operation),
                        Err(Error::NotFound)
                    ));
                    let names = names_snapshot(&fixture.1).unwrap();
                    let mut attempted = names.items.clone();
                    attempted.push(name(
                        &StoredProfile {
                            profile: request.profile.clone(),
                            entry_id: entry_id(&request.profile.id),
                            revision: 1,
                            status: Status::Disabled,
                            created_at: 1,
                            updated_at: 1,
                            author: Authorship {
                                principal: "test".into(),
                                operation_id: "test".into(),
                            },
                        },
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
