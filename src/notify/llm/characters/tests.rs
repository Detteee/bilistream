use super::*;
use crate::notify::config::{LlmModel, Provider};
use crate::notify::llm::{complete, image_state, visual, ReplyPlan, Route};
use crate::notify::stickers::understand::{ImageFacts, Perspective, SourceKind};
use crate::notify::test_support::TestStore;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Mutex;
use tokio::time::{Duration, Instant};

fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
        12,
        12,
        ::image::Rgba([25, 120, 220, 255]),
    ))
    .write_to(&mut bytes, ::image::ImageFormat::Png)
    .unwrap();
    bytes.into_inner()
}

fn association(hash: &str, character: &str) -> Association {
    Association::Asset {
        sha256: hash.into(),
        depicted: vec![Depiction {
            character_id: character.into(),
            region: "画面中央".into(),
            role: "表情主体".into(),
        }],
        variant: "测试审核版".into(),
        source: "管理员审核素材".into(),
        reference: true,
    }
}

#[test]
fn character_aliases_keep_pet_model_and_selected_persona_separate() {
    let tmp = TestStore::with_characters("character-context");
    assert!(
        !self_context(&tmp.1).contains("当前选定角色形象："),
        "fresh identity has no implicit depicted character"
    );
    assert!(context(&tmp.1, "AI拟人表情里的哈基米和はちみ").contains("Gemini"));
    assert!(context(&tmp.1, "肥鱼跟哈基米贴贴").contains("Gemini"));
    assert!(context(&tmp.1, "这张是基米娘").contains("Gemini"));
    assert!(context(&tmp.1, "我家哈基米今天不吃猫粮").is_empty());
    assert!(context(&tmp.1, "我家猫吃了蜂蜜").is_empty());
    assert!(context(&tmp.1, "Kimi月之暗面").is_empty());
    assert!(context(&tmp.1, "Gemini API比GPT便宜吗").is_empty());
    assert!(context(&tmp.1, "plain noahx hnnx consumption").is_empty());
    assert!(context(&tmp.1, "角色 hnn 的造型").contains("橘ひなの"));
    assert!(context(&tmp.1, "NOAH 的形象").contains("胡桃のあ"));
    let id = crate::notify::test_support::select_persona(&tmp.1, "别的人格", "你是另一个角色");
    assert!(!self_context(&tmp.1).contains("当前选定角色形象：DeepSeek"));
    let (mut personas, revision) = store::load_personas(&tmp.1).unwrap();
    personas
        .cards
        .iter_mut()
        .find(|card| card.id == id)
        .unwrap()
        .depiction = Some(store::PersonaDepiction {
        character_id: "gemini.cat".into(),
        enabled: true,
    });
    store::save_personas(&tmp.1, &personas, revision, "test", 3).unwrap();
    assert!(self_context(&tmp.1).contains("当前选定角色形象：Gemini"));
    assert!(self_context(&tmp.1).contains("更换后端模型"));
}

fn operation(store: &Store, id: &str) -> operations::OperationKey {
    operations::OperationKey {
        epoch: operations::epoch_in(&super::super::knowledge::open(store).unwrap()).unwrap(),
        id: id.into(),
    }
}

fn initialize(store: &Arc<Store>) {
    crate::notify::bot_profile::seed(store).unwrap();
    set_depiction(store, "deepseek.whale", true);
}

fn set_depiction(store: &Store, id: &str, enabled: bool) {
    let (mut personas, revision) = crate::notify::store::load_personas(store).unwrap();
    let selected = personas.default_id.clone();
    personas
        .cards
        .iter_mut()
        .find(|card| Some(&card.id) == selected.as_ref())
        .unwrap()
        .depiction = Some(crate::notify::store::PersonaDepiction {
        character_id: id.into(),
        enabled,
    });
    crate::notify::store::save_personas(store, &personas, revision, "test", crate::storage::now())
        .unwrap();
}

