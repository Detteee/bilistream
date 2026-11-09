use super::*;
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
use std::collections::BTreeMap;

fn document(store: &Store, name: &str, body: String, scope: Scope) -> knowledge::DocMeta {
    knowledge::create_document(
        store,
        knowledge::DocDraft {
            title: name.into(),
            filename: format!("{name}.md"),
            body,
            scope,
            kind: knowledge::DocKind::Glossary,
        },
    )
    .unwrap()
}

fn noise(prefix: &str, count: usize, enabled: bool) -> String {
    (0..count)
        .map(|index| entry_line(&format!("{prefix}{index}"), "无关含义", "", enabled))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn related_lookup_survives_more_than_one_thousand_same_scope_entries() {
    let temp = TempStore::new();
    let mut body = noise("本地背景词", 999, true);
    body.push_str("\n月桥 = 本场景中的夜间协作计划 | 简短接话\n");
    document(&temp.1, "当前词库", body, Scope::local_ids(vec![7]));
    document(
        &temp.1,
        "后续无关词库",
        noise("后来背景词", 650, true),
        Scope::local_ids(vec![7]),
    );
    assert!(!list(&temp.1)
        .unwrap()
        .iter()
        .any(|entry| entry.term == "月桥"));
    let hits = local_lookup(&temp.1, "月桥", Some(7)).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].meaning, "本场景中的夜间协作计划");
    assert_eq!(terms_in(&temp.1, "月桥开始了吗", Some(7)), ["月桥"]);
    assert_eq!(inject_hits(&temp.1, "月桥开始了吗", Some(7)), hits);
    assert!(local_lookup(&temp.1, "月桥", Some(8)).unwrap().is_empty());
}

#[test]
fn foreign_disabled_and_off_rows_do_not_fill_the_lookup_window() {
    let temp = TempStore::new();
    let mut body = noise("本地陪衬", 999, true);
    body.push_str("\n星河 = 允许的社区含义\n");
    let target = document(&temp.1, "允许词库", body, Scope::local_ids(vec![7]));
    document(
        &temp.1,
        "其他群",
        noise("星河异域", 700, true),
        Scope::local_ids(vec![8]),
    );
    document(
        &temp.1,
        "停用词",
        noise("星河停用", 700, false),
        Scope::local_ids(vec![7]),
    );
    let off = document(
        &temp.1,
        "关闭来源",
        noise("星河关闭", 700, true),
        Scope::local_ids(vec![7]),
    );
    let config = LlmConfig {
        knowledge_sources: Some(BTreeMap::from([
            (target.id, KnowledgeSource::default()),
            (
                off.id,
                KnowledgeSource {
                    reply: KnowledgeReply::Off,
                    caption: false,
                },
            ),
        ])),
        ..Default::default()
    };
    let sources = knowledge::SourcePlan::of(&config);
    let hits = local_lookup_with_sources(&temp.1, "星河", Some(7), &sources).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].meaning, "允许的社区含义");
    assert_eq!(
        terms_in_with_sources(&temp.1, "星河异域1 星河关闭1 星河停用1", Some(7), &sources),
        ["星河"]
    );
    assert!(!list(&temp.1)
        .unwrap()
        .iter()
        .any(|entry| entry.term == "星河"));
}

#[test]
fn scoped_definitions_override_global_names_and_keep_distinct_meanings_and_counts() {
    let temp = TempStore::new();
    let first = document(
        &temp.1,
        "AI话题",
        "哈基米 = AI拟人话题中的Gemini | 按AI角色话题接\n".into(),
        Scope::local_ids(vec![7]),
    );
    let second = document(
        &temp.1,
        "宠物话题",
        "哈基米 = 宠物话题中的猫 | 按宠物话题接\n".into(),
        Scope::local_ids(vec![7]),
    );
    document(
        &temp.1,
        "公共词库",
        "哈基米 = 公共词典里的蜂蜜用法\n".into(),
        Scope::all(),
    );
    let hits = local_lookup(&temp.1, "哈基米", Some(7)).unwrap();
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|hit| !hit.meaning.contains("蜂蜜")));
    let matched = match_window(
        &temp.1,
        &super::super::super::context::Asked {
            line: "这里说哈基米指谁".into(),
            ..Default::default()
        },
        &super::super::super::room::Transcript::default(),
        Some(7),
    );
    assert_eq!(matched.hits.len(), 2);
    assert!(matched
        .hits
        .iter()
        .any(|hit| hit.meaning.contains("Gemini")));
    assert!(matched.hits.iter().any(|hit| hit.meaning.contains("宠物")));
    assert_eq!(
        matched
            .ids
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            entry_id(&first.id, "哈基米"),
            entry_id(&second.id, "哈基米")
        ]
        .into_iter()
        .collect()
    );
    note_injected(&temp.1, &matched, 2, 500).unwrap();
    for selected_id in &matched.ids {
        let entry = by_id(&temp.1, selected_id).unwrap();
        assert_eq!(entry.hit_count, 1);
        assert_eq!(entry.last_hit_at, 500);
    }
    let other_scope = local_lookup(&temp.1, "哈基米", Some(8)).unwrap();
    assert_eq!(other_scope.len(), 1);
    assert!(other_scope[0].meaning.contains("蜂蜜"));
    assert_eq!(terms_in(&temp.1, "哈基米", Some(7)), ["哈基米"]);
}

