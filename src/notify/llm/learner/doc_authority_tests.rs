use super::*;
use crate::notify::llm::learned;
use serde_json::json;

/// Quoted from live OperatorDoc `streamer-relationships.md` rev4
/// (SHA256 3056b301c6e0d56fe0992718c5fcfc12a559838c98bda265c55cdd045f35f1f8).
const KAMI_BENI: &str = "Kamibeni（かみべに）指 Kamito 与八雲べに（八云贝妮，Yakumo Beni）。";
const KAMI_UOUO: &str = "Kamiuouo（かみうぉうぉ）也叫「ギャンブル兄妹」，指 Kamito 与獅子堂あかり（Shishido Akari，uouo／うぉうぉ，善良林神）。";
const KAMI_AKA: &str = "Kamiaka（かみあか）在二创检索中对应 Kamito 与夢野あかり（梦野阿卡林，Yumeno Akari，濃いめのあかりん，Akarin，林神／邪恶林神）。Kamiuouo 中的 Akari 则指獅子堂あかり。";

fn document_texts() -> Vec<&'static str> {
    vec![KAMI_BENI, KAMI_UOUO, KAMI_AKA]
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
fn granted_doc_rejects_binding_lin_shen_to_yakumo_beni_and_writes_no_pending() {
    let quote = "林神就是八雲べに";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(quote, "m0")],
        vec![fact_json("林神", "是八雲べに", quote, "m0")],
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
    let bad = "林神就是八雲べに";
    let good = "善良林神是獅子堂あかり";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(bad, "m0"), (good, "m1")],
        vec![
            fact_json("林神", "是八雲べに", bad, "m0"),
            fact_json("善良林神", "是獅子堂あかり", good, "m1"),
        ],
    );
    assert_eq!(parsed.proposals.len(), 1);
    match &parsed.proposals[0].content {
        learned::Content::Fact {
            subject, statement, ..
        } => {
            assert_eq!(subject, "善良林神");
            assert_eq!(statement, "是獅子堂あかり");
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
fn documented_bindings_for_lin_shen_and_shanliang_are_not_dropped() {
    let a = "林神／邪恶林神是夢野あかり";
    let b = "善良林神是獅子堂あかり";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(a, "m0"), (b, "m1")],
        vec![
            fact_json("林神", "是夢野あかり，也叫邪恶林神", a, "m0"),
            fact_json("善良林神", "是獅子堂あかり", b, "m1"),
        ],
    );
    assert_eq!(parsed.proposals.len(), 2);
    assert!(parsed.diagnostics.rejected.is_empty());
    // Fixtures quote the OperatorDoc; Kamibeni is not treated as 八雲べに's identity.
    assert!(document_texts().iter().any(|text| text.contains(KAMI_BENI)));
}

#[test]
fn gate_is_inactive_without_granted_document_text() {
    let quote = "林神就是八雲べに";
    let parsed = parse(
        &[],
        &[],
        &[(quote, "m0")],
        vec![fact_json("林神", "是八雲べに", quote, "m0")],
    );
    assert_eq!(parsed.proposals.len(), 1);
    assert!(parsed.diagnostics.rejected.is_empty());
}

#[test]
fn pending_comparison_row_cannot_override_granted_document() {
    let quote = "林神就是八雲べに";
    let parsed = parse(
        &document_texts(),
        &["林神是八雲べに"],
        &[(quote, "m0")],
        vec![fact_json("林神", "是八雲べに", quote, "m0")],
    );
    assert!(parsed.proposals.is_empty());
    assert_eq!(
        parsed.diagnostics.rejected[&super::super::diagnostics::Rejection::DocAuthority],
        1
    );
}

#[test]
fn granted_person_aliases_and_pairing_names_cannot_receive_an_opposing_appellation() {
    for name in [
        "八云贝妮",
        "Yakumo Beni",
        "yakumo beni",
        "Kamibeni",
        "かみべに",
    ] {
        for appellation in ["林神", "邪恶林神", "善良林神"] {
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
    let quote = "林神就是Yakumo Beni";
    let parsed = parse(
        &document_texts(),
        &[],
        &[(quote, "m0")],
        vec![
            json!({"kind":"term","content":{"term":"林神","aliases":[],"meaning":"Yakumo Beni","context":"群内称呼"},"sources":[{"id":"m0","quote":quote}],"replaces":null,"expires_at":null}),
        ],
    );
    assert!(parsed.proposals.is_empty());
    assert_eq!(parsed.diagnostics.rejected[&Rejection::DocAuthority], 1);
}

#[test]
fn documented_correct_aliases_and_pairing_definitions_remain_separate() {
    for (subject, statement) in [
        ("林神", "是Yumeno Akari，也叫邪恶林神"),
        ("林神", "是Akarin"),
        ("善良林神", "是Shishido Akari"),
        ("善良林神", "是うぉうぉ"),
        ("八云贝妮", "英文名是Yakumo Beni"),
        ("Kamibeni", "指Kamito与八云贝妮的组合"),
        ("林神", "是夢野あかり，检索词MyYakumo BeniFan"),
        ("林神", "是夢野あかり，检索词Kamibenissimo"),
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
    let changed = KAMI_BENI
        .replace("八云贝妮", "示例译名")
        .replace("Kamibeni", "ExampleDuo");
    for (documents, pending, name, rejected) in [
        (vec![KAMI_AKA, changed.as_str()], vec![], "示例译名", true),
        (vec![KAMI_AKA, changed.as_str()], vec![], "ExampleDuo", true),
        (vec![KAMI_AKA, changed.as_str()], vec![], "八云贝妮", false),
        (vec![KAMI_AKA, changed.as_str()], vec![], "Kamibeni", false),
        (vec![KAMI_AKA], vec![KAMI_BENI], "Yakumo Beni", false),
        (vec![], vec![], "Yakumo Beni", false),
    ] {
        let quote = format!("林神就是{name}");
        let parsed = parse(
            &documents,
            &pending,
            &[(&quote, "m0")],
            vec![fact_json("林神", &format!("是{name}"), &quote, "m0")],
        );
        assert_eq!(parsed.proposals.is_empty(), rejected, "{quote}");
    }
}
