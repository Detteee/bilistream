use super::*;
use serde_json::{json, Value};

fn write(mut action: Value) -> Value {
    action["operation"] = json!({"epoch":1,"id":"plugin-protocol"});
    action["expected_revision"] = json!(1);
    action
}

#[test]
fn reads_accept_only_their_own_fields_and_require_current_identifiers() {
    for body in [
        json!({"action":"overview"}),
        json!({"action":"initialize_preview"}),
        json!({"action":"detail","plugin_id":"image-generation"}),
        json!({"action":"selected","plugin_id":"","character_id":"","offset":0,"limit":25}),
        json!({"action":"work","plugin_id":"characters","source_id":"source","work_id":"work","catalogue_stamp":"a".repeat(64)}),
        json!({"action":"operation","operation":{"epoch":1,"id":"original"}}),
        json!({"action":"catalogue","plugin_id":"characters","source_id":"source","character_id":"","query":"","types":[],"tags":[],"author":null,"sort":"newest","limit":25}),
        json!({"action":"refresh","plugin_id":"characters"}),
    ] {
        let parsed: Read = serde_json::from_value(body.clone()).unwrap();
        let forwarded = serde_json::to_value(parsed).unwrap();
        assert_eq!(forwarded["action"], body["action"]);
        for field in ["expected_revision", "zip_base64", "enabled", "unexpected"] {
            let mut invalid = body.clone();
            invalid[field] = json!(true);
            assert!(
                serde_json::from_value::<Read>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }
    for body in [
        json!({"action":"overview","work_id":"ignored-before"}),
        json!({"action":"detail","plugin_id":"characters","url":"https://example.org"}),
        json!({"action":"work","plugin_id":"characters","id":"old-id"}),
        json!({"action":"design_preview","id":"saved-design"}),
        json!({"action":"registry"}),
        json!({"action":"plugin","plugin_id":"image-generation"}),
        json!({"action":"preview"}),
    ] {
        assert!(
            serde_json::from_value::<Read>(body.clone()).is_err(),
            "{body}"
        );
    }
}

#[test]
fn writes_keep_deployed_action_names_without_accepting_internal_commands() {
    for body in [
        json!({"action":"activate","expected_config_revision":1}),
        json!({"action":"toggle","plugin_id":"characters","enabled":true}),
        json!({"action":"image_settings","plugin_id":"image-generation","settings":{}}),
        json!({"action":"reset_image_settings"}),
        json!({"action":"adopt","plugin_id":"characters","characters":[]}),
        json!({"action":"uninstall","plugin_id":"characters","impact_hash":"a".repeat(64),"mode":"keep"}),
        json!({"action":"selection_save","plugin_id":"characters","source_id":"source","work_id":"work","catalogue_stamp":"a".repeat(64),"work_digest":"b".repeat(64)}),
        json!({"action":"selection_delete","id":"artwork"}),
        json!({"action":"design_default","character_id":"character","design_id":null}),
        json!({"action":"design_delete","id":"design"}),
        json!({"action":"reference_bind","plugin_id":"","artwork_id":"artwork","character_id":"character"}),
        json!({"action":"import_recover","plugin_id":"characters"}),
        json!({"action":"import_cancel","plugin_id":"characters"}),
    ] {
        let body = write(body);
        let parsed: Write = serde_json::from_value(body.clone()).unwrap();
        let forwarded = serde_json::to_value(parsed).unwrap();
        assert_eq!(forwarded["action"], body["action"]);
        assert_eq!(forwarded["operation"], body["operation"]);
        let mut extra = body.clone();
        extra["url"] = json!("https://example.org/ignored-before");
        assert!(
            serde_json::from_value::<Write>(extra.clone()).is_err(),
            "{extra}"
        );
    }
    for action in [
        "initialize",
        "adopt_characters",
        "save_artwork",
        "save_design",
        "bind_reference",
        "import_sticker",
        "reset",
    ] {
        assert!(
            serde_json::from_value::<Write>(write(json!({"action":action}))).is_err(),
            "{action}"
        );
    }
    for body in [
        json!({"action":"reset_image_settings","plugin_id":null}),
        json!({"action":"image_settings","plugin_id":"other","settings":{}}),
        json!({"action":"design_default","character_id":"character"}),
        json!({"action":"install","zip_base64":"","url":null}),
        json!({"action":"install","zip_base64":"","expected_sha256":null}),
        json!({"action":"install","package":{}}),
    ] {
        assert!(
            serde_json::from_value::<Write>(write(body.clone())).is_err(),
            "{body}"
        );
    }
}

#[test]
fn forwarded_installs_and_imports_omit_absent_fields_rejected_by_deployed_readers() {
    for body in [
        json!({"action":"install","url":"https://example.org/plugin.zip"}),
        json!({"action":"install","zip_base64":"a"}),
        json!({"action":"sticker_import","plugin_id":"characters","source_id":"source","work_id":"work","catalogue_stamp":"a".repeat(64),"work_digest":"b".repeat(64),"pack_id":"pack","category":"category","name":"原图","tags":[],"expected_gallery_revision":1}),
    ] {
        let body = write(body);
        let parsed: Write = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), body);
    }
}
