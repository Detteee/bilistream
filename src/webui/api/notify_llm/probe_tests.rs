use super::*;
use crate::notify::store::LlmProvider;

fn probe(id: &str, base_url: &str, api_key: &str) -> ModelsProbe {
    ModelsProbe {
        id: (!id.is_empty()).then(|| id.to_string()),
        base_url: base_url.to_string(),
        api_key: (!api_key.is_empty()).then(|| api_key.to_string()),
        protocol: Protocol::ChatCompletions,
        auth: Auth::Auto,
    }
}

fn saved() -> Vec<LlmProvider> {
    vec![LlmProvider::new(
        "p1",
        "https://saved.example/v1",
        "sk-saved",
    )]
}

#[test]
fn what_the_operator_typed_wins_over_the_saved_card() {
    let mut ask = probe("p1", "https://typed.example", "sk-typed");
    let target = probe_target(&mut ask, &saved()).expect("typed fields win");
    assert_eq!(target.base_url, "https://typed.example");
    assert_eq!(target.api_key, "sk-typed");
}

#[test]
fn an_empty_field_falls_back_to_the_saved_card() {
    let mut ask = probe("p1", "", "");
    let target = probe_target(&mut ask, &saved()).expect("saved card fills the gaps");
    assert_eq!(target.base_url, "https://saved.example/v1");
    assert_eq!(target.api_key, "sk-saved");
}

#[test]
fn a_new_card_has_to_bring_its_own_address_and_key() {
    let mut ask = probe("", "", "");
    assert!(matches!(
        probe_target(&mut ask, &saved()),
        Err(RelayError::Invalid("llm.providers", _))
    ));
    // A key without an address (or the reverse) is just as incomplete.
    let mut only_key = probe("", "", "sk-typed");
    assert!(probe_target(&mut only_key, &[]).is_err());
}

#[test]
fn plain_http_is_only_allowed_on_this_machine() {
    let mut ask = probe("", "http://relay.example/v1", "sk-typed");
    assert!(matches!(
        probe_target(&mut ask, &[]),
        Err(RelayError::Invalid("llm.providers", _))
    ));
    let mut local = probe("", "http://127.0.0.1:8080/v1", "sk-typed");
    assert!(probe_target(&mut local, &[]).is_ok());
}
#[test]
fn the_participation_view_maps_openids_to_roster_labels_without_leaking_them() {
    use crate::notify::conversation::participation::{DecisionOutcome, ParticipationBook, Signal};
    use crate::notify::llm::room::LogLine;
    use std::sync::{Arc, Mutex};

    let mut book = ParticipationBook::default();
    book.entry(
        "group-openid-1",
        1_000,
        LogLine::member(1_000, Some("speaker"), "在吗", true, false, "m-1"),
        Signal::Addressed,
    );
    book.note_decision(
        "group-openid-1",
        1_000,
        "m-1",
        Some(crate::notify::llm::Trigger::Mention),
        false,
        None,
        None,
        DecisionOutcome::Sent,
        false,
        false,
    );
    let view = participation_view(
        Some(Arc::new(Mutex::new(book))),
        &[("group-openid-1".to_string(), 7, "甲群".to_string())],
        1_001,
    );
    assert_eq!(view["available"], true);
    assert_eq!(view["groups"][0]["local_id"], 7);
    assert_eq!(view["groups"][0]["label"], "甲群");
    assert_eq!(view["groups"][0]["messages"], 1);
    assert_eq!(view["decisions"][0]["trigger"], "mention");
    assert_eq!(view["decisions"][0]["outcome"], "sent");
    assert_eq!(view["decisions"][0]["reason"], "sent");
    assert_eq!(view["decisions"][0]["reason_zh"], "已发送");
    assert_eq!(view["decisions"][0]["layer"], "reply");
    assert!(view["reasons"].as_array().is_some_and(|rows| rows
        .iter()
        .any(|r| r["reason"] == "budget_hourly" && r["reason_zh"] == "回话任务启动次数已用完")));
    assert!(!view.to_string().contains("group-openid-1"));

    let empty = participation_view(None, &[], 1);
    assert_eq!(empty["available"], false);
    assert_eq!(empty["groups"].as_array().map(Vec::len), Some(0));
}

#[test]
fn the_context_view_lists_sections_for_rostered_groups_only() {
    use crate::notify::llm::context::{record, Manifest};
    use crate::notify::llm::prompt::Section;
    let sections = vec![
        Section {
            key: "transcript",
            chars: 420,
            items: 9,
        },
        Section {
            key: "knowledge",
            chars: 180,
            items: 1,
        },
    ];
    record(70_707, Manifest::new(2_000, "judged", sections.clone()));
    record(70_708, Manifest::new(2_001, "mention", sections));
    let view = context_view(&[("group-openid-x".to_string(), 70_707, "乙群".to_string())]);
    let mine: Vec<&Value> = view
        .iter()
        .filter(|row| row["local_id"] == 70_707 || row["local_id"] == 70_708)
        .collect();
    assert_eq!(mine.len(), 1, "{view:?}");
    let reply = &mine[0]["replies"][0];
    assert_eq!(mine[0]["label"], "乙群");
    assert_eq!(reply["trigger"], "judged");
    assert_eq!(reply["total"], 600);
    assert_eq!(reply["sections"][0]["label"], "群聊记录");
    assert_eq!(reply["sections"][1]["items"], 1);
    assert!(!Value::Array(view.clone())
        .to_string()
        .contains("group-openid-x"));
}
