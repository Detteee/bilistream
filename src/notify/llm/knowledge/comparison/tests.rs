use std::collections::BTreeMap;

use super::*;
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
use crate::notify::llm::knowledge::{self, DocDraft, Scope};

fn document(store: &Store, body: &str, scope: Scope) -> DocMeta {
    knowledge::create_document(
        store,
        DocDraft {
            title: "人物关系".into(),
            filename: "relationships.md".into(),
            body: body.into(),
            scope,
            kind: DocKind::Document,
        },
    )
    .unwrap()
}

fn allowed(id: &str) -> BTreeMap<String, KnowledgeSource> {
    BTreeMap::from([(
        id.into(),
        KnowledgeSource {
            reply: KnowledgeReply::Always,
            caption: false,
        },
    )])
}

fn runa_body() -> String {
    format!(
        "# 资料\n\n### 节目旧闻\n紫宮るな曾是节目挑战者。\n\n{}\n### Kamito 的组合\n- Kamiruna：Kamito 与紫宮るな（Shinomiya Runa，VSPO!）。\n\n### Shinomiya Runa（紫宮るな）\n☪️🐾👻；JP；单独出道；昵称：Shinomu、Runa-chan；粉丝名：Shinomin。\n检索别名：紫宫、露娜、runa、67、紫色小女孩、紫发小女孩。\n\n## 来源说明\n基础资料：Fandom成员页，2026-10-30抓取；未保存逐条原页链接。\n",
        "无关的历史资料。".repeat(1500),
    )
}

#[test]
fn noninitial_profile_and_covered_affiliation_are_selected_with_source_limits() {
    let temp = crate::notify::test_support::TestStore::new("comparison-runa");
    let doc = document(&temp.1, &runa_body(), Scope::all());
    let plan = SourcePlan::for_bilibili(&LlmConfig::default(), allowed(&doc.id));
    for query in [
        "紫宮るな是谁",
        "Shinomiya Runa",
        "runa",
        "紫宫这个主播",
        "67是谁",
    ] {
        let selected = plan.comparison(&temp.1, query, None).unwrap();
        let body = selected
            .fragments
            .iter()
            .map(|fragment| fragment.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(body.contains("Shinomin"), "query={query}: {body}");
        assert!(body.contains("未保存逐条原页链接"));
        assert!(selected.fragments[0].start > 10_000);
        assert!(selected
            .fragments
            .iter()
            .all(|fragment| fragment.doc_id == doc.id));
        assert!(
            selected
                .fragments
                .iter()
                .map(|fragment| fragment.text.chars().count())
                .sum::<usize>()
                <= TOTAL_CHARS
        );
        let reply = plan.reply(&temp.1, query, None, Vec::new());
        assert!(reply.join("\n").contains("Shinomin"));
        assert!(reply.len() <= 3);
        assert!(reply.iter().map(|line| line.chars().count()).sum::<usize>() <= 1024);
    }
    let selected = plan.comparison(&temp.1, "紫宮るな", None).unwrap();
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("VSPO!")));
    assert!(plan
        .comparison(&temp.1, "比赛分数67", None)
        .unwrap()
        .fragments
        .is_empty());
}

