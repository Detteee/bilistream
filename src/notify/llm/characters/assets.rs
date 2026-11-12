use std::sync::Arc;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio::time::{timeout_at, Instant};

use super::{associations, fingerprint, learning, memory, profiles, Association};
use crate::cluster::{membership, peer_call};
use crate::notify::{bot_profile, stickers};
use crate::storage::Store;

pub(crate) const MAX_READ_BYTES: usize = 6 * 1024 * 1024 - 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Handle {
    pub entry_id: String,
    pub revision: u64,
    pub sha256: String,
    pub audience: learning::Audience,
    pub characters: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct Pin {
    pub entry_id: String,
    pub revision: u64,
    pub sha256: String,
    pub audience: learning::Audience,
    pub characters: Vec<String>,
}

pub(crate) fn pins(store: &Store) -> Result<Vec<Pin>, learning::Error> {
    Ok(associations(store)?
        .into_iter()
        .filter_map(|(entry, association)| {
            let Association::Asset {
                sha256,
                depicted,
                reference: true,
                ..
            } = association
            else {
                return None;
            };
            (entry.value.status == learning::Status::UserConfirmed).then(|| Pin {
                entry_id: entry.id,
                revision: entry.revision,
                sha256,
                audience: entry.value.audience,
                characters: depicted
                    .into_iter()
                    .map(|depiction| depiction.character_id)
                    .collect(),
            })
        })
        .collect())
}

#[derive(Clone)]
pub(crate) struct Availability {
    file: String,
    state: Option<(u64, Option<std::time::SystemTime>)>,
}

impl Availability {
    fn state(store: &Store, file: &str) -> Option<(u64, Option<std::time::SystemTime>)> {
        std::fs::symlink_metadata(store.data_dir().join("stickers").join(file))
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| (metadata.len(), metadata.modified().ok()))
    }

    pub(crate) fn is_current(&self, store: &Store) -> bool {
        Self::state(store, &self.file) == self.state
    }
}

pub(crate) fn availability(store: &Store, handle: &Handle) -> Option<Availability> {
    let item = eligible_item(store, &handle.sha256, &handle.audience)?;
    Some(Availability {
        state: Availability::state(store, &item.file),
        file: item.file,
    })
}

pub(super) fn handle(entry: &learning::Entry, association: &Association) -> Option<Handle> {
    let Association::Asset {
        sha256,
        depicted,
        reference: true,
        ..
    } = association
    else {
        return None;
    };
    (entry.value.status == learning::Status::UserConfirmed).then(|| Handle {
        entry_id: entry.id.clone(),
        revision: entry.revision,
        sha256: sha256.clone(),
        audience: entry.value.audience.clone(),
        characters: depicted
            .iter()
            .map(|depiction| depiction.character_id.clone())
            .collect(),
    })
}

fn local_id(audience: &learning::Audience) -> Option<u32> {
    match audience {
        learning::Audience::Community {
            domain: learning::Domain::QqGroup { local_id, .. },
        } => Some(*local_id),
        _ => None,
    }
}

pub(super) fn eligible_item(
    store: &Store,
    hash: &str,
    audience: &learning::Audience,
) -> Option<stickers::Item> {
    stickers::library(store)
        .ok()?
        .items
        .into_iter()
        .find(|item| item_eligible(store, item, hash, audience) && stickers::plugin::visible(store, item))
}

fn item_eligible(
    store: &Store,
    item: &stickers::Item,
    hash: &str,
    audience: &learning::Audience,
) -> bool {
    let group = local_id(audience);
    item.sha256 == hash
        && item
            .understanding
            .as_ref()
            .is_none_or(|meaning| Some(meaning.local_id) == group)
        && stickers::generated::visible(store, item.generated.as_ref(), group)
        && item.bytes <= MAX_READ_BYTES as u64
}

pub(crate) fn pin_present(store: &Store, library: &stickers::Library, pin: &Pin) -> bool {
    library
        .items
        .iter()
        .any(|item| item_eligible(store, item, &pin.sha256, &pin.audience))
}

pub(super) fn association_available(
    store: &Store,
    association: &Association,
    audience: &learning::Audience,
) -> bool {
    match association {
        Association::Asset {
            sha256,
            reference: true,
            ..
        } => {
            if let Some(item) = eligible_item(store, sha256, audience) {
                stickers::read(store, &item.file).is_some()
            } else {
                profiles::names_snapshot(store).is_ok_and(|names| {
                    names
                        .items
                        .iter()
                        .any(|name| name.reference_hashes.contains(sha256))
                })
            }
        }
        _ => true,
    }
}

