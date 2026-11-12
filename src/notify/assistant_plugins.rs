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
mod types;

pub(crate) use operations::{
    character_deleted_in, character_dependencies_in, effective_character_enabled_in,
};
pub(crate) use operations::{execute_guarded, Command, WriteRequest};
pub(crate) use operations::{CharacterAdoption, Disposition};
pub(crate) use queries::{read, Query};
pub(crate) use references::{association_edit_allowed, reference_stamp};
use storage::{advance, check_revision, default_in, design_in, remove_sources_in, sources_in};
pub(crate) use storage::{artwork_in, source_in};
pub(crate) use storage::{record_in, records_in, registry, registry_in, save_in, validate_inventory_in};
pub(crate) use storage::{transition_in, validate_record};
#[cfg(test)]
pub(crate) use test_support::impact;
pub(crate) use types::*;

use crate::notify::config::{ImageGeneration, LlmConfig};
use crate::notify::llm::learning;
use crate::storage::Store;

pub(crate) fn image_configuration(
    store: &Store,
    legacy: &LlmConfig,
) -> Result<ImageConfiguration, learning::Error> {
    match registry(store)? {
        None => Ok(ImageConfiguration::from_legacy(legacy)),
        Some(registry) => registry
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
            .ok_or(learning::Error::Revoked),
    }
}

pub(crate) fn image_projection(
    store: &Store,
    legacy: &LlmConfig,
) -> Result<LlmConfig, learning::Error> {
    let configuration = image_configuration(store, legacy)?;
    let mut result = legacy.clone();
    result.planner_routes = configuration.settings.planner_routes;
    result.image_generation = ImageGeneration {
        enabled: configuration.enabled,
        provider_id: configuration.settings.provider_id,
        model_id: configuration.settings.model_id,
        per_group_hourly: configuration.settings.per_group_hourly,
    };
    Ok(result)
}

pub(crate) fn plugin_current(store: &Store, id: &str, generation: u64) -> bool {
    crate::notify::llm::knowledge::open(store).is_ok_and(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM learning_records AS registry,json_each(registry.body,'$.value.data.value.plugins') AS plugin WHERE registry.kind='plugin_registry' AND plugin.key=?1 AND json_extract(plugin.value,'$.installed')=1 AND json_extract(plugin.value,'$.enabled')=1 AND json_extract(plugin.value,'$.generation')=?2) AND EXISTS(SELECT 1 FROM learning_records WHERE kind='lifecycle' AND json_extract(body,'$.value.data.plugins_initialized')=1)",
            rusqlite::params![id,generation], |row|row.get::<_,bool>(0),
        ).unwrap_or(false)
    })
}
