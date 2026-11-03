use super::*;
use crate::notify::test_support::TestStore;
use serde_json::json;

fn configured(label: &str) -> TestStore {
    let store = TestStore::new(label);
    let mut cfg = config::NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    cfg.llm.enabled = true;
    cfg.llm.model = "reply-model".into();
    cfg.llm.model_provider = "p1".into();
    cfg.llm.providers.push(config::Provider {
        id: "p1".into(),
        name: "fixture".into(),
        models: vec![config::LlmModel {
            id: "reply-model".into(),
            max_tokens: 1024,
            ..Default::default()
        }],
        ..Default::default()
    });
    store::save_providers(
        &store.1,
        &cfg,
        None,
        vec![store::LlmProvider::new(
            "p1",
            "https://fixture.invalid/v1",
            "SYNTHETIC_PROFILE_KEY",
        )],
        None,
    )
    .unwrap();
    store
}

#[test]
fn copies_whole_model_persona_and_group_flags_without_local_transport_or_qq_secret() {
    let source = configured("profile-source");
    let receiver = TestStore::new("profile-receiver");
    let mut local = config::NotifyConfig::default();
    local.qq.api_base = "http://127.0.0.1:18888".into();
    local.qq.token_url = "http://127.0.0.1:18888/token".into();
    local.qq.proxy = Some("http://127.0.0.1:18889".into());
    store::save_config(&receiver.1, &local, None).unwrap();
    store::save_secret(&receiver.1, Some("SYNTHETIC_QQ_SECRET"), None).unwrap();
    let found = groups::discovered(&source.1, "SYNTHETIC_GROUP_ID", 1, "source").unwrap();
    let roster = groups::load(&source.1).unwrap();
    groups::save_changes(
        &source.1,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(found.local_id.unwrap(), true)],
            assistant: &[(found.local_id.unwrap(), true)],
            rename: None,
        },
        "source",
        2,
    )
    .unwrap();
    store::save_personas(
        &source.1,
        &store::Personas {
            default_id: Some("card".into()),
            cards: vec![store::PersonaCard {
                id: "card".into(),
                name: "测试人格".into(),
                content: "慢慢说".into(),
                updated_at: 0,
            }],
        },
        None,
        "source",
        3,
    )
    .unwrap();
    let copy = store::export_copy(&source.1).unwrap();
    assert!(
        store::accept_copy_as(&receiver.1, &copy, None, 4)
            .unwrap()
            .applied
    );
    let cfg = store::load_config(&receiver.1).unwrap().0;
    assert_eq!(cfg.llm, store::load_config(&source.1).unwrap().0.llm);
    assert_eq!(cfg.qq.api_base, local.qq.api_base);
    assert_eq!(cfg.qq.token_url, local.qq.token_url);
    assert_eq!(cfg.qq.proxy, local.qq.proxy);
    assert_eq!(
        store::load_secret(&receiver.1).unwrap().0.unwrap().expose(),
        "SYNTHETIC_QQ_SECRET"
    );
    assert_eq!(
        store::load_llm_providers(&receiver.1).unwrap().0[0]
            .api_key
            .as_str(),
        "SYNTHETIC_PROFILE_KEY"
    );
    assert_eq!(store::default_card(&receiver.1).unwrap(), "慢慢说");
    assert!(groups::load(&receiver.1).unwrap().groups[0].assistant);
    assert!(status(&receiver.1).unwrap().profile_current);
    for text in [
        format!("{copy:?}"),
        serde_json::to_string(&status(&receiver.1).unwrap()).unwrap(),
    ] {
        for canary in [
            "SYNTHETIC_GROUP_ID",
            "SYNTHETIC_PROFILE_KEY",
            "SYNTHETIC_QQ_SECRET",
            "fixture.invalid",
        ] {
            assert!(!text.contains(canary));
        }
    }
}

