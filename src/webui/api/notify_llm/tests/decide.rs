#[test]
fn judge_hourly_limit_switch_round_trips_without_reinterpreting_legacy_zero() {
    let store = TestStore::new("llm-api-judge-hourly-switch");
    let mut update: DecideUpdate = serde_json::from_value(json!({
        "model":"fixture","confidence_permille":700,"per_hour":0,
    }))
    .unwrap();
    assert!(update.hourly_limit_enabled);
    let saved = apply_decide(&store.1, &mut update).unwrap();
    assert_eq!(saved["decide"]["per_hour"], 60);
    assert_eq!(saved["decide"]["hourly_limit_enabled"], true);
    update.expected_revision = saved["revision"].as_u64();
    update.hourly_limit_enabled = false;
    update.per_hour = 137;
    let saved = apply_decide(&store.1, &mut update).unwrap();
    assert_eq!(saved["decide"]["hourly_limit_enabled"], false);
    assert_eq!(saved["decide"]["per_hour"], 137);
    let config = store::load_config(&store.1).unwrap().0;
    assert!(!config.llm.decide.hourly_limit_enabled);
    assert_eq!(config.llm.decide.hourly(), 137);
}