fn save_profile(store: &Store, profile: profiles::Profile, revision: u64, id: &str) {
    profiles::save_guarded(
        store,
        &profiles::SaveRequest {
            profile,
            expected_revision: revision,
            operation: operation(store, id),
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
}

#[test]
fn unknown_character_ids_remain_structurally_editable_for_disabled_repairs() {
    let tmp = TestStore::with_characters("character-unavailable-repair");
    let association = Association::Persona {
        persona_id: store::BUILTIN_CARD_ID.into(),
        character_id: "custom:removed.role".into(),
    };
    assert!(association.valid());
    assert!(save(
        &tmp.1,
        association.clone(),
        Audience::Global,
        0,
        "unavailable_enabled",
        true
    )
    .is_err());
    set_depiction(&tmp.1, "custom:removed.role", false);
    assert!(!self_context(&tmp.1).contains("当前选定角色形象："));
}

#[test]
fn initialized_runtime_uses_current_profile_and_never_restores_a_deleted_identity() {
    let tmp = TestStore::with_characters("character-runtime-sql-authority");
    initialize(&tmp.1);
    let selected = profiles::lookup(&tmp.1, "deepseek.whale").unwrap().unwrap();
    let mut profile = selected.profile;
    profile.description = "当前已维护的鲸鱼形象哨兵；女仆装不是必要条件。".into();
    save_profile(&tmp.1, profile, selected.revision, "edit_identity_profile");
    let before = Snapshot::capture(&tmp.1, memory::Scope::Direct, "肥鱼").unwrap();
    assert!(before.self_context().contains("当前已维护的鲸鱼形象哨兵"));
    assert!(before.self_context().contains("女仆装不是必要条件"));
    let guard = before.guard(Arc::clone(&tmp.1));
    let selected = profiles::lookup(&tmp.1, "deepseek.whale").unwrap().unwrap();
    let target = profiles::Target {
        id: selected.profile.id.clone(),
        expected_revision: selected.revision,
    };
    let impact = profiles::delete_preview(&tmp.1, &target).unwrap();
    profiles::delete_guarded(
        &tmp.1,
        &profiles::DeleteRequest {
            id: target.id,
            expected_revision: target.expected_revision,
            impact_hash: impact.impact_hash,
            operation: operation(&tmp.1, "delete_identity_profile"),
        },
        &|| true,
    )
    .unwrap();
    assert!(
        !crate::notify::bot_profile::load(&tmp.1)
            .unwrap()
            .unwrap()
            .text_pending
    );
    assert!(!guard());
    let after = Snapshot::capture(&tmp.1, memory::Scope::Direct, "肥鱼").unwrap();
    assert!(after.context().is_empty());
    assert!(after.self_context().contains("当前选定的角色资料不可用"));
    assert!(!after.self_context().contains("当前选定角色形象：DeepSeek"));
    assert_eq!(view(&tmp.1).unwrap()["identity"], "deepseek.whale");
}

#[test]
fn name_matching_preserves_ambiguous_candidates_and_stable_id_precedence() {
    let tmp = TestStore::with_characters("character-shared-alias");
    initialize(&tmp.1);
    for (id, name) in [("custom:first", "第一人物"), ("custom:second", "第二人物")] {
        let mut profile = fixtures::profiles()[0].clone();
        profile.id = id.into();
        profile.name = name.into();
        profile.aliases = vec!["shared".into()];
        profile.context_aliases = vec!["猫".into()];
        save_profile(
            &tmp.1,
            profile,
            0,
            &format!("create_{}", id.replace(':', "_")),
        );
    }
    let shared = plan(&tmp.1, memory::Scope::Direct, "角色 shared", "");
    assert!(shared.candidates.contains(&"custom:first".into()));
    assert!(shared.candidates.contains(&"custom:second".into()));
    assert!(context(&tmp.1, "unshared").is_empty());
    assert!(context(&tmp.1, "普通猫在吃饭").is_empty());
    let priority = plan(
        &tmp.1,
        memory::Scope::Direct,
        "GPT娘 GLM娘 千问娘 custom:second",
        "",
    );
    assert_eq!(
        priority.candidates.first().map(String::as_str),
        Some("custom:second")
    );
}

#[test]
fn one_turn_decodes_eight_distinct_profiles_once_and_guards_only_recheck_metadata() {
    let tmp = TestStore::with_characters("character-bounded-turn");
    initialize(&tmp.1);
    let asset = stickers::add(&tmp.1, "四人合成素材", &png()).unwrap();
    save_managed_guarded(
        &tmp.1,
        Association::Asset {
            sha256: asset.sha256.clone(),
            depicted: [
                "gemini.cat",
                "qwen.girl",
                "vspo:kurumi_noah",
                "vspo:tachibana_hinano",
            ]
            .into_iter()
            .enumerate()
            .map(|(index, id)| Depiction {
                character_id: id.into(),
                region: format!("第{}人", index + 1),
                role: "素材人物".into(),
            })
            .collect(),
            variant: "四人图".into(),
            source: "人工审核".into(),
            reference: true,
        },
        Audience::Global,
        0,
        &operation(&tmp.1, "four_depictions"),
        true,
        &|| true,
    )
    .unwrap();
    let ((snapshot, exact), reads) = profiles::measure_reads(|| {
        let snapshot =
            Snapshot::capture(&tmp.1, memory::Scope::Direct, "GPT娘 Claude娘 GLM娘").unwrap();
        let exact = snapshot.plan(&tmp.1, &asset.sha256).unwrap();
        assert!(snapshot.context().contains("Claude娘"));
        assert!(snapshot.self_context().contains("DeepSeek"));
        assert!(exact.exact.as_deref().unwrap().contains("Gemini"));
        assert!(snapshot
            .plan(&tmp.1, &asset.sha256)
            .unwrap()
            .exact
            .is_some());
        assert!(!snapshot.plan(&tmp.1, "").unwrap().render().is_empty());
        (snapshot, exact)
    });
    assert_eq!(reads.selected_profile_rows, 8);
    assert!(reads.selected_payload_bytes <= 64 * 1024);
    assert!(reads.cold_profile_rows <= 256);
    assert!(reads.cold_payload_bytes <= 2 * 1024 * 1024);
    let other = TestStore::with_characters("character-names-cache-other");
    initialize(&other.1);
    profiles::names_snapshot(&other.1).unwrap();
    let (_, guards) = profiles::measure_reads(|| {
        for _ in 0..8 {
            assert!(snapshot.is_current(&tmp.1));
            assert!(exact.guard(Arc::clone(&tmp.1))());
        }
    });
    assert_eq!(guards.selected_profile_rows, 0);
    assert_eq!(guards.selected_payload_bytes, 0);
    assert_eq!(guards.selected_sql_body_bytes, 0);
    assert_eq!(guards.cold_profile_rows, 0);
    assert_eq!(guards.cold_payload_bytes, 0);
    assert_eq!(guards.cold_sql_body_bytes, 0);
}

#[test]
fn oversized_character_descriptions_are_omitted_whole_with_final_negations_preserved() {
    let tmp = TestStore::with_characters("character-whole-description-budget");
    initialize(&tmp.1);
    let long_description = format!(
        "假设性肯定哨兵{}；这些前提不能单独证明角色身份。",
        "appearance detail ".repeat(280)
    );
    let record = profiles::lookup(&tmp.1, "gpt.dragon").unwrap().unwrap();
    let mut profile = record.profile;
    profile.description = long_description.clone();
    save_profile(
        &tmp.1,
        profile,
        record.revision,
        "long_character_description",
    );
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "GPT娘 Claude娘").unwrap();
    let (context, omissions) = snapshot.context_measured();
    assert!(context.contains("Claude娘"));
    assert!(!context.contains("假设性肯定哨兵"));
    assert_eq!(omissions.len(), 1);
    assert_eq!(omissions[0].items, Some(1));
    assert!(omissions[0].chars.unwrap() >= long_description.chars().count() as u64);
    let rendered = snapshot.plan(&tmp.1, "").unwrap().render();
    assert!(rendered.chars().count() <= 2400);
    assert!(!rendered.contains("假设性肯定哨兵"));
    assert!(rendered.contains("不能替代当前像素"));
    let record = profiles::lookup(&tmp.1, "deepseek.whale").unwrap().unwrap();
    let mut profile = record.profile;
    profile.description = long_description;
    save_profile(
        &tmp.1,
        profile,
        record.revision,
        "long_identity_description",
    );
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "肥鱼").unwrap();
    let (identity, omission) = snapshot.self_context_measured();
    assert!(identity.contains("当前选定角色形象：DeepSeek"));
    assert!(!identity.contains("假设性肯定哨兵"));
    assert!(identity.contains("不是") || identity.contains("不代表你的真实经历"));
    assert_eq!(omission.unwrap().items, Some(1));
}

