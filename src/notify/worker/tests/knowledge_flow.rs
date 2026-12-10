use super::*;
use crate::notify::config::{KnowledgeReply, KnowledgeSource};
use crate::notify::llm::{knowledge, packs};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};

const PACK_ID: &str = "knowledge-fixture";
const PACK_PATH: &str = "notes/knowledge.md";
const PACK_TITLE: &str = "测试组合甲资料";
const PACK_BODY: &str = "测试组合甲指测试成员甲与测试成员乙，限定于本测试频道。";
const OTHER_GROUP: &str = "G2A2B3C4D5E6F708192A3B4C5D6E7F80";

fn pack_archive() -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let manifest = json!({
        "id": PACK_ID,
        "title": "知识链路夹具",
        "version": "fixture-1",
        "files": [{
            "path": PACK_PATH,
            "title": PACK_TITLE,
            "bytes": PACK_BODY.len(),
            "uploadable": true,
            "priority": 1
        }]
    });
    archive.start_file("manifest.json", options).unwrap();
    archive.write_all(manifest.to_string().as_bytes()).unwrap();
    archive.start_file(PACK_PATH, options).unwrap();
    archive.write_all(PACK_BODY.as_bytes()).unwrap();
    archive.finish().unwrap().into_inner()
}

#[tokio::test]
async fn installed_pack_import_selection_and_scope_reach_worker_wire_and_qq() {
    crate::install_crypto_provider();
    let archive = pack_archive();
    for (case, imported, usage, group, local_id, expected_fact) in [
        (
            "installed_only",
            false,
            KnowledgeReply::PriorityExcerpt,
            GROUP,
            1,
            false,
        ),
        (
            "selected",
            true,
            KnowledgeReply::PriorityExcerpt,
            GROUP,
            1,
            true,
        ),
        ("off", true, KnowledgeReply::Off, GROUP, 1, false),
        (
            "other_group",
            true,
            KnowledgeReply::PriorityExcerpt,
            OTHER_GROUP,
            2,
            false,
        ),
    ] {
        let response = if expected_fact {
            "测试组合甲在本测试频道指测试成员甲与测试成员乙。"
        } else {
            "当前没有可用的测试组合甲资料。"
        };
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer(response))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        crate::notify::groups::discovered(&store, OTHER_GROUP, 11, "solo").unwrap();
        let roster_revision = crate::notify::groups::load(&store).unwrap().revision;
        crate::notify::groups::save_changes(
            &store,
            roster_revision,
            crate::notify::groups::RosterEdit {
                enabled: &[(2, true)],
                assistant: &[(2, true)],
                rename: None,
            },
            "solo",
            20,
        )
        .unwrap();
        let (mut cfg, revision) = store::load_config(&store).unwrap();
        cfg.llm.auto = false;
        cfg.llm.knowledge = true;
        cfg.llm.tools.meme_glossary_enabled = false;
        cfg.llm.knowledge_sources = Some(BTreeMap::from([(
            format!("pack:{PACK_ID}"),
            KnowledgeSource {
                reply: usage,
                caption: false,
            },
        )]));
        store::save_config(&store, &cfg, revision).unwrap();

        let installed = packs::install_zip(&store, &archive, false).unwrap();
        assert_eq!(installed.id, PACK_ID);
        assert_eq!(installed.version, "fixture-1");
        assert!(knowledge::list(&store).unwrap().is_empty());
        let document = if imported {
            let result = packs::import_paths(
                &store,
                &installed.id,
                &[PACK_PATH.into()],
                knowledge::Scope::local_ids(vec![1]),
            )
            .unwrap();
            assert!(result.skipped.is_empty());
            assert!(result.publication_pending.is_none());
            assert_eq!(result.imported.len(), 1);
            let item = &result.imported[0];
            assert!(item.ok);
            assert_eq!(item.path, PACK_PATH);
            let document = knowledge::get_document(&store, item.doc_id.as_ref().unwrap()).unwrap();
            assert_eq!(document.body, PACK_BODY);
            assert_eq!(document.meta.revision, 1);
            assert_eq!(document.meta.source_pack, PACK_ID);
            assert_eq!(document.meta.source_path, PACK_PATH);
            assert_eq!(document.meta.pack_version, "fixture-1");
            assert_eq!(document.meta.scope, knowledge::Scope::local_ids(vec![1]));
            Some(document.meta)
        } else {
            None
        };

        let (mut worker, now) = worker_with(&store).await;
        let question = "<@!BOTID> 测试组合甲指的是谁？";
        let mut event = at(question, case, now);
        if let GatewayEvent::GroupAt { openid, .. } = &mut event {
            *openid = group.into();
        }
        worker.handle_gateway_event(event).await;
        let messages = wait_messages(&mock, 1).await;
        assert_eq!(
            relay.calls(),
            1,
            "{case}: target={:?}, owner={}, baseline={}, profile={:?}, decisions={:?}",
            worker.roster.assistant_target(group),
            worker.gateway_owner,
            worker.control_baseline,
            worker.bot_profile.reason,
            worker.participation.lock().unwrap().snapshot(now).decisions,
        );
        assert_eq!(
            messages.len(),
            1,
            "{case}: profile={:?}, decisions={:?}",
            worker.bot_profile.reason,
            worker.participation.lock().unwrap().snapshot(now).decisions,
        );
        assert_eq!(messages[0].0, group, "{case}");
        assert_eq!(messages[0].1["content"], response, "{case}");
        assert_eq!(messages[0].1["msg_id"], case, "{case}");
        tokio::time::timeout(Duration::from_secs(3), async {
            while memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(local_id)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("group reply must finish before its Store is removed");
        assert!(
            worker
                .llm_memory
                .lock()
                .unwrap()
                .was_said(memory::Scope::Group(local_id), "msg-1"),
            "{case}"
        );
        let requests = relay.requests();
        assert_eq!(requests.len(), 1, "{case}");
        let reference = reference_message(&requests[0].1);
        assert_eq!(
            reference.contains("测试成员甲与测试成员乙"),
            expected_fact,
            "{case}: {reference}"
        );
        assert_eq!(
            reference.contains(PACK_TITLE),
            expected_fact,
            "{case}: {reference}"
        );
        if expected_fact {
            assert!(reference.contains("限定于本测试频道"));
            assert_eq!(reference.matches("测试成员甲与测试成员乙").count(), 1);
        }
        if let Some(document) = document {
            assert_eq!(knowledge::list(&store).unwrap(), vec![document], "{case}");
        } else {
            assert!(knowledge::list(&store).unwrap().is_empty());
        }
    }
}
