use std::collections::BTreeSet;

use rusqlite::Connection;

use super::*;
use crate::notify::llm::{characters::profiles, knowledge, learning};
use crate::storage::Store;

use knowledge::replication::valid_receipt as digest;
pub(crate) use learning::{plugin_record_in as record_in, save_plugin_in as save_in};
pub(super) use learning::{
    plugin_sources_in as sources_in, remove_plugin_sources_in as remove_sources_in,
};

pub(crate) fn records_in(
    conn: &Connection,
    kind: &str,
    limit: usize,
) -> Result<Vec<PluginRecord>, learning::Error> {
    if !matches!(
        kind,
        "plugin_registry"
            | "plugin_source"
            | "plugin_artwork"
            | "character_design"
            | "design_default"
    ) {
        return Err(learning::Error::Invalid("plugin_record_kind"));
    }
    learning::plugin_records_in(conn, kind, limit.min(8193))
}

pub(crate) fn registry_in(conn: &Connection) -> Result<Option<PluginRegistry>, learning::Error> {
    let initialized =
        learning::lifecycle_state_in(conn)?.is_some_and(|state| state.plugins_initialized);
    match record_in(conn, "plugin_registry")? {
        Some(PluginRecord::Registry(registry)) if initialized => Ok(Some(registry)),
        None if !initialized => Ok(None),
        _ => Err(learning::Error::Invalid("plugin_registry_missing")),
    }
}

pub(crate) fn registry(store: &Store) -> Result<Option<PluginRegistry>, learning::Error> {
    let registry = registry_in(&knowledge::open(store)?)?;
    if registry.is_none()
        && crate::notify::bot_profile::published_schema(store).map_err(knowledge::Error::Sync)?
            >= crate::notify::bot_profile::PLUGIN_SCHEMA
    {
        return Err(learning::Error::Invalid("plugin_registry_missing"));
    }
    Ok(registry)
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
        && handle.audience == learning::Audience::Global
        && positive(handle.revision)
        && digest(&handle.sha256)
        && !handle.characters.is_empty()
        && handle.characters.len() <= 4
        && handle.characters.iter().all(|id| profiles::valid_id(id))
}

pub(crate) fn validate_record(record: &PluginRecord) -> Result<(), learning::Error> {
    let maximum = if matches!(record, PluginRecord::Registry(_)) {
        MAX_REGISTRY_BYTES - 512
    } else {
        MAX_RECORD_BYTES - 512
    };
    if !positive(record.revision())
        || record.at() > i64::MAX as u64
        || serde_json::to_vec(record)
            .map_err(|_| learning::Error::Invalid("plugin_record"))?
            .len()
            > maximum
    {
        return Err(learning::Error::Invalid("plugin_record"));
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
                            && source.digest == learning::hash_json(profile)
                    }
                    None => {
                        source.character_id.is_empty()
                            && source.digest == learning::hash_json(&source.descriptor)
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
        Err(learning::Error::Invalid("plugin_record"))
    }
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), learning::Error> {
    let registry = registry_in(conn)?;
    let count: u64 = conn.query_row("SELECT COUNT(*) FROM learning_records WHERE kind IN ('plugin_source','plugin_artwork','character_design','design_default')", [], |row| row.get(0))?;
    let Some(registry) = registry else {
        return if count == 0 {
            Ok(())
        } else {
            Err(learning::Error::Invalid("plugin_registry_missing"))
        };
    };
    validate_record(&PluginRecord::Registry(registry.clone()))?;
    let mut characters = BTreeSet::new();
    for plugin in registry.plugins.values() {
        if plugin.installed && plugin.kind == "characters" {
            let source_key = source_key(&plugin.id, "");
            let Some(PluginRecord::Source(source)) = record_in(conn, &source_key)? else {
                return Err(learning::Error::Invalid("plugin_source_missing"));
            };
            for mapping in &source.descriptor.character_mappings {
                let profile_key = super::source_key(&plugin.id, &mapping.character_id);
                let Some(PluginRecord::Source(profile)) = record_in(conn, &profile_key)? else {
                    return Err(learning::Error::Invalid("plugin_source_profile_missing"));
                };
                if profile.profile.is_none() || profile.descriptor != source.descriptor {
                    return Err(learning::Error::Invalid("plugin_source_profile_mismatch"));
                }
            }
        }
        for member in plugin.characters.values().filter(|member| !member.deleted) {
            if !plugin.installed || !characters.insert(&member.character_id) {
                return Err(learning::Error::Invalid("plugin_character_owner"));
            }
            let entry = learning::entry_in(conn, &profiles::entry_id(&member.character_id))?
                .ok_or(learning::Error::Invalid("plugin_character_missing"))?;
            let expected = if plugin.enabled && member.enabled {
                learning::Status::UserConfirmed
            } else {
                learning::Status::Disabled
            };
            if entry.value.kind != learning::Kind::CharacterProfile
                || entry.value.status != expected
            {
                return Err(learning::Error::Invalid("plugin_character_status"));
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
                return Err(learning::Error::Invalid("plugin_owner_missing"));
            }
            if let PluginRecord::Design(design) = &record {
                if !design.deleted {
                    if learning::entry_in(conn, &profiles::entry_id(&design.character_id))?
                        .is_none()
                    {
                        return Err(learning::Error::Invalid("design_character_missing"));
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
                                return Err(learning::Error::Invalid("design_artwork_missing"));
                            };
                            if *expected_revision > artwork.revision
                                || !artwork
                                    .roles
                                    .iter()
                                    .any(|role| role.character_id == design.character_id)
                            {
                                return Err(learning::Error::Invalid("design_artwork_identity"));
                            }
                        }
                    }
                }
            }
            if let PluginRecord::Default(default) = &record {
                if let Some(id) = &default.design_id {
                    let Some(PluginRecord::Design(design)) = record_in(conn, &design_key(id))?
                    else {
                        return Err(learning::Error::Invalid("default_design_missing"));
                    };
                    if design.character_id != default.character_id
                        || design.deleted
                        || !design.enabled
                        || learning::entry_in(conn, &profiles::entry_id(&default.character_id))?
                            .is_none_or(|entry| entry.value.status == learning::Status::Retracted)
                    {
                        return Err(learning::Error::Invalid("default_design_unavailable"));
                    }
                }
            }
        }
    }
    let oversized: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='plugin_source' GROUP BY json_extract(body,'$.value.data.value.plugin_id') HAVING SUM(bytes)>524288)", [], |row| row.get(0))?;
    if oversized {
        return Err(learning::Error::Capacity("plugin_source_bytes"));
    }
    Ok(())
}