#[test]
fn identity_wrappers_and_topic_material_share_the_actual_rendered_budget() {
    let tmp = TestStore::with_characters("character-actual-context-budget");
    initialize(&tmp.1);
    for (id, name, description) in [
        ("custom:identity", "Identity", "a".repeat(2200)),
        ("custom:other", "Other", "b".repeat(150)),
    ] {
        let profile = profiles::Profile {
            id: id.into(),
            name: name.into(),
            aliases: Vec::new(),
            context_aliases: Vec::new(),
            description,
            sources: vec![profiles::Source {
                id: "source".into(),
                url: "https://example.com".into(),
                version: "v".into(),
            }],
            variants: Vec::new(),
        };
        save_profile(
            &tmp.1,
            profile,
            0,
            &format!("create_{}", id.replace(':', "_")),
        );
    }
    set_depiction(&tmp.1, "custom:identity", true);
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "Other").unwrap();
    let (identity, identity_omission) = snapshot.self_context_measured();
    let (context, omissions) = snapshot.context_measured();
    assert!(identity_omission.is_none());
    assert!(identity.contains(&"a".repeat(2200)));
    assert!(identity.chars().count() + context.chars().count() <= 2400);
    assert!(context.is_empty());
    assert_eq!(omissions.len(), 1);
    assert_eq!(omissions[0].items, Some(1));
    assert_eq!(
        omissions[0].chars,
        Some(
            "Other：".chars().count() as u64
                + 150
                + " 来源：https://example.com（v）。".chars().count() as u64
        )
    );
}

#[test]
fn long_reviewed_asset_context_keeps_safety_rules_and_omits_whole_exact_detail() {
    let tmp = TestStore::with_characters("character-asset-context-budget");
    initialize(&tmp.1);
    for index in 0..4 {
        let mut profile = fixtures::profiles()[0].clone();
        profile.id = format!("custom:asset{index}");
        profile.name = format!("人物{index}{}", "名".repeat(125));
        profile.aliases.clear();
        save_profile(&tmp.1, profile, 0, &format!("long_asset_profile_{index}"));
    }
    let asset = stickers::add(&tmp.1, "长审核资料素材", &png()).unwrap();
    save_managed_guarded(
        &tmp.1,
        Association::Asset {
            sha256: asset.sha256.clone(),
            depicted: (0..4)
                .map(|index| Depiction {
                    character_id: format!("custom:asset{index}"),
                    region: "r".repeat(128),
                    role: "a".repeat(128),
                })
                .collect(),
            variant: "v".repeat(128),
            source: format!("exact-start-{}-not-bot-biography", "s".repeat(475)),
            reference: true,
        },
        Audience::Global,
        0,
        &operation(&tmp.1, "long_asset_association"),
        true,
        &|| true,
    )
    .unwrap();
    let plan = plan(
        &tmp.1,
        memory::Scope::Direct,
        "custom:asset0 custom:asset1 custom:asset2",
        &asset.sha256,
    );
    assert!(plan.exact.as_deref().unwrap().contains("not-bot-biography"));
    let (context, omissions) = plan.reference_context_measured();
    assert!(context.chars().count() <= 2400);
    assert!(context.contains("不能替代当前像素"));
    assert!(!context.contains("exact-start-"));
    assert!(!context.contains("not-bot-biography"));
    assert!(context.contains("未采用完整身份细节"));
    assert_eq!(omissions.len(), 1);
    assert_eq!(omissions[0].items, Some(1));
    assert_eq!(
        omissions[0].chars,
        Some(plan.exact.as_ref().unwrap().chars().count() as u64)
    );
}

