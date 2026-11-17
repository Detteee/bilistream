use super::*;
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
use crate::notify::llm::{
    knowledge,
    memory::{self, Memory, Scope},
    room::{LogLine, Speaker},
};
use std::collections::BTreeMap;

use crate::notify::test_support::TestStore;

#[test]
fn mixed_platform_capacity_and_retired_drop_preserve_current_lease() {
    let shared = Arc::new(Mutex::new(Memory::new()));
    let qq = Memory::begin(&shared, Scope::Group(42)).unwrap();
    let bili = Memory::begin(&shared, Scope::Bilibili(42)).unwrap();
    assert!(Memory::begin(&shared, Scope::Direct).is_none());
    memory::lock(&shared).rotate_bilibili();
    let replacement = Memory::begin(&shared, Scope::Bilibili(42)).unwrap();
    drop(bili);
    assert!(Memory::begin(&shared, Scope::Direct).is_none());
    assert!(qq.is_current());
    assert!(replacement.is_current());
    let first = Memory::begin_consolidation(&shared).unwrap();
    let second = Memory::begin_consolidation(&shared).unwrap();
    assert!(Memory::begin_consolidation(&shared).is_none());
    drop(first);
    assert!(Memory::begin_consolidation(&shared).is_some());
    drop(second);
    let salt = "0123456789abcdef0123456789abcdef";
    assert_ne!(
        memory::member_key(salt, Scope::Group(42), "123"),
        memory::member_key(salt, Scope::Bilibili(42), "123")
    );
}

#[test]
fn explicit_bili_grant_retrieves_middle_document_but_keeps_qq_local_private() {
    let tmp = TestStore::new("bili-core");
    let body = format!(
        "序言\n\n{}\n\nOreApo是橘ひなの和Kamito的组合。OTBN是三人组合。\n\n{}\n\n深夜联动的补充约定。",
        "开头资料。".repeat(300),
        "中段资料。".repeat(300)
    );
    let public = knowledge::upload(
        &tmp.1,
        "vspo.md",
        "VSPO",
        body.as_bytes(),
        knowledge::Scope::all(),
    )
    .unwrap();
    let private = knowledge::upload(
        &tmp.1,
        "private.md",
        "private",
        "OreApo群内私密备忘".as_bytes(),
        knowledge::Scope::local_ids(vec![42]),
    )
    .unwrap();
    let cfg = LlmConfig {
        knowledge: true,
        ..Default::default()
    };
    let empty = knowledge::SourcePlan::for_bilibili(&cfg, BTreeMap::new());
    assert!(empty.reply(&tmp.1, "OreApo", None, vec![]).is_empty());
    let usage = KnowledgeSource {
        reply: KnowledgeReply::OnDemand,
        caption: true,
    };
    let plan = knowledge::SourcePlan::for_bilibili(
        &cfg,
        BTreeMap::from([(public.id, usage), (private.id, usage)]),
    );
    let hits = plan.reply(&tmp.1, "OreApo", None, vec![]).join("\n");
    assert!(hits.contains("Kamito"), "{hits}");
    assert!(!hits.contains("私密"), "{hits}");
    assert!(plan
        .reply(&tmp.1, "深夜联动", None, vec![])
        .join("\n")
        .contains("补充约定"));
    assert!(knowledge::SourcePlan::of(&cfg)
        .reply(&tmp.1, "OreApo", Some(42), vec![])
        .join("\n")
        .contains("私密"));
}

#[test]
#[ignore = "requires the operator's actual VSPO corpus via BILISTREAM_REVIEW_KNOWLEDGE"]
fn operator_vspo_corpus_retrieves_granted_relations_and_late_sections() {
    let file = std::env::var("BILISTREAM_REVIEW_KNOWLEDGE").expect("operator document path");
    let bytes = std::fs::read(file).unwrap();
    assert!(
        bytes.len() > 60_000,
        "probe uses the complete operator document"
    );
    let temp = TestStore::new("bili-operator-vspo");
    let doc = knowledge::upload(
        &temp.1,
        "vspo-relationships.md",
        "VSPO",
        &bytes,
        knowledge::Scope::all(),
    )
    .unwrap();
    let cfg = LlmConfig {
        knowledge: true,
        ..Default::default()
    };
    let plan = knowledge::SourcePlan::for_bilibili(
        &cfg,
        BTreeMap::from([(
            doc.id.clone(),
            KnowledgeSource {
                reply: KnowledgeReply::OnDemand,
                caption: true,
            },
        )]),
    );
    let absent = knowledge::SourcePlan::for_bilibili(&cfg, BTreeMap::new());
    for (query, expected) in [
        ("OreApo是啥", vec!["橘ひなの", "Kamito"]),
        ("OTBN 是指？", vec!["一ノ瀬うるは", "橘ひなの", "八雲べに"]),
        ("Senchinels", vec!["紫宮るな", "Nakiri Ayame"]),
    ] {
        let reply = plan.reply(&temp.1, query, None, vec![]).join("\n");
        let tools = plan.tool_search(&temp.1, query, None).unwrap().join("\n");
        let caption = plan.caption(&temp.1, query).join("\n");
        for term in expected {
            assert!(reply.contains(term), "reply missed {query}: {term}");
            assert!(tools.contains(term), "tool missed {query}: {term}");
            assert!(caption.contains(term), "caption missed {query}: {term}");
        }
        assert!(absent.reply(&temp.1, query, None, vec![]).is_empty());
    }
    println!("complete VSPO corpus: {} bytes; reply/tool/caption retrieval passed for OreApo, OTBN and late-file Senchinels", bytes.len());
}

