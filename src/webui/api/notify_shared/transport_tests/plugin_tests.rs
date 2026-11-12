use super::*;
use crate::notify::{assistant_plugins as plugins, bot_profile, llm::learning};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Cursor, Write as _};
use zip::write::SimpleFileOptions;

async fn activate(config: crate::notify::NotifyConfig) -> (Installation, Installation, Value, u64) {
    let (writer, source) = paired().await;
    notify_store::save_config(writer.store(), &config, None).unwrap();
    bot_profile::activate_lifecycle(writer.store(), &|| true).unwrap();
    let (status, preview) = source
        .call(
            "ny",
            json!({"operation":"plugin_read","payload":{"action":"initialize_preview"}}),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["data"]["initialized"], false);
    let binding = preview["shared_edit"]["binding"].clone();
    let epoch = preview["data"]["operation_epoch"].as_u64().unwrap();
    let (status, initialized) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_write",
                json!({
                    "action":"activate","expected_revision":0,
                    "expected_config_revision":preview["data"]["expected_config_revision"],
                    "operation":{"epoch":epoch,"id":"signed_plugin_initialize"}
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{initialized}");
    assert_eq!(initialized["shared_edit"]["binding"], binding);
    assert_eq!(bot_profile::active_schema(writer.store()).unwrap(), 7);
    (writer, source, binding, epoch)
}

fn envelope(binding: &Value, operation: &str, payload: Value) -> Value {
    json!({"binding":binding,"operation":operation,"payload":payload})
}

#[tokio::test]
async fn signed_plugin_activation_migrates_image_settings_and_keeps_common_save_independent() {
    let mut legacy = crate::notify::NotifyConfig::default();
    legacy.llm.planner_routes = vec![crate::notify::config::ModelRoute {
        provider_id: "legacy-planner".into(),
        model_id: "legacy-model".into(),
    }];
    legacy.llm.image_generation.enabled = true;
    legacy.llm.image_generation.provider_id = "legacy-images".into();
    legacy.llm.image_generation.model_id = "legacy-image-model".into();
    legacy.llm.image_generation.per_group_hourly = 7;
    let (writer, source, binding, epoch) = activate(legacy.clone()).await;
    let (status, detail) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"detail","plugin_id":plugins::IMAGE_PLUGIN}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["data"]["plugin"]["origin"], "system");
    assert_eq!(detail["data"]["plugin"]["enabled"], true);
    assert_eq!(detail["data"]["plugin"]["settings"]["per_group_hourly"], 7);
    assert_eq!(
        detail["data"]["plugin"]["settings"]["planner_routes"],
        serde_json::to_value(&legacy.llm.planner_routes).unwrap()
    );
    let replacement = json!({
        "planner_routes":[{"provider_id":"other-planner","model_id":"selected-model"}],
        "provider_id":"other-images","model_id":"image-v2","per_group_hourly":9
    });
    let (status, saved) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_write",
                json!({"action":"image_settings","plugin_id":plugins::IMAGE_PLUGIN,
                    "settings":replacement,"expected_revision":1,
                    "operation":{"epoch":epoch,"id":"signed_plugin_image_settings"}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{saved}");
    assert!(
        !notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let (_, settings) = source
        .call("ny", envelope(&binding, "settings", json!({})))
        .await
        .unwrap();
    assert_eq!(
        settings["data"]["config"]["llm"]["planner_routes"],
        replacement["planner_routes"]
    );
    assert_eq!(
        settings["data"]["config"]["llm"]["image_generation"]["model_id"],
        "image-v2"
    );
    let revision = settings["data"]["revision"].as_u64().unwrap();
    let (status, denied) = source
        .call(
            "ny",
            envelope(
                &binding,
                "config",
                json!({"expected_revision":revision,"config":{"llm":{"image_generation":{"per_group_hourly":10}}}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 409, "{denied}");
    assert_eq!(denied["data"]["code"], "image_plugin_settings_required");
    let (status, common) = source
        .call(
            "ny",
            envelope(
                &binding,
                "config",
                json!({"expected_revision":revision,"config":{"llm":{"enabled":true}}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{common}");
    assert_eq!(common["data"]["config"]["llm"]["enabled"], true);
    assert_eq!(
        plugins::image_configuration(writer.store(), &legacy.llm)
            .unwrap()
            .settings
            .per_group_hourly,
        9
    );
    assert_eq!(
        plugins::registry(writer.store()).unwrap().unwrap().plugins[plugins::IMAGE_PLUGIN].revision,
        2
    );
}

fn design(raw: &str) -> Value {
    json!({
        "id":"signed-gemini-design","character_id":"gemini.cat","name":"星河猫娘用户版",
        "description":raw,"provenance":"user_supplied","revision":0,"generation":0,"updated_at":0,
        "plugin_id":null,"enabled":true,"deleted":false,"reference_bindings":[]
    })
}

#[tokio::test]
async fn signed_plugin_design_draft_preview_and_lost_save_preserve_exact_text_and_receipt() {
    let (writer, source, binding, epoch) = activate(crate::notify::NotifyConfig::default()).await;
    let (status, initialized) = source
        .call(
            "ny",
            envelope(
                &binding,
                "character_initialize",
                json!({"operation":{"epoch":epoch,"id":"signed_plugin_characters"}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{initialized}");
    assert_eq!(bot_profile::active_schema(writer.store()).unwrap(), 7);
    let raw = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/notify/assistant_plugins/tests/gemini-design.txt"
    ));
    let draft = design(raw);
    let current_request = "只画一个角色在雨后街边喝咖啡，保留异色瞳方向";
    let (status, preview) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"design_preview","design":draft,"request":current_request}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["data"]["design"]["description"], raw);
    assert_eq!(preview["data"]["preview_only"], true);
    let prompt = preview["data"]["prompt"].as_str().unwrap();
    assert!(prompt.contains(raw));
    assert!(prompt.contains(current_request));
    assert_eq!(
        preview["data"]["bytes"].as_u64().unwrap(),
        prompt.len() as u64
    );
    let (_, before) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"designs","character_id":"gemini.cat"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(before["data"]["total"], 0);
    let operation = learning::OperationKey {
        epoch,
        id: "signed_gemini_design_save".into(),
    };
    let command = envelope(
        &binding,
        "plugin_write",
        json!({
            "action":"design_save","design":draft,"expected_revision":0,"operation":operation
        }),
    );
    let calls = writer.calls.load(Ordering::SeqCst);
    set_response_fault(&writer.address, Some(ResponseFault::TamperBody));
    let missing = source.call("ny", command).await;
    set_response_fault(&writer.address, None);
    assert!(missing.is_err());
    assert_eq!(writer.calls.load(Ordering::SeqCst), calls + 1);
    let (status, recovered) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"operation","operation":operation}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{recovered}");
    assert_eq!(recovered["data"]["receipt"]["operation_id"], operation.id);
    assert_eq!(
        recovered["data"]["receipt"]["operation_kind"],
        "plugin_write"
    );
    assert_eq!(writer.calls.load(Ordering::SeqCst), calls + 2);
    let (_, saved) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"design","id":"signed-gemini-design"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(saved["data"]["design"]["description"], raw);
    assert_eq!(saved["data"]["design"]["revision"], 1);
    let (status, stale) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_write",
                json!({
                    "action":"design_save","design":draft,"expected_revision":0,
                    "operation":{"epoch":epoch,"id":"signed_gemini_stale"}
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["data"]["code"], "revision_conflict");
    let (status, selected) = source
        .call(
            "ny",
            envelope(&binding,"plugin_write",json!({
                "action":"design_default","character_id":"gemini.cat","design_id":"signed-gemini-design",
                "expected_revision":0,"operation":{"epoch":epoch,"id":"signed_gemini_default"}
            })),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{selected}");
    let (status, refused) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_write",
                json!({
                    "action":"design_default","character_id":"gemini.cat","expected_revision":1,
                    "operation":{"epoch":epoch,"id":"missing_default_selection"}
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["data"]["outcome"], "not_sent");
    let (_, listing) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"designs","character_id":"gemini.cat"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(listing["data"]["total"], 1);
    assert_eq!(
        listing["data"]["default"]["design_id"],
        "signed-gemini-design"
    );
}

fn optional_archive() -> Vec<u8> {
    let characters: Vec<Value> = serde_json::from_slice(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugin-packs/bluedafeiyu-characters/characters.json"
    )))
    .unwrap();
    let source = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugin-packs/bluedafeiyu-characters/source.json"
    ));
    let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    let mut members = BTreeMap::from([("source.json".to_string(), source.to_vec())]);
    let mut profiles = Vec::new();
    for character in characters {
        let source_id = character["source_character_id"].as_str().unwrap();
        let slug = character["work_slug"].as_str().unwrap();
        let id = character["id"].as_str().unwrap();
        let profile = json!({
            "id":id,"name":character["name"],"aliases":character["aliases"],
            "context_aliases":character["context_aliases"],"description":character["description"],
            "sources":[{"id":"site","url":format!("https://xn--pssy23gqgbz2d718b.com/zh-hant/characters/{source_id}.html"),"version":"2026-11-11"},
                {"id":"design","url":format!("https://xn--pssy23gqgbz2d718b.com/zh-hant/works/{slug}.html"),"version":character["author"]}],
            "variants":[{"id":slug,"name":character["variant_name"],"description":character["variant_description"],"source_ids":["design"],"reference":null}]
        });
        let bytes = serde_json::to_vec(&profile).unwrap();
        let path = format!("characters/{id}.json");
        profiles.push(json!({"path":path,"sha256":digest(&bytes)}));
        members.insert(path, bytes);
    }
    let manifest = json!({
        "schema_version":1,"id":"bluedafeiyu.characters","name":"蓝色大肥鱼角色资料",
        "version":"2026.11.11.1","description":"独立安装的完整角色来源","author":"资料整理",
        "homepage":"https://xn--pssy23gqgbz2d718b.com/zh-hant/characters.html","minimum_reader":7,
        "source":{"path":"source.json","sha256":digest(source)},"profiles":profiles,"files":[]
    });
    members.insert(
        "manifest.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (path, bytes) in members {
        archive
            .start_file(path, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(&bytes).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

#[tokio::test]
async fn signed_optional_archive_has_twenty_four_candidates_without_implicit_adoption() {
    let (writer, source, binding, epoch) = activate(crate::notify::NotifyConfig::default()).await;
    let archive = optional_archive();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&archive);
    let digest = format!("{:x}", Sha256::digest(&archive));
    let (status, rejected) = source
        .call(
            "ny",
            envelope(&binding,"plugin_write",json!({
                "action":"install","zip_base64":encoded,"expected_sha256":"0".repeat(64),
                "expected_revision":1,"operation":{"epoch":epoch,"id":"signed_plugin_wrong_digest"}
            })),
        )
        .await
        .unwrap();
    assert_eq!(status, 400, "{rejected}");
    assert_eq!(
        plugins::registry(writer.store())
            .unwrap()
            .unwrap()
            .plugins
            .len(),
        1
    );
    let (status, installed) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_write",
                json!({
                    "action":"install","zip_base64":encoded,"expected_sha256":digest,
                    "expected_revision":1,"operation":{"epoch":epoch,"id":"signed_plugin_archive"}
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{installed}");
    let (status, detail) = source
        .call(
            "ny",
            envelope(
                &binding,
                "plugin_read",
                json!({"action":"detail","plugin_id":"bluedafeiyu.characters"}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["data"]["characters"].as_array().unwrap().len(), 24);
    assert_eq!(detail["data"]["plugin"]["enabled"], false);
    assert!(detail["data"]["plugin"]["characters"]
        .as_object()
        .unwrap()
        .is_empty());
    assert!(
        crate::notify::llm::characters::profiles::lookup(writer.store(), "grok.girl")
            .unwrap()
            .is_none()
    );
    assert!(
        !learning::lifecycle_state(writer.store())
            .unwrap()
            .unwrap()
            .characters_initialized
    );
    assert!(crate::notify::stickers::library(writer.store())
        .unwrap()
        .items
        .is_empty());
    assert_eq!(
        detail["data"]["source"]["descriptor"]["character_mappings"]
            .as_array()
            .unwrap()
            .len(),
        24
    );
    let (_, market) = source
        .call(
            "ny",
            envelope(&binding, "plugin_read", json!({"action":"market"})),
        )
        .await
        .unwrap();
    assert_eq!(market["data"]["source_health"]["configured"], false);
    assert_eq!(market["data"]["market"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn signed_plugin_api_refuses_internal_media_actions_and_unknown_fields() {
    let (writer, source, binding, epoch) = activate(crate::notify::NotifyConfig::default()).await;
    for action in ["bind_reference", "import_sticker"] {
        let (status, refused) = source
            .call(
                "ny",
                envelope(&binding,"plugin_write",json!({
                    "action":action,"expected_revision":0,"operation":{"epoch":epoch,"id":format!("reject_{action}")}
                })),
            )
            .await
            .unwrap();
        assert_eq!(status, 400, "{refused}");
        assert_eq!(refused["data"]["code"], "shared_request_invalid");
        assert_eq!(refused["data"]["outcome"], "not_sent");
    }
    let (status, refused) = source
        .call(
            "ny",
            envelope(&binding,"plugin_write",json!({
                "action":"toggle","plugin_id":plugins::IMAGE_PLUGIN,"enabled":true,"unexpected":"ignored?",
                "expected_revision":1,"operation":{"epoch":epoch,"id":"reject_unknown_field"}
            })),
        )
        .await
        .unwrap();
    assert_eq!(status, 400, "{refused}");
    for (index, payload) in [
        json!({"action":"install","url":"https://127.0.0.1/plugin.zip"}),
        json!({"action":"install","url":"https://[::1]/plugin.zip"}),
        json!({"action":"install","zip_base64":"","expected_sha256":42}),
        json!({"action":"install","zip_base64":"","unexpected":true}),
        json!({"action":"image_settings","plugin_id":"unrelated-plugin","settings":{}}),
        json!({"action":"reset_image_settings","plugin_id":null}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut payload = payload;
        payload["expected_revision"] = json!(1);
        payload["operation"] = json!({"epoch":epoch,"id":format!("reject_plugin_request_{index}")});
        let (status, refused) = source
            .call("ny", envelope(&binding, "plugin_write", payload))
            .await
            .unwrap();
        assert_eq!(status, 400, "{refused}");
    }
    for payload in [
        json!({"action":"overview","plugin_id":"ignored-before"}),
        json!({"action":"detail","plugin_id":plugins::IMAGE_PLUGIN,"work_id":"ignored-before"}),
        json!({"action":"gallery_targets","url":"https://example.org/ignored-before"}),
        json!({"action":"design_preview","id":"legacy-saved-preview"}),
        json!({"action":"registry"}),
    ] {
        let (status, refused) = source
            .call("ny", envelope(&binding, "plugin_read", payload))
            .await
            .unwrap();
        assert_eq!(status, 400, "{refused}");
        assert_eq!(refused["data"]["code"], "shared_request_invalid");
        assert_eq!(refused["data"]["outcome"], "not_sent");
    }
    assert_eq!(
        plugins::registry(writer.store()).unwrap().unwrap().revision,
        1
    );
    assert!(crate::notify::stickers::library(writer.store())
        .unwrap()
        .items
        .is_empty());
}
