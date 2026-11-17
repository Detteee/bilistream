use super::*;

fn fixture() -> crate::notify::test_support::TestStore {
    crate::notify::test_support::TestStore::new("independent-rules")
}

fn request(id: &str) -> SaveRequest {
    SaveRequest {
        operation: operations::OperationKey {
            epoch: 1,
            id: id.into(),
        },
        id: String::new(),
        expected_revision: 0,
        audience: Audience::Global,
        kind: RuleKind::ForbiddenLiteral,
        text: "固定尾句".into(),
        enabled: true,
    }
}

#[test]
fn rules_save_with_learning_off_and_cas_replay_delete_are_authoritative() {
    let fixture = fixture();
    let (config, _) = crate::notify::store::load_config(&fixture.1).unwrap();
    assert!(!config.llm.enabled);
    let request = request("create_rule");
    let receipt = save(&fixture.1, &request, &|| true).unwrap();
    assert_eq!(save(&fixture.1, &request, &|| true).unwrap(), receipt);
    let rule = list(&fixture.1).unwrap().remove(0);
    assert_eq!(rule.text, "固定尾句");
    assert_eq!(rule.revision, 1);
    let mut stale = request.clone();
    stale.operation.id = "stale_rule".into();
    stale.id = rule.id.clone();
    stale.text = "新句".into();
    assert!(matches!(
        save(&fixture.1, &stale, &|| true),
        Err(Error::Conflict(1))
    ));
    stale.expected_revision = 1;
    assert!(matches!(
        save(&fixture.1, &stale, &|| false),
        Err(Error::Revoked)
    ));
    let deletion = DeleteRequest {
        operation: operations::OperationKey {
            epoch: 1,
            id: "delete_rule".into(),
        },
        id: rule.id,
        expected_revision: 1,
    };
    delete(&fixture.1, &deletion, &|| true).unwrap();
    assert!(list(&fixture.1).unwrap().is_empty());
    assert!(fingerprints(&fixture.1).unwrap().is_empty());
    let conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM assistant_rules WHERE deleted=1",
            [],
            |row| row.get::<_, u64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='learning_records'",
            [],
            |row| row.get::<_, u64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn empty_rule_snapshot_is_revoked_when_a_rule_appears() {
    let fixture = fixture();
    let before = crate::notify::llm::behavior::snapshot(
        &fixture.1,
        crate::notify::llm::memory::Scope::Direct,
    )
    .unwrap();
    assert!(before.rules.is_empty());
    save(&fixture.1, &request("new_global_rule"), &|| true).unwrap();
    assert!(!before.is_current(&fixture.1));
    let after = crate::notify::llm::behavior::snapshot(
        &fixture.1,
        crate::notify::llm::memory::Scope::Direct,
    )
    .unwrap();
    assert!(!after.allows("带上固定尾句"));
}

#[test]
fn rules_replicate_and_missing_tombstone_or_accounting_mutation_is_refused() {
    let fixture = fixture();
    save(&fixture.1, &request("source_rule"), &|| true).unwrap();
    let expected = list(&fixture.1).unwrap();
    let destination = crate::notify::test_support::TestStore::new("rule-replica");
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    knowledge::replication::begin(&destination.1, &receipt).unwrap();
    let mut cursor = None;
    loop {
        let page =
            knowledge::replication::manifest(&fixture.1, &receipt, cursor.as_deref()).unwrap();
        for id in knowledge::replication::stage_manifest(&destination.1, &page).unwrap() {
            let body = knowledge::replication::body(&fixture.1, &receipt, &id).unwrap();
            knowledge::replication::stage_body(&destination.1, &body).unwrap();
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    knowledge::replication::apply(&destination.1, &receipt).unwrap();
    assert_eq!(list(&destination.1).unwrap(), expected);
    let result: Result<(), Error> =
        knowledge::replication::edit_accounting_with(&fixture.1, |tx| {
            tx.execute("DELETE FROM assistant_rules", [])?;
            Ok(())
        });
    assert!(result.is_err());
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let before = baseline_in(&conn).unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute("DELETE FROM assistant_rules", []).unwrap();
    assert!(validate_transition_in(&tx, &before).is_err());
    tx.rollback().unwrap();
}