pub(crate) fn authorized(store: &Store, handle: &Handle) -> Result<(), learning::Error> {
    if handle.entry_id.len() > 128
        || handle.revision == 0
        || handle.sha256.len() != 64
        || handle.characters.is_empty()
        || handle.characters.len() > 4
    {
        return Err(learning::Error::Invalid("character_reference"));
    }
    let entry = learning::entry(store, &handle.entry_id)?;
    let association: Association = serde_json::from_str(&entry.value.text)
        .map_err(|_| learning::Error::Invalid("character_reference"))?;
    if !association.valid() {
        return Err(learning::Error::Invalid("character_reference"));
    }
    let current = self::handle(&entry, &association).ok_or(learning::Error::Revoked)?;
    if entry.value.kind != learning::Kind::CharacterAssociation
        || current.revision != handle.revision
        || current.sha256 != handle.sha256
        || current.audience != handle.audience
        || current.characters != handle.characters
    {
        return Err(learning::Error::Revoked);
    }
    crate::notify::assistant_plugins::reference_stamp(store, handle)?;
    if let learning::Audience::Community { domain } = &handle.audience {
        let scope = match domain {
            learning::Domain::QqGroup { local_id, .. } => memory::Scope::Group(*local_id),
            learning::Domain::BiliRoom { room_id } => memory::Scope::Bilibili(*room_id),
        };
        if super::audience(store, scope).as_ref() != Some(&handle.audience) {
            return Err(learning::Error::Revoked);
        }
    }
    let at = crate::storage::now();
    if entry.value.valid_from.is_some_and(|start| start > at)
        || entry.value.expires_at.is_some_and(|end| end <= at)
    {
        return Err(learning::Error::Revoked);
    }
    let mut qualified = vec![entry];
    learning::filter_current_sources(store, &mut qualified, at)?;
    if qualified.is_empty() {
        return Err(learning::Error::Revoked);
    }
    for id in &handle.characters {
        if !profiles::lookup(store, id)?.is_some_and(|record| record.usable) {
            return Err(learning::Error::Revoked);
        }
    }
    Ok(())
}

pub(crate) fn read_local(
    store: &Store,
    handle: &Handle,
) -> Result<(Vec<u8>, &'static str), learning::Error> {
    authorized(store, handle)?;
    let item =
        eligible_item(store, &handle.sha256, &handle.audience).ok_or(learning::Error::NotFound)?;
    let (bytes, content_type) =
        stickers::read(store, &item.file).ok_or(learning::Error::NotFound)?;
    if bytes.len() > MAX_READ_BYTES || fingerprint(&bytes) != handle.sha256 {
        return Err(learning::Error::Invalid("character_reference_bytes"));
    }
    authorized(store, handle)?;
    Ok((bytes, content_type))
}

fn writer(store: &Store) -> Option<(String, bool)> {
    let Some(document) = store.read("config.json").ok()? else {
        return Some(("local".into(), true));
    };
    let config: crate::config::Config = serde_json::from_value(document.value).ok()?;
    if !config.cluster.enabled {
        return Some((config.cluster.node_id, true));
    }
    if membership::execution_hold(store).ok()?.is_some() {
        return None;
    }
    let name = crate::notify::status_view()["openid_writer"]["node_id"]
        .as_str()?
        .to_string();
    let local = name == config.cluster.node_id;
    Some((name, local))
}