#[test]
fn reviewed_exact_mapping_correction_and_disable_change_evidence_version() {
    let tmp = TestStore::with_characters("character-exact");
    let asset = stickers::add(&tmp.1, "角色测试", &png()).unwrap();
    let first = save(
        &tmp.1,
        association(&asset.sha256, "deepseek.whale"),
        Audience::Global,
        0,
        "review_one",
        true,
    )
    .unwrap();
    let before = plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256);
    assert!(before.exact.as_deref().unwrap().contains("DeepSeek"));
    let current = before.guard(Arc::clone(&tmp.1));
    assert!(current());
    let second = save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        Audience::Global,
        first.revision,
        "review_two",
        true,
    )
    .unwrap();
    assert!(!current());
    let corrected = plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256);
    assert!(corrected.exact.as_deref().unwrap().contains("GPT娘"));
    assert_ne!(before.version, corrected.version);
    assert!(save(
        &tmp.1,
        association(&asset.sha256, "glm.fox"),
        Audience::Global,
        first.revision,
        "stale_edit",
        true
    )
    .is_err());
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        Audience::Global,
        second.revision,
        "disable",
        false,
    )
    .unwrap();
    assert!(
        plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256)
            .exact
            .is_none()
    );
    assert!(save(
        &tmp.1,
        association(&"0".repeat(64), "deepseek.whale"),
        Audience::Global,
        0,
        "nonexistent",
        true
    )
    .is_err());
}

#[test]
fn image_context_cache_tracks_selected_candidates_and_attached_reference_pixels() {
    let tmp = TestStore::with_characters("character-context-cache");
    let generic = plan(&tmp.1, memory::Scope::Direct, "这是谁", "test-image");
    let named = plan(
        &tmp.1,
        memory::Scope::Direct,
        "这是胡桃のあ吗",
        "test-image",
    );
    let key = generic.cache_key("test-image", "model", Picture::Still, &[]);
    let named_without_pixels = named.cache_key("test-image", "model", Picture::Still, &[]);
    let named_with_pixels = named.cache_key(
        "test-image",
        "model",
        Picture::Still,
        &["vspo:kurumi_noah".into()],
    );
    assert_ne!(key, named_without_pixels);
    assert_ne!(named_without_pixels, named_with_pixels);
    let state = image_state::Shared::default();
    image_state::lock(&state).remember_characters(
        key,
        Observations(vec![Observation {
            character_id: None,
            region: "画面中央".into(),
            basis: Basis::Unknown,
            evidence: "当前没有可比对参考".into(),
        }]),
    );
    assert!(image_state::lock(&state)
        .characters(&named_without_pixels)
        .is_none());
    assert!(image_state::lock(&state)
        .characters(&named_with_pixels)
        .is_none());
}

#[test]
fn unrelated_profile_persona_and_gallery_edits_preserve_selected_dependencies() {
    let tmp = TestStore::with_characters("character-exact-dependencies");
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "GPT娘").unwrap();
    let before = snapshot.plan(&tmp.1, "unmatched-image").unwrap();
    let current = before.guard(Arc::clone(&tmp.1));
    let other = profiles::lookup(&tmp.1, "glm.fox").unwrap().unwrap();
    let mut profile = other.profile;
    profile.description.push_str("本次编辑只影响另一角色。");
    save_profile(&tmp.1, profile, other.revision, "edit_unselected_profile");
    let asset = stickers::add(&tmp.1, "其他角色参考", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "gemini.cat"),
        Audience::Global,
        0,
        "other_character_reference",
        true,
    )
    .unwrap();
    let (mut personas, revision) = store::load_personas(&tmp.1).unwrap();
    personas.cards.push(store::PersonaCard {
        name: "备用人格".into(),
        content: "只有选中后使用。".into(),
        ..Default::default()
    });
    store::save_personas(&tmp.1, &personas, revision, "test", 1).unwrap();
    assert!(current());
    let after = plan(&tmp.1, memory::Scope::Direct, "GPT娘", "unmatched-image");
    assert_eq!(before.version, after.version);
    assert_eq!(
        before.cache_key("unmatched-image", "model", Picture::Still, &[]),
        after.cache_key("unmatched-image", "model", Picture::Still, &[])
    );
    let selected = profiles::lookup(&tmp.1, "gpt.dragon").unwrap().unwrap();
    let mut profile = selected.profile;
    profile.description.push_str("当前采用资料的新修订。");
    save_profile(&tmp.1, profile, selected.revision, "edit_selected_profile");
    assert!(!current());
}