#[test]
fn missing_text_keeps_live_records_and_rejects_local_edits_until_complete() {
    let source = configured("profile-pending-source");
    let receiver = configured("profile-pending-target");
    let before = store::load_config(&receiver.1).unwrap().0;
    let mut copy = store::export_copy(&source.1)
        .unwrap()
        .bot_profile
        .clone()
        .unwrap();
    copy.meta.stamp.revision += 10;
    copy.meta.knowledge_receipt = "1".repeat(64);
    copy.settings.llm.aliases = vec!["新名字".into()];
    let staged = copy.clone();
    assert!(receiver
        .1
        .transaction(move |tx| stage_tx(tx, &staged))
        .unwrap());
    assert!(!finish_pending(&receiver.1).unwrap());
    assert_eq!(store::load_config(&receiver.1).unwrap().0, before);
    assert_eq!(
        status(&receiver.1).unwrap().reason.as_deref(),
        Some("profile_pending")
    );
    let error = store::save_config(&receiver.1, &before, None).unwrap_err();
    assert_eq!(refusal(&error).unwrap().code(), "profile_pending");
    let doc = receiver.1.read(PENDING_META_RECORD).unwrap().unwrap();
    assert_eq!(doc.value["revision"], copy.meta.stamp.revision);
    assert!(!doc.value.to_string().contains("SYNTHETIC_PROFILE_KEY"));
}

#[test]
fn deleting_keys_cards_and_ticks_supersedes_an_offline_positive_copy() {
    let source = configured("profile-clears-source");
    let receiver = TestStore::new("profile-clears-target");
    store::save_personas(
        &source.1,
        &store::Personas {
            default_id: None,
            cards: vec![store::PersonaCard {
                id: "c1".into(),
                name: "卡".into(),
                content: "内容".into(),
                updated_at: 0,
            }],
        },
        None,
        "source",
        1,
    )
    .unwrap();
    let positive = store::export_copy(&source.1).unwrap();
    store::accept_copy_as(&receiver.1, &positive, None, 2).unwrap();
    let mut cfg = store::load_config(&source.1).unwrap().0;
    cfg.llm.providers.clear();
    store::save_providers(&source.1, &cfg, None, vec![], None).unwrap();
    store::save_personas(&source.1, &store::Personas::default(), None, "source", 3).unwrap();
    let clear = store::export_copy(&source.1).unwrap();
    store::accept_copy_as(&receiver.1, &clear, None, 4).unwrap();
    store::accept_copy_as(&receiver.1, &positive, None, 5).unwrap();
    assert!(store::load_llm_providers(&receiver.1).unwrap().0.is_empty());
    assert!(store::load_personas(&receiver.1)
        .unwrap()
        .0
        .cards
        .is_empty());
    assert_eq!(load(&receiver.1).unwrap(), load(&source.1).unwrap());
}

#[test]
fn content_refresh_preserves_send_generation_and_stale_profile_guard_rolls_back() {
    let fixture = configured("profile-content");
    let before = load(&fixture.1).unwrap().unwrap();
    let guard = WriteGuard::capture(&fixture.1).unwrap();
    mutate(&fixture.1, |tx| {
        tx.write(memory::MEMORY_RECORD, memory::empty_copy())
    })
    .unwrap();
    let after = load(&fixture.1).unwrap().unwrap();
    assert!(after.stamp > before.stamp);
    assert_eq!(after.send_revision, before.send_revision);
    let result = fixture.1.transaction(move |tx| {
        guard.check(tx)?;
        tx.write(store::PERSONA_RECORD, json!({"cards":[]}))
    });
    assert_eq!(
        refusal(&result.unwrap_err()).unwrap().code(),
        "profile_conflict"
    );
    assert!(fixture.1.read(store::PERSONA_RECORD).unwrap().is_none());
}

