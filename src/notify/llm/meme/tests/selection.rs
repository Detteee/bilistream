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


fn marked(store: &Store, name: &str, body: &str, scope: Scope) -> knowledge::DocMeta {
    document(
        store,
        name,
        format!("# {name}\n{ALIAS_MARKER}\n{body}"),
        scope,
    )
}

#[test]
fn marked_alias_shares_canonical_identity_and_survives_noise() {
    let temp = TempStore::new();
    let mut body = noise("本地背景词", 999, true);
    body.push_str("\nYYDS（别名 赢、永远的神简称） = 永远的神 | 附和夸一句\n");
    let meta = marked(&temp.1, "别名词库", &body, Scope::local_ids(vec![7]));
    let canonical = local_lookup(&temp.1, "YYDS", Some(7)).unwrap();
    let alias = local_lookup(&temp.1, "赢", Some(7)).unwrap();
    assert_eq!(canonical.len(), 1);
    assert_eq!(alias, canonical);
    assert_eq!(alias[0].term, "YYDS");
    assert_eq!(alias[0].meaning, "永远的神");
    let stored = by_id(&temp.1, &entry_id(&meta.id, &normalize_term("YYDS"))).unwrap();
    assert_eq!(stored.term, "YYDS");
    let mut aliases = stored.aliases.clone();
    aliases.sort();
    let mut expected = vec!["赢".to_string(), "永远的神简称".to_string()];
    expected.sort();
    assert_eq!(aliases, expected);
    assert_eq!(terms_in(&temp.1, "永远的神简称是什么梗", Some(7)), ["YYDS"]);
    let hits = inject_hits(&temp.1, "永远的神简称是什么梗", Some(7));
    assert_eq!(hits, alias);
    assert!(local_lookup(&temp.1, "赢", Some(8)).unwrap().is_empty());
}

#[test]
fn short_alias_does_not_inherit_canonical_length() {
    let temp = TempStore::new();
    marked(
        &temp.1,
        "长词",
        "supercalifragilistic（别名 zz） = 长词释义\nzzzz = 四字母释义\n",
        Scope::all(),
    );
    let hits = inject_hits(&temp.1, "zz zzzz", Some(1));
    assert_eq!(
        hits.iter().map(|hit| hit.term.as_str()).collect::<Vec<_>>(),
        ["zzzz", "supercalifragilistic"]
    );
    assert!(local_lookup(&temp.1, "book", Some(1)).unwrap().is_empty());
    marked(
        &temp.1,
        "短别名",
        "同意语（别名 ok） = 同意\n",
        Scope::all(),
    );
    assert!(local_lookup(&temp.1, "book", Some(1)).unwrap().is_empty());
    assert!(local_lookup(&temp.1, "ok_", Some(1)).unwrap().is_empty());
    assert_eq!(local_lookup(&temp.1, "is ok", Some(1)).unwrap()[0].term, "同意语");
    assert!(local_lookup(&temp.1, "cook", Some(1)).unwrap().is_empty());
    assert_eq!(local_lookup(&temp.1, "Book is OK", Some(1)).unwrap()[0].term, "同意语");
}

#[test]
fn disabled_local_suppresses_global_but_not_other_rooms_or_disabled_all() {
    let temp = TempStore::new();
    marked(
        &temp.1,
        "本群停用",
        "# 停用：月桥（别名 夜桥） = 不该泄漏的释义\n",
        Scope::local_ids(vec![7]),
    );
    document(
        &temp.1,
        "公共词库",
        "月桥 = 公共词典里的用法\n".into(),
        Scope::all(),
    );
    document(
        &temp.1,
        "公开夜桥",
        "夜桥 = 另一公共用法\n".into(),
        Scope::all(),
    );
    assert!(local_lookup(&temp.1, "月桥", Some(7)).unwrap().is_empty());
    assert!(local_lookup(&temp.1, "夜桥", Some(7)).unwrap().is_empty());
    assert!(inject_hits(&temp.1, "月桥开始了吗", Some(7)).is_empty());
    let other = local_lookup(&temp.1, "月桥", Some(8)).unwrap();
    assert_eq!(other.len(), 1);
    assert!(other[0].meaning.contains("公共词典"));
    document(
        &temp.1,
        "全局停用",
        "# 停用：星河 = 全局停用词\n".into(),
        Scope::all(),
    );
    document(
        &temp.1,
        "全局仍可用",
        "星河 = 仍然可见的公共释义\n".into(),
        Scope::all(),
    );
    let kept = local_lookup(&temp.1, "星河", Some(7)).unwrap();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].meaning.contains("仍然可见"));
    document(
        &temp.1,
        "外群停用",
        "# 停用：哈基米 = 外群停用\n".into(),
        Scope::local_ids(vec![8]),
    );
    document(
        &temp.1,
        "公共哈基米",
        "哈基米 = 对7群仍可见\n".into(),
        Scope::all(),
    );
    let visible = local_lookup(&temp.1, "哈基米", Some(7)).unwrap();
    assert_eq!(visible.len(), 1);
    assert!(visible[0].meaning.contains("对7群仍可见"));
}

