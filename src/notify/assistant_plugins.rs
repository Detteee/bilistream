pub(crate) mod design_runtime;
mod operations;
pub(crate) mod package;
mod queries;
mod references;
pub(crate) mod source;
mod storage;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod transition;
mod types;

pub(crate) use operations::{
    character_deleted_in, character_dependencies_in, effective_character_enabled_in,
};
pub(crate) use operations::{execute_guarded, Command, WriteRequest};
pub(crate) use operations::{CharacterAdoption, Disposition};
pub(crate) use queries::{read, Query};
pub(crate) use references::{association_edit_allowed, reference_stamp, reference_stamp_in};
pub(crate) use storage::{adopt_pristine_in, initialize_fresh_in, pristine_in};
use storage::{advance, check_revision, default_in, design_in, remove_sources_in, sources_in};
pub(crate) use storage::{artwork_in, source_in};
pub(crate) use storage::{baseline_in, validate_record, validate_transition_in};
pub(crate) use storage::{initialize, restore_in, retain_staged_in};
pub(crate) use storage::{
    record_in, records_in, registry, registry_in, save_in, validate_inventory_in,
};
#[cfg(test)]
pub(crate) use test_support::impact;
pub(crate) use transition::{
    apply_in as apply_transition_in, prepare_image as prepare_image_transition,
    preview_in as preview_transition_in, PluginTransition,
};
pub(crate) use types::*;

use crate::notify::assistant_error::Error;
use crate::storage::Store;

pub(crate) fn image_configuration(store: &Store) -> Result<ImageConfiguration, Error> {
    registry(store)?
        .ok_or(Error::Invalid("plugin_registry_missing"))?
        .plugins
        .get(IMAGE_PLUGIN)
        .filter(|plugin| plugin.installed)
        .and_then(|plugin| {
            plugin.settings.clone().map(|settings| ImageConfiguration {
                enabled: plugin.enabled,
                generation: plugin.generation,
                settings,
            })
        })
        .ok_or(Error::Revoked)
}

pub(crate) fn plugin_current(store: &Store, id: &str, generation: u64) -> bool {
    crate::notify::llm::knowledge::open(store).is_ok_and(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM plugin_registry AS registry,json_each(registry.body,'$.value.plugins') AS plugin WHERE plugin.key=?1 AND json_extract(plugin.value,'$.installed')=1 AND json_extract(plugin.value,'$.enabled')=1 AND json_extract(plugin.value,'$.generation')=?2)",
            rusqlite::params![id,generation], |row|row.get::<_,bool>(0),
        ).unwrap_or(false)
    })
}