#[test]
fn canonical_id_replacement_does_not_relabel_local_resource_scope() {
    let source = configured("profile-resource-source");
    let receiver = configured("profile-resource-target");
    groups::discovered(&source.1, "SOURCE_GROUP", 1, "source").unwrap();
    groups::discovered(&receiver.1, "OTHER_GROUP", 1, "target").unwrap();
    for fixture in [&source, &receiver] {
        crate::notify::stickers::set_rules(
            &fixture.1,
            crate::notify::stickers::Rules {
                default_packs: vec!["local".into()],
                groups: [(1, vec!["local".into()])].into_iter().collect(),
            },
        )
        .unwrap();
    }
    let mut cfg = store::load_config(&source.1).unwrap().0;
    cfg.llm.aliases = vec!["测试".into()];
    store::save_config(&source.1, &cfg, None).unwrap();
    let copy = store::export_copy(&source.1).unwrap();
    assert!(resources_allowed(&receiver.1));
    store::accept_copy_as(&receiver.1, &copy, None, 2).unwrap();
    assert_eq!(
        groups::load(&receiver.1).unwrap().groups[0].openid,
        "SOURCE_GROUP"
    );
    assert!(!resources_allowed(&receiver.1));
    assert!(status(&receiver.1).unwrap().resources_missing);
    // Manifest revision/pending-image churn must not relabel retained rules.
    let rules = crate::notify::stickers::library(&receiver.1).unwrap().rules;
    crate::notify::stickers::set_rules(&receiver.1, rules).unwrap();
    assert!(!resources_allowed(&receiver.1));
    // An unrelated semantic edit must not bless every retained scoped rule.
    crate::notify::stickers::edit_pack(&receiver.1, "local", "改个包名", true).unwrap();
    assert!(!resources_allowed(&receiver.1));
    assert!(status(&receiver.1).unwrap().resources_missing);
    // Removing all old scoped references establishes a safe empty baseline.
    crate::notify::stickers::set_rules(&receiver.1, crate::notify::stickers::Rules::default())
        .unwrap();
    assert!(resources_allowed(&receiver.1));
    crate::notify::stickers::set_rules(
        &receiver.1,
        crate::notify::stickers::Rules {
            default_packs: vec!["local".into()],
            groups: [(1, vec!["local".into()])].into_iter().collect(),
        },
    )
    .unwrap();
    assert!(resources_allowed(&receiver.1));
    // A newly discovered unrelated group never changes the referenced scope.
    let stamp = load(&source.1).unwrap().unwrap().resources;
    groups::discovered(&source.1, "UNRELATED_GROUP", 3, "source").unwrap();
    assert_eq!(load(&source.1).unwrap().unwrap().resources, stamp);
}

#[test]
fn unadvertised_peers_receive_legacy_shape_and_empty_install_cannot_seed() {
    let fixture = configured("profile-wire");
    let copy = crate::notify::openid_sync::serve_pull(
        &fixture.1,
        "peer",
        &["peer".into()],
        true,
        true,
        true,
        false,
    )
    .unwrap();
    assert!(copy.bot_profile.is_none());
    assert!(serde_json::to_value(copy)
        .unwrap()
        .get("bot_profile")
        .is_none());
    let blank = TestStore::new("profile-empty");
    assert!(!seed(&blank.1).unwrap());
    assert!(store::export_copy(&blank.1).unwrap().bot_profile.is_none());
}