#[test]
fn selected_persona_text_changes_revoke_without_changing_depiction() {
    let tmp = TestStore::with_characters("character-persona-text-guard");
    set_depiction(&tmp.1, "gemini.cat", true);
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "").unwrap();
    let (mut personas, revision) = store::load_personas(&tmp.1).unwrap();
    let selected = personas.default_id.clone();
    personas
        .cards
        .iter_mut()
        .find(|card| Some(&card.id) == selected.as_ref())
        .unwrap()
        .content
        .push_str("改用新的说话方式。");
    store::save_personas(&tmp.1, &personas, revision, "test", 2).unwrap();
    assert!(!snapshot.is_current(&tmp.1));
}

#[test]
fn only_queried_missing_or_disabled_profiles_revoke_on_availability_change() {
    let tmp = TestStore::with_characters("character-missing-dependency");
    set_depiction(&tmp.1, "test:missing", true);
    let missing = Snapshot::capture(&tmp.1, memory::Scope::Direct, "").unwrap();
    assert!(missing.self_context().contains("不可用"));
    let mut profile = fixtures::profiles()[0].clone();
    profile.id = "test:other".into();
    save_profile(&tmp.1, profile.clone(), 0, "create_unqueried_profile");
    assert!(missing.is_current(&tmp.1));
    profile.id = "test:missing".into();
    profiles::save_guarded(
        &tmp.1,
        &profiles::SaveRequest {
            profile: profile.clone(),
            expected_revision: 0,
            operation: operation(&tmp.1, "create_disabled_identity"),
            enabled: false,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
    assert!(!missing.is_current(&tmp.1));
    let disabled = Snapshot::capture(&tmp.1, memory::Scope::Direct, "").unwrap();
    assert!(disabled.self_context().contains("不可用"));
    assert!(disabled.is_current(&tmp.1));
    save_profile(&tmp.1, profile, 1, "enable_queried_identity");
    assert!(!disabled.is_current(&tmp.1));
}

#[test]
fn newly_matching_alias_changes_only_the_relevant_query_selection() {
    let tmp = TestStore::with_characters("character-query-selection");
    let relevant = Snapshot::capture(&tmp.1, memory::Scope::Direct, "角色 requestedalias").unwrap();
    let unrelated =
        Snapshot::capture(&tmp.1, memory::Scope::Direct, "角色 differentalias").unwrap();
    assert!(relevant.requested_characters().is_empty());
    let record = profiles::lookup(&tmp.1, "gpt.dragon").unwrap().unwrap();
    let mut profile = record.profile;
    profile.aliases.push("requestedalias".into());
    save_profile(&tmp.1, profile, record.revision, "add_requested_alias");
    assert!(!relevant.is_current(&tmp.1));
    assert!(unrelated.is_current(&tmp.1));
}

#[test]
fn queried_hash_absence_and_disabled_mapping_are_retained_dependencies() {
    let tmp = TestStore::with_characters("character-public-correction");
    let profile = fixtures::profiles()
        .into_iter()
        .find(|profile| {
            profile
                .variants
                .iter()
                .any(|variant| variant.reference.is_some())
        })
        .unwrap();
    let hash = &profile
        .variants
        .iter()
        .find_map(|variant| variant.reference.as_ref())
        .unwrap()
        .sha256;
    let before = plan(&tmp.1, memory::Scope::Direct, "这是谁", hash);
    assert!(before
        .exact
        .as_deref()
        .unwrap()
        .contains("公开素材精确匹配"));
    let entry = save(
        &tmp.1,
        association(hash, "gemini.cat"),
        Audience::Global,
        0,
        "disable_public_identity",
        false,
    )
    .unwrap();
    assert!(!before.guard(Arc::clone(&tmp.1))());
    let disabled = plan(&tmp.1, memory::Scope::Direct, "这是谁", hash);
    assert!(disabled.exact.is_none());
    save(
        &tmp.1,
        association(hash, "gemini.cat"),
        Audience::Global,
        entry.revision,
        "correct_public_identity",
        true,
    )
    .unwrap();
    assert!(!disabled.guard(Arc::clone(&tmp.1))());
    let corrected = plan(&tmp.1, memory::Scope::Direct, "这是谁", hash);
    assert!(corrected.exact.as_deref().unwrap().contains("Gemini"));
    assert_ne!(before.version, corrected.version);
}

#[test]
fn new_reference_for_selected_character_retires_reference_selection() {
    let tmp = TestStore::with_characters("character-reference-selection");
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "GPT娘").unwrap();
    snapshot.generation_references(&tmp.1).unwrap();
    let asset = stickers::add(&tmp.1, "新增选中角色参考", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        Audience::Global,
        0,
        "add_selected_reference",
        true,
    )
    .unwrap();
    assert!(!snapshot.is_current(&tmp.1));
}

#[test]
fn asset_edits_preserve_identity_and_selected_persona_changes_retire_the_snapshot() {
    let tmp = TestStore::with_characters("character-identity-guard");
    let identity = Snapshot::capture(&tmp.1, memory::Scope::Direct, "")
        .unwrap()
        .self_context();
    let asset = stickers::add(&tmp.1, "参考素材", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        Audience::Global,
        0,
        "unrelated_reference",
        true,
    )
    .unwrap();
    let snapshot = Snapshot::capture(&tmp.1, memory::Scope::Direct, "").unwrap();
    assert_eq!(snapshot.self_context(), identity);
    let current = snapshot.guard(Arc::clone(&tmp.1));
    assert!(current());
    set_depiction(&tmp.1, "gpt.dragon", true);
    assert!(!current());
    assert!(Snapshot::capture(&tmp.1, memory::Scope::Direct, "")
        .unwrap()
        .self_context()
        .contains("GPT娘"));
}

#[test]
fn community_character_evidence_stays_local_and_reference_permission_survives_pack_deselection() {
    let tmp = TestStore::with_characters("character-community-access");
    let mut config = crate::notify::config::NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    config.llm.enabled = true;
    config.qq.app_id = "123456789".into();
    store::save_config(&tmp.1, &config, None).unwrap();
    for group in ["character-group-one", "character-group-two"] {
        crate::notify::groups::discovered(&tmp.1, group, 1, "test").unwrap();
    }
    let roster = crate::notify::groups::load(&tmp.1).unwrap();
    crate::notify::groups::save_changes(
        &tmp.1,
        roster.revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "test",
        2,
    )
    .unwrap();
    let asset = stickers::add(&tmp.1, "本群审核", &png()).unwrap();
    let domain =
        crate::notify::llm::memory_binding::snapshot(&tmp.1, memory::Scope::Group(1), (0, 0, 0, 0))
            .unwrap()
            .domain;
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        Audience::Community { domain },
        0,
        "community_character",
        true,
    )
    .unwrap();
    let local = plan(&tmp.1, memory::Scope::Group(1), "这是谁", &asset.sha256);
    assert!(local.exact.as_deref().unwrap().contains("GPT娘"));
    assert!(
        plan(&tmp.1, memory::Scope::Group(2), "这是谁", &asset.sha256)
            .exact
            .is_none()
    );
    assert!(plan(&tmp.1, memory::Scope::Direct, "这是谁", &asset.sha256)
        .exact
        .is_none());
    let current = local.guard(Arc::clone(&tmp.1));
    let mut rules = stickers::library(&tmp.1).unwrap().rules;
    rules.groups.insert(1, Vec::new());
    stickers::set_rules(&tmp.1, rules).unwrap();
    assert!(current());
    assert!(
        plan(&tmp.1, memory::Scope::Group(1), "这是谁", &asset.sha256)
            .exact
            .as_deref()
            .unwrap()
            .contains("GPT娘")
    );
    assert!(stickers::catalog(&tmp.1, Some(1)).keys.is_empty());
}

