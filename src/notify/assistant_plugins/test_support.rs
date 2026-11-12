use std::sync::Arc;

use super::*;
use crate::notify::llm::{characters, knowledge};
use crate::notify::{bot_profile, store, test_support::TestStore};

pub(super) fn key(store: &Store, id: &str) -> learning::OperationKey {
    learning::OperationKey {
        epoch: learning::lifecycle_state(store)
            .unwrap()
            .unwrap()
            .operation_epoch,
        id: id.into(),
    }
}

pub(super) fn initialized(label: &str) -> TestStore {
    let fixture = TestStore::new(label);
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    let revision = store::load_config(&fixture.1).unwrap().1.unwrap_or(0);
    execute(
        &fixture.1,
        "plugin_initialize",
        0,
        Command::Initialize {
            expected_config_revision: revision,
        },
    );
    fixture
}

pub(super) fn initialized_with_characters(label: &str) -> TestStore {
    let fixture = initialized(label);
    initialize_characters(&fixture.1);
    fixture
}

fn initialize_characters(store: &Arc<Store>) {
    bot_profile::initialize_characters(store, &key(store, "characters_initialize"), &|| true)
        .unwrap();
}

pub(super) fn execute(
    store: &Arc<Store>,
    id: &str,
    revision: u64,
    command: Command,
) -> learning::OperationReceipt {
    execute_guarded(
        store,
        &WriteRequest {
            operation: key(store, id),
            expected_revision: revision,
            command,
        },
        &|| true,
    )
    .unwrap()
}

pub(super) fn plugin_package() -> package::InstallPackage {
    let profile = characters::profiles::Profile {
        id: "test.cat".into(),
        name: "测试猫娘".into(),
        aliases: vec!["测试喵".into()],
        context_aliases: vec![],
        description: "明确的测试角色".into(),
        sources: vec![characters::profiles::Source {
            id: "site".into(),
            url: "https://example.com/cat".into(),
            version: "1".into(),
        }],
        variants: vec![],
    };
    package::InstallPackage {
        manifest: package::PackageInfo {
            id: "test-characters".into(),
            name: "测试角色资料".into(),
            version: "1.0".into(),
            description: "可选择的测试角色".into(),
            author: "test".into(),
            homepage: "https://example.com/plugin".into(),
            minimum_reader: 7,
        },
        source: source::SourceDescriptor {
            id: "test-source".into(),
            kind: "bluedafeiyu_archive_v1".into(),
            base_url: "https://xn--pssy23gqgbz2d718b.com/".into(),
            catalogue_url: "https://xn--pssy23gqgbz2d718b.com/archive-data.json".into(),
            allowed_media_origins: vec!["https://xn--pssy23gqgbz2d718b.com/".into()],
            character_mappings: vec![source::CharacterMapping {
                source_character_id: "gemini".into(),
                character_id: profile.id.clone(),
                work_slugs: vec![],
            }],
        },
        profiles: vec![profile],
        digest: "a".repeat(64),
    }
}

pub(super) fn install_character(store: &Arc<Store>) {
    initialize_characters(store);
    execute(
        store,
        "source_install",
        registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(plugin_package()),
        },
    );
    execute(
        store,
        "character_adopt",
        1,
        Command::AdoptCharacters {
            plugin_id: "test-characters".into(),
            characters: vec![CharacterAdoption {
                character_id: "test.cat".into(),
                expected_revision: 0,
                adopt_existing: false,
                enabled: true,
                profile: None,
            }],
        },
    );
}

pub(super) fn design_fixture(
    id: &str,
    character_id: &str,
    description: &str,
    plugin_id: Option<&str>,
) -> CharacterDesign {
    CharacterDesign {
        id: id.into(),
        character_id: character_id.into(),
        name: format!("版本 {id}"),
        description: description.into(),
        provenance: "user_supplied".into(),
        revision: 0,
        generation: 0,
        updated_at: 0,
        plugin_id: plugin_id.map(str::to_owned),
        enabled: true,
        deleted: false,
        reference_bindings: Vec::new(),
    }
}

pub(super) fn saved_design(store: &Store, id: &str) -> CharacterDesign {
    serde_json::from_value(read(store, &Query::Design { id: id.into() }).unwrap()["design"].clone())
        .unwrap()
}

