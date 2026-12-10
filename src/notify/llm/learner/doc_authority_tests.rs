use super::*;
use crate::notify::llm::learned;
use serde_json::json;

const MOON_PAIR: &str = "MoonPair（つきぐみ）指 南星 与青葉みな（青叶美奈，Aoba Mina）。";
const SUN_PAIR: &str =
    "SunPair（ひぐみ）也叫「空想搭档」，指 南星 与朝霧そら（Asagiri Sora，soso／そら，明星灯）。";
const STAR_PAIR: &str = "StarPair（ほしぐみ）在二创检索中对应 南星 与星野れい（星野玲，Hoshino Rei，ほしのれい，Rei，星灯／夜星灯）。SunPair 中的 Akari 则指朝霧そら。";

fn document_texts() -> Vec<&'static str> {
    vec![MOON_PAIR, SUN_PAIR, STAR_PAIR]
}

fn fact_json(subject: &str, statement: &str, quote: &str, id: &str) -> serde_json::Value {
    json!({
        "kind": "fact",
        "content": {
            "subject": subject,
            "statement": statement,
            "qualifiers": [],
            "retrieval_phrases": []
        },
        "sources": [{"id": id, "quote": quote}],
        "replaces": null,
        "expires_at": null
    })
}

fn parse(
    comparison_docs: &[&str],
    pending: &[&str],
    messages: &[(&str, &str)],
    proposals: Vec<serde_json::Value>,
) -> super::Parsed {
    let (prepared, audience) = authority_fixture(messages, comparison_docs, pending);
    let raw = json!({ "proposals": proposals, "lookup": null }).to_string();
    super::parse(&raw, &prepared, &audience, 130).expect("parse")
}

#[test]
fn granted_doc_rejects_an_opposing_identity_and_writes_no_pending() {
    let quote = "星灯就是青葉みな";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(quote, "m0")],
        vec![fact_json("星灯", "是青葉みな", quote, "m0")],
    );
    assert!(parsed.proposals.is_empty());
    assert_eq!(
        parsed.diagnostics.rejected[&super::super::diagnostics::Rejection::DocAuthority],
        1
    );
    assert_eq!(parsed.diagnostics.validated, 0);
    assert_eq!(parsed.diagnostics.candidates, 1);
}

#[test]
fn invalid_neighbor_does_not_discard_a_correct_doc_binding() {
    let bad = "星灯就是青葉みな";
    let good = "明星灯是朝霧そら";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(bad, "m0"), (good, "m1")],
        vec![
            fact_json("星灯", "是青葉みな", bad, "m0"),
            fact_json("明星灯", "是朝霧そら", good, "m1"),
        ],
    );
    assert_eq!(parsed.proposals.len(), 1);
    match &parsed.proposals[0].content {
        learned::Content::Fact {
            subject, statement, ..
        } => {
            assert_eq!(subject, "明星灯");
            assert_eq!(statement, "是朝霧そら");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        parsed.diagnostics.rejected[&super::super::diagnostics::Rejection::DocAuthority],
        1
    );
    assert_eq!(parsed.diagnostics.validated, 1);
}

#[test]
fn documented_bindings_with_overlapping_aliases_are_not_dropped() {
    let a = "星灯／夜星灯是星野れい";
    let b = "明星灯是朝霧そら";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(a, "m0"), (b, "m1")],
        vec![
            fact_json("星灯", "是星野れい，也叫夜星灯", a, "m0"),
            fact_json("明星灯", "是朝霧そら", b, "m1"),
        ],
    );
    assert_eq!(parsed.proposals.len(), 2);
    assert!(parsed.diagnostics.rejected.is_empty());
    // Fixtures quote the OperatorDoc; MoonPair is not treated as 青葉みな's identity.
    assert!(document_texts().iter().any(|text| text.contains(MOON_PAIR)));
}

#[test]
fn gate_is_inactive_without_granted_document_text() {
    let quote = "星灯就是青葉みな";
    let parsed = parse(
        &[],
        &[],
        &[(quote, "m0")],
        vec![fact_json("星灯", "是青葉みな", quote, "m0")],
    );
    assert_eq!(parsed.proposals.len(), 1);
    assert!(parsed.diagnostics.rejected.is_empty());
}