#[test]
fn bounded_high_capacity_profile_fits_and_oversized_local_write_rolls_back() {
    let source = configured("profile-capacity");
    for id in 1..=5 {
        groups::discovered(&source.1, &format!("GROUP{id}"), 1, "source").unwrap();
    }
    let personas = store::Personas {
        default_id: Some("c0".into()),
        cards: (0..20)
            .map(|id| store::PersonaCard {
                id: format!("c{id}"),
                name: "名".repeat(40),
                content: "文".repeat(4096),
                updated_at: 1,
            })
            .collect(),
    };
    store::save_personas(&source.1, &personas, None, "source", 1).unwrap();
    let episodes: Vec<Value> = (0..1000).map(|id| json!({
        "local_id":id / 200 + 1,"text":"情景".repeat(200),"at":1,"importance":3,"expires_at":0,
    })).collect();
    let members: Vec<Value> = (0..1000).map(|id| json!({
        "local_id":id / 200 + 1,"key":format!("{id:016x}"),"label":"称呼".repeat(12),"facts":"喜好".repeat(180),"at":1,
    })).collect();
    let value = json!({"revision":1,"updated_at":1,"salt":"ab".repeat(32),"episodes":episodes,"members":members});
    mutate(&source.1, move |tx| tx.write(memory::MEMORY_RECORD, value)).unwrap();
    let copy = store::export_copy(&source.1).unwrap();
    assert!(serde_json::to_vec(&copy).unwrap().len() < WIRE_LIMIT);
    let before = load(&source.1).unwrap();
    let secret_revision = source.1.revision(store::SECRETS_RECORD).unwrap();
    let result = store::save_llm_providers(
        &source.1,
        vec![store::LlmProvider::new(
            "p1",
            "https://fixture.invalid/v1",
            &"x".repeat(WIRE_LIMIT),
        )],
        None,
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        source.1.revision(store::SECRETS_RECORD).unwrap(),
        secret_revision
    );
    assert_eq!(load(&source.1).unwrap(), before);
}

#[test]
fn received_copy_cannot_commit_after_member_lifecycle_changes() {
    let source = configured("profile-membership-source");
    let receiver = TestStore::new("profile-membership-target");
    let copy = store::export_copy(&source.1).unwrap();
    let guard =
        crate::notify::openid_sync::MemberGuard::capture(&receiver.1, "source", None).unwrap();
    receiver
        .1
        .write(
            crate::cluster::membership::LOCAL_RECORD,
            json!({"hold":"removed"}),
        )
        .unwrap();
    let result = store::accept_copy_guarded(&receiver.1, &copy, guard);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(receiver.1.read(store::SECRETS_RECORD).unwrap().is_none());
    assert!(receiver.1.read(store::CONFIG_RECORD).unwrap().is_none());
    assert!(load(&receiver.1).unwrap().is_none());
    assert!(pending(&receiver.1).unwrap().is_none());
}

#[test]
fn last_seen_update_does_not_read_memory_secrets_or_resource_manifests() {
    let source = configured("profile-discovery-hotpath");
    groups::discovered(&source.1, "GROUP", 1, "source").unwrap();
    let before = load(&source.1).unwrap();
    source
        .1
        .write(
            memory::MEMORY_RECORD,
            json!("malformed body irrelevant to discovery"),
        )
        .unwrap();
    source
        .1
        .write(
            store::SECRETS_RECORD,
            json!("malformed keys irrelevant to discovery"),
        )
        .unwrap();
    std::fs::write(
        source.1.data_dir().join("stickers.json"),
        b"malformed manifest",
    )
    .unwrap();
    let result = groups::discovered(&source.1, "GROUP", 10, "source").unwrap();
    assert!(result.changed);
    assert_eq!(groups::load(&source.1).unwrap().groups[0].last_seen_at, 10);
    assert_eq!(load(&source.1).unwrap(), before);
}

#[test]
fn failed_resource_publication_recovers_unchanged_fingerprint_without_rebinding() {
    let source = configured("profile-resource-repair");
    groups::discovered(&source.1, "GROUP", 1, "source").unwrap();
    crate::notify::stickers::set_rules(
        &source.1,
        crate::notify::stickers::Rules {
            default_packs: vec!["local".into()],
            groups: [(1, vec!["local".into()])].into_iter().collect(),
        },
    )
    .unwrap();
    assert!(resources_allowed(&source.1));
    resources_changing(&source.1).unwrap();
    assert!(!resources_allowed(&source.1));
    repair_publication(&source.1).unwrap();
    assert!(resources_allowed(&source.1));
}
