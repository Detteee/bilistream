use super::*;
use crate::notify::llm::{characters::profiles, knowledge, learning};
use crate::notify::{bot_profile, store};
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
    operation: &'a learning::OperationKey,
    expected_revision: u64,
    at: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WriteRequest {
    pub operation: learning::OperationKey,
    pub expected_revision: u64,
    pub command: Command,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Command {
    Initialize {
        expected_config_revision: u64,
    },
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
) -> Result<learning::OperationReceipt, learning::Error> {
    if !current() {
        return Err(learning::Error::Revoked);
    }
    if let Ok(receipt) = learning::operation_receipt(store, &request.operation) {
        return if receipt.operation_kind == "plugin_write"
            && receipt.request_digest == learning::hash_json(&("plugin_write", request))
        {
            Ok(receipt)
        } else {
            Err(learning::Error::OperationReused)
        };
    }
    let initialize = matches!(request.command, Command::Initialize { .. });
    let expected_config = match &request.command {
        Command::Initialize {
            expected_config_revision,
        } => Some(*expected_config_revision),
        _ => None,
    };
    let guard = || {
        current()
            && (!initialize || bot_profile::plugins_ready(store))
            && expected_config.is_none_or(|expected| {
                store::load_config(store)
                    .is_ok_and(|(_, revision)| revision.unwrap_or(0) == expected)
            })
    };
    if !guard() {
        return Err(learning::Error::Invalid("plugin_members_or_config_changed"));
    }
    learning::ensure_operation_capacity(store, &request.operation, &guard)?;
    profiles::edit_guarded(store, &guard, |tx| {
        if let Some(receipt) =
            learning::operation_begin_in(tx, &request.operation, "plugin_write", request)?
        {
            return Ok(receipt);
        }
        let (plugin_id, generation, count) = if let Command::Initialize { .. } = &request.command {
            let existing = registry_in(tx)?;
            check_revision(
                existing.as_ref().map_or(0, |registry| registry.revision),
                request.expected_revision,
            )?;
            if existing.is_some() {
                return Err(learning::Error::Invalid("plugins_already_initialized"));
            }
            learning::initialize_plugins_in(tx)?;
            let (config, _) = store::load_config(store).map_err(knowledge::Error::Sync)?;
            let plugin = registry::system_image(&config.llm);
            save_in(
                tx,
                PluginRecord::Registry(PluginRegistry {
                    revision: 1,
                    updated_at: crate::storage::now(),
                    plugins: BTreeMap::from([(IMAGE_PLUGIN.into(), plugin)]),
                }),
            )?;
            (IMAGE_PLUGIN.to_string(), 1, 1)
        } else {
            let mut registry =
                registry_in(tx)?.ok_or(learning::Error::Invalid("plugins_not_initialized"))?;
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
        let revision = registry_in(tx)?.ok_or(learning::Error::Revoked)?.revision;
        let import = match &request.command {
            Command::ImportSticker { import, .. } => Some(Box::new(PluginImportReceipt {
                identity: import.clone(),
                artwork_generation: generation,
            })),
            _ => None,
        };
        let outcome = learning::OperationResult::PluginChanged {
            plugin_id,
            revision,
            generation,
            affected_count: count,
            outcome_digest: learning::hash_json(&(request, revision, generation, count)),
            import,
        };
        learning::operation_finish_in(tx, &request.operation, "plugin_write", request, outcome)
    })
}

fn verify_owner(registry: &PluginRegistry, id: Option<&str>) -> Result<(), learning::Error> {
    if id.is_some_and(|id| {
        registry
            .plugins
            .get(id)
            .is_none_or(|plugin| !plugin.installed)
    }) {
        Err(learning::Error::Invalid("plugin_owner_missing"))
    } else {
        Ok(())
    }
}

fn execute_in(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    command: &Command,
) -> Result<Change, learning::Error> {
    match command {
        Command::Initialize { .. } => Err(learning::Error::Invalid("plugin_initialize")),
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
