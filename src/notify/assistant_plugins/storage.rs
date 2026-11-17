use crate::notify::assistant_operations as operations;
use std::collections::BTreeSet;

use rusqlite::Connection;

use super::*;
use crate::notify::assistant_error::Error;
use crate::notify::llm::{characters::profiles, knowledge};
use crate::notify::scope::Audience;
use crate::storage::Store;

use knowledge::replication::valid_receipt as digest;

mod records;
mod replication;
use records::enforce_caps;
pub(crate) use records::{
    initialize, record_in, records_in, restore_in, retain_staged_in, save_in,
};
pub(super) use records::{metadata, remove_sources_in, sources_in};
pub(crate) use replication::{adopt_pristine_in, baseline_in, pristine_in, validate_transition_in};

pub(super) fn initial_registry(at: u64, enabled: bool, settings: ImageSettings) -> PluginRegistry {
    PluginRegistry {
        revision: 1,
        updated_at: at,
        plugins: std::collections::BTreeMap::from([(
            IMAGE_PLUGIN.into(),
            super::operations::registry::system_image(enabled, settings),
        )]),
    }
}

pub(crate) fn initialize_fresh_in(tx: &rusqlite::Transaction<'_>) -> Result<(), Error> {
    if record_in(tx, "plugin_registry")?.is_some() {
        return Err(Error::Invalid("plugin_registry_occupied"));
    }
    save_in(
        tx,
        PluginRecord::Registry(initial_registry(0, false, ImageSettings::default())),
    )
}

pub(crate) fn registry_in(conn: &Connection) -> Result<Option<PluginRegistry>, Error> {
    let predecessor_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='learning_records')",
        [],
        |row| row.get(0),
    )?;
    let legacy: bool = predecessor_exists && conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind IN ('plugin_registry','plugin_source','plugin_artwork','character_design','design_default'))", [], |row| row.get(0))?;
    if legacy {
        return Err(Error::Invalid("plugin_transition_required"));
    }
    match record_in(conn, "plugin_registry")? {
        Some(PluginRecord::Registry(registry)) => Ok(Some(registry)),
        None => Ok(None),
        _ => Err(Error::Invalid("plugin_registry_missing")),
    }
}

pub(crate) fn registry(store: &Store) -> Result<Option<PluginRegistry>, Error> {
    registry_in(&knowledge::open(store)?)
}