#[test]
fn original_scope_and_explicit_bili_grants_control_reads() {
    let temp = crate::notify::test_support::TestStore::new("comparison-grants");
    let private = document(
        &temp.1,
        "### Private Person\n秘密所属。",
        Scope::local_ids(vec![7]),
    );
    let public = document(&temp.1, "### Public Person\n公开资料。", Scope::all());
    let qq = SourcePlan::default();
    assert!(qq
        .comparison(&temp.1, "Private Person", Some(7))
        .unwrap()
        .fragments
        .iter()
        .any(|fragment| fragment.doc_id == private.id));
    let unrelated = qq.comparison(&temp.1, "Private Person", Some(8)).unwrap();
    assert_eq!(unrelated.documents_read, 1);
    assert_eq!(unrelated.bytes_read, public.bytes as usize);
    assert!(unrelated
        .fragments
        .iter()
        .all(|fragment| fragment.doc_id == public.id));
    assert!(unrelated
        .fragments
        .iter()
        .all(|fragment| !fragment.text.contains("秘密所属")));
    let bili = SourcePlan::for_bilibili(&LlmConfig::default(), allowed(&private.id));
    assert!(bili
        .comparison(&temp.1, "Private Person", Some(7))
        .unwrap()
        .fragments
        .is_empty());
    assert!(bili
        .comparison(&temp.1, "Public Person", None)
        .unwrap()
        .fragments
        .is_empty());
    let mut bili = SourcePlan::for_bilibili(&LlmConfig::default(), allowed(&public.id));
    assert!(!bili
        .comparison(&temp.1, "Public Person", None)
        .unwrap()
        .fragments
        .is_empty());
    bili.sources
        .as_mut()
        .unwrap()
        .get_mut(&public.id)
        .unwrap()
        .reply = KnowledgeReply::Off;
    assert!(bili
        .comparison(&temp.1, "Public Person", None)
        .unwrap()
        .fragments
        .is_empty());
    bili.enabled = false;
    assert_eq!(
        bili.comparison(&temp.1, "Public Person", None)
            .unwrap()
            .documents_read,
        0
    );
}

#[test]
fn short_alias_ambiguity_retains_both_people_and_never_matches_numeric_substrings() {
    let temp = crate::notify::test_support::TestStore::new("comparison-ambiguity");
    document(&temp.1, "### 夢野あかり（Yumeno Akari）\n检索别名：林神、akari。\n语境：VSPO人物，与另一位Akari区分。\n\n### 獅子堂あかり（Shishido Akari）\n检索别名：林神、akari。\n语境：NIJISANJI人物，哥哥是互动称呼。", Scope::all());
    let selected = SourcePlan::default()
        .comparison(&temp.1, "林神是谁", None)
        .unwrap();
    assert_eq!(selected.fragments.len(), 2);
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("夢野")));
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("獅子堂")));
    assert!(selected
        .fragments
        .iter()
        .all(|fragment| fragment.text.contains("语境：")));
    assert_eq!(label_score("67", "167是谁", true), 0);
    assert_eq!(label_score("runa", "runaway", true), 0);
}

#[test]
fn document_limits_and_fingerprint_are_bounded_and_deterministic() {
    let temp = crate::notify::test_support::TestStore::new("comparison-bounds");
    let mut grants = BTreeMap::new();
    for index in 0..6 {
        let doc = document(
            &temp.1,
            &format!("### Subject {index}\n检索别名：short{index}。\n原有事实。"),
            Scope::all(),
        );
        grants.extend(allowed(&doc.id));
    }
    let plan = SourcePlan::for_bilibili(&LlmConfig::default(), grants.clone());
    let identical = SourcePlan::for_bilibili(&LlmConfig::default(), grants.clone());
    assert_eq!(plan.fingerprint(), identical.fingerprint());
    let selected = plan.comparison(&temp.1, "Subject", None).unwrap();
    assert!(selected.limited);
    assert_eq!(selected.documents_read, DOCUMENT_LIMIT);
    assert!(selected.bytes_read <= DOCUMENT_LIMIT * MAX_DOC_BYTES);
    assert!(selected.fragments.len() <= FRAGMENT_LIMIT);
    for usage in grants.values_mut() {
        usage.caption = true;
    }
    assert_eq!(
        plan.fingerprint(),
        SourcePlan::for_bilibili(&LlmConfig::default(), grants.clone()).fingerprint()
    );
    grants.values_mut().next().unwrap().reply = KnowledgeReply::Off;
    assert_ne!(
        plan.fingerprint(),
        SourcePlan::for_bilibili(&LlmConfig::default(), grants).fingerprint()
    );
}