#[test]
fn model_observations_need_actual_references_and_keep_unknown_multiple_regions() {
    let tmp = TestStore::with_characters("character-observations");
    let plan = plan(
        &tmp.1,
        memory::Scope::Direct,
        "胡桃のあ 橘ひなの 花芽すみれ Gemini娘",
        "different",
    );
    assert_eq!(plan.candidates.len(), 3);
    let observation = Observations(vec![Observation {
        character_id: Some(plan.candidates[0].clone()),
        region: "左侧人物".into(),
        basis: Basis::ReferenceComparison,
        evidence: "发饰与脸部线索".into(),
    }]);
    assert!(!observation.validate(&plan, &[]));
    assert!(observation.validate(&plan, &[plan.candidates[0].clone()]));
    let unknown = Observations(vec![
        Observation {
            character_id: None,
            region: "左侧人物".into(),
            basis: Basis::Unknown,
            evidence: "仅背影".into(),
        },
        Observation {
            character_id: Some("其他作品候选".into()),
            region: "右侧人物".into(),
            basis: Basis::ModelPriorCandidate,
            evidence: "模型内建知识，未提供这个角色的参考".into(),
        },
    ]);
    assert!(unknown.validate(&plan, &[]));
    assert!(unknown.render().contains("无法确认"));
    assert!(unknown.render().contains("未经审核"));
    for character in fixtures::profiles() {
        assert!(!character.sources.is_empty());
        assert!(!character.sources[0].version.is_empty());
    }
}

type Captured = Arc<Mutex<Vec<Value>>>;
async fn image() -> ([(&'static str, &'static str); 1], Vec<u8>) {
    ([("content-type", "image/png")], png())
}

async fn identify(State(calls): State<Captured>, Json(body): Json<Value>) -> Json<Value> {
    calls.lock().unwrap().push(body);
    Json(json!({"choices":[{"message":{"content":json!({
        "facts":{"visible_text":"","visual":"蓝色方块","suggested_usage":"","perspective":"unknown"},
        "characters":[{"character_id":null,"region":"整个输入区","basis":"unknown","evidence":"看不清人物"}]
    }).to_string()}}]}))
}

