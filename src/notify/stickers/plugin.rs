use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::*;
use crate::notify::assistant_operations as operations;
use crate::notify::assistant_plugins::{self as plugins, PluginRecord};
use crate::notify::llm::knowledge;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportIdentity {
    pub plugin_id: String,
    pub plugin_generation: u64,
    pub artwork_id: String,
    pub source_id: String,
    pub work_id: String,
    pub content_digest: String,
    pub pack_id: String,
    pub category: String,
    pub name: String,
    pub tags: Vec<String>,
    pub sha256: String,
}

impl ImportIdentity {
    pub(crate) fn valid(&self) -> bool {
        identifier(&self.plugin_id)
            && self.plugin_generation > 0
            && identifier(&self.artwork_id)
            && identifier(&self.source_id)
            && identifier(&self.work_id)
            && hash_valid(&self.content_digest)
            && hash_valid(&self.sha256)
            && protocol::validate_id(&self.pack_id, false).is_ok()
            && protocol::validate_id(&self.category, true).is_ok()
            && check_text(&self.name, MAX_LABEL_CHARS, "图片名字需要 1–64 个字")
                .is_ok_and(|name| name == self.name)
            && check_tags(&self.tags).is_ok_and(|tags| tags == self.tags)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Membership {
    pub identity: ImportIdentity,
    pub operation: operations::OperationKey,
    pub request_digest: String,
    pub artwork_generation: u64,
    pub ready: bool,
}

impl Membership {
    pub(super) fn valid(&self) -> bool {
        self.identity.valid()
            && self.operation.epoch > 0
            && identifier(&self.operation.id)
            && hash_valid(&self.request_digest)
            && self.artwork_generation > 0
    }

    pub(super) fn valid_for(&self, item: &Item) -> bool {
        self.valid()
            && item.id == operation_id(&self.operation)
            && item.sha256 == self.identity.sha256
    }
}

pub(crate) struct ImportRequest {
    pub identity: ImportIdentity,
    pub operation: operations::OperationKey,
    pub request_digest: String,
    pub artwork_generation: u64,
    pub expected_gallery_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    artwork_revision: u64,
    artwork_generation: u64,
    plugin_generation: u64,
}

#[derive(Default, Serialize)]
pub(crate) struct ReconcileResult {
    pub detached: usize,
    pub deleted: usize,
    pub pending: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct DeleteDependency {
    pub entry_id: String,
    pub revision: u64,
    pub sha256: String,
    pub characters: Vec<String>,
    pub artwork_ids: Vec<String>,
    pub independent_copy: bool,
}

pub(crate) fn delete_impact(
    store: &Store,
    plugin_id: &str,
) -> Result<Vec<DeleteDependency>, Error> {
    let library = library(store)?;
    let pins = crate::notify::llm::characters::assets::pins(store)
        .map_err(|_| invalid("角色引用暂不可核对，请稍后重试"))?;
    let mut outside = library.clone();
    outside.items.retain(|item| {
        item.plugin_owner
            .as_ref()
            .is_none_or(|owner| owner.identity.plugin_id != plugin_id)
    });
    let mut result = Vec::new();
    for pin in pins {
        let mut artwork_ids = std::collections::BTreeSet::new();
        for item in &library.items {
            if item.sha256 != pin.sha256 {
                continue;
            }
            let Some(owner) = item
                .plugin_owner
                .as_ref()
                .filter(|owner| owner.identity.plugin_id == plugin_id)
            else {
                continue;
            };
            let single = Library {
                items: vec![item.clone()],
                ..Library::default()
            };
            if crate::notify::llm::characters::assets::pin_present(store, &single, &pin) {
                artwork_ids.insert(owner.identity.artwork_id.clone());
            }
        }
        if !artwork_ids.is_empty() {
            let independent_copy =
                crate::notify::llm::characters::assets::pin_present(store, &outside, &pin);
            result.push(DeleteDependency {
                entry_id: pin.entry_id,
                revision: pin.revision,
                sha256: pin.sha256,
                characters: pin.characters,
                artwork_ids: artwork_ids.into_iter().collect(),
                independent_copy,
            });
        }
    }
    result.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
    Ok(result)
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn hash_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn operation_id(operation: &operations::OperationKey) -> String {
    format!("plugin_{}", operations::hash_json(operation))
}

fn receipt_matches(receipt: &operations::OperationReceipt, owner: &Membership) -> bool {
    receipt.operation_kind == "plugin_write"
        && receipt.request_digest == owner.request_digest
        && matches!(&receipt.result, operations::OperationResult::PluginChanged { plugin_id, import: Some(import), .. }
            if plugin_id == &owner.identity.plugin_id && import.identity == owner.identity
                && import.artwork_generation == owner.artwork_generation)
}

fn artwork(store: &Store, owner: &Membership) -> Option<plugins::AdoptedArtwork> {
    let conn = knowledge::read(store).ok()?;
    let PluginRecord::Artwork(artwork) =
        plugins::record_in(&conn, &plugins::artwork_key(&owner.identity.artwork_id)).ok()??
    else {
        return None;
    };
    (artwork.id == owner.identity.artwork_id
        && artwork.source_id == owner.identity.source_id
        && artwork.work_id == owner.identity.work_id
        && artwork.content_digest == owner.identity.content_digest)
        .then_some(*artwork)
}

pub(super) fn snapshot(store: &Store, item: &Item) -> Option<Snapshot> {
    let owner = item.plugin_owner.as_ref()?;
    if !owner.ready || owner.identity.sha256 != item.sha256 {
        return None;
    }
    let artwork = artwork(store, owner)?;
    if artwork.deleted
        || !artwork.enabled
        || artwork.plugin_id.as_deref() != Some(&owner.identity.plugin_id)
    {
        return None;
    }
    let registry = plugins::registry(store).ok()??;
    let plugin = registry.plugins.get(&owner.identity.plugin_id)?;
    if !plugins::plugin_current(store, &plugin.id, plugin.generation) {
        return None;
    }
    Some(Snapshot {
        artwork_revision: artwork.revision,
        artwork_generation: artwork.generation,
        plugin_generation: plugin.generation,
    })
}

pub(crate) fn visible(store: &Store, item: &Item) -> bool {
    item.plugin_owner.is_none() || snapshot(store, item).is_some()
}

pub(crate) fn status(
    store: &Store,
    operation: &operations::OperationKey,
) -> Result<Option<Item>, Error> {
    let id = operation_id(operation);
    Ok(library(store)?.items.into_iter().find(|item| {
        item.id == id
            && item
                .plugin_owner
                .as_ref()
                .is_some_and(|owner| owner.operation == *operation)
    }))
}

pub(crate) fn cancel_staged(
    store: &Store,
    operation: &operations::OperationKey,
    expected_gallery_revision: u64,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = knowledge::replication::publication(store)?;
    if !current()
        || !knowledge::read(store).is_ok_and(|conn| {
            crate::notify::assistant_operations::epoch_in(&conn)
                .is_ok_and(|epoch| epoch == operation.epoch)
        })
        || !matches!(
            operations::operation_receipt(store, operation),
            Err(crate::notify::assistant_error::Error::NotFound)
        )
    {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    if old.revision != expected_gallery_revision {
        return Err(Error::RevisionConflict);
    }
    let id = operation_id(operation);
    let Some(item) = old.items.iter().find(|item| item.id == id) else {
        return Ok(());
    };
    if !item
        .plugin_owner
        .as_ref()
        .is_some_and(|owner| owner.operation == *operation && !owner.ready)
    {
        return Err(Error::Conflict);
    }
    let mut next = old.clone();
    next.items.retain(|item| item.id != id);
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_locked(store, &old, &mut next, &[])
}

pub(crate) fn stage(
    store: &Store,
    request: &ImportRequest,
    bytes: &[u8],
    current: &dyn Fn() -> bool,
) -> Result<Item, Error> {
    let owner = Membership {
        identity: request.identity.clone(),
        operation: request.operation.clone(),
        request_digest: request.request_digest.clone(),
        artwork_generation: request.artwork_generation,
        ready: false,
    };
    if !owner.valid() {
        return Err(invalid("插件图片导入标识无效"));
    }
    let asset = image_asset(bytes)?;
    if asset.sha256 != owner.identity.sha256 {
        return Err(invalid("插件原图摘要不匹配"));
    }
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = knowledge::replication::publication(store)?;
    if !current()
        || !plugins::plugin_current(
            store,
            &owner.identity.plugin_id,
            owner.identity.plugin_generation,
        )
    {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    let id = operation_id(&request.operation);
    if let Some(item) = old.items.iter().find(|item| item.id == id) {
        let mut expected = owner.clone();
        expected.ready = item.plugin_owner.as_ref().is_some_and(|owner| owner.ready);
        if item.plugin_owner.as_ref() != Some(&expected) || item.sha256 != asset.sha256 {
            return Err(Error::Conflict);
        }
        read_asset(store, &Asset::from(item)).ok_or(Error::Corrupt)?;
        return Ok(item.clone());
    }
    if old.revision != request.expected_gallery_revision {
        return Err(Error::RevisionConflict);
    }
    if !old.packs.iter().any(|pack| {
        pack.manifest.id == owner.identity.pack_id
            && pack
                .manifest
                .categories
                .contains_key(&owner.identity.category)
    }) {
        return Err(Error::NotFound);
    }
    let mut next = old.clone();
    let item = Item {
        id,
        name: owner.identity.name.clone(),
        file: asset.file.clone(),
        bytes: asset.bytes,
        sha256: asset.sha256.clone(),
        at: now(),
        tags: owner.identity.tags.clone(),
        pack_id: owner.identity.pack_id.clone(),
        category: owner.identity.category.clone(),
        understanding: None,
        generated: None,
        reference_only: false,
        disabled: false,
        state_revision: 0,
        plugin_owner: Some(owner),
        source_url: None,
    };
    next.items.push(item.clone());
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_iter_locked(store, &old, &mut next, [Ok((&asset, bytes))])?;
    Ok(item)
}

pub(crate) fn promote(
    store: &Store,
    operation: &operations::OperationKey,
    current: &dyn Fn() -> bool,
) -> Result<Item, Error> {
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = knowledge::replication::publication(store)?;
    if !current() {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    let mut next = old.clone();
    let item = next
        .items
        .iter_mut()
        .find(|item| item.id == operation_id(operation))
        .ok_or(Error::NotFound)?;
    let owner = item.plugin_owner.as_ref().ok_or(Error::Conflict)?;
    if owner.operation != *operation {
        return Err(Error::Conflict);
    }
    if owner.ready {
        read_asset(store, &Asset::from(&*item)).ok_or(Error::Corrupt)?;
        return Ok(item.clone());
    }
    let receipt =
        operations::operation_receipt(store, operation).map_err(|_| Error::RevisionConflict)?;
    if !receipt_matches(&receipt, owner)
        || !plugins::plugin_current(
            store,
            &owner.identity.plugin_id,
            owner.identity.plugin_generation,
        )
    {
        return Err(Error::RevisionConflict);
    }
    let artwork = artwork(store, owner).ok_or(Error::NotFound)?;
    if artwork.deleted
        || !artwork.enabled
        || artwork.generation != owner.artwork_generation
        || artwork.plugin_id.as_deref() != Some(&owner.identity.plugin_id)
    {
        return Err(Error::RevisionConflict);
    }
    read_asset(store, &Asset::from(&*item)).ok_or(Error::Corrupt)?;
    item.plugin_owner.as_mut().ok_or(Error::Corrupt)?.ready = true;
    item.source_url = Some(artwork.work_url);
    let item = item.clone();
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_locked(store, &old, &mut next, &[])?;
    Ok(item)
}

pub(crate) fn reconcile(
    store: &Store,
    plugin_id: &str,
    current: &dyn Fn() -> bool,
) -> Result<ReconcileResult, Error> {
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = knowledge::replication::publication(store)?;
    if !current() {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    let mut next = old.clone();
    let mut result = ReconcileResult::default();
    let mut overflow = false;
    next.items.retain_mut(|item| {
        let Some(owner) = item
            .plugin_owner
            .as_ref()
            .filter(|owner| owner.identity.plugin_id == plugin_id)
        else {
            return true;
        };
        let Some(artwork) = artwork(store, owner) else {
            result.pending += 1;
            return true;
        };
        if artwork.generation <= owner.artwork_generation {
            result.pending += 1;
            return true;
        }
        if artwork.deleted {
            result.deleted += 1;
            return false;
        }
        if artwork.plugin_id.is_none() && owner.ready {
            if !artwork.enabled && !item.disabled {
                match item.state_revision.checked_add(1) {
                    Some(revision) => item.state_revision = revision,
                    None => {
                        overflow = true;
                        return true;
                    }
                }
            }
            item.disabled |= !artwork.enabled;
            item.source_url = Some(artwork.work_url);
            item.plugin_owner = None;
            result.detached += 1;
        } else {
            result.pending += 1;
        }
        true
    });
    if overflow {
        return Err(Error::Corrupt);
    }
    if result.detached > 0 || result.deleted > 0 {
        if !current() {
            return Err(Error::RevisionConflict);
        }
        publish_locked(store, &old, &mut next, &[])?;
    }
    Ok(result)
}

pub(crate) fn reacquire(
    store: &Store,
    request: &ImportRequest,
    bytes: &[u8],
    expected_plugin_generation: u64,
    current: &dyn Fn() -> bool,
) -> Result<Item, Error> {
    let owner = Membership {
        identity: request.identity.clone(),
        operation: request.operation.clone(),
        request_digest: request.request_digest.clone(),
        artwork_generation: request.artwork_generation,
        ready: true,
    };
    if !owner.valid() {
        return Err(invalid("插件图片导入标识无效"));
    }
    let asset = image_asset(bytes)?;
    if asset.sha256 != owner.identity.sha256 {
        return Err(invalid("重新下载的原图与原导入摘要不同"));
    }
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = knowledge::replication::publication(store)?;
    if !current()
        || !plugins::plugin_current(store, &owner.identity.plugin_id, expected_plugin_generation)
    {
        return Err(Error::RevisionConflict);
    }
    let receipt = operations::operation_receipt(store, &request.operation)
        .map_err(|_| Error::RevisionConflict)?;
    if !receipt_matches(&receipt, &owner) {
        return Err(Error::RevisionConflict);
    }
    let artwork = artwork(store, &owner).ok_or(Error::NotFound)?;
    if artwork.deleted
        || !artwork.enabled
        || artwork.generation < owner.artwork_generation
        || artwork.plugin_id.as_deref() != Some(&owner.identity.plugin_id)
    {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    if old.revision != request.expected_gallery_revision {
        return Err(Error::RevisionConflict);
    }
    let mut next = old.clone();
    let id = operation_id(&request.operation);
    let item = if let Some(item) = next.items.iter_mut().find(|item| item.id == id) {
        let mut expected = owner.clone();
        expected.ready = item.plugin_owner.as_ref().is_some_and(|held| held.ready);
        if item.plugin_owner.as_ref() != Some(&expected) || item.sha256 != asset.sha256 {
            return Err(Error::Conflict);
        }
        item.plugin_owner = Some(owner);
        item.source_url = Some(artwork.work_url);
        item.clone()
    } else {
        if !old.packs.iter().any(|pack| {
            pack.manifest.id == owner.identity.pack_id
                && pack
                    .manifest
                    .categories
                    .contains_key(&owner.identity.category)
        }) {
            return Err(Error::NotFound);
        }
        let item = Item {
            id,
            name: owner.identity.name.clone(),
            file: asset.file.clone(),
            bytes: asset.bytes,
            sha256: asset.sha256.clone(),
            at: now(),
            tags: owner.identity.tags.clone(),
            pack_id: owner.identity.pack_id.clone(),
            category: owner.identity.category.clone(),
            understanding: None,
            generated: None,
            reference_only: false,
            disabled: false,
            state_revision: 0,
            plugin_owner: Some(owner),
            source_url: Some(artwork.work_url),
        };
        next.items.push(item.clone());
        item
    };
    quota(&next)?;
    references::protect_pins(store, &old, &next)?;
    if !current() {
        return Err(Error::RevisionConflict);
    }
    if read_asset(store, &asset).is_none() {
        crate::notify::bot_profile::resources_changing(store)?;
        fs::create_dir_all(dir(store))?;
        crate::config::write_file_atomic(&dir(store).join(&asset.file), bytes)?;
    }
    publish_iter_locked(store, &old, &mut next, [Ok((&asset, bytes))])?;
    Ok(item)
}

pub(crate) fn guard(
    store: Arc<Store>,
    catalog: Catalog,
    item: Item,
) -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(move || catalog.item_current(&store, &item))
}

#[cfg(test)]
mod tests;