pub(crate) fn impact(store: &Store, id: &str) -> Result<serde_json::Value, learning::Error> {
    let database = knowledge::open(store)?;
    let conn = database.unchecked_transaction()?;
    super::operations::uninstall::impact_in(store, &conn, id)
}

pub(super) fn transfer(source: &Store, destination: &Store) -> std::io::Result<bool> {
    let receipt = knowledge::replication::receipt(source)?;
    knowledge::replication::begin(destination, &receipt)?;
    let mut cursor = None;
    loop {
        let page = knowledge::replication::manifest(source, &receipt, cursor.as_deref())?;
        for id in knowledge::replication::stage_manifest(destination, &page)? {
            let body = knowledge::replication::body(source, &receipt, &id)?;
            knowledge::replication::stage_body(destination, &body)?;
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    knowledge::replication::apply(destination, &receipt)
}

pub(super) fn design(id: &str, plugin_id: Option<&str>) -> CharacterDesign {
    design_fixture(
        id,
        "test.cat",
        "角色自身右眼粉红、左眼金色；正面观者左右相反。",
        plugin_id,
    )
}

pub(super) fn artwork_fixture(store: &Arc<Store>, count: usize) -> Vec<AdoptedArtwork> {
    let descriptor = plugin_package().source;
    let raw = serde_json::json!({
        "characters":[{"id":"gemini","name":"Gemini娘"}],
        "types":[{"id":"meme","name":"梗图"}],"topics":[],
        "works":(0..count).map(|index| serde_json::json!({
            "id":format!("selected-{index}"),"slug":format!("selected-{index}"),
            "n":format!("第{index}件作品"),"d":"保持完整的来源说明", "cid":"gemini","cids":["gemini"],"k":["meme"],
            "tg":["星空"],"sa":"原作者","a":"投稿者","rights":{"type":"unknown","creator":"原作者"},
            "lk":"unknown","ls":"未注明授权","ln":"授权按来源核对", "i":format!("/previews/{index}.webp"),
            "l":format!("/large/{index}.webp"),"o":format!("/original/{index}.png"),
            "f":"PNG","bytes":300,"w":12,"h":12,"at":index,
        })).collect::<Vec<_>>()
    });
    let stamp =
        source::cache_fixture(store, &descriptor, &serde_json::to_vec(&raw).unwrap()).unwrap();
    (0..count)
        .map(|index| {
            let work =
                source::cached_detail(store, &descriptor, &format!("selected-{index}"), &stamp)
                    .unwrap()
                    .work;
            AdoptedArtwork {
                id: artwork_id(&descriptor.id, &work.id),
                source_id: descriptor.id.clone(),
                work_id: work.id,
                slug: work.slug,
                catalogue_stamp: stamp.clone(),
                content_digest: work.work_digest,
                revision: 0,
                generation: 0,
                updated_at: 0,
                plugin_id: Some("test-characters".into()),
                enabled: true,
                deleted: false,
                roles: vec![ArtworkRole {
                    character_id: "test.cat".into(),
                    variant: String::new(),
                }],
                name: work.title,
                description: work.description,
                types: work.types,
                tags: work.tags,
                author: work.author,
                submission_credit: work.submission_credit,
                rights: work.rights,
                work_url: work.work_url,
                original_source_url: work.source_url.unwrap_or_default(),
                preview_url: work.preview_url,
                original_url: work.original_url,
                license: work.license_kind,
                license_note: work.license_note,
                reference: None,
                reference_owned: false,
            }
        })
        .collect()
}

pub(super) fn saved_artwork(store: &Store, id: &str) -> AdoptedArtwork {
    serde_json::from_value(
        read(store, &Query::Artwork { id: id.into() }).unwrap()["artwork"].clone(),
    )
    .unwrap()
}

pub(super) fn set_plugin_enabled(store: &Arc<Store>, operation: &str, enabled: bool) {
    let plugin = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    let preview = impact(store, &plugin.id).unwrap();
    execute(
        store,
        operation,
        plugin.revision,
        Command::Toggle {
            plugin_id: plugin.id,
            enabled,
            impact_hash: Some(preview["impact_hash"].as_str().unwrap().into()),
        },
    );
}