pub(crate) async fn read_current(
    store: &Arc<Store>,
    handle: &Handle,
    deadline: Instant,
    current: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<u8>> {
    if !current() || authorized(store, handle).is_err() || Instant::now() >= deadline {
        return None;
    }
    let (target, local) = writer(store)?;
    if local {
        let owned = Arc::clone(store);
        let captured = handle.clone();
        let bytes = timeout_at(
            deadline,
            tokio::task::spawn_blocking(move || read_local(&owned, &captured)),
        )
        .await
        .ok()?
        .ok()?
        .ok()?
        .0;
        return (current()
            && writer(store) == Some((target, true))
            && authorized(store, handle).is_ok())
        .then_some(bytes);
    }
    if bot_profile::published_schema(store).ok()? < bot_profile::ROUTE_GROUP_SCHEMA {
        return None;
    }
    let membership = membership::Membership::new(Arc::clone(store));
    let trust = membership::trust_snapshot(store).ok()?;
    let client = peer_call::peer_client().ok()?;
    let body = serde_json::to_vec(&serde_json::json!({
        "binding":null,"operation":"character_reference_read","payload":handle,
    }))
    .ok()?;
    let response = peer_call::send_ordinary_with(
        &membership,
        &client,
        &target,
        peer_call::routes::NOTIFY_SHARED,
        body,
        deadline
            .saturating_duration_since(Instant::now())
            .min(std::time::Duration::from_secs(15)),
    )
    .await
    .ok()?;
    if response.status != 200
        || !current()
        || writer(store) != Some((target.clone(), false))
        || membership::trust_snapshot(store)
            .ok()
            .is_none_or(|current| {
                current.revisions != trust.revisions || current.cluster_id != trust.cluster_id
            })
        || authorized(store, handle).is_err()
    {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    if value["success"] != true
        || value["shared_edit"]["writer"] != target
        || value["data"]["sha256"] != handle.sha256
        || value["data"]["revision"] != handle.revision
    {
        return None;
    }
    let encoded = value["data"]["base64"].as_str()?;
    if encoded.len() > MAX_READ_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    (bytes.len() <= MAX_READ_BYTES && fingerprint(&bytes) == handle.sha256 && current())
        .then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::llm::characters::{self, Depiction, Snapshot};
    use crate::notify::test_support::TestStore;

    fn png(color: [u8; 4]) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
            12,
            12,
            ::image::Rgba(color),
        ))
        .write_to(&mut bytes, ::image::ImageFormat::Png)
        .unwrap();
        bytes.into_inner()
    }

    fn association(hash: &str, reference: bool) -> Association {
        Association::Asset {
            sha256: hash.into(),
            depicted: vec![Depiction {
                character_id: "gemini.cat".into(),
                region: "中央".into(),
                role: "设计图".into(),
            }],
            variant: "管理员上传三视图".into(),
            source: "自备素材；作者待补充".into(),
            reference,
        }
    }

    #[tokio::test]
    async fn uploaded_reference_is_not_sendable_and_actual_pixels_require_current_association() {
        crate::install_crypto_provider();
        let fixture = TestStore::new("reference-upload-separation");
        bot_profile::activate_reference_assets(&fixture.1, Arc::new(|| true)).unwrap();
        let lifecycle = bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
        let operation_key = |id: &str| learning::OperationKey {
            epoch: lifecycle.operation_epoch,
            id: id.into(),
        };
        bot_profile::initialize_characters(
            &fixture.1,
            &operation_key("local_reference_initialize"),
            &|| true,
        )
        .unwrap();
        let mut record = profiles::lookup(&fixture.1, "gemini.cat").unwrap().unwrap();
        record.profile.variants.clear();
        profiles::save_guarded(
            &fixture.1,
            &profiles::SaveRequest {
                profile: record.profile,
                expected_revision: record.revision,
                operation: operation_key("local_reference_profile"),
                enabled: true,
                impact_hash: None,
            },
            &|| true,
        )
        .unwrap();
        let bytes = png([0, 20, 250, 255]);
        let operation = format!("r{}", fingerprint(&bytes));
        let original_rules = stickers::library(&fixture.1).unwrap().rules;
        let item = stickers::references::add(&fixture.1, &operation, "角色参考", &bytes, &|| true)
            .unwrap();
        let revision = stickers::library(&fixture.1).unwrap().revision;
        let repeated =
            stickers::references::add(&fixture.1, &operation, "重复上传", &bytes, &|| true)
                .unwrap();
        assert_eq!(repeated, item);
        assert_eq!(stickers::library(&fixture.1).unwrap().revision, revision);
        assert_eq!(stickers::library(&fixture.1).unwrap().rules, original_rules);
        assert!(stickers::catalog(&fixture.1, None).keys.is_empty());
        assert!(stickers::by_name(&fixture.1, "角色参考").is_none());
        let receipt = characters::save_managed_guarded(
            &fixture.1,
            association(&item.sha256, true),
            learning::Audience::Global,
            0,
            &operation_key("reference_assoc"),
            true,
            &|| true,
        )
        .unwrap();
        let learning::OperationResult::Entries { entries } = receipt.result else {
            panic!("reference association save must return the committed entry");
        };
        assert_eq!(entries.len(), 1);
        let entry = learning::entry(&fixture.1, &entries[0].id).unwrap();
        let snapshot = Snapshot::capture(&fixture.1, memory::Scope::Direct, "哈基米角色").unwrap();
        let plan = snapshot.plan(&fixture.1, "different-image").unwrap();
        assert_eq!(plan.references.len(), 1);
        assert!(matches!(
            plan.references[0],
            characters::Reference::Shared { .. }
        ));
        let inventory = snapshot.generation_references(&fixture.1).unwrap();
        let handle = match &inventory
            .references
            .iter()
            .find(|reference| reference.character_id == "gemini.cat")
            .unwrap()
            .source
        {
            super::super::generation_refs::Source::Shared { handle } => handle.clone(),
            _ => panic!("uploaded reference must use exact association handle"),
        };
        assert_eq!(read_local(&fixture.1, &handle).unwrap().0, bytes);
        assert_eq!(
            read_current(
                &fixture.1,
                &handle,
                Instant::now() + std::time::Duration::from_secs(5),
                &|| true
            )
            .await
            .unwrap(),
            bytes
        );
        let input = super::super::super::picture::prepare(&png([250, 0, 0, 255])).unwrap();
        let visual = characters::prepare_references(
            &reqwest::Client::new(),
            &fixture.1,
            &plan,
            input,
            1,
            Instant::now() + std::time::Duration::from_secs(5),
        )
        .await;
        assert!(visual.references.contains(&"gemini.cat".into()));
        let pixels = base64::engine::general_purpose::STANDARD
            .decode(visual.image.base64)
            .unwrap();
        let decoded = crate::notify::media::decode_rgba(&pixels).unwrap();
        assert!(decoded.get_pixel(500, 500)[0] > 240);
        assert!(decoded.get_pixel(1504, 500)[2] > 240);
        assert!(stickers::delete_pack(&fixture.1, stickers::LOCAL_PACK).is_err());
        assert_eq!(pins(&fixture.1).unwrap()[0].entry_id, entry.id);

        characters::save_managed_guarded(
            &fixture.1,
            association(&item.sha256, true),
            learning::Audience::Global,
            entry.revision,
            &operation_key("disable_reference"),
            false,
            &|| true,
        )
        .unwrap();
        assert!(!snapshot.is_current(&fixture.1));
        assert!(read_local(&fixture.1, &handle).is_err());
        assert!(read_current(
            &fixture.1,
            &handle,
            Instant::now() + std::time::Duration::from_secs(5),
            &|| true
        )
        .await
        .is_none());
        assert!(stickers::read(&fixture.1, &item.file).is_some());
        stickers::delete_pack(&fixture.1, stickers::LOCAL_PACK).unwrap();
        assert!(stickers::read(&fixture.1, &item.file).is_none());
    }

    #[test]
    fn reference_permission_hash_scope_and_old_reader_fences_are_explicit() {
        let fixture = TestStore::new("reference-identity-guards");
        let bytes = png([40, 70, 120, 255]);
        let ordinary = stickers::add(&fixture.1, "普通表情", &bytes).unwrap();
        let disabled = association(&ordinary.sha256, false);
        let entry = characters::save(
            &fixture.1,
            disabled,
            learning::Audience::Global,
            0,
            "not_a_reference",
            true,
        )
        .unwrap();
        let snapshot = Snapshot::capture(&fixture.1, memory::Scope::Direct, "哈基米角色").unwrap();
        assert!(snapshot
            .plan(&fixture.1, &ordinary.sha256)
            .unwrap()
            .exact
            .is_none());
        characters::save(
            &fixture.1,
            association(&ordinary.sha256, true),
            learning::Audience::Global,
            entry.revision,
            "allow_reference",
            true,
        )
        .unwrap();
        let current = learning::entry(&fixture.1, &entry.id).unwrap();
        let mut handle = handle(&current, &association(&ordinary.sha256, true)).unwrap();
        assert!(read_local(&fixture.1, &handle).is_ok());
        handle.revision += 1;
        assert!(read_local(&fixture.1, &handle).is_err());
        handle.revision -= 1;
        handle.characters = vec!["deepseek.whale".into()];
        assert!(read_local(&fixture.1, &handle).is_err());
        handle.characters = vec!["gemini.cat".into()];
        handle.audience = learning::Audience::Community {
            domain: learning::Domain::BiliRoom { room_id: 123 },
        };
        assert!(read_local(&fixture.1, &handle).is_err());
        let wrong = format!("r{}", "0".repeat(64));
        assert!(
            stickers::references::add(&fixture.1, &wrong, "错误摘要", &bytes, &|| true).is_err()
        );
        let operation = format!("r{}", fingerprint(&bytes));
        assert!(
            stickers::references::add(&fixture.1, &operation, "取消上传", &bytes, &|| false)
                .is_err()
        );
        let reference =
            stickers::references::add(&fixture.1, &operation, "上传参考", &bytes, &|| true)
                .unwrap();
        let path = fixture.1.data_dir().join("stickers.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(manifest["version"], 5);
        manifest["version"] = serde_json::json!(4);
        crate::config::write_file_atomic(&path, &serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(stickers::library(&fixture.1).is_err());
        manifest["version"] = serde_json::json!(5);
        crate::config::write_file_atomic(&path, &serde_json::to_vec(&manifest).unwrap()).unwrap();
        let snapshot = Snapshot::capture(&fixture.1, memory::Scope::Direct, "哈基米角色").unwrap();
        snapshot.plan(&fixture.1, "different-image").unwrap();
        std::fs::remove_file(fixture.1.data_dir().join("stickers").join(reference.file)).unwrap();
        assert!(!snapshot.is_current(&fixture.1));
    }

    #[test]
    fn only_adopted_reference_files_affect_an_in_flight_snapshot() {
        let fixture = TestStore::new("reference-availability-scope");
        let reference_bytes = png([20, 30, 40, 255]);
        let reference = stickers::references::add(
            &fixture.1,
            &format!("r{}", fingerprint(&reference_bytes)),
            "选中参考",
            &reference_bytes,
            &|| true,
        )
        .unwrap();
        let unused_bytes = png([60, 70, 80, 255]);
        let unused = stickers::references::add(
            &fixture.1,
            &format!("r{}", fingerprint(&unused_bytes)),
            "其他参考",
            &unused_bytes,
            &|| true,
        )
        .unwrap();
        characters::save(
            &fixture.1,
            association(&reference.sha256, true),
            learning::Audience::Global,
            0,
            "selected_reference",
            true,
        )
        .unwrap();
        let snapshot = Snapshot::capture(&fixture.1, memory::Scope::Direct, "哈基米角色").unwrap();
        snapshot.plan(&fixture.1, "different-image").unwrap();
        std::fs::remove_file(fixture.1.data_dir().join("stickers").join(unused.file)).unwrap();
        assert!(snapshot.is_current(&fixture.1));
        std::fs::remove_file(fixture.1.data_dir().join("stickers").join(reference.file)).unwrap();
        assert!(!snapshot.is_current(&fixture.1));
    }

    #[test]
    fn generated_group_assets_cannot_be_associated_in_another_scope() {
        let fixture = TestStore::new("reference-generated-scope");
        let mut config = crate::notify::config::NotifyConfig::default();
        config.qq.app_id = "reference-generated-app".into();
        crate::notify::store::save_config(&fixture.1, &config, None).unwrap();
        fixture
            .1
            .write(
                crate::notify::groups::GROUPS_RECORD,
                serde_json::json!({"groups":[
                    {"local_id":1,"openid":"group-one","present":true,"assistant":true},
                    {"local_id":2,"openid":"group-two","present":true,"assistant":true}
                ]}),
            )
            .unwrap();
        stickers::set_rules(
            &fixture.1,
            stickers::Rules {
                default_packs: vec![stickers::LOCAL_PACK.into()],
                groups: Default::default(),
            },
        )
        .unwrap();
        let binding = stickers::generated::binding(&fixture.1, 1).unwrap();
        let operation = stickers::generated::operation_id(1, &binding, "source-message");
        stickers::generated::reserve(
            &fixture.1,
            stickers::generated::Reservation {
                operation_id: operation.clone(),
                local_id: 1,
                group_binding: binding,
                request_digest: "a".repeat(64),
                model: "image-model".into(),
                provider_id: "relay".into(),
            },
            3,
            crate::storage::now(),
            &|| true,
        )
        .unwrap();
        stickers::generated::dispatch(&fixture.1, &operation, &"b".repeat(64), Vec::new(), &|| {
            true
        })
        .unwrap();
        let bytes = png([90, 100, 110, 255]);
        stickers::generated::complete(&fixture.1, &operation, "本群生成图", &bytes, &|| true)
            .unwrap();
        stickers::generated::sent(
            &fixture.1,
            &operation,
            &["accepted-message".into()],
            &|| true,
        )
        .unwrap();
        stickers::generated::adopt(&fixture.1, 1, &["accepted-message".into()], &|| true).unwrap();
        assert_eq!(
            characters::selected_items(&fixture.1, memory::Scope::Group(1)).len(),
            1
        );
        assert!(characters::selected_items(&fixture.1, memory::Scope::Group(2)).is_empty());
        assert!(characters::selected_items(&fixture.1, memory::Scope::Direct).is_empty());
        assert!(characters::save(
            &fixture.1,
            association(&fingerprint(&bytes), false),
            learning::Audience::Global,
            0,
            "wrong_generated_scope",
            true
        )
        .is_err());
    }

    #[test]
    fn reference_pin_requires_remaining_membership_visible_to_original_audience() {
        let fixture = TestStore::new("reference-pin-membership-scope");
        let mut config = crate::notify::config::NotifyConfig {
            enabled: true,
            ..Default::default()
        };
        config.llm.enabled = true;
        config.qq.app_id = "reference-pin-app".into();
        crate::notify::store::save_config(&fixture.1, &config, None).unwrap();
        fixture
            .1
            .write(
                crate::notify::groups::GROUPS_RECORD,
                serde_json::json!({"groups":[
                    {"local_id":1,"openid":"group-one","present":true,"enabled":true,"assistant":true},
                    {"local_id":2,"openid":"group-two","present":true,"enabled":true,"assistant":true}
                ]}),
            )
            .unwrap();
        bot_profile::seed(&fixture.1).unwrap();
        let bytes = png([110, 130, 150, 255]);
        for local_id in [1, 2] {
            let binding = stickers::generated::binding(&fixture.1, local_id).unwrap();
            let operation = stickers::generated::operation_id(local_id, &binding, "same-pixels");
            stickers::generated::reserve(
                &fixture.1,
                stickers::generated::Reservation {
                    operation_id: operation.clone(),
                    local_id,
                    group_binding: binding,
                    request_digest: "a".repeat(64),
                    model: "fixture-model".into(),
                    provider_id: "fixture-provider".into(),
                },
                3,
                crate::storage::now(),
                &|| true,
            )
            .unwrap();
            stickers::generated::dispatch(
                &fixture.1,
                &operation,
                &"b".repeat(64),
                Vec::new(),
                &|| true,
            )
            .unwrap();
            stickers::generated::complete(&fixture.1, &operation, "同一图像", &bytes, &|| true)
                .unwrap();
            let handles = [format!("accepted-{local_id}")];
            stickers::generated::sent(&fixture.1, &operation, &handles, &|| true).unwrap();
            stickers::generated::adopt(&fixture.1, local_id, &handles, &|| true).unwrap();
        }
        let audience = super::super::audience(&fixture.1, memory::Scope::Group(1)).unwrap();
        let hash = fingerprint(&bytes);
        let saved = characters::save(
            &fixture.1,
            association(&hash, true),
            audience,
            0,
            "group_one_reference",
            true,
        )
        .unwrap();
        let handle = handle(&saved, &association(&hash, true)).unwrap();
        assert_eq!(read_local(&fixture.1, &handle).unwrap().0, bytes);
        let before = stickers::library(&fixture.1).unwrap();
        let group_one = before
            .items
            .iter()
            .find(|item| item.generated.as_ref().is_some_and(|scope| scope.local_id == 1))
            .unwrap();
        let group_two = before
            .items
            .iter()
            .find(|item| item.generated.as_ref().is_some_and(|scope| scope.local_id == 2))
            .unwrap();
        assert_eq!(group_one.sha256, group_two.sha256);
        let selected = [group_one.id.clone()];
        assert!(stickers::bulk_items(&fixture.1, stickers::LOCAL_PACK, &selected, None).is_err());
        assert_eq!(stickers::library(&fixture.1).unwrap().revision, before.revision);
        assert_eq!(read_local(&fixture.1, &handle).unwrap().0, bytes);
        let reference = stickers::references::add(
            &fixture.1,
            &format!("r{hash}"),
            "共享参考副本",
            &bytes,
            &|| true,
        )
        .unwrap();
        assert_eq!(
            stickers::bulk_items(&fixture.1, stickers::LOCAL_PACK, &selected, None).unwrap(),
            1
        );
        assert_eq!(read_local(&fixture.1, &handle).unwrap().0, bytes);
        assert!(stickers::bulk_items(
            &fixture.1,
            stickers::LOCAL_PACK,
            &[reference.id],
            None,
        )
        .is_err());
    }
}