fn text(value: &str, maximum: usize, empty: bool) -> bool {
    (empty || !value.trim().is_empty())
        && value.len() <= maximum
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

fn url(value: &str, empty: bool) -> bool {
    empty && value.is_empty()
        || value.len() <= 2048
            && reqwest::Url::parse(value).is_ok_and(|parsed| {
                matches!(parsed.scheme(), "https" | "http")
                    && parsed.host_str().is_some()
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
            })
}

fn positive(value: u64) -> bool {
    value > 0 && value <= i64::MAX as u64
}
fn owner(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(profiles::valid_id)
}

fn handle(handle: &crate::notify::llm::characters::assets::Handle) -> bool {
    profiles::valid_id(&handle.entry_id)
        && handle.audience == Audience::Global
        && positive(handle.revision)
        && digest(&handle.sha256)
        && !handle.characters.is_empty()
        && handle.characters.len() <= 4
        && handle.characters.iter().all(|id| profiles::valid_id(id))
}

pub(crate) fn validate_record(record: &PluginRecord) -> Result<(), Error> {
    let maximum = if matches!(record, PluginRecord::Registry(_)) {
        MAX_REGISTRY_BYTES - 512
    } else {
        MAX_RECORD_BYTES - 512
    };
    if !positive(record.revision())
        || record.at() > i64::MAX as u64
        || serde_json::to_vec(record)
            .map_err(|_| Error::Invalid("plugin_record"))?
            .len()
            > maximum
    {
        return Err(Error::Invalid("plugin_record"));
    }
    let valid = match record {
        PluginRecord::Registry(registry) => {
            registry.plugins.len() <= MAX_PLUGINS
                && registry.plugins.get(IMAGE_PLUGIN).is_some_and(|plugin| {
                    plugin.installed
                        && plugin.kind == "image_generation"
                        && plugin.origin == "system"
                })
                && registry
                    .plugins
                    .values()
                    .map(|plugin| plugin.characters.len())
                    .sum::<usize>()
                    <= MAX_CHARACTERS
                && registry.plugins.iter().all(|(id, plugin)| {
                    id == &plugin.id
                        && profiles::valid_id(id)
                        && text(&plugin.name, 256, false)
                        && text(&plugin.version, 128, false)
                        && text(&plugin.description, 4096, true)
                        && text(&plugin.author, 256, true)
                        && url(&plugin.homepage, true)
                        && positive(plugin.revision)
                        && positive(plugin.generation)
                        && digest(&plugin.digest)
                        && (!plugin.enabled || plugin.installed)
                        && match (plugin.kind.as_str(), plugin.origin.as_str()) {
                            ("image_generation", "system") => {
                                id == IMAGE_PLUGIN
                                    && plugin.characters.is_empty()
                                    && plugin
                                        .settings
                                        .as_ref()
                                        .is_some_and(|settings| settings.validate().is_ok())
                            }
                            ("characters", "external") => {
                                id != IMAGE_PLUGIN && plugin.settings.is_none()
                            }
                            _ => false,
                        }
                        && plugin.characters.iter().all(|(id, member)| {
                            id == &member.character_id
                                && profiles::valid_id(id)
                                && digest(&member.imported_digest)
                                && (!member.deleted || !member.enabled)
                        })
                })
        }
        PluginRecord::Source(source) => {
            profiles::valid_id(&source.plugin_id)
                && digest(&source.digest)
                && source.descriptor.validate().is_ok()
                && match &source.profile {
                    Some(profile) => {
                        profile.id == source.character_id
                            && profile.validate().is_ok()
                            && source.digest == operations::hash_json(profile)
                    }
                    None => {
                        source.character_id.is_empty()
                            && source.digest == operations::hash_json(&source.descriptor)
                    }
                }
        }
        PluginRecord::Artwork(artwork) => {
            profiles::valid_id(&artwork.id)
                && artwork.id == artwork_id(&artwork.source_id, &artwork.work_id)
                && profiles::valid_id(&artwork.source_id)
                && text(&artwork.work_id, 128, false)
                && text(&artwork.slug, 256, false)
                && digest(&artwork.catalogue_stamp)
                && digest(&artwork.content_digest)
                && positive(artwork.generation)
                && owner(&artwork.plugin_id)
                && (!artwork.deleted || !artwork.enabled)
                && artwork.roles.len() <= 32
                && artwork
                    .roles
                    .iter()
                    .map(|role| &role.character_id)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == artwork.roles.len()
                && artwork.roles.iter().all(|role| {
                    profiles::valid_id(&role.character_id) && text(&role.variant, 256, true)
                })
                && text(&artwork.name, 1024, false)
                && text(&artwork.description, 8192, true)
                && artwork.types.len() <= 16
                && artwork.types.iter().all(|value| profiles::valid_id(value))
                && artwork.tags.len() <= 64
                && artwork.tags.iter().all(|value| text(value, 256, false))
                && text(&artwork.author, 1024, true)
                && text(&artwork.submission_credit, 1024, true)
                && url(&artwork.work_url, false)
                && url(&artwork.original_source_url, true)
                && url(&artwork.preview_url, true)
                && url(&artwork.original_url, true)
                && text(&artwork.license, 2048, true)
                && text(&artwork.license_note, 4096, true)
                && artwork.reference.as_ref().is_none_or(handle)
                && (!artwork.reference_owned || artwork.reference.is_some())
        }
        PluginRecord::Design(design) => {
            profiles::valid_id(&design.id)
                && profiles::valid_id(&design.character_id)
                && text(&design.name, 256, false)
                && text(&design.description, 8192, true)
                && matches!(
                    design.provenance.as_str(),
                    "user_supplied" | "adopted_source"
                )
                && positive(design.generation)
                && owner(&design.plugin_id)
                && (!design.deleted || !design.enabled)
                && design.reference_bindings.len() <= 64
                && design
                    .reference_bindings
                    .iter()
                    .map(|binding| &binding.id)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == design.reference_bindings.len()
                && design.reference_bindings.iter().all(|binding| {
                    profiles::valid_id(&binding.id)
                        && match &binding.source {
                            DesignReferenceSource::Association { handle: value } => handle(value),
                            DesignReferenceSource::Artwork {
                                artwork_id,
                                expected_revision,
                            } => profiles::valid_id(artwork_id) && positive(*expected_revision),
                        }
                })
        }
        PluginRecord::Default(default) => {
            profiles::valid_id(&default.character_id)
                && positive(default.generation)
                && default.design_id.as_deref().is_none_or(profiles::valid_id)
        }
    };
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid("plugin_record"))
    }
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    enforce_caps(conn)?;
    let registry = registry_in(conn)?;
    let Some(registry) = registry else {
        return Err(Error::Invalid("plugin_registry_missing"));
    };
    validate_record(&PluginRecord::Registry(registry.clone()))?;
    let mut characters = BTreeSet::new();
    for plugin in registry.plugins.values() {
        if plugin.installed && plugin.kind == "characters" {
            let source_key = source_key(&plugin.id, "");
            let Some(PluginRecord::Source(source)) = record_in(conn, &source_key)? else {
                return Err(Error::Invalid("plugin_source_missing"));
            };
            for mapping in &source.descriptor.character_mappings {
                let profile_key = super::source_key(&plugin.id, &mapping.character_id);
                let Some(PluginRecord::Source(profile)) = record_in(conn, &profile_key)? else {
                    return Err(Error::Invalid("plugin_source_profile_missing"));
                };
                if profile.profile.is_none() || profile.descriptor != source.descriptor {
                    return Err(Error::Invalid("plugin_source_profile_mismatch"));
                }
            }
        }
        for member in plugin.characters.values().filter(|member| !member.deleted) {
            if !plugin.installed || !characters.insert(&member.character_id) {
                return Err(Error::Invalid("plugin_character_owner"));
            }
            let entry =
                crate::notify::llm::characters::storage::profile_in(conn, &member.character_id)?
                    .ok_or(Error::Invalid("plugin_character_missing"))?;
            let expected = if plugin.enabled && member.enabled {
                crate::notify::llm::characters::Status::UserConfirmed
            } else {
                crate::notify::llm::characters::Status::Disabled
            };
            if entry.status != expected {
                return Err(Error::Invalid("plugin_character_status"));
            }
        }
    }
    for kind in [
        "plugin_source",
        "plugin_artwork",
        "character_design",
        "design_default",
    ] {
        for record in records_in(conn, kind, MAX_SOURCE_RECORDS + 1)? {
            validate_record(&record)?;
            let owner = match &record {
                PluginRecord::Source(source) => Some(source.plugin_id.as_str()),
                PluginRecord::Artwork(artwork) if !artwork.deleted => artwork.plugin_id.as_deref(),
                PluginRecord::Design(design) if !design.deleted => design.plugin_id.as_deref(),
                _ => None,
            };
            if owner.is_some_and(|id| {
                registry
                    .plugins
                    .get(id)
                    .is_none_or(|plugin| !plugin.installed)
            }) {
                return Err(Error::Invalid("plugin_owner_missing"));
            }
            if let PluginRecord::Design(design) = &record {
                if !design.deleted {
                    if crate::notify::llm::characters::storage::profile_in(
                        conn,
                        &design.character_id,
                    )?
                    .is_none()
                    {
                        return Err(Error::Invalid("design_character_missing"));
                    }
                    for binding in &design.reference_bindings {
                        if let DesignReferenceSource::Artwork {
                            artwork_id,
                            expected_revision,
                        } = &binding.source
                        {
                            let Some(PluginRecord::Artwork(artwork)) =
                                record_in(conn, &super::artwork_key(artwork_id))?
                            else {
                                return Err(Error::Invalid("design_artwork_missing"));
                            };
                            if *expected_revision > artwork.revision
                                || !artwork
                                    .roles
                                    .iter()
                                    .any(|role| role.character_id == design.character_id)
                            {
                                return Err(Error::Invalid("design_artwork_identity"));
                            }
                        }
                    }
                }
            }
            if let PluginRecord::Default(default) = &record {
                if let Some(id) = &default.design_id {
                    let Some(PluginRecord::Design(design)) = record_in(conn, &design_key(id))?
                    else {
                        return Err(Error::Invalid("default_design_missing"));
                    };
                    if design.character_id != default.character_id
                        || design.deleted
                        || !design.enabled
                        || crate::notify::llm::characters::storage::profile_in(
                            conn,
                            &default.character_id,
                        )?
                        .is_none_or(|entry| {
                            entry.status == crate::notify::llm::characters::Status::Retracted
                        })
                    {
                        return Err(Error::Invalid("default_design_unavailable"));
                    }
                }
            }
        }
    }
    let oversized: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM plugin_sources GROUP BY json_extract(body,'$.value.plugin_id') HAVING SUM(bytes)>524288)", [], |row| row.get(0))?;
    if oversized {
        return Err(Error::Capacity("plugin_source_bytes"));
    }
    Ok(())
}