#[test]
fn corrected_echo_reclassifies_once_and_main_manual_chat_remains() {
    let mut book = ParticipationBook::default();
    let key = group(12);
    book.entry_from(
        &key,
        10,
        LogLine::member(10, Some("main"), "手动说的话", false, false, "manual"),
        Signal::Skip,
        Some("main"),
    );
    book.entry_from(
        &key,
        11,
        LogLine::member(11, Some("bot"), "实际通知", false, false, "wire1"),
        Signal::Skip,
        Some("bot"),
    );
    book.note_notice(&key, 11, "实际通知", "wire1");
    let transcript = book.transcript(&key, "", 12, llm::room::TranscriptBudget::default());
    assert_eq!(transcript.said.len(), 2);
    assert!(matches!(
        transcript.said[0].line.speaker,
        Speaker::Member(_)
    ));
    assert_eq!(transcript.said[1].line.speaker, Speaker::Bot);
    assert!(transcript.said[1].line.notice);
}

#[test]
fn bilingual_judge_receives_trusted_transport_scene() {
    let situation = llm::decide::Situation {
        bilibili: true,
        line: "大肥鱼你怎么看".into(),
        ..Default::default()
    };
    let chat = llm::decide::chat_request("model", &situation);
    assert!(chat["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("Bilibili"));
    assert!(!chat["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("a QQ reply"));
    let typed = llm::decide::request("model", &situation);
    assert!(typed["questions"]["should_reply"]["instructions"]
        .as_str()
        .unwrap()
        .contains("Bilibili"));
}

#[tokio::test]
async fn shared_generation_sends_bili_scene_history_and_granted_knowledge_to_real_model_wire() {
    use crate::notify::config::{LlmModel, Provider};
    use axum::{extract::State, routing::post, Json, Router};
    use serde_json::{json, Value};
    type Captured = Arc<Mutex<Vec<Value>>>;
    async fn reply(State(seen): State<Captured>, Json(value): Json<Value>) -> Json<Value> {
        seen.lock().unwrap().push(value);
        Json(json!({"choices":[{"message":{"content":"YT联动在继续"}}]}))
    }
    crate::install_crypto_provider();
    let _stats = llm::tools::STATS_TEST_LOCK.lock().await;
    let tmp = TestStore::new("bili-core");
    let mut config = crate::test_support::config("bili-core", 1);
    config.cluster.enabled = false;
    config.bililive.room = 42;
    tmp.1
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    let binding = llm::memory_binding::snapshot(&tmp.1, Scope::Bilibili(42), (0, 0, 0, 0))
        .expect("the fixture must use the configured Bilibili room");
    assert!(binding.is_current(&tmp.1, binding.source_binding));
    let document = knowledge::upload(
        &tmp.1,
        "vspo.md",
        "VSPO",
        "OreApo：Kamito和橘ひなの的组合".as_bytes(),
        knowledge::Scope::all(),
    )
    .unwrap();
    let cfg = LlmConfig {
        knowledge: true,
        ..Default::default()
    };
    let sources = knowledge::SourcePlan::for_bilibili(
        &cfg,
        BTreeMap::from([(
            document.id,
            KnowledgeSource {
                reply: KnowledgeReply::OnDemand,
                caption: false,
            },
        )]),
    );
    let seen: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/chat/completions", post(reply))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let model = LlmModel {
        id: "test".into(),
        max_tokens: 128,
        ..Default::default()
    };
    let plan = llm::ReplyPlan {
        reply: vec![llm::Route::new(
            &Provider::default(),
            store::LlmProvider::new("test", &base, "key"),
            model,
        )],
        vision: None,
    };
    let memory = Arc::new(Mutex::new(Memory::new()));
    let lease = Memory::begin(&memory, Scope::Bilibili(42)).unwrap();
    let mut log = llm::room::RoomLog::default();
    log.push(LogLine::member(
        100,
        Some("viewer"),
        "刚刚在聊OreApo",
        false,
        false,
        "before",
    ));
    log.push(LogLine::notice(101, "实际开播附句", "notice"));
    let transcript = log.transcript("question", 102, llm::room::TranscriptBudget::default());
    let http = llm::complete::client();
    let sticker_hints = vec!["bili0（困猫）：困倦，准备睡觉".to_owned()];
    let request = llm::generation::Request {
        http: &http,
        plan: &plan,
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        store: &tmp.1,
        memory: &memory,
        lease: &lease,
        live: None,
        user_text: "OreApo是什么",
        trigger: llm::Trigger::NameHit,
        purpose: llm::decide::Purpose::Conversation,
        usage_context: None,
        speaker: Some("viewer"),
        members: false,
        image_url: None,
        group_image: None,
        pins: &[],
        sources: &sources,
        transcript: &transcript,
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &sticker_hints,
        search: None,
        tools_cfg: &cfg.tools,
        now: 102,
        memory_cfg: &cfg.memory,
        force_followup: false,
        output_units: Some(20),
    };
    let generated = llm::generation::run(&request, || true);
    let future_bytes = std::mem::size_of_val(&generated);
    assert!(
        future_bytes <= 16 * 1024,
        "shared generation future uses {future_bytes} bytes"
    );
    assert_eq!(generated.await.unwrap().text, "YT联动在继续");
    {
        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let turns = captured[0]["messages"].as_array().unwrap();
        let head = turns[0]["content"].as_str().unwrap();
        assert!(head.starts_with(llm::prompt::DEFAULT_PERSONA));
        assert!(head.contains("随口感叹或玩笑则接住它"));
        assert!(head.contains("没有本人说法或明确记录，就不知道为什么这样安排"));
        assert!(head.contains("自己的旧回复可能说错"));
        assert!(!head.contains("你在这儿待了很久"));
        assert!(!head.contains("你就说「刚好看到」"));
        assert!(!head.contains("哪个台"));
        assert_eq!(turns.last().unwrap()["content"], "OreApo是什么");
        let messages = captured[0]["messages"].to_string();
        assert!(messages.contains("B站直播间弹幕"), "{messages}");
        assert!(messages.contains("Kamito"), "{messages}");
        assert!(messages.contains("实际开播附句"), "{messages}");
        assert!(messages.contains("最多20个半角单位"), "{messages}");
        assert!(!messages.contains("有人随消息发图"), "{messages}");
        assert!(!messages.contains("【直播摘要】"), "{messages}");
        assert!(!messages.contains("relay-cache"), "{messages}");
        assert!(messages.contains("bili0"), "{messages}");
        assert!(
            messages.contains("以 [[sticker:键]] 选择一个"),
            "{messages}"
        );
        assert!(!messages.contains("不发图片或表情包标记"), "{messages}");
        let tools = captured[0]["tools"].as_array().unwrap();
        let names = tools
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names, ["live_status", "runtime_status"].into());
    }
    let video_question = "总结这个视频 https://www.bilibili.com/video/BV1bK411W797";
    let request = llm::generation::Request {
        user_text: video_question,
        ..request
    };
    assert!(llm::generation::run(&request, || true).await.is_ok());
    {
        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(
            captured[1]["messages"].as_array().unwrap().last().unwrap()["content"],
            video_question,
            "the Bili text adapter must not select or prepare QQ video evidence"
        );
    }
    assert!(llm::generation::run(&request, || false).await.is_err());
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "retired generation cannot start a request"
    );
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    let live = llm::live::Handle::new(move || {
        observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        None
    });
    let mut visual = plan.clone();
    visual.reply[0].model.vision = true;
    let request = llm::generation::Request {
        plan: &visual,
        live: Some(live),
        user_text: "晚上好",
        ..request
    };
    let ordinary = llm::generation::run(&request, || true).await.unwrap();
    assert!(ordinary.live_guard.is_none());
    assert_eq!(
        reads.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "ordinary answer never reads live frames"
    );
    assert!(!seen.lock().unwrap().last().unwrap()["messages"]
        .to_string()
        .contains("relay-cache"));
    server.abort();
}

#[test]
fn real_reply_metadata_addresses_separate_bot_without_claiming_main_manual_chat() {
    use crate::danmaku_bot::events;
    let tmp = TestStore::new("bili-reply-target");
    let mut cfg = crate::test_support::config("bili-reply", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 42;
    cfg.bililive.credentials = crate::config::Credentials {
        sessdata: "main-session".into(),
        bili_jct: "main-csrf".into(),
        dede_user_id: "111".into(),
        ..Default::default()
    };
    let main = account::snapshot_from(&tmp.1, &cfg).unwrap().unwrap();
    let mut bot = main.clone();
    bot.uid = 222;
    bot.dedicated = true;
    let mut metadata = vec![serde_json::Value::Null; 16];
    metadata[15] = serde_json::json!({"extra":{"reply_mid":222}});
    let info = serde_json::json!([metadata, "刚才那个", [333, "viewer"]]);
    let mut event = events::parse(42, &info, 100).unwrap();
    let mut memory = Memory::new();
    assert!(replies_to_bot(&event, &bot, &memory));
    assert!(!replies_to_bot(&event, &main, &memory));
    event.reply_uid = Some(111);
    assert!(!replies_to_bot(&event, &main, &memory));
    assert!(!replies_to_bot(&event, &bot, &memory));
    memory.note_said(Scope::Bilibili(42), "known-bot-message");
    event.reply_message_id = Some("known-bot-message".into());
    assert!(replies_to_bot(&event, &main, &memory));
    event.room_id = 99;
    assert!(!replies_to_bot(&event, &main, &memory));
}
