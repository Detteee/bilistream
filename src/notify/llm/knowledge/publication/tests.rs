use super::*;
use crate::notify::llm::{learned, learner};
use crate::notify::test_support::TestStore;
use serde_json::json;

pub(crate) fn source(store: &Store, seed: &str) -> Item {
    source_until(store, seed, None)
}

fn source_until(store: &Store, seed: &str, expires_at: Option<u64>) -> Item {
    source_value(
        store,
        seed,
        "紡木こかげ",
        "小猪指代紡木こかげ。",
        expires_at,
    )
}

fn source_value(
    store: &Store,
    seed: &str,
    topic: &str,
    text: &str,
    expires_at: Option<u64>,
) -> Item {
    let proposal = learned::Proposal {
        source_window: None,
        content: Content::Fact {
            subject: topic.into(),
            statement: text.into(),
            qualifiers: vec!["主播称呼，不表示真实动物。".into()],
            retrieval_phrases: vec![],
            source_record: None,
        },
        audience: Audience::Global,
        evidence: vec![learned::Evidence {
            source: learned::Source::Web {
                url: format!("https://example.com/{seed}"),
                provider: "fixture".into(),
            },
            audience: Audience::Global,
            observed_at: super::super::now_secs(),
            excerpt: text.into(),
            context: None,
        }],
        replaces: None,
        expires_at,
    };
    let pending = super::super::replication::edit_with(store, |tx| {
        learned::propose_in(store, tx, &proposal, super::super::now_secs())
    })
    .unwrap()
    .created()
    .unwrap();
    let receipt = learned::command(
        store,
        &learned::Command {
            operation: OperationKey {
                epoch: operations::epoch_in(&super::super::open(store).unwrap()).unwrap(),
                id: format!("accept_{seed}"),
            },
            id: pending.id,
            expected_revision: pending.revision,
            action: learned::Decision::Accept,
            content: None,
        },
        &|| true,
    )
    .unwrap();
    learned::item_for_receipt(store, &receipt).unwrap().unwrap()
}

fn statement(item: &Item) -> &str {
    let Content::Fact { statement, .. } = &item.content else {
        panic!("fact fixture")
    };
    statement
}

pub(crate) fn request(store: &Store, entry: &Item, operation: &str) -> PreviewRequest {
    let prepared = prepare(
        store,
        &PrepareRequest {
            entries: vec![EntryRef {
                id: entry.id.clone(),
                revision: entry.revision,
            }],
        },
    )
    .unwrap();
    PreviewRequest {
        operation: OperationKey {
            epoch: prepared.operation_epoch,
            id: operation.into(),
        },
        identity_digest: prepared.identity_digest,
        target: Target::New {
            title: "主播称呼".into(),
            filename: "streamers.md".into(),
            scope: Scope::all(),
        },
        edits: vec![BlockEdit {
            section: None,
            replace_block: None,
            entries: vec![prepared.materials[0].entry.clone()],
            text: prepared.materials[0].draft.clone(),
        }],
        routes: Vec::new(),
        remove_blocks: Vec::new(),
    }
}

pub(crate) fn publish(store: &Store, request: PreviewRequest) -> String {
    let preview = preview(store, &request).unwrap();
    let id = preview.document_id.clone();
    commit(
        store,
        &CommitRequest {
            preview: request,
            preview_digest: preview.preview_digest,
        },
        &|| true,
    )
    .unwrap();
    id
}

pub(crate) fn disable(store: &Store, entry: &Item) {
    decide(store, entry, learned::Decision::Disable, "disable_source");
}

pub(crate) fn retire(store: &Store, entry: &Item) {
    decide(store, entry, learned::Decision::Reject, "retire_source");
}

fn decide(store: &Store, entry: &Item, action: learned::Decision, id: &str) {
    learned::command(
        store,
        &learned::Command {
            operation: OperationKey {
                epoch: operations::epoch_in(&super::super::open(store).unwrap()).unwrap(),
                id: id.into(),
            },
            id: entry.id.clone(),
            expected_revision: entry.revision,
            action,
            content: None,
        },
        &|| true,
    )
    .unwrap();
}