#[test]
fn ordinary_text_fallback_and_live_document_revision_keep_their_contract() {
    let temp = crate::notify::test_support::TestStore::new("comparison-plain");
    let original = document(
        &temp.1,
        "OrdinaryTopic 的普通资料，没有结构化标题。",
        Scope::all(),
    );
    let plan = SourcePlan::default();
    let selected = plan.comparison(&temp.1, "OrdinaryTopic", None).unwrap();
    assert_eq!(selected.fragments.len(), 1);
    let old_digest = selected.fragments[0].digest.clone();
    let before = knowledge::replication::documents_stamp(&temp.1).unwrap();
    let changed = knowledge::save_document(
        &temp.1,
        &original.id,
        original.revision,
        DocDraft {
            title: original.title.clone(),
            filename: original.filename.clone(),
            scope: Scope::all(),
            kind: DocKind::Document,
            body: "OrdinaryTopic 的新资料。".into(),
        },
    )
    .unwrap();
    let selected = plan.comparison(&temp.1, "OrdinaryTopic", None).unwrap();
    assert_eq!(selected.fragments[0].doc_id, changed.id);
    assert_ne!(selected.fragments[0].digest, old_digest);
    assert!(selected.fragments[0].text.contains("新资料"));
    assert!(!selected.fragments[0].text.contains("没有结构化标题"));
    let mut conn = knowledge::open(&temp.1).unwrap();
    let transaction = conn.transaction().unwrap();
    let current = knowledge::replication::documents_stamp_in(&transaction).unwrap();
    assert_ne!(before, current);
    transaction.commit().unwrap();
    assert_eq!(
        current,
        knowledge::replication::documents_stamp(&temp.1).unwrap()
    );
    assert!(plan
        .reply(&temp.1, "OrdinaryTopic", None, Vec::new())
        .join("\n")
        .contains("新资料"));
}

#[test]
fn long_queries_keep_exact_aliases_without_promoting_unbounded_tail_terms() {
    let temporary = crate::notify::test_support::TestStore::new("comparison-long-query");
    let note = document(
        &temporary.1,
        "OrdinaryTail fact should not be selected only by discarded query tail.",
        Scope::all(),
    );
    let person = document(
        &temporary.1,
        "### 紫宮るな（Shinomiya Runa）\n检索别名：runa、67。\n粉丝名：Shinomin。",
        Scope::all(),
    );
    let query = format!(
        "{} OrdinaryTail 67是谁",
        "first second third fourth fifth sixth seventh eighth ".repeat(200)
    );
    let selected = SourcePlan::default()
        .comparison(&temporary.1, &query, None)
        .unwrap();
    assert!(selected.limited);
    assert!(selected
        .fragments
        .iter()
        .all(|fragment| fragment.doc_id != note.id));
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.doc_id == person.id && fragment.text.contains("Shinomin")));
    assert!(selected.bytes_read <= MAX_DOC_BYTES * DOCUMENT_LIMIT);
}