#[test]
fn bilibili_glossary_needs_explicit_public_grant_even_with_a_group_context() {
    let temp = TempStore::new();
    let public = document(
        &temp.1,
        "公共说明",
        "月桥 = 可供公开使用的解释\n".into(),
        Scope::all(),
    );
    let private = document(
        &temp.1,
        "群内说明",
        "星河 = 只属于群的解释\n".into(),
        Scope::local_ids(vec![7]),
    );
    let config = LlmConfig::default();
    let no_grants = knowledge::SourcePlan::for_bilibili(&config, BTreeMap::new());
    assert!(
        local_lookup_with_sources(&temp.1, "月桥", Some(7), &no_grants)
            .unwrap()
            .is_empty()
    );
    let granted = knowledge::SourcePlan::for_bilibili(
        &config,
        BTreeMap::from([
            (public.id, KnowledgeSource::default()),
            (private.id, KnowledgeSource::default()),
        ]),
    );
    assert_eq!(
        local_lookup_with_sources(&temp.1, "月桥", Some(7), &granted)
            .unwrap()
            .len(),
        1
    );
    assert!(
        local_lookup_with_sources(&temp.1, "星河", Some(7), &granted)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn current_term_precedes_always_supplements_and_counts_only_injected_entries() {
    let temp = TempStore::new();
    let current = document(
        &temp.1,
        "当前话题",
        "月桥 = 夜间计划\n".into(),
        Scope::local_ids(vec![7]),
    );
    let always = document(
        &temp.1,
        "常驻解释",
        "甲词 = 常驻甲\n乙词 = 常驻乙\n丙词 = 常驻丙\n丁词 = 常驻丁\n".into(),
        Scope::all(),
    );
    let sources = knowledge::SourcePlan::of(&LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(
            always.id,
            KnowledgeSource {
                reply: KnowledgeReply::Always,
                caption: false,
            },
        )])),
        ..Default::default()
    });
    let matched = match_window_with_sources(
        &temp.1,
        &super::super::super::context::Asked {
            line: "月桥开始了".into(),
            ..Default::default()
        },
        &super::super::super::room::Transcript::default(),
        Some(7),
        &sources,
    );
    assert_eq!(matched.hits[0].term, "月桥");
    assert_eq!(matched.hits.len(), INJECT_MAX_HITS);
    assert!(
        render_inject_lines(&matched.hits)
            .iter()
            .map(|line| line.chars().count() + 3)
            .sum::<usize>()
            <= INJECT_MAX_CHARS
    );
    note_injected(&temp.1, &matched, 1, 600).unwrap();
    assert_eq!(
        by_id(&temp.1, &entry_id(&current.id, "月桥"))
            .unwrap()
            .hit_count,
        1
    );
    assert_eq!(
        list(&temp.1)
            .unwrap()
            .iter()
            .filter(|entry| entry.hit_count != 0)
            .count(),
        1
    );
}

#[test]
fn tool_partial_matches_keep_ascii_boundaries() {
    let temp = TempStore::new();
    document(&temp.1, "短词", "ok = 同意\n".into(), Scope::all());
    assert!(local_lookup(&temp.1, "book", Some(7)).unwrap().is_empty());
    assert!(local_lookup(&temp.1, "ok_", Some(7)).unwrap().is_empty());
    assert_eq!(
        local_lookup(&temp.1, "is ok", Some(7)).unwrap()[0].term,
        "ok"
    );
}