#[test]
fn publication_saves_atomic_block_and_receipt_without_learning_accounting() {
    let temp = TestStore::new("publication-receipt");
    let source = source(&temp.1, "publication_receipt");
    let before =
        serde_json::to_value(learner::storage::catalogue(&temp.1, &Default::default()).unwrap())
            .unwrap();
    let request = request(&temp.1, &source, "save_publication");
    let preview = preview(&temp.1, &request).unwrap();
    assert!(!preview.model_called);
    assert!(!preview.after.contains("证据引用"));
    let body = CommitRequest {
        preview: request,
        preview_digest: preview.preview_digest,
    };
    let receipt = commit(&temp.1, &body, &|| true).unwrap();
    assert_eq!(commit(&temp.1, &body, &|| true).unwrap(), receipt);
    assert_eq!(
        serde_json::to_value(learner::storage::catalogue(&temp.1, &Default::default()).unwrap())
            .unwrap(),
        before
    );
    let mut changed = body.clone();
    changed.preview.edits[0].text.push_str("额外改写");
    assert!(matches!(
        commit(&temp.1, &changed, &|| true),
        Err(DomainError::OperationReused)
    ));
    let conn = super::super::open(&temp.1).unwrap();
    lineage::validate_corpus(&conn).unwrap();
}

