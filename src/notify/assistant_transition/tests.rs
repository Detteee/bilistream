use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn predecessor() -> crate::notify::test_support::TestStore {
    let fixture = crate::notify::test_support::TestStore::new("assistant-transition");
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    bot_profile::publish_text(&fixture.1, &receipt).unwrap();
    predecessor_documents(&fixture.1);
    fixture
}

pub(super) fn predecessor_documents(store: &Store) {
    predecessor::initialize_fixture(&knowledge::open(store).unwrap()).unwrap();
    let mut config = serde_json::to_value(crate::notify::config::NotifyConfig::default()).unwrap();
    config["llm"]["aliases"] = serde_json::json!(["旧呼名"]);
    config["llm"]["knowledge_sources"] =
        serde_json::json!({"doc":{"reply":"always","caption":true}});
    store
        .transaction(move |tx| {
            tx.write(store::CONFIG_RECORD, config)?;
            tx.write(
                persona::PERSONA_RECORD,
                serde_json::json!({
                    "revision":2,"updated_by":"test","updated_at":5,"default_id":"c1",
                    "cards":[{"id":"c1","name":"原人格","content":"保留人格内容","updated_at":5}]
                }),
            )?;
            let mut profile = tx.read(bot_profile::RECORD)?.unwrap().value;
            profile["schema"] = serde_json::json!(7);
            tx.write(bot_profile::RECORD, profile)?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn preview_preserves_state_and_incomplete_conversion_cannot_start() {
    let fresh = crate::notify::test_support::TestStore::new("assistant-current-format");
    assert!(prepare(&fresh.1).is_err());
    let fixture = predecessor();
    let before = fixture.1.read(persona::PERSONA_RECORD).unwrap().unwrap();
    let plan = prepare(&fixture.1).unwrap();
    assert!(plan.blockers.is_empty());
    let persona = plan.persona.as_ref().unwrap();
    assert_eq!(
        persona
            .document
            .cards
            .iter()
            .find(|card| card.id == "c1")
            .unwrap()
            .aliases,
        vec!["旧呼名"]
    );
    let config = plan.configuration.as_ref().unwrap();
    assert!(config.pointer("/llm/aliases").is_none());
    assert_eq!(
        config.pointer("/llm/knowledge_sources/doc/reply").unwrap(),
        "priority_excerpt"
    );
    assert_eq!(
        fixture
            .1
            .read(persona::PERSONA_RECORD)
            .unwrap()
            .unwrap()
            .value,
        before.value
    );
    let mut incomplete = plan.clone();
    incomplete
        .blockers
        .push("character_domain_conversion_pending".into());
    incomplete.id = plan_id(&incomplete);
    assert!(begin(&fixture.1, &incomplete, Arc::new(|| true)).is_err());
    assert!(!pending(&fixture.1).unwrap());
}

#[test]
fn interrupted_sql_to_store_transition_resumes_original_checkpoint() {
    let fixture = predecessor();
    let plan = prepare(&fixture.1).unwrap();
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    assert!(pending(&fixture.1).unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    let current = Arc::new(move || calls.fetch_add(1, Ordering::SeqCst) < 3);
    assert!(resume(&fixture.1, current, &|| true).is_err());
    let conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT plan_id FROM assistant_transition_sql WHERE singleton=1",
            [],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        plan.id
    );
    assert_eq!(
        checkpoint(&fixture.1).unwrap().unwrap().phase,
        Phase::Prepared
    );
    assert_eq!(prepare(&fixture.1).unwrap(), plan);
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    assert!(!pending(&fixture.1).unwrap());
    assert_eq!(current_plan(&fixture.1).unwrap(), Some(plan.clone()));
    assert!(prepare(&fixture.1).is_err());
    let saved = persona::persona_copy(fixture.1.read(persona::PERSONA_RECORD).unwrap()).unwrap();
    assert_eq!(saved, plan.persona.unwrap().document);
    let revision = fixture.1.revision(persona::PERSONA_RECORD).unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    assert_eq!(
        fixture.1.revision(persona::PERSONA_RECORD).unwrap(),
        revision
    );
}

#[test]
fn committed_store_images_resume_exact_revisions_and_reject_rewrites() {
    for rewrite in [false, true] {
        let fixture = predecessor();
        let plan = prepare(&fixture.1).unwrap();
        begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        assert!(resume(
            &fixture.1,
            Arc::new(move || calls.fetch_add(1, Ordering::SeqCst) < 5),
            &|| true
        )
        .is_err());
        let saved = checkpoint(&fixture.1).unwrap().unwrap();
        assert_eq!(saved.phase, Phase::StoreCommitted);
        for name in [persona::PERSONA_RECORD, store::CONFIG_RECORD] {
            let document = fixture.1.read(name).unwrap().unwrap();
            assert_eq!(saved.after[name], captured(Some(&document)));
            assert!(document.revision > plan.before[name].revision.unwrap() + 1);
        }
        if rewrite {
            let document = fixture.1.read(persona::PERSONA_RECORD).unwrap().unwrap();
            fixture
                .1
                .write(persona::PERSONA_RECORD, document.value)
                .unwrap();
            assert!(resume(&fixture.1, Arc::new(|| true), &|| true).is_err());
            assert!(pending(&fixture.1).unwrap());
        } else {
            resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
            assert!(!pending(&fixture.1).unwrap());
            assert_eq!(current_plan(&fixture.1).unwrap(), Some(plan));
        }
    }
}

#[test]
fn changed_store_before_image_and_active_calls_refuse_conversion() {
    let fixture = predecessor();
    let plan = prepare(&fixture.1).unwrap();
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    assert!(resume(&fixture.1, Arc::new(|| true), &|| false).is_err());
    assert_eq!(
        checkpoint(&fixture.1).unwrap().unwrap().phase,
        Phase::Prepared
    );
    fixture
        .1
        .transaction(|tx| {
            let mut document = tx.read(persona::PERSONA_RECORD)?.unwrap();
            document.value["cards"][0]["content"] = serde_json::json!("期间修改");
            tx.write(persona::PERSONA_RECORD, document.value)?;
            Ok(())
        })
        .unwrap();
    assert!(resume(&fixture.1, Arc::new(|| true), &|| true).is_err());
    assert!(pending(&fixture.1).unwrap());
    assert_eq!(
        fixture
            .1
            .read(persona::PERSONA_RECORD)
            .unwrap()
            .unwrap()
            .value["cards"][0]["content"],
        "期间修改"
    );
}

fn legacy_row(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    kind: &str,
    data: serde_json::Value,
    revision: u64,
    at: u64,
) {
    let body =
        serde_json::to_string(&serde_json::json!({"schema":3,"value":{"record":kind,"data":data}}))
            .unwrap();
    let meta = knowledge::DocMeta {
        id: format!("learning_{key}"),
        title: String::new(),
        filename: String::new(),
        created_at: at,
        updated_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(vec![]),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Learning,
        revision,
        publication: None,
    };
    let raw = serde_json::to_string(&meta).unwrap();
    let digest = knowledge::replication::document_digest(&raw, &body);
    tx.execute("INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body) VALUES(?1,?2,'','','','',?3,?4,?5,?6,?7)", params![meta.id,kind,at,body.len(),raw,digest,body]).unwrap();
}

fn publish_fixture_sql(store: &Store, edit: impl FnOnce(&rusqlite::Transaction<'_>)) {
    let mut conn = knowledge::open(store).unwrap();
    let tx = conn.transaction().unwrap();
    edit(&tx);
    let receipt = predecessor::receipt_in(&tx).unwrap();
    tx.execute(
        "UPDATE knowledge_meta SET value=?1 WHERE name='replication_receipt_v1'",
        [&receipt],
    )
    .unwrap();
    tx.commit().unwrap();
    store
        .transaction(move |tx| {
            let mut meta = tx.read(bot_profile::RECORD)?.unwrap().value;
            meta["knowledge_receipt"] = serde_json::json!(receipt);
            tx.write(bot_profile::RECORD, meta)?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn reset_keeps_attempts_authored_notes_names_and_document_bytes_across_recovery() {
    use crate::notify::{
        assistant_transition::predecessor as old,
        scope::{Audience, Domain, Origin},
    };
    use serde_json::json;
    let fixture = crate::notify::test_support::TestStore::new("assistant-reset-combined");
    // Publication setup uses the current fixture API before replacing its SQL
    // representation with the installed predecessor envelope.
    let (id, body, root) = knowledge::publication::transition::tests::predecessor(&fixture.1);
    predecessor_documents(&fixture.1);
    let audience = Audience::Member {
        domain: Domain::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        },
        origin: Origin::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        },
        key: "0123456789abcdef".into(),
    };
    let mut evidence = old::Evidence {
        id: String::new(),
        source: old::Source::Administrator {
            principal: "operator".into(),
            operation_id: "authored_note".into(),
        },
        audience: audience.clone(),
        public_topic: false,
        observed_at: 5,
        occurred_at: None,
        excerpt: "人工备注".into(),
    };
    evidence.id = evidence.source_id();
    let value = old::Value {
        kind: old::Kind::MemberNote,
        topic: "member".into(),
        predicate: "note".into(),
        text: "管理员确认的备注".into(),
        context: String::new(),
        audience,
        status: old::Status::Disabled,
        evidence_ids: vec![evidence.id.clone()],
        valid_from: Some(4),
        expires_at: None,
    };
    let entry = old::Entry {
        id: value.identity(),
        revision: 2,
        change_id: "lc_note".into(),
        batch_id: String::new(),
        created_at: 4,
        updated_at: 5,
        value,
    };
    let change = old::Change {
        id: entry.change_id.clone(),
        target_id: entry.id.clone(),
        batch_id: String::new(),
        at: 5,
        author: old::Author::Operator,
        before: None,
        after: entry.clone(),
        reverts: None,
        reviewed_at: None,
        sequence: 0,
        revert_fields: vec![],
    };
    let attempts = json!([
        {"kind":"model","source":"b".repeat(64),"at":crate::storage::now()},
        {"kind":"page","source":"b".repeat(64),"at":crate::storage::now()+100}
    ]);
    publish_fixture_sql(&fixture.1, |tx| {
        legacy_row(tx, &evidence.id, "evidence", json!(evidence), 1, 5);
        legacy_row(tx, &entry.id, "entry", json!(entry), 2, 5);
        legacy_row(tx, &change.id, "change", json!(change), 2, 5);
        legacy_row(
            tx,
            "budget",
            "budget",
            attempts.clone(),
            1,
            crate::storage::now() + 100,
        );
        legacy_row(
            tx,
            "lb_interrupted",
            "batch",
            json!({"finished_at":null,"usage_complete":false,"results":[{"status":"pending"}],"usage":{"model_attempts":1,"search_requests":0,"page_requests":1}}),
            1,
            5,
        );
    });
    let mut memory = memory::empty_copy();
    memory["schema"] = json!(3);
    memory["salt"] = json!("c".repeat(64));
    memory["members"] = json!([{"local_id":7,"key":"0123456789abcdef","label":"保留称呼","facts":"来源不明的旧事实","at":5,"names":{}}]);
    memory["episodes"] =
        json!([{"local_id":7,"text":"旧自动摘要","at":5,"importance":3,"expires_at":0}]);
    fixture.1.write(memory::MEMORY_RECORD, memory).unwrap();
    let plan = prepare(&fixture.1).unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert_eq!(plan.memory.retained_notes, 1);
    assert_eq!(plan.memory.retained_members, 1);
    assert_eq!(plan.memory.removed_episodes, 1);
    assert_eq!(plan.memory.quarantined[0].text, "来源不明的旧事实");
    let unfinished = plan.learning.unfinished.clone();
    assert_eq!(unfinished.len(), 1);
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&count);
    assert!(resume(
        &fixture.1,
        Arc::new(move || calls.fetch_add(1, Ordering::SeqCst) < 3),
        &|| true
    )
    .is_err());
    assert_eq!(
        fixture
            .1
            .read(memory::MEMORY_RECORD)
            .unwrap()
            .unwrap()
            .value["members"][0]["facts"],
        "来源不明的旧事实"
    );
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    let conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='learning_records'",
            [],
            |row| row.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_inventory", [], |row| row
            .get::<_, usize>(0))
            .unwrap(),
        0
    );
    let budget: String = conn
        .query_row(
            "SELECT body FROM learning_accounting WHERE id='learning_run_budget'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&budget).unwrap()["value"]["attempts"],
        attempts
    );
    let memory = fixture
        .1
        .read(memory::MEMORY_RECORD)
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(memory["members"][0]["label"], "保留称呼");
    assert!(memory["members"][0].get("facts").is_none());
    assert_eq!(memory["salt"], "c".repeat(64));
    assert_eq!(memory["notes"][0]["text"], "管理员确认的备注");
    assert_eq!(memory["notes"][0]["enabled"], false);
    assert_eq!(memory["notes"][0]["valid_from"], 4);
    assert!(memory.get("episodes").is_none());
    assert_eq!(knowledge::get_document(&fixture.1, &id).unwrap().body, body);
    assert!(knowledge::publication::root_denied_in(&conn, &root).unwrap());
    let published = bot_profile::load(&fixture.1).unwrap().unwrap();
    assert!(!published.text_pending);
    assert_eq!(
        published.knowledge_receipt,
        knowledge::replication::receipt(&fixture.1).unwrap()
    );
    let revision = fixture.1.revision(memory::MEMORY_RECORD).unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    assert_eq!(fixture.1.revision(memory::MEMORY_RECORD).unwrap(), revision);
    let archived = current_plan(&fixture.1)
        .unwrap()
        .unwrap()
        .learning
        .unfinished;
    assert_eq!(archived, unfinished);
    let batch: serde_json::Value = serde_json::from_str(&archived[0].body).unwrap();
    assert_eq!(batch["value"]["data"]["usage_complete"], false);
    assert_eq!(batch["value"]["data"]["usage"]["model_attempts"], 1);
    assert_eq!(archived[0].retirement_status, "unknown");
}

#[test]
fn reset_preserves_unfinalized_batch_and_refuses_changed_sql_before_image() {
    let fixture = predecessor();
    publish_fixture_sql(&fixture.1, |tx| {
        legacy_row(
            tx,
            "lb_pending",
            "batch",
            serde_json::json!({"finished_at":null,"usage_complete":false,"results":[{"status":"pending"}]}),
            1,
            5,
        );
    });
    let plan = prepare(&fixture.1).unwrap();
    assert!(plan.blockers.is_empty());
    assert_eq!(plan.learning.unfinished.len(), 1);
    assert_eq!(plan.learning.unfinished[0].retirement_status, "unknown");
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let tx = conn.transaction().unwrap();
    legacy_row(
        &tx,
        "budget",
        "budget",
        serde_json::json!([{ "kind":"model", "source":"d".repeat(64), "at":5 }]),
        1,
        5,
    );
    knowledge::replication::refresh_receipt(&tx).unwrap();
    tx.commit().unwrap();
    assert!(resume(&fixture.1, Arc::new(|| true), &|| true).is_err());
    assert!(pending(&fixture.1).unwrap());
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='learning_records'",
            [],
            |row| row.get::<_, usize>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn conversion_preserves_explicit_source_modes_beyond_256_documents() {
    use crate::notify::config::KnowledgeReply;
    let fixture = predecessor();
    let body = "保留文档内容";
    publish_fixture_sql(&fixture.1, |tx| {
        for index in 0..260 {
            let meta = knowledge::DocMeta {
                id: format!("document_{index:03}"),
                title: "文档".into(),
                filename: "document.txt".into(),
                created_at: 5,
                updated_at: 5,
                bytes: body.len() as u64,
                chunk_count: 1,
                scope: knowledge::Scope::local_ids(vec![7]),
                source_pack: String::new(),
                source_path: String::new(),
                pack_version: String::new(),
                kind: knowledge::DocKind::Document,
                revision: 1,
                publication: None,
            };
            let raw = serde_json::to_string(&meta).unwrap();
            let digest = knowledge::replication::document_digest(&raw, body);
            tx.execute("INSERT INTO docs(id,title,filename,created_at,updated_at,bytes,chunk_count,body,scope_json,kind,revision) VALUES(?1,?2,?3,5,5,?4,1,?5,?6,'document',1)",
                params![meta.id,meta.title,meta.filename,meta.bytes,body,serde_json::to_string(&meta.scope).unwrap()]).unwrap();
            tx.execute(
                "INSERT INTO knowledge_digests(doc_id,digest,meta_json) VALUES(?1,?2,?3)",
                params![meta.id, digest, raw],
            )
            .unwrap();
        }
    });
    fixture
        .1
        .transaction(|tx| {
            let mut value = tx.read(store::CONFIG_RECORD)?.unwrap().value;
            value["llm"]["knowledge"] = serde_json::json!(true);
            value["llm"]["knowledge_sources"] = serde_json::Value::Null;
            value["llm"]["knowledge_prefer_docs"] = serde_json::json!(["document_000"]);
            value["llm"]["caption_prefer_docs"] = serde_json::json!(["document_259"]);
            tx.write(store::CONFIG_RECORD, value)?;
            Ok(())
        })
        .unwrap();
    let plan = prepare(&fixture.1).unwrap();
    assert_eq!(
        plan.configuration.as_ref().unwrap()["llm"]["knowledge_sources"]
            .as_object()
            .unwrap()
            .len(),
        260
    );
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    let (config, _) = store::load_config(&fixture.1).unwrap();
    let sources = config.llm.sources().unwrap();
    assert_eq!(sources.len(), 260);
    let reply = knowledge::SourcePlan::of(&config.llm);
    let granted = knowledge::SourcePlan::for_bilibili(&config.llm, sources);
    for policy in [reply, granted] {
        assert_eq!(
            policy
                .usage("document_000", "", knowledge::DocKind::Document)
                .reply,
            KnowledgeReply::PriorityExcerpt
        );
        for index in 1..260 {
            let usage = policy.usage(
                &format!("document_{index:03}"),
                "",
                knowledge::DocKind::Document,
            );
            assert_eq!(
                usage.reply,
                KnowledgeReply::Off,
                "document {index} was re-enabled"
            );
            assert_eq!(usage.caption, index == 259);
        }
    }
    assert_eq!(
        knowledge::get_document(&fixture.1, "document_259")
            .unwrap()
            .body,
        body
    );
}

#[test]
fn retained_image_and_bilibili_policy_move_once_to_current_authorities() {
    use crate::danmaku_bot::{account, policy};
    let fixture = predecessor();
    publish_fixture_sql(&fixture.1, |tx| {
        tx.execute("DELETE FROM plugin_registry", []).unwrap();
    });
    fixture.1.transaction(|tx| {
        let mut config=tx.read(store::CONFIG_RECORD)?.unwrap().value;
        config["llm"]["planner_routes"]=serde_json::json!([{"provider_id":"planner","model_id":"plan"}]);
        config["llm"]["image_generation"]=serde_json::json!({"enabled":true,"provider_id":"images","model_id":"image","per_group_hourly":7});
        tx.write(store::CONFIG_RECORD,config)?;
        tx.write(policy::RECORD,serde_json::json!({"stamp":{"sequence":4,"writer":"previous"},"policy":{"enabled":true,"talk":37,"episodic":true,"knowledge_docs":{"document":{"reply":"always","caption":true}}}}))?;
        tx.write(account::RECORD,serde_json::to_value(account::Record::default()).unwrap())?;
        Ok(())
    }).unwrap();
    assert!(plugins::image_configuration(&fixture.1).is_err());
    assert!(policy::load(&fixture.1).is_err());
    let account_before = fixture.1.read(account::RECORD).unwrap().unwrap();
    let plan = prepare(&fixture.1).unwrap();
    assert!(plan.configuration.as_ref().unwrap()["llm"]
        .get("image_generation")
        .is_none());
    assert!(plan.configuration.as_ref().unwrap()["llm"]
        .get("planner_routes")
        .is_none());
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    let image = plugins::image_configuration(&fixture.1).unwrap();
    assert!(image.enabled);
    assert_eq!(image.generation, 1);
    assert_eq!(image.settings.per_group_hourly, 7);
    assert_eq!(image.settings.planner_routes[0].provider_id, "planner");
    let (policy, _) = policy::load(&fixture.1).unwrap();
    assert!(policy.chat_enabled());
    assert_eq!(policy.talk.value(), 37);
    assert_eq!(
        policy.knowledge_docs["document"].reply,
        crate::notify::config::KnowledgeReply::PriorityExcerpt
    );
    let after = fixture.1.read(account::RECORD).unwrap().unwrap();
    assert_eq!(captured(Some(&after)), captured(Some(&account_before)));
    let revision = fixture
        .1
        .revision(crate::danmaku_bot::policy::RECORD)
        .unwrap();
    resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
    assert_eq!(
        fixture
            .1
            .revision(crate::danmaku_bot::policy::RECORD)
            .unwrap(),
        revision
    );
}

#[test]
fn pending_transition_revokes_previously_admitted_bilibili_account_writer() {
    let fixture = predecessor();
    let mut config = crate::test_support::config("local", 0);
    config.cluster.enabled = false;
    fixture
        .1
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    let guard = crate::danmaku_bot::account::WriterGuard::capture(&fixture.1, &config).unwrap();
    let plan = prepare(&fixture.1).unwrap();
    begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    assert!(fixture.1.transaction(move |tx| guard.check(tx)).is_err());
    assert!(crate::danmaku_bot::account::WriterGuard::capture(&fixture.1, &config).is_err());
    assert!(crate::danmaku_bot::sync::export(&fixture.1).is_err());
    fixture
        .1
        .write("cookies.json", serde_json::json!({"changed":true}))
        .unwrap();
    assert!(resume(&fixture.1, Arc::new(|| true), &|| true).is_err());
    assert!(pending(&fixture.1).unwrap());
}