#[test]
fn long_relationship_sentences_keep_qualifiers_roster_roles_and_source_together() {
    let temporary = crate::notify::test_support::TestStore::new("comparison-qualified-sentences");
    let body = format!("### OreApo / おれあぽ：橘ひなの与 Kamito\nOreApo 是橘ひなの（Tachibana Hinano）与 Kamito 的双人联动组合。{}原稿描述两人为朋友及搭档，没有确认现实恋爱关系。\n\n### 历史朋友组合\n- Shirayuki Reid wo Sukuitai（白雪レイドを救いたい，I Want to Rescue Shirayuki Reid）：胡桃のあ（Kurumi Noah）、Nun Bora、Shirayuki Reid 及后来的替补 Astel Leda。最初为 Restart Games Festival 结队；KAGAYAKI Cup 时 Astel 在 Bora 休息期间代替她出场，队伍拿到该届冠军。四个名字不表示四人同时上场。\n\n## 来源说明\n基础资料：Fandom 成员页；未保存逐条原页链接。", "OreApo 的历史游戏联动资料。".repeat(18));
    document(&temporary.1, &body, Scope::all());
    let selected = SourcePlan::default()
        .comparison(&temporary.1, "OreApo", None)
        .unwrap();
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("双人联动组合")));
    assert!(selected
        .fragments
        .iter()
        .all(|fragment| fragment.text.contains("没有确认现实恋爱关系")
            && fragment.text.contains("未保存逐条原页链接")));
    let selected = SourcePlan::default()
        .comparison(&temporary.1, "Shirayuki Reid wo Sukuitai", None)
        .unwrap();
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("替补 Astel Leda")
            && fragment.text.contains("不表示四人同时上场")));
    assert!(selected
        .fragments
        .iter()
        .all(|fragment| fragment.text.chars().count() <= FRAGMENT_CHARS));
}

#[test]
fn named_relation_preserves_roles_without_foreign_affiliation_or_partial_word_matches() {
    let temporary = crate::notify::test_support::TestStore::new("comparison-relation-context");
    let relation = "Rescue Shared Friend（救援朋友活动，A Long Running Rescue Collaboration）";
    let source = "基础资料：Archive成员页，2026-10-30抓取，2026-11-03整理；未保存逐条原页链接；只保留原稿的历史关系记载，不作为当前机构所属的证明";
    let roster = format!(
        "- {relation}：First Person、Shared Friend、Early Member及后来的替补 Replacement。{}。",
        "适用于本届赛事活动期间".repeat(3),
    );
    let qualifier = format!("- 语境：{relation}｜四个名字不表示四人同时上场。");
    assert!(
        roster.chars().count() + qualifier.chars().count() + source.chars().count()
            > FRAGMENT_CHARS
    );
    let body = format!(
        "### TEAM★STAR：队员与教练\n- TEAM★STAR队员是First Person和Shared Friend；Coach One是教练，不是额外队员。\n- 语境：Shared Friend｜所属记载：Other Agency。当前机构资料与历史队伍身份分开。[成员目录](https://example.test/members)。\n\n### Separate Artist\n- 检索别名：TEAM★STAR。\n{}\n\n### 其他关系\n- Shared Club：Shared Friend与Other Friend。\n{roster}\n{qualifier}\n- 语境：Replacement｜所属记载：HOLOSTARS。当前机构资料不证明历史队伍角色。[另页](https://example.test/replacement)。\n\n## 来源说明\n{source}。\n",
        "- 语境：Foreign Person｜所属记载：HOLOSTARS。当前机构资料不证明历史队伍身份。[所属页](https://example.test/foreign)。\n".repeat(3),
    );
    document(&temporary.1, &body, Scope::all());
    let plan = SourcePlan::default();
    let selected = plan.comparison(&temporary.1, "TEAM★STAR", None).unwrap();
    assert!(selected
        .fragments
        .iter()
        .any(|fragment| fragment.text.contains("Coach One")
            && fragment.text.contains("不是额外队员")
            && fragment.text.contains("First Person")));
    assert!(
        selected
            .fragments
            .iter()
            .all(|fragment| !fragment.text.contains("HOLOSTARS")),
        "unrelated affiliation: {:?}",
        selected.fragments,
    );
    let selected = plan
        .comparison(&temporary.1, "Rescue Shared Friend", None)
        .unwrap();
    let first = selected.fragments.first().expect("exact relation first");
    assert!(first.text.contains(relation));
    assert!(first.text.contains("替补 Replacement"));
    assert!(first.text.contains("四个名字不表示四人同时上场"));
    assert!(first.text.contains("未保存逐条原页链接"));
    assert_eq!(first.text.matches(relation).count(), 1);
    assert!(!first.text.contains("所属记载：HOLOSTARS"));
    assert!(first.text.chars().count() <= FRAGMENT_CHARS);
    let reply = plan.reply(&temporary.1, "Rescue Shared Friend", None, Vec::new());
    assert!(reply
        .iter()
        .any(|fragment| fragment.contains("替补 Replacement")
            && fragment.contains("四个名字不表示四人同时上场")
            && fragment.contains("未保存逐条原页链接")));
}

