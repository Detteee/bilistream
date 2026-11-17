use super::*;
use crate::notify::assistant_operations as operations;
use crate::notify::llm::{characters::profiles, knowledge};
use crate::storage::Store;
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod artworks;
mod designs;
pub(super) mod registry;
pub(super) mod uninstall;
use designs::clear_default_in;
pub(crate) use registry::{
    character_deleted_in, character_dependencies_in, effective_character_enabled_in,
};
use registry::{retired, set_character_status};
use uninstall::{impact_in, protect_gallery_deletions};

type Change = (String, u64, u64);
struct Edit<'a, 'conn> {
    store: &'a Store,
    tx: &'a Transaction<'conn>,
    operation: &'a operations::OperationKey,
    expected_revision: u64,
    at: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WriteRequest {
    pub operation: operations::OperationKey,
    pub expected_revision: u64,
    pub command: Command,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Command {
    Install {
        package: Box<package::InstallPackage>,
    },
    Toggle {
        plugin_id: String,
        enabled: bool,
        #[serde(default)]
        impact_hash: Option<String>,
    },
    ImageSettings {
        settings: ImageSettings,
    },
    ResetImageSettings,
    AdoptCharacters {
        plugin_id: String,
        characters: Vec<CharacterAdoption>,
    },
    Uninstall {
        plugin_id: String,
        impact_hash: String,
        mode: Disposition,
        #[serde(default)]
        dispositions: BTreeMap<String, Disposition>,
    },
    SaveArtwork {
        artwork: Box<AdoptedArtwork>,
    },
    BindReference {
        artwork_id: String,
        character_id: String,
        sha256: String,
    },
    ImportSticker {
        artwork: Box<AdoptedArtwork>,
        import: crate::notify::stickers::plugin::ImportIdentity,
    },
    DeleteArtwork {
        id: String,
    },
    SaveDesign {
        design: Box<CharacterDesign>,
    },
    DeleteDesign {
        id: String,
    },
    DefaultDesign {
        character_id: String,
        design_id: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterAdoption {
    pub character_id: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub adopt_existing: bool,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub profile: Option<profiles::Profile>,
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Disposition {
    Keep,
    Delete,
}

pub(crate) fn execute_guarded(
    store: &Arc<Store>,
    request: &WriteRequest,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    if !current() {
        return Err(Error::Revoked);
    }
    if let Ok(receipt) = operations::operation_receipt(store, &request.operation) {
        return if receipt.operation_kind == "plugin_write"
            && receipt.request_digest == operations::hash_json(&("plugin_write", request))
        {
            Ok(receipt)
        } else {
            Err(Error::OperationReused)
        };
    }
    operations::ensure_operation_capacity(store, &request.operation, current)?;
    profiles::edit_guarded(store, current, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "plugin_write", request)?
        {
            return Ok(receipt);
        }
        let (plugin_id, generation, count) = {
            let mut registry = registry_in(tx)?.ok_or(Error::Invalid("plugins_not_initialized"))?;
            let edit = Edit {
                store,
                tx,
                operation: &request.operation,
                expected_revision: request.expected_revision,
                at: crate::storage::now(),
            };
            let result = execute_in(&edit, &mut registry, &request.command)?;
            registry.revision = advance(registry.revision)?;
            registry.updated_at = crate::storage::now();
            save_in(tx, PluginRecord::Registry(registry))?;
            result
        };
        validate_inventory_in(tx)?;
        let revision = registry_in(tx)?.ok_or(Error::Revoked)?.revision;
        let import = match &request.command {
            Command::ImportSticker { import, .. } => Some(Box::new(PluginImportReceipt {
                identity: import.clone(),
                artwork_generation: generation,
            })),
            _ => None,
        };
        let outcome = operations::OperationResult::PluginChanged {
            plugin_id,
            revision,
            generation,
            affected_count: count,
            outcome_digest: operations::hash_json(&(request, revision, generation, count)),
            import,
        };
        operations::operation_finish_in(tx, &request.operation, "plugin_write", request, outcome)
    })
}

fn verify_owner(registry: &PluginRegistry, id: Option<&str>) -> Result<(), Error> {
    if id.is_some_and(|id| {
        registry
            .plugins
            .get(id)
            .is_none_or(|plugin| !plugin.installed)
    }) {
        Err(Error::Invalid("plugin_owner_missing"))
    } else {
        Ok(())
    }
}

fn execute_in(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    command: &Command,
) -> Result<Change, Error> {
    match command {
        Command::Install { package } => registry::install(edit, registry, package),
        Command::Toggle {
            plugin_id,
            enabled,
            impact_hash,
        } => registry::toggle(edit, registry, plugin_id, *enabled, impact_hash),
        Command::ImageSettings { settings } => registry::image_settings(edit, registry, settings),
        Command::ResetImageSettings => registry::reset_image_settings(edit, registry),
        Command::AdoptCharacters {
            plugin_id,
            characters,
        } => registry::adopt(edit, registry, plugin_id, characters),
        Command::Uninstall {
            plugin_id,
            impact_hash,
            mode,
            dispositions,
        } => uninstall::execute(edit, registry, plugin_id, impact_hash, *mode, dispositions),
        Command::SaveArtwork { artwork } => artworks::save(edit, registry, artwork),
        Command::BindReference {
            artwork_id,
            character_id,
            sha256,
        } => artworks::bind(edit, registry, artwork_id, character_id, sha256),
        Command::ImportSticker { artwork, import } => {
            artworks::import(edit, registry, artwork, import)
        }
        Command::DeleteArtwork { id } => artworks::delete(edit, id),
        Command::SaveDesign { design } => designs::save(edit, registry, design),
        Command::DeleteDesign { id } => designs::delete(edit, id),
        Command::DefaultDesign {
            character_id,
            design_id,
        } => designs::set_default(edit, character_id, design_id),
    }
}