#[test]
fn foreign_disabled_alias_noise_does_not_fill_or_suppress() {
    let temp = TempStore::new();
    let mut allowed = noise("本地陪衬", 999, true);
    allowed.push_str("\n星河 = 允许的社区含义\n");
    let target = document(&temp.1, "允许词库", allowed, Scope::local_ids(vec![7]));
    let mut foreign = noise("星河异域", 400, true);
    foreign.push_str(&format!(
        "\n# 停用：星河（别名 禁用别名） = 外群停用\n{}",
        noise("禁用别名噪", 300, false)
    ));
    document(
        &temp.1,
        "其他群",
        format!("{ALIAS_MARKER}\n{foreign}"),
        Scope::local_ids(vec![8]),
    );
    let config = LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(target.id, KnowledgeSource::default())])),
        ..Default::default()
    };
    let sources = knowledge::SourcePlan::of(&config);
    let hits = local_lookup_with_sources(&temp.1, "星河", Some(7), &sources).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].meaning, "允许的社区含义");
}

#[test]
fn update_keeps_marked_aliases_and_ordinary_create_does_not_mark() {
    let temp = TempStore::new();
    marked(
        &temp.1,
        "别名编辑",
        "YYDS（别名 赢） = 永远的神\n",
        Scope::all(),
    );
    let entry = list(&temp.1)
        .unwrap()
        .into_iter()
        .find(|entry| entry.term == "YYDS")
        .unwrap();
    assert_eq!(entry.aliases, vec!["赢".to_string()]);
    let updated = update(
        &temp.1,
        &entry.id,
        "YYDS",
        "永远的神（更新）",
        "夸一句",
        Scope::all(),
        true,
    )
    .unwrap();
    assert_eq!(updated.aliases, vec!["赢".to_string()]);
    assert_eq!(updated.meaning, "永远的神（更新）");
    assert_eq!(local_lookup(&temp.1, "赢", Some(1)).unwrap()[0].meaning, "永远的神（更新）");
    let plain = TempStore::new();
    create(&plain.1, "FOO（别名 BAR）", "字面词", "", Scope::all(), true).unwrap();
    let body = knowledge::get_document(
        &plain.1,
        &list(&plain.1).unwrap()[0].doc_id,
    )
    .unwrap()
    .body;
    assert!(!aliases_format(&body));
    assert_eq!(list(&plain.1).unwrap()[0].term, "FOO（别名 BAR）");
    assert!(list(&plain.1).unwrap()[0].aliases.is_empty());
}

#[test]
fn ungranted_or_off_disabled_local_is_not_a_tombstone() {
    let temp = TempStore::new();
    let public = document(
        &temp.1,
        "公共说明",
        "月桥 = 可供公开使用的解释\n".into(),
        Scope::all(),
    );
    let _private = marked(
        &temp.1,
        "未授权停用",
        "# 停用：月桥（别名 夜桥） = 不该泄漏\n",
        Scope::local_ids(vec![7]),
    );
    let off = marked(
        &temp.1,
        "关闭停用",
        "# 停用：月桥 = 关闭来源\n",
        Scope::local_ids(vec![7]),
    );
    let config = LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(
            off.id,
            KnowledgeSource {
                reply: KnowledgeReply::Off,
                caption: false,
            },
        )])),
        ..Default::default()
    };
    let granted = knowledge::SourcePlan::for_bilibili(
        &config,
        BTreeMap::from([(public.id, KnowledgeSource::default())]),
    );
    let hits = local_lookup_with_sources(&temp.1, "月桥", Some(7), &granted).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].meaning.contains("公开"));
    assert!(local_lookup_with_sources(&temp.1, "夜桥", Some(7), &granted)
        .unwrap()
        .is_empty());
}

#[test]
fn attach_aliases_loads_a_batch_not_one_query_per_entry() {
    let temp = TempStore::new();
    let mut body = String::new();
    for index in 0..40 {
        body.push_str(&format!(
            "词条{index:02}（别名 别名{index:02}、第二{index:02}） = 释义{index:02}\n"
        ));
    }
    marked(&temp.1, "批量别名", &body, Scope::all());
    super::super::alias_sql::start();
    let entries = list(&temp.1).unwrap();
    let queries = super::super::alias_sql::stop();
    let with_aliases: Vec<_> = entries
        .into_iter()
        .filter(|entry| entry.term.starts_with("词条"))
        .collect();
    assert_eq!(with_aliases.len(), 40);
    assert!(
        with_aliases.iter().all(|entry| entry.aliases.len() == 2),
        "aliases should stay attached and ordered by alias_norm"
    );
    assert_eq!(with_aliases[0].aliases.len(), 2);
    assert_eq!(queries, 1, "list should issue one alias batch query, got {queries}");
    super::super::alias_sql::start();
    let hits = inject_hits(&temp.1, "别名07 是什么", Some(1));
    let window_queries = super::super::alias_sql::stop();
    assert_eq!(hits[0].term, "词条07");
    assert!(
        (1..40).contains(&window_queries),
        "window alias load must not be one query per entry, got {window_queries}"
    );
}