#[test]
fn added_field_citation_preserves_the_original_profile_provenance() {
    let temporary = crate::notify::test_support::TestStore::new("comparison-mixed-sources");
    document(
        &temporary.1,
        "### Example Artist\n- 所属：Example Group。[官方成员目录](https://example.test/members)（2026-11-08）。\n- 昵称：Example-chan。\n- 检索别名：example。\n\n## 来源说明\n基础资料：Fandom成员页；未保存逐条原页链接。\n",
        Scope::all(),
    );
    let selected = SourcePlan::default()
        .comparison(&temporary.1, "Example Artist", None)
        .unwrap();
    let profile = selected.fragments.first().expect("whole profile selected");
    assert!(profile.text.contains("所属：Example Group。[官方成员目录]"));
    assert!(profile.text.contains("昵称：Example-chan"));
    assert!(profile
        .text
        .contains("基础资料：Fandom成员页；未保存逐条原页链接"));
    assert!(profile.text.chars().count() <= FRAGMENT_CHARS);
}

#[test]
fn later_matching_sentence_keeps_its_source_span_and_required_context() {
    let temporary = crate::notify::test_support::TestStore::new("comparison-later-sentence");
    let selected_sentence = "LaterSubject（另一个名字）在第二阶段加入协作。";
    let body = format!(
        "### 历史活动\n  {}[原始记录](https://example.test/history)包含早期名单。  {selected_sentence}这份记录未确认当前所属。\n",
        "与目标无关的前期活动内容。".repeat(24),
    );
    document(&temporary.1, &body, Scope::all());
    let plan = SourcePlan::default();
    let selected = plan.comparison(&temporary.1, "LaterSubject", None).unwrap();
    let first = selected.fragments.first().expect("later sentence selected");
    assert_eq!(&body[first.start..first.end], selected_sentence);
    assert!(first.text.contains(selected_sentence));
    assert!(first.text.contains("未确认当前所属"));
    assert!(first.text.contains("来源：[原始记录]"));
    assert!(!first.text.contains("与目标无关的前期活动内容"));
    assert!(first.text.chars().count() <= FRAGMENT_CHARS);
    let reply = plan.reply(&temporary.1, "LaterSubject", None, Vec::new());
    assert!(reply
        .iter()
        .any(|fragment| fragment.contains(selected_sentence)
            && fragment.contains("未确认当前所属")
            && fragment.contains("[原始记录]")));
}