pub(crate) fn transition_in(
    conn: &Connection,
    previous: &[PluginRecord],
) -> Result<(), learning::Error> {
    for old in previous {
        if matches!(old, PluginRecord::Source(_)) {
            continue;
        }
        let current = record_in(conn, &old.key())?
            .ok_or(learning::Error::Invalid("plugin_record_removed"))?;
        if current.revision() < old.revision()
            || current.revision() == old.revision() && current != *old
        {
            return Err(learning::Error::Invalid("plugin_record_downgrade"));
        }
        match (old, &current) {
            (PluginRecord::Registry(old), PluginRecord::Registry(current)) => {
                for (id, plugin) in &old.plugins {
                    let next = current
                        .plugins
                        .get(id)
                        .ok_or(learning::Error::Invalid("plugin_tombstone_missing"))?;
                    if next.revision < plugin.revision
                        || next.generation < plugin.generation
                        || next.revision == plugin.revision && next != plugin
                        || next != plugin && next.generation == plugin.generation
                    {
                        return Err(learning::Error::Invalid("plugin_revision_downgrade"));
                    }
                }
            }
            (PluginRecord::Artwork(old), PluginRecord::Artwork(current))
                if current.generation < old.generation
                    || current != old && current.generation == old.generation
                    || old.deleted && !current.deleted =>
            {
                return Err(learning::Error::Invalid("artwork_downgrade"))
            }
            (PluginRecord::Design(old), PluginRecord::Design(current))
                if current.generation < old.generation
                    || current != old && current.generation == old.generation
                    || old.deleted && !current.deleted =>
            {
                return Err(learning::Error::Invalid("design_downgrade"))
            }
            (PluginRecord::Default(old), PluginRecord::Default(current))
                if current.generation < old.generation
                    || current != old && current.generation == old.generation =>
            {
                return Err(learning::Error::Invalid("design_default_downgrade"))
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn source_in(
    conn: &Connection,
    plugin: &str,
    character: &str,
) -> Result<Option<PluginSource>, learning::Error> {
    match record_in(conn, &source_key(plugin, character))? {
        Some(PluginRecord::Source(source)) => Ok(Some(source)),
        None => Ok(None),
        _ => Err(learning::Error::Invalid("plugin_source")),
    }
}

pub(crate) fn artwork_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<AdoptedArtwork>, learning::Error> {
    match record_in(conn, &artwork_key(id))? {
        Some(PluginRecord::Artwork(value)) => Ok(Some(*value)),
        None => Ok(None),
        _ => Err(learning::Error::Invalid("plugin_artwork")),
    }
}

pub(super) fn design_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<CharacterDesign>, learning::Error> {
    match record_in(conn, &design_key(id))? {
        Some(PluginRecord::Design(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(learning::Error::Invalid("character_design")),
    }
}

pub(super) fn default_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<DesignDefault>, learning::Error> {
    match record_in(conn, &default_key(id))? {
        Some(PluginRecord::Default(value)) => Ok(Some(value)),
        None => Ok(None),
        _ => Err(learning::Error::Invalid("design_default")),
    }
}

pub(super) fn advance(value: u64) -> Result<u64, learning::Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(learning::Error::Capacity("plugin_revision"))
}

pub(super) fn check_revision(actual: u64, expected: u64) -> Result<(), learning::Error> {
    if actual == expected {
        Ok(())
    } else {
        Err(learning::Error::Conflict(actual))
    }
}