#[test]
fn pending_comparison_row_cannot_override_granted_document() {
    let quote = "星灯就是青葉みな";
    let parsed = parse(
        &document_texts(),
        &["星灯是青葉みな"],
        &[(quote, "m0")],
        vec![fact_json("星灯", "是青葉みな", quote, "m0")],
    );
    assert!(parsed.proposals.is_empty());
    assert_eq!(
        parsed.diagnostics.rejected[&super::super::diagnostics::Rejection::DocAuthority],
        1
    );
}

#[test]
fn granted_person_aliases_and_pairing_names_cannot_receive_an_opposing_appellation() {
    for name in ["青叶美奈", "Aoba Mina", "aoba mina", "MoonPair", "つきぐみ"] {
        for appellation in ["星灯", "夜星灯", "明星灯"] {
            let quote = format!("{appellation}就是{name}");
            let parsed = parse(
                &document_texts(),
                &[],
                &[(&quote, "m0")],
                vec![fact_json(appellation, &format!("是{name}"), &quote, "m0")],
            );
            assert!(parsed.proposals.is_empty(), "{quote}");
            assert_eq!(parsed.diagnostics.rejected[&Rejection::DocAuthority], 1);
        }
    }
    let quote = "星灯就是Aoba Mina";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(quote, "m0")],
        vec![
            json!({"kind":"term","content":{"term":"星灯","aliases":[],"meaning":"Aoba Mina","context":"群内称呼"},"sources":[{"id":"m0","quote":quote}],"replaces":null,"expires_at":null}),
        ],
    );
    assert!(parsed.proposals.is_empty());
    assert_eq!(parsed.diagnostics.rejected[&Rejection::DocAuthority], 1);
}

#[test]
fn documented_correct_aliases_and_pairing_definitions_remain_separate() {
    for (subject, statement) in [
        ("星灯", "是Hoshino Rei，也叫夜星灯"),
        ("星灯", "是Rei"),
        ("明星灯", "是Asagiri Sora"),
        ("明星灯", "是そら"),
        ("青叶美奈", "英文名是Aoba Mina"),
        ("MoonPair", "指南星与青叶美奈的组合"),
        ("星灯", "是星野れい，检索词MyAoba MinaFan"),
        ("星灯", "是星野れい，检索词MoonPairssimo"),
    ] {
        let quote = format!("{subject}{statement}");
        let parsed = parse(
            &document_texts(),
            &[],
            &[(&quote, "m0")],
            vec![fact_json(subject, statement, &quote, "m0")],
        );
        assert_eq!(parsed.proposals.len(), 1, "{quote}");
        assert!(parsed.diagnostics.rejected.is_empty());
    }
}

#[test]
fn opposition_names_come_only_from_the_granted_document_text() {
    let changed = MOON_PAIR
        .replace("青叶美奈", "示例译名")
        .replace("MoonPair", "ExampleDuo");
    for (documents, pending, name, rejected) in [
        (vec![STAR_PAIR, changed.as_str()], vec![], "示例译名", true),
        (
            vec![STAR_PAIR, changed.as_str()],
            vec![],
            "ExampleDuo",
            true,
        ),
        (vec![STAR_PAIR, changed.as_str()], vec![], "青叶美奈", false),
        (vec![STAR_PAIR, changed.as_str()], vec![], "MoonPair", false),
        (vec![STAR_PAIR], vec![MOON_PAIR], "Aoba Mina", false),
        (vec![], vec![], "Aoba Mina", false),
    ] {
        let quote = format!("星灯就是{name}");
        let parsed = parse(
            &documents,
            &pending,
            &[(&quote, "m0")],
            vec![fact_json("星灯", &format!("是{name}"), &quote, "m0")],
        );
        assert_eq!(parsed.proposals.is_empty(), rejected, "{quote}");
    }
}

#[test]
fn renamed_documents_and_negated_relations_keep_the_same_gate() {
    for (first, second, alias, other_alias) in [
        ("甲角色", "乙角色", "短名称", "长短名称"),
        ("Alice", "Bella", "Ace", "Bee"),
        ("あおい", "しろ", "あおちゃん", "しろちゃん"),
    ] {
        let document = format!("{first}（{alias}）\n{second}（{other_alias}）");
        for (statement, rejected) in [
            (format!("是{second}"), true),
            (format!("不是{second}"), false),
            (format!("不是{first}"), true),
            (format!("是{second}的朋友"), false),
        ] {
            let quote = format!("{alias}{statement}");
            let result = parse(
                &[&document],
                &[],
                &[(&quote, "m0")],
                vec![fact_json(alias, &statement, &quote, "m0")],
            );
            assert_eq!(result.proposals.is_empty(), rejected, "{quote}");
        }
    }
}