#[test]
#[ignore = "requires the explicit original and formatted corpus files"]
fn actual_relationship_corpus_preserves_facts_and_authorized_retrieval() {
    let original =
        std::fs::read_to_string(std::env::var("BILISTREAM_CORPUS_ORIGINAL").unwrap()).unwrap();
    let formatted =
        std::fs::read_to_string(std::env::var("BILISTREAM_CORPUS_FORMATTED").unwrap()).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(original.as_bytes())),
        "1814c57e6d8ac7b37ae142cfba8da6dfd7f77fc46039ae7311d0948564006d94"
    );
    let links = |body: &str| {
        regex::Regex::new(r"\]\((https?://[^\s)]+)\)")
            .unwrap()
            .captures_iter(body)
            .map(|capture| capture[1].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(links(&original).len(), 47);
    let additions: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(std::env::var("BILISTREAM_CORPUS_AFFILIATIONS").unwrap()).unwrap(),
    )
    .unwrap();
    let additions = additions.as_array().expect("verified affiliation rows");
    let mut originals = links(&original).into_iter().peekable();
    for link in links(&formatted) {
        if originals.peek() == Some(&link) {
            originals.next();
        } else {
            assert!(
                additions
                    .iter()
                    .any(|row| row["url"].as_str() == Some(link.as_str())),
                "undeclared added source {link}"
            );
        }
    }
    assert!(
        originals.next().is_none(),
        "all 47 original links stay ordered"
    );
    let people = formatted
        .split("## 人物名称与检索别名")
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    let cards = people.split("### ").skip(1).collect::<Vec<_>>();
    assert_eq!(cards.len(), 44);
    for card in cards {
        assert!(
            card.lines().any(|line| line.starts_with("- 所属：")),
            "missing explicit affiliation: {}",
            card.lines().next().unwrap()
        );
        assert!(!card.contains("原稿分类：JP；单独出道"));
        if card.contains("单独出道") {
            assert!(card.contains("出道记载：单独出道"));
        }
    }
    assert_eq!(
        formatted
            .lines()
            .filter(|line| line.starts_with("## "))
            .count(),
        7
    );
    assert_eq!(
        formatted
            .lines()
            .filter(|line| line.starts_with("### "))
            .count(),
        99
    );
    for marker in [
        "未保存逐条原页链接",
        "CC-BY-SA",
        "未据此与橘ひなの合并",
        "未区分教练与选手",
        "没有确认现实恋爱关系",
        "未标明轮换或教练身份",
        "当时属ブイアパ",
        "月份、年份或组织性质",
    ] {
        assert!(formatted.contains(marker), "missing qualifier {marker}");
    }
    let queries = [
        ("紫宮るな是谁", "Shinomin"),
        ("Shinomiya Runa", "Shinomin"),
        ("runa", "Shinomin"),
        ("紫宫这个主播", "Shinomin"),
        ("67是谁", "Shinomin"),
        ("KamiEma", "RP"),
        ("OreApo", "没有确认现实恋爱关系"),
        ("BIG★STAR", "教练"),
        ("nazup", "粉丝"),
        ("夢野あかり", "獅子堂"),
        ("Hikari no Senshi", "待核对"),
        ("Shirayuki Reid wo Sukuitai", "替补"),
        ("MADTOWN XVI", "月份、年份"),
    ];
    for (label, body) in [("original", original), ("formatted", formatted)] {
        let temp =
            crate::notify::test_support::TestStore::new(&format!("comparison-corpus-{label}"));
        let doc = document(&temp.1, &body, Scope::all());
        let plan = SourcePlan::for_bilibili(&LlmConfig::default(), allowed(&doc.id));
        let mut cases = queries.to_vec();
        if label == "formatted" {
            cases.extend([
                ("Kamito", "个人势"),
                ("絲依とい", "Neo-Porte"),
                ("Hendy", "UUUM"),
            ]);
        }
        for (query, expected) in cases {
            let baseline_started = std::time::Instant::now();
            let baseline = plan.comparison_baseline(&temp.1, query, None);
            let baseline_first = baseline_started.elapsed().as_micros();
            let started = std::time::Instant::now();
            let selected = plan.comparison(&temp.1, query, None).unwrap();
            let first = started.elapsed().as_micros();
            assert!(!selected.fragments.is_empty(), "{label}: {query}");
            let joined = selected
                .fragments
                .iter()
                .map(|fragment| fragment.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                joined.contains(expected),
                "{label}: {query} missing {expected}: {joined}"
            );
            if query == "BIG★STAR" {
                for required in [
                    "一ノ瀬うるは",
                    "小森めと",
                    "Shirayuki Reid",
                    "Uruca",
                    "Ak1to",
                    "Yufuna",
                    "是教练",
                    "不是三人队伍的额外队员",
                ] {
                    assert!(
                        joined.contains(required),
                        "{label}: missing {required}: {joined}"
                    );
                }
                assert!(
                    !joined.contains("HOLOSTARS"),
                    "{label}: unrelated affiliation: {joined}"
                );
            }
            if query == "Shirayuki Reid wo Sukuitai" {
                assert!(
                    joined.contains("替补 Astel Leda")
                        && joined.contains("不表示四人同时上场")
                        && joined.contains("未保存逐条原页链接")
                );
            }
            if label == "formatted"
                && [
                    "紫宮るな是谁",
                    "Shinomiya Runa",
                    "runa",
                    "紫宫这个主播",
                    "67是谁",
                ]
                .contains(&query)
            {
                assert!(
                    joined.contains("VSPO!"),
                    "Runa affiliation missing: {joined}"
                );
                assert!(
                    joined.contains("官方") && joined.contains("2026-11-08"),
                    "Runa source/time missing: {joined}"
                );
            }
            assert!(selected
                .fragments
                .iter()
                .all(|fragment| fragment.doc_id == doc.id));
            assert_eq!(selected.documents_read, 1);
            assert_eq!(selected.bytes_read, body.len());
            assert!(
                selected
                    .fragments
                    .iter()
                    .map(|fragment| fragment.text.chars().count())
                    .sum::<usize>()
                    <= TOTAL_CHARS
            );
            let reply = plan.reply(&temp.1, query, None, Vec::new());
            assert!(
                reply.join("\n").contains(expected),
                "reply {label}: {query} missing {expected}: {reply:?}"
            );
            if query == "BIG★STAR" {
                let joined = reply.join("\n");
                assert!(
                    joined.contains("Uruca")
                        && joined.contains("Ak1to")
                        && joined.contains("Yufuna")
                        && joined.contains("不是三人队伍的额外队员")
                );
                assert!(!joined.contains("HOLOSTARS"));
            }
            if query == "Shirayuki Reid wo Sukuitai" {
                let joined = reply.join("\n");
                assert!(
                    joined.contains("替补 Astel Leda")
                        && joined.contains("不表示四人同时上场")
                        && joined.contains("未保存逐条原页链接")
                );
            }
            if label == "formatted" && ["紫宮るな是谁", "Shinomiya Runa"].contains(&query) {
                assert!(reply.join("\n").contains("VSPO!") && reply.join("\n").contains("官方"));
            }
            let mut timings = Vec::new();
            let mut baseline_timings = Vec::new();
            for _ in 0..12 {
                let start = std::time::Instant::now();
                let result = plan.comparison(&temp.1, query, None).unwrap();
                timings.push(start.elapsed().as_micros());
                assert_eq!(
                    result
                        .fragments
                        .iter()
                        .map(|fragment| &fragment.digest)
                        .collect::<Vec<_>>(),
                    selected
                        .fragments
                        .iter()
                        .map(|fragment| &fragment.digest)
                        .collect::<Vec<_>>()
                );
                let start = std::time::Instant::now();
                let _ = plan.comparison_baseline(&temp.1, query, None);
                baseline_timings.push(start.elapsed().as_micros());
            }
            timings.sort_unstable();
            baseline_timings.sort_unstable();
            println!(
                "{}",
                serde_json::json!({"corpus":label,"query":query,"expected":expected,
                "baseline_first_us":baseline_first,"baseline_median_us":baseline_timings[6],"baseline_covered":baseline.join("\n").contains(expected),
                "first_us":first,"median_us":timings[6],"max_us":timings[11],"documents":selected.documents_read,"bytes":selected.bytes_read,
                "fragments":selected.fragments.len(),"chars":joined.chars().count(),"limited":selected.limited,"texts":selected.fragments.iter().map(|fragment| &fragment.text).collect::<Vec<_>>() })
            );
        }
        let disabled = SourcePlan::for_bilibili(&LlmConfig::default(), BTreeMap::new());
        let selected = disabled.comparison(&temp.1, "紫宮るな", None).unwrap();
        assert_eq!(selected.documents_read, 0);
        assert!(selected.fragments.is_empty());
    }
}
