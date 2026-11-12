use super::operations::{registry::system_image, uninstall::impact_in};
use super::*;
use crate::notify::llm::{knowledge, learning};
use crate::notify::{bot_profile, store};
use crate::storage::Store;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub(crate) enum Query {
    Registry,
    Plugin {
        plugin_id: String,
    },
    Source {
        plugin_id: String,
        character_id: String,
    },
    Artwork {
        id: String,
    },
    Artworks {
        plugin_id: Option<String>,
        character_id: Option<String>,
        offset: usize,
        limit: Option<usize>,
    },
    Design {
        id: String,
    },
    Designs {
        character_id: String,
        offset: usize,
        limit: Option<usize>,
    },
    Impact {
        plugin_id: String,
    },
}

pub(crate) fn read(store: &Store, query: &Query) -> Result<Value, learning::Error> {
    let database = knowledge::open(store)?;
    let conn = database.unchecked_transaction()?;
    let registry = registry_in(&conn)?;
    let epoch = learning::lifecycle_state_in(&conn)?.map_or(0, |state| state.operation_epoch);
    let publication = if bot_profile::load(store)
        .map_err(knowledge::Error::Sync)?
        .is_some_and(|meta| meta.text_pending)
    {
        "pending"
    } else {
        "current"
    };
    let mut value = match query {
        Query::Registry => {
            let legacy = store::load_config(store).map_err(knowledge::Error::Sync)?;
            let plugins: Vec<_> = registry
                .as_ref()
                .map(|registry| {
                    registry
                        .plugins
                        .values()
                        .filter(|plugin| plugin.installed)
                        .cloned()
                        .collect()
                })
                .unwrap_or_else(|| vec![system_image(&legacy.0.llm)]);
            json!({"initialized":registry.is_some(),"revision":registry.as_ref().map_or(0, |registry|registry.revision),"plugins":plugins,"expected_config_revision":legacy.1.unwrap_or(0),"readiness":bot_profile::plugin_upgrade_status(store).map_err(knowledge::Error::Sync)?})
        }
        Query::Plugin { plugin_id } => {
            let plugin = if let Some(registry) = &registry {
                registry
                    .plugins
                    .get(plugin_id)
                    .filter(|plugin| plugin.installed)
                    .cloned()
                    .ok_or(learning::Error::NotFound)?
            } else if plugin_id == IMAGE_PLUGIN {
                let (config, _) = store::load_config(store).map_err(knowledge::Error::Sync)?;
                system_image(&config.llm)
            } else {
                return Err(learning::Error::NotFound);
            };
            let sources = sources_in(&conn, plugin_id)?;
            let profiles = sources
                .iter()
                .filter_map(|source| source.profile.clone())
                .collect::<Vec<_>>();
            let source = sources.into_iter().find(|source| source.profile.is_none());
            json!({"plugin":plugin,"characters":profiles,"source":source})
        }
        Query::Source {
            plugin_id,
            character_id,
        } => {
            json!({"source":source_in(&conn,plugin_id,character_id)?.ok_or(learning::Error::NotFound)?})
        }
        Query::Artwork { id } => {
            json!({"artwork":artwork_in(&conn,id)?.ok_or(learning::Error::NotFound)?})
        }
        Query::Artworks {
            plugin_id,
            character_id,
            offset,
            limit,
        } => {
            let rows = records_in(&conn, "plugin_artwork", 4097)?
                .into_iter()
                .filter_map(|record| match record {
                    PluginRecord::Artwork(artwork)
                        if !artwork.deleted
                            && plugin_id
                                .as_ref()
                                .is_none_or(|id| artwork.plugin_id.as_ref() == Some(id))
                            && character_id.as_ref().is_none_or(|id| {
                                artwork.roles.iter().any(|role| &role.character_id == id)
                            }) =>
                    {
                        Some(artwork)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            page(rows, *offset, *limit)?
        }
        Query::Design { id } => {
            json!({"design":design_in(&conn,id)?.ok_or(learning::Error::NotFound)?})
        }
        Query::Designs {
            character_id,
            offset,
            limit,
        } => {
            let rows = records_in(&conn, "character_design", 1025)?
                .into_iter()
                .filter_map(|record| match record {
                    PluginRecord::Design(design)
                        if design.character_id == *character_id && !design.deleted =>
                    {
                        Some(design)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let mut page = page(rows, *offset, *limit)?;
            page["default"] = serde_json::to_value(default_in(&conn, character_id)?)
                .map_err(|_| learning::Error::Invalid("serialization"))?;
            page
        }
        Query::Impact { plugin_id } => impact_in(store, &conn, plugin_id)?,
    };
    value["operation_epoch"] = json!(epoch);
    value["publication"] = json!(publication);
    Ok(value)
}

fn page<Row: Serialize>(
    rows: Vec<Row>,
    offset: usize,
    limit: Option<usize>,
) -> Result<Value, learning::Error> {
    let limit = limit.unwrap_or(25);
    if limit == 0 || limit > 50 || offset > rows.len() {
        return Err(learning::Error::Invalid("plugin_page"));
    }
    let total = rows.len();
    Ok(
        json!({"items":rows.into_iter().skip(offset).take(limit).collect::<Vec<_>>(),"total":total,"offset":offset,"next":(offset+limit<total).then_some(offset+limit)}),
    )
}