#[test]
fn insertion_keeps_large_authored_document_bytes_and_stale_source_cannot_commit() {
    let temp = TestStore::new("publication-existing");
    let source = source(&temp.1, "publication_existing");
    let old = format!(
        "## 紡木こかげ\r\n人工别名：小猪 🐷\r\n\r\n## 其他主播\r\n{}",
        "人工资料保持。\r\n".repeat(6000)
    );
    let doc = super::super::create_document(
        &temp.1,
        DocDraft {
            title: "关系资料".into(),
            filename: "streamer-relationships.md".into(),
            body: old.clone(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    let mut request = request(&temp.1, &source, "insert_publication");
    let mut limited = false;
    let section = super::super::comparison::sections(&old, &mut limited).remove(0);
    request.target = Target::Existing {
        id: doc.id.clone(),
        revision: doc.revision,
        body_sha256: lineage::digest(old.as_bytes()),
    };
    request.edits[0].section = Some(SectionRef {
        start: section.range.start,
        end: section.range.end,
        sha256: lineage::digest(old[section.range.clone()].as_bytes()),
    });
    let preview = preview(&temp.1, &request).unwrap();
    assert!(preview.after.starts_with(&old[..section.range.end]));
    assert!(preview.after.ends_with(&old[section.range.end..]));
    disable(&temp.1, &source);
    assert!(commit(
        &temp.1,
        &CommitRequest {
            preview: request,
            preview_digest: preview.preview_digest
        },
        &|| true
    )
    .is_err());
    assert_eq!(
        super::super::get_document(&temp.1, &doc.id).unwrap().body,
        old
    );
}

#[test]
fn replacing_unchanged_text_persists_the_new_source_binding() {
    let temp = TestStore::new("publication-same-text-new-source");
    let original = source(&temp.1, "original_binding");
    let replacement = source(&temp.1, "replacement_binding");
    let document_id = publish(&temp.1, request(&temp.1, &original, "initial_binding"));
    let before = super::super::get_document(&temp.1, &document_id).unwrap();
    let old_publication = get_in(&super::super::open(&temp.1).unwrap(), &document_id)
        .unwrap()
        .unwrap();
    retire(&temp.1, &original);
    assert!(!lineage::block_current(
        &temp.1,
        &super::super::open(&temp.1).unwrap(),
        &old_publication.blocks[0],
        super::super::now_secs()
    )
    .unwrap());
    let mut update = request(&temp.1, &replacement, "replace_binding");
    update.target = Target::Existing {
        id: document_id.clone(),
        revision: before.meta.revision,
        body_sha256: lineage::digest(before.body.as_bytes()),
    };
    update.edits[0].replace_block = Some(old_publication.blocks[0].id.clone());
    let shown = preview(&temp.1, &update).unwrap();
    assert_eq!(shown.before, shown.after);
    let receipt = commit(
        &temp.1,
        &CommitRequest {
            preview: update,
            preview_digest: shown.preview_digest,
        },
        &|| true,
    )
    .unwrap();
    let after = super::super::get_document(&temp.1, &document_id).unwrap();
    assert_eq!(after.body, before.body);
    assert_eq!(after.meta.revision, before.meta.revision + 1);
    let connection = super::super::open(&temp.1).unwrap();
    let publication = get_in(&connection, &document_id).unwrap().unwrap();
    assert!(
        matches!(&publication.blocks[0].origin, Origin::Local { entries, .. } if entries == &vec![EntryRef { id: replacement.id, revision: replacement.revision }])
    );
    assert!(lineage::block_current(
        &temp.1,
        &connection,
        &publication.blocks[0],
        super::super::now_secs()
    )
    .unwrap());
    assert!(
        matches!(receipt.result, OperationResult::Publication { revision, block_ids, .. }
        if revision == after.meta.revision && block_ids == vec![publication.blocks[0].id.clone()])
    );
}

#[test]
fn source_retirement_filters_actual_reply_tool_caption_and_comparison() {
    let temp = TestStore::new("publication-consumers");
    let source = source(&temp.1, "publication_consumers");
    let id = publish(&temp.1, request(&temp.1, &source, "publish_consumers"));
    let mut cfg = crate::notify::config::LlmConfig {
        knowledge: true,
        ..Default::default()
    };
    cfg.knowledge_sources = Some(BTreeMap::from([(
        id.clone(),
        crate::notify::config::KnowledgeSource {
            reply: crate::notify::config::KnowledgeReply::PriorityExcerpt,
            caption: true,
        },
    )]));
    let plan = super::super::SourcePlan::of(&cfg);
    assert!(plan
        .comparison(&temp.1, "小猪", None)
        .unwrap()
        .fragments
        .is_empty());
    assert!(plan
        .reply(&temp.1, "小猪", None, Vec::new())
        .iter()
        .any(|line| line.contains(statement(&source))));
    let tool_plan = plan.with_community(None);
    let tool_hits = tool_plan.tool_search(&temp.1, "小猪指代", None).unwrap();
    assert!(
        tool_hits.iter().any(|hit| hit.starts_with("[主播称呼]")),
        "{tool_hits:?}"
    );
    assert!(plan
        .caption(&temp.1, "小猪")
        .iter()
        .any(|line| line.contains(statement(&source))));
    assert!(plan.tracker().current(&temp.1));
    retire(&temp.1, &source);
    assert!(!plan.tracker().current(&temp.1));
    assert!(!tool_plan.tracker().current(&temp.1));
    assert!(plan.reply(&temp.1, "小猪", None, Vec::new()).is_empty());
    assert!(plan
        .tool_search(&temp.1, "小猪指代", None)
        .unwrap()
        .is_empty());
    assert!(plan.caption(&temp.1, "小猪").is_empty());
    assert!(plan
        .reply(&temp.1, "紡木こかげ", None, Vec::new())
        .is_empty());
    assert!(plan
        .comparison(&temp.1, "紡木こかげ", None)
        .unwrap()
        .fragments
        .is_empty());
    let document = super::super::get_document(&temp.1, &id).unwrap();
    super::super::save_document(
        &temp.1,
        &id,
        document.meta.revision,
        DocDraft {
            title: document.meta.title,
            filename: document.meta.filename,
            body: format!(
                "## 人工资料\n小猪称呼还有待核实，不引入更多所属信息。\n\n{}",
                document.body
            ),
            scope: document.meta.scope,
            kind: document.meta.kind,
        },
    )
    .unwrap();
    let still_authored = plan.reply(&temp.1, "小猪", None, Vec::new()).join("\n");
    assert!(still_authored.contains("还有待核实"));
    assert!(!still_authored.contains("小猪指代紡木こかげ"));
    assert!(plan
        .comparison(&temp.1, "小猪称呼", None)
        .unwrap()
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("还有待核实")));
}

#[test]
fn removing_disabled_block_preserves_authored_bytes_and_ordinary_edits_cannot_unbind() {
    let temp = TestStore::new("publication-remove");
    let source = source(&temp.1, "publication_remove");
    let id = publish(&temp.1, request(&temp.1, &source, "publish_remove"));
    let original = super::super::get_document(&temp.1, &id).unwrap();
    let draft = DocDraft {
        title: original.meta.title.clone(),
        filename: original.meta.filename.clone(),
        body: format!("人工资料\n{}", original.body),
        scope: original.meta.scope.clone(),
        kind: original.meta.kind,
    };
    let meta = super::super::save_document(&temp.1, &id, 1, draft.clone()).unwrap();
    let mut unbound = draft.clone();
    unbound.body = "人工资料\n".into();
    assert!(matches!(
        super::super::save_document(&temp.1, &id, meta.revision, unbound),
        Err(Error::Publication("publication_bound_edit"))
    ));
    let held = get_in(&super::super::open(&temp.1).unwrap(), &id)
        .unwrap()
        .unwrap();
    let mut remove = request(&temp.1, &source, "remove_block");
    remove.edits.clear();
    remove.remove_blocks = vec![held.blocks[0].id.clone()];
    remove.target = Target::Existing {
        id: id.clone(),
        revision: meta.revision,
        body_sha256: lineage::digest(draft.body.as_bytes()),
    };
    disable(&temp.1, &source);
    let preview = preview(&temp.1, &remove).unwrap();
    assert_eq!(preview.after, "人工资料\n### 紡木こかげ\n");
    commit(
        &temp.1,
        &CommitRequest {
            preview: remove,
            preview_digest: preview.preview_digest,
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(
        super::super::get_document(&temp.1, &id).unwrap().body,
        "人工资料\n### 紡木こかげ\n"
    );
    assert!(get_in(&super::super::open(&temp.1).unwrap(), &id)
        .unwrap()
        .unwrap()
        .blocks
        .is_empty());
}

#[tokio::test]
async fn held_caption_http_cannot_return_retired_published_fact() {
    let temp = TestStore::new("publication-held-caption");
    let source = source(&temp.1, "caption_source");
    let id = publish(&temp.1, request(&temp.1, &source, "caption_publish"));
    assert_held_caption_revoked(&temp, id, || retire(&temp.1, &source)).await;
}

#[tokio::test]
async fn held_caption_http_cannot_return_edited_or_deleted_authored_document() {
    for delete in [false, true] {
        let temp = TestStore::new("authored-held-caption");
        let draft = DocDraft {
            title: "人工主播资料".into(),
            filename: "streamers.md".into(),
            body: "小猪指代紡木こかげ。\n".into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        };
        let doc = super::super::create_document(&temp.1, draft.clone()).unwrap();
        assert_held_caption_revoked(&temp, doc.id.clone(), || {
            if delete {
                super::super::delete(&temp.1, &doc.id).unwrap();
            } else {
                super::super::save_document(
                    &temp.1,
                    &doc.id,
                    doc.revision,
                    DocDraft {
                        body: "这一称呼尚未核实。\n".into(),
                        ..draft
                    },
                )
                .unwrap();
            }
            assert!(
                !crate::notify::bot_profile::load(&temp.1)
                    .unwrap()
                    .unwrap()
                    .text_pending
            );
        })
        .await;
    }
}

async fn assert_held_caption_revoked(temp: &TestStore, id: String, revoke: impl FnOnce()) {
    use crate::notify::llm::{comment, complete, ReplyPlan};
    use axum::{routing::post, Json, Router};
    use std::sync::Arc;
    use std::time::Duration;
    crate::install_crypto_provider();
    let cfg = crate::notify::config::LlmConfig {
        knowledge: true,
        knowledge_sources: Some(std::collections::BTreeMap::from([(
            id,
            crate::notify::config::KnowledgeSource {
                reply: crate::notify::config::KnowledgeReply::OnDemand,
                caption: true,
            },
        )])),
        ..Default::default()
    };
    let sources = super::super::SourcePlan::of(&cfg);
    let selected = sources.caption_measured(&temp.1, "小猪");
    assert!(!selected.document_uses.is_empty());
    let (arrived, received) = tokio::sync::oneshot::channel();
    let arrived = Arc::new(std::sync::Mutex::new(Some(arrived)));
    let release = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::clone(&release);
    let app = Router::new().route("/chat/completions", post(move |Json(body): Json<serde_json::Value>| {
        let arrived = Arc::clone(&arrived); let resume = Arc::clone(&resume);
        async move {
            arrived.lock().unwrap().take().unwrap().send(body).unwrap();
            resume.notified().await;
            Json(serde_json::json!({"choices":[{"message":{"role":"assistant","content":"今晚小猪的昵称又派上用场了"},"finish_reason":"stop"}]}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let model = crate::notify::config::LlmModel {
        id: "publication-test".into(),
        max_tokens: 100,
        ..Default::default()
    };
    let plan = ReplyPlan {
        reply: vec![complete::Route::new(
            &crate::notify::config::Provider::default(),
            crate::notify::store::LlmProvider::new("test", &base, "synthetic-key"),
            model,
        )],
        vision: None,
    };
    let store = Arc::clone(&temp.1);
    let tracker = sources.tracker();
    let request = tokio::spawn(async move {
        let brief = comment::Brief {
            name: "小猪",
            is_premiere: false,
            aliases: &[],
            title: Some("游戏直播"),
            platforms: &[],
            recent: &[],
            collabs: None,
            start: None,
            cover: None,
        };
        comment::live_guarded(
            &complete::client(),
            "测试人格",
            &plan,
            None,
            &brief,
            &selected,
            tokio::time::Instant::now() + Duration::from_secs(10),
            &|| tracker.current(&store),
        )
        .await
    });
    let wire = tokio::time::timeout(Duration::from_secs(5), received)
        .await
        .unwrap()
        .unwrap();
    assert!(wire.to_string().contains("小猪指代紡木こかげ"));
    revoke();
    release.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    server.abort();
}

#[test]
fn configured_alias_suggests_the_canonical_heading_without_a_saved_rule() {
    let temp = TestStore::new("publication-canonical-heading");
    temp.1
        .write(
            "channels.json",
            json!({"channels":[{"name":"紡木こかげ","aliases":["小猪"],"platforms":{"twitch":"kokage_test"}}]}),
        )
        .unwrap();
    let entry = source_value(
        &temp.1,
        "canonical_heading",
        "小猪",
        "小猪指代紡木こかげ。",
        None,
    );
    let document = super::super::create_document(
        &temp.1,
        DocDraft {
            title: "主播资料".into(),
            filename: "streamer-relationships.md".into(),
            body: "### 紡木こかげ\n所属：ぶいすぽっ！。\n".into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    let selection = PrepareRequest {
        entries: vec![EntryRef {
            id: entry.id.clone(),
            revision: entry.revision,
        }],
    };
    let prepared = prepare(&temp.1, &selection).unwrap();
    let suggestion = prepared
        .suggestions
        .iter()
        .find(|suggestion| suggestion.document_id == document.id)
        .unwrap();
    assert_eq!(suggestion.heading, "紡木こかげ");
    assert_eq!(suggestion.reason, "heading_match");
    assert_eq!(
        prepared.materials[0].subject_key,
        "canonical:twitch:kokage_test"
    );
    assert!(get_in(&super::super::open(&temp.1).unwrap(), &document.id)
        .unwrap()
        .is_none());
    temp.1
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"紡木こかげ","aliases":["小猪"],"platforms":{"twitch":"kokage_test"}},
                {"name":"另一位主播","aliases":["小猪"],"platforms":{"twitch":"another_test"}}
            ]}),
        )
        .unwrap();
    let ambiguous = prepare(&temp.1, &selection).unwrap();
    assert_eq!(ambiguous.materials[0].subject_key, "topic:小猪");
    assert!(ambiguous.suggestions.is_empty());
}

#[test]
fn new_document_groups_canonical_subjects_without_mixing_source_blocks() {
    let temp = TestStore::new("publication-subject-groups");
    temp.1
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"紡木こかげ","aliases":["小猪"],"platforms":{"twitch":"kokage_test"}},
                {"name":"Kamito","aliases":["かみと"],"platforms":{"twitch":"kamito_test"}}
            ]}),
        )
        .unwrap();
    let kokage = source_value(
        &temp.1,
        "subject_kokage",
        "紡木こかげ",
        "紡木こかげ的正式称呼。",
        None,
    );
    let kamito = source_value(
        &temp.1,
        "subject_kamito",
        "Kamito",
        "Kamito的正式称呼。",
        None,
    );
    let alias = source_value(
        &temp.1,
        "subject_alias",
        "小猪",
        "小猪指代紡木こかげ。",
        None,
    );
    let prepared = prepare(
        &temp.1,
        &PrepareRequest {
            entries: [&kokage, &kamito, &alias]
                .into_iter()
                .map(|entry| EntryRef {
                    id: entry.id.clone(),
                    revision: entry.revision,
                })
                .collect(),
        },
    )
    .unwrap();
    let mut request = request(&temp.1, &kokage, "group_subjects");
    request.edits = prepared
        .materials
        .iter()
        .map(|material| BlockEdit {
            section: None,
            replace_block: None,
            entries: vec![material.entry.clone()],
            text: material.draft.clone(),
        })
        .collect();
    let mut mixed = request.clone();
    mixed.edits[0]
        .entries
        .push(prepared.materials[1].entry.clone());
    assert!(matches!(
        preview(&temp.1, &mixed),
        Err(DomainError::Knowledge(Error::Publication(
            "publication_subject_mismatch"
        )))
    ));
    let id = publish(&temp.1, request);
    let document = super::super::get_document(&temp.1, &id).unwrap();
    assert_eq!(document.body.matches("### 紡木こかげ\n").count(), 1);
    assert_eq!(document.body.matches("### Kamito\n").count(), 1);
    assert!(!document.body.contains("### 小猪"));
    let mut limited = false;
    let sections = super::super::comparison::sections(&document.body, &mut limited);
    assert!(!limited);
    let section = sections
        .iter()
        .find(|section| section.heading == "紡木こかげ")
        .unwrap();
    let body = &document.body[section.range.clone()];
    assert!(body.contains(statement(&kokage)));
    assert!(body.contains(statement(&alias)));
    assert!(!body.contains(statement(&kamito)));
    let publication = get_in(&super::super::open(&temp.1).unwrap(), &id)
        .unwrap()
        .unwrap();
    assert_eq!(publication.blocks.len(), 3);
    for block in &publication.blocks {
        assert!(document.body[block.start..block.end].starts_with("- "));
        let Origin::Local { entries, .. } = &block.origin else {
            panic!("new publication must retain its local sources")
        };
        assert_eq!(entries.len(), 1);
        let material = prepared
            .materials
            .iter()
            .find(|material| material.entry == entries[0])
            .unwrap();
        assert_eq!(&document.body[block.start..block.end], material.draft);
    }
}

#[test]
fn exact_coverage_does_not_republish_and_saved_target_survives_own_insertion() {
    let temp = TestStore::new("publication-target-routing");
    let source = source(&temp.1, "publication_routing");
    let prepared = prepare(
        &temp.1,
        &PrepareRequest {
            entries: vec![EntryRef {
                id: source.id.clone(),
                revision: source.revision,
            }],
        },
    )
    .unwrap();
    let body =
        "## 紡木こかげ\n先前人物卡不修改\n\n## 紡木こかげ\n人工资料保持\n\n## 其他人\n尾段\n";
    let meta = super::super::create_document(
        &temp.1,
        DocDraft {
            title: "主播资料".into(),
            filename: "people.md".into(),
            body: body.into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    let prepared = prepare(
        &temp.1,
        &PrepareRequest {
            entries: vec![prepared.materials[0].entry.clone()],
        },
    )
    .unwrap();
    let suggestion = prepared
        .suggestions
        .iter()
        .find(|suggestion| suggestion.document_id == meta.id && suggestion.occurrence == 1)
        .unwrap();
    let mut first = request(&temp.1, &source, "insert_rule");
    first.target = Target::Existing {
        id: meta.id.clone(),
        revision: meta.revision,
        body_sha256: suggestion.body_sha256.clone(),
    };
    first.edits[0].section = Some(suggestion.section.clone());
    first.routes.push(lineage::Route {
        subject_key: prepared.materials[0].subject_key.clone(),
        claim_kind: source.content.kind(),
        predicate: predicate(&source).into(),
        heading: lineage::HeadingLocator {
            heading: suggestion.heading.clone(),
            occurrence: suggestion.occurrence,
            section_sha256: suggestion.section.sha256.clone(),
        },
    });
    publish(&temp.1, first);
    let refreshed = prepare(
        &temp.1,
        &PrepareRequest {
            entries: vec![prepared.materials[0].entry.clone()],
        },
    )
    .unwrap();
    let suggestion = refreshed
        .suggestions
        .iter()
        .find(|suggestion| suggestion.document_id == meta.id && suggestion.occurrence == 1)
        .unwrap();
    assert_eq!(suggestion.reason, "saved_target");
    let mut repeated = request(&temp.1, &source, "already_covered");
    repeated.target = Target::Existing {
        id: meta.id.clone(),
        revision: 2,
        body_sha256: suggestion.body_sha256.clone(),
    };
    repeated.edits[0].section = Some(suggestion.section.clone());
    let preview = preview(&temp.1, &repeated).unwrap();
    assert_eq!(preview.covered, 1);
    assert_eq!(preview.before, preview.after);
    commit(
        &temp.1,
        &CommitRequest {
            preview: repeated,
            preview_digest: preview.preview_digest,
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(
        super::super::get_document(&temp.1, &meta.id)
            .unwrap()
            .meta
            .revision,
        2
    );
}

#[test]
fn expiry_is_checked_at_use_without_rebuilding_document_or_clearing_history() {
    let temp = TestStore::new("publication-expiry");
    let expires_at = super::super::now_secs() + 60;
    let source = source_until(&temp.1, "publication_expiry", Some(expires_at));
    let id = publish(&temp.1, request(&temp.1, &source, "publish_expiry"));
    let conn = super::super::open(&temp.1).unwrap();
    let publication = get_in(&conn, &id).unwrap().unwrap();
    assert!(
        lineage::block_current(&temp.1, &conn, &publication.blocks[0], expires_at - 1).unwrap()
    );
    assert!(!lineage::block_current(&temp.1, &conn, &publication.blocks[0], expires_at).unwrap());
    assert_eq!(
        super::super::get_document(&temp.1, &id)
            .unwrap()
            .meta
            .revision,
        1
    );
    assert_eq!(
        learned::item_in(&conn, &source.id).unwrap().unwrap(),
        source
    );
}

#[test]
fn publication_requires_enabled_fact_or_term_and_keeps_qualifiers() {
    let temp = TestStore::new("publication-typed-eligibility");
    let source = source_until(&temp.1, "qualified", Some(super::super::now_secs() + 60));
    let mut request = request(&temp.1, &source, "qualified_publish");
    assert!(request.edits[0].text.contains("语境："));
    assert!(request.edits[0].text.contains("适用至："));
    request.edits[0].text = "- 小猪指代紡木こかげ。".into();
    assert!(matches!(
        preview(&temp.1, &request),
        Err(DomainError::Knowledge(Error::Publication(
            "publication_qualifier_required"
        )))
    ));
    let reference = EntryRef {
        id: source.id,
        revision: source.revision + 1,
    };
    assert!(matches!(
        prepare(
            &temp.1,
            &PrepareRequest {
                entries: vec![reference]
            }
        ),
        Err(DomainError::Conflict(_))
    ));
    let receipt = learned::create(
        &temp.1,
        &learned::Create {
            operation: OperationKey {
                epoch: operations::epoch_in(&super::super::open(&temp.1).unwrap()).unwrap(),
                id: "expression".into(),
            },
            content: Content::Expression {
                cue: "晚上好".into(),
                reply: "晚上好呀".into(),
                scene: "开场招呼".into(),
            },
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    let expression = learned::item_for_receipt(&temp.1, &receipt)
        .unwrap()
        .unwrap();
    let reference = EntryRef {
        id: expression.id,
        revision: expression.revision,
    };
    assert!(matches!(
        prepare(
            &temp.1,
            &PrepareRequest {
                entries: vec![reference]
            }
        ),
        Err(DomainError::Knowledge(Error::Publication(
            "publication_source_ineligible"
        )))
    ));
    let term = learned::Proposal {
        source_window: None,
        content: Content::Term {
            term: "小猪".into(),
            aliases: vec![],
            meaning: "紡木こかげ的昵称".into(),
            context: "主播称呼".into(),
        },
        audience: Audience::Global,
        evidence: source.evidence,
        expires_at: None,
        replaces: None,
    };
    let pending = super::super::replication::edit_with(&temp.1, |tx| {
        learned::propose_in(&temp.1, tx, &term, super::super::now_secs())
    })
    .unwrap()
    .created()
    .unwrap();
    let reference = EntryRef {
        id: pending.id.clone(),
        revision: pending.revision,
    };
    assert!(matches!(
        prepare(
            &temp.1,
            &PrepareRequest {
                entries: vec![reference]
            }
        ),
        Err(DomainError::Knowledge(Error::Publication(
            "publication_source_ineligible"
        )))
    ));
    decide(&temp.1, &pending, learned::Decision::Accept, "accept_term");
    let enabled = learned::item_in(&super::super::open(&temp.1).unwrap(), &pending.id)
        .unwrap()
        .unwrap();
    let prepared = prepare(
        &temp.1,
        &PrepareRequest {
            entries: vec![EntryRef {
                id: enabled.id,
                revision: enabled.revision,
            }],
        },
    )
    .unwrap();
    assert_eq!(prepared.materials[0].kind, Kind::Term);
    assert!(prepared.materials[0]
        .draft
        .starts_with("- 小猪：紡木こかげ的昵称"));
}