#[derive(Clone)]
struct HeldVision {
    calls: Captured,
    arrived: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

async fn held_vision(State(state): State<HeldVision>, body: Json<Value>) -> Json<Value> {
    let result = identify(State(state.calls), body).await;
    state.arrived.notify_one();
    state.release.notified().await;
    result
}

#[tokio::test]
async fn independent_image_and_live_http_report_whole_character_omissions_with_original_operation()
{
    use crate::ai_usage::{Omission, OmissionKind, Purpose, Scene, Stage, UsageContext};
    use crate::notify::llm::{live, usage};
    crate::install_crypto_provider();
    for live_case in [false, true] {
        let tmp = TestStore::with_characters("character-vision-omission-wire");
        initialize(&tmp.1);
        let record = profiles::lookup(&tmp.1, "gpt.dragon").unwrap().unwrap();
        let mut profile = record.profile;
        profile.description = format!(
            "不完整描述前缀{}末尾否定：不能据此确认人物身份。",
            "a".repeat(3000)
        );
        let omitted_chars = format!(
            "{}：{}；视觉线索：{}",
            profile.id, profile.name, profile.description
        )
        .chars()
        .count() as u64;
        save_profile(&tmp.1, profile, record.revision, "vision_oversized_profile");
        let calls: Captured = Arc::new(Mutex::new(Vec::new()));
        let state = HeldVision {
            calls: Arc::clone(&calls),
            arrived: Arc::default(),
            release: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/image", get(image))
            .route("/chat/completions", post(held_vision))
            .with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let vision = Route::new(
            &Provider::default(),
            store::LlmProvider::new("eyes", &base, "test"),
            LlmModel {
                id: "model".into(),
                vision: true,
                ..Default::default()
            },
        );
        let mut text = vision.clone();
        text.model.vision = false;
        let reply_plan = ReplyPlan {
            reply: vec![text],
            vision: Some(vision),
        };
        let scope = if live_case {
            memory::Scope::Bilibili(1)
        } else {
            memory::Scope::Group(7)
        };
        let snapshot = Snapshot::capture(&tmp.1, scope, "GPT娘").unwrap();
        let mut usage_context = UsageContext::new(
            Purpose::Reply,
            if live_case {
                Scene::BiliRoom
            } else {
                Scene::QqGroup
            },
            Some("character-meter-fixture"),
        );
        usage_context.operation_id = "character-visual-original-operation".into();
        usage_context.batch_id = Some("character-visual-original-batch".into());
        let bus = Arc::new(crate::events::Bus::new());
        let mut meter = bus.register("character-omissions", 8, |kind| {
            matches!(kind, crate::events::EventKind::AiUsageFinished(_))
        });
        bus.seal();
        let http = complete::client();
        let work = crate::events::with_test_bus(
            bus,
            usage::scope(
                usage_context,
                Vec::new(),
                vec![Omission {
                    kind: OmissionKind::TranscriptCharacters,
                    items: Some(1),
                    chars: Some(99),
                }],
                async {
                    if live_case {
                        let mut bytes = Vec::new();
                        ::image::codecs::jpeg::JpegEncoder::new(&mut bytes)
                            .encode_image(&::image::load_from_memory(&png()).unwrap().to_rgb8())
                            .unwrap();
                        let observed_at = Instant::now();
                        let frame = live::Frame {
                            jpeg: bytes.into(),
                            sampled_at: 1,
                            observed_at,
                        };
                        let handle = live::Handle::new(move || {
                            Some(live::Snapshot {
                                frames: vec![frame.clone()],
                                source: "合成缓存画面".into(),
                                current: Arc::new(|| true),
                            })
                        });
                        let turn = live::Turn::new(
                            handle,
                            "当前直播间画面是GPT娘吗",
                            None,
                            &Default::default(),
                            &reply_plan,
                            observed_at + Duration::from_secs(90),
                        )
                        .unwrap()
                        .with_characters(
                            Arc::clone(&tmp.1),
                            &snapshot,
                            "GPT娘",
                        );
                        let mut evidence = turn.freeze("当前直播间", &|| true).await.unwrap();
                        evidence.bridge(&http, &|| true).await;
                        assert!(evidence
                            .message(false)
                            .content
                            .contains("Image View对同一份采样的观察"));
                    } else {
                        let prepared = visual::prepare_snapshot(
                            &http,
                            &reply_plan,
                            Some(&format!("{base}/image")),
                            None,
                            (&tmp.1, &snapshot, "GPT娘"),
                            Instant::now() + Duration::from_secs(90),
                            Arc::new(|| true),
                        )
                        .await;
                        assert!(prepared.description().unwrap().contains("蓝色方块"));
                    }
                },
            ),
        );
        let inspect = async {
            tokio::time::timeout(Duration::from_secs(3), state.arrived.notified())
                .await
                .unwrap();
            let captured = calls.lock().unwrap()[0].to_string();
            assert!(captured.contains("GPT娘"));
            assert!(!captured.contains("不完整描述前缀"));
            assert!(!captured.contains("末尾否定"));
            state.release.notify_one();
        };
        tokio::join!(work, inspect);
        assert_eq!(calls.lock().unwrap().len(), 1);
        let event = meter.try_recv().unwrap();
        let crate::events::EventKind::AiUsageFinished(finished) = &event.kind else {
            unreachable!()
        };
        assert!(meter.try_recv().is_err());
        assert_eq!(
            finished.started.attribution.operation_id,
            "character-visual-original-operation"
        );
        assert_eq!(
            finished.started.attribution.batch_id.as_deref(),
            Some("character-visual-original-batch")
        );
        assert_eq!(finished.started.attribution.purpose, Purpose::Vision);
        assert_eq!(
            finished.started.attribution.stage,
            if live_case {
                Stage::LiveView
            } else {
                Stage::ImageFacts
            }
        );
        assert_eq!(
            finished.started.context.omissions,
            vec![Omission {
                kind: OmissionKind::KnowledgeSkipped,
                items: Some(1),
                chars: Some(omitted_chars),
            }]
        );
        server.abort();
    }
}

#[tokio::test]
async fn static_image_view_combines_objective_facts_and_character_result_in_one_request() {
    crate::install_crypto_provider();
    let tmp = TestStore::with_characters("character-single-model");
    let calls: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/image", get(image))
        .route("/chat/completions", post(identify))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("eyes", &base, "test"),
        LlmModel {
            id: "model".into(),
            vision: true,
            ..Default::default()
        },
    );
    let mut text = route.clone();
    text.model.vision = false;
    let plan = ReplyPlan {
        reply: vec![text],
        vision: Some(route),
    };
    let source = visual::Source::new(
        &crate::notify::qq::gateway::Attachment {
            content_type: "image/png".into(),
            url: format!("{base}/image"),
            asr: None,
        },
        SourceKind::Current,
        "这是谁",
    );
    let state = image_state::Shared::default();
    let group = visual::Group {
        source,
        local_id: 7,
        state: Arc::clone(&state),
        collect: false,
        extra_limit: 1,
    };
    let http = complete::client();
    for _ in 0..2 {
        let result = visual::prepare_context(
            &http,
            &plan,
            Some(&group.source.attachment.url),
            Some(&group),
            (&tmp.1, memory::Scope::Group(7), "这是谁"),
            Instant::now() + Duration::from_secs(90),
            Arc::new(|| true),
        )
        .await;
        assert!(result.description().unwrap().contains("蓝色方块"));
        assert!(result.characters.as_deref().unwrap().contains("无法确认"));
    }
    assert_eq!(calls.lock().unwrap().len(), 1);
    let body = calls.lock().unwrap()[0].clone();
    assert!(body["tools"].is_null());
    assert!(body["messages"][0]["content"]
        .to_string()
        .contains("image_url"));
    let facts = image_state::lock(&state).get(&fingerprint(&png())).unwrap();
    assert_eq!(facts.visual, "蓝色方块");
    assert!(!serde_json::to_string(&facts)
        .unwrap()
        .contains("character_id"));
    server.abort();
}

#[tokio::test]
async fn exact_reviewed_asset_needs_no_identity_model_call_or_fact_rewrite() {
    crate::install_crypto_provider();
    let tmp = TestStore::with_characters("character-exact-zero-call");
    let asset = stickers::add(&tmp.1, "已审核角色", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "deepseek.whale"),
        Audience::Global,
        0,
        "review_asset",
        true,
    )
    .unwrap();
    let calls: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/image", get(image))
        .route("/chat/completions", post(identify))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("eyes", &base, "test"),
        LlmModel {
            id: "model".into(),
            vision: true,
            ..Default::default()
        },
    );
    let mut text = route.clone();
    text.model.vision = false;
    let plan = ReplyPlan {
        reply: vec![text],
        vision: Some(route),
    };
    let state = image_state::Shared::default();
    let facts = ImageFacts {
        visible_text: "我先睡了".into(),
        visual: "困倦表情".into(),
        suggested_usage: "困".into(),
        perspective: Perspective::SelfTarget,
    };
    let lease = image_state::Recognition::begin(&state, &asset.sha256, None).unwrap();
    lease.finish(facts.clone());
    drop(lease);
    let group = visual::Group {
        source: visual::Source::new(
            &crate::notify::qq::gateway::Attachment {
                content_type: "image/png".into(),
                url: format!("{base}/image"),
                asr: None,
            },
            SourceKind::Current,
            "这是谁",
        ),
        local_id: 7,
        state: Arc::clone(&state),
        collect: false,
        extra_limit: 1,
    };
    let prepared = visual::prepare_context(
        &complete::client(),
        &plan,
        Some(&group.source.attachment.url),
        Some(&group),
        (&tmp.1, memory::Scope::Group(7), "这是谁"),
        Instant::now() + Duration::from_secs(90),
        Arc::new(|| true),
    )
    .await;
    assert!(prepared
        .characters
        .as_deref()
        .unwrap()
        .contains("已审核素材精确匹配"));
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(image_state::lock(&state).get(&asset.sha256).unwrap(), facts);
    assert!(prepared.characters_current.unwrap()());
    server.abort();
}