pub(crate) fn source_in(
    conn: &Connection,
    plugin: &str,
    character: &str,
) -> Result<Option<PluginSource>, Error> {
    match record_in(conn, &source_key(plugin, character))? {
        Some(PluginRecord::Source(source)) => Ok(Some(source)),
        None => Ok(None),
        _ => Err(Error::Invalid("plugin_source")),
    }
}

pub(crate) fn artwork_in(conn: &Connection, id: &str) -> Result<Option<AdoptedArtwork>, Error> {
    match record_in(conn, &artwork_key(id))? {
        Some(PluginRecord::Artwork(value)) => Ok(Some(*value)),
        None => Ok(None),
        _ => Err(Error::Invalid("plugin_artwork")),
    }
}

pub(super) fn design_in(conn: &Connection, id: &str) -> Result<Option<CharacterDesign>, Error> {
    match record_in(conn, &design_key(id))? {
        Some(PluginRecord::Design(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(Error::Invalid("character_design")),
    }
}

pub(super) fn default_in(conn: &Connection, id: &str) -> Result<Option<DesignDefault>, Error> {
    match record_in(conn, &default_key(id))? {
        Some(PluginRecord::Default(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(Error::Invalid("design_default")),
    }
}

pub(super) fn advance(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("plugin_revision"))
}

pub(super) fn check_revision(actual: u64, expected: u64) -> Result<(), Error> {
    if actual == expected {
        Ok(())
    } else {
        Err(Error::Conflict(actual))
    }
}
