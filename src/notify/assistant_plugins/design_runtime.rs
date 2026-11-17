use crate::notify::assistant_error::Error;
use std::collections::BTreeSet;
use std::sync::Arc;

use super::{
    artwork_key, default_key, design_key, CharacterDesign, DesignReferenceSource, PluginRecord,
};
use crate::notify::llm::{characters, knowledge, live};
use crate::storage::Store;

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct Captured {
    design: CharacterDesign,
    default: Option<(String, u64, u64)>,
    dependencies: Vec<(String, u64, u64)>,
    plugins: Vec<(String, u64)>,
    references: Vec<(
        characters::assets::Handle,
        String,
        Option<characters::assets::Availability>,
    )>,
}

#[derive(Clone, Default)]
pub(crate) struct DesignSnapshot {
    captured: Vec<Captured>,
    empty_defaults: Vec<(String, Option<super::DesignDefault>)>,
}

pub(crate) struct BoundReference {
    pub character_id: String,
    pub design_id: String,
    pub design_revision: u64,
    pub design_generation: u64,
    pub design_name: String,
    pub binding_id: String,
    pub label: String,
    pub purpose: super::ReferencePurpose,
    pub handle: characters::assets::Handle,
}

fn capture_plugin(
    conn: &rusqlite::Connection,
    id: &Option<String>,
    plugins: &mut Vec<(String, u64)>,
) -> Result<bool, Error> {
    let Some(id) = id else { return Ok(true) };
    if plugins.iter().any(|(held, _)| held == id) {
        return Ok(true);
    }
    let Some(registry) = super::registry_in(conn)? else {
        return Ok(false);
    };
    let Some(plugin) = registry
        .plugins
        .get(id)
        .filter(|plugin| plugin.installed && plugin.enabled)
    else {
        return Ok(false);
    };
    plugins.push((id.clone(), plugin.generation));
    Ok(true)
}

impl DesignSnapshot {
    pub(crate) fn for_request(
        store: &Store,
        characters: &[String],
        request: &str,
    ) -> Result<Self, Error> {
        let conn = knowledge::open(store)?;
        let mut requested = Vec::new();
        for character in characters {
            let mut statement = conn.prepare("SELECT json_extract(body,'$.value.id'),json_extract(body,'$.value.name') FROM character_designs WHERE json_extract(body,'$.value.character_id')=?1 AND json_extract(body,'$.value.deleted')=0 ORDER BY id LIMIT 1025")?;
            let choices = statement
                .query_map([character], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let normalized = crate::notify::llm::identities::normalized(request);
            let matching = choices
                .into_iter()
                .filter(|(id, name)| {
                    crate::notify::llm::identities::contains_name(
                        &normalized,
                        &crate::notify::llm::identities::normalized(id),
                    ) || crate::notify::llm::identities::contains_name(
                        &normalized,
                        &crate::notify::llm::identities::normalized(name),
                    )
                })
                .collect::<Vec<_>>();
            if matching.len() > 1 {
                return Err(Error::Invalid("ambiguous_character_design"));
            }
            if let Some((id, _)) = matching.into_iter().next() {
                requested.push((character.clone(), id));
            }
        }
        Self::capture(store, characters, &requested)
    }

    fn capture(
        store: &Store,
        characters: &[String],
        requested: &[(String, String)],
    ) -> Result<Self, Error> {
        let conn = knowledge::open(store)?;
        let tx = conn.unchecked_transaction()?;
        let mut captured = Vec::new();
        let mut empty_defaults = Vec::new();
        let mut seen = BTreeSet::new();
        for character in characters
            .iter()
            .chain(requested.iter().map(|(character, _)| character))
        {
            if !seen.insert(character.clone()) {
                continue;
            }
            let explicit = requested
                .iter()
                .find(|(id, _)| id == character)
                .map(|(_, id)| id);
            let (design_id, default) = if let Some(explicit) = explicit {
                (Some(explicit.clone()), None)
            } else {
                let default = super::default_in(&tx, character)?;
                (
                    default.as_ref().and_then(|value| value.design_id.clone()),
                    default,
                )
            };
            let Some(design_id) = design_id else {
                empty_defaults.push((character.clone(), default));
                continue;
            };
            let Some(design) = super::design_in(&tx, &design_id)? else {
                return Err(Error::Revoked);
            };
            if design.character_id != *character || design.deleted || !design.enabled {
                return Err(Error::Revoked);
            }
            let mut plugins = Vec::new();
            if !capture_plugin(&tx, &design.plugin_id, &mut plugins)? {
                return Err(Error::Revoked);
            }
            let mut dependencies = Vec::new();
            let mut references = Vec::new();
            for binding in design
                .reference_bindings
                .iter()
                .filter(|binding| binding.enabled)
            {
                let handle = match &binding.source {
                    DesignReferenceSource::Association { handle } => handle.clone(),
                    DesignReferenceSource::Artwork {
                        artwork_id,
                        expected_revision,
                    } => {
                        let Some(artwork) = super::artwork_in(&tx, artwork_id)? else {
                            return Err(Error::Revoked);
                        };
                        if artwork.deleted
                            || !artwork.enabled
                            || artwork.revision != *expected_revision
                            || !artwork
                                .roles
                                .iter()
                                .any(|role| role.character_id == *character)
                            || !capture_plugin(&tx, &artwork.plugin_id, &mut plugins)?
                        {
                            return Err(Error::Revoked);
                        }
                        dependencies.push((artwork.id, artwork.revision, artwork.generation));
                        artwork.reference.ok_or(Error::NotFound)?
                    }
                };
                let stamp = characters::assets::authorized_in(store, &tx, &handle)?;
                let availability = characters::assets::availability(store, &handle);
                references.push((handle, stamp, availability));
            }
            captured.push(Captured {
                design,
                default: default
                    .map(|value| (value.character_id, value.revision, value.generation)),
                dependencies,
                plugins,
                references,
            });
            if captured.len() > 8 {
                return Err(Error::Capacity("selected_designs"));
            }
        }
        tx.commit()?;
        let snapshot = Self {
            captured,
            empty_defaults,
        };
        if !snapshot.current(store) {
            return Err(Error::Revoked);
        }
        Ok(snapshot)
    }

    pub(crate) fn designs(&self) -> Vec<CharacterDesign> {
        self.captured
            .iter()
            .map(|captured| captured.design.clone())
            .collect()
    }

    pub(crate) fn references(&self, store: &Store) -> Result<Vec<BoundReference>, Error> {
        if !self.current(store) {
            return Err(Error::Revoked);
        }
        let conn = knowledge::open(store)?;
        let tx = conn.unchecked_transaction()?;
        let mut references = Vec::new();
        for captured in &self.captured {
            for binding in captured
                .design
                .reference_bindings
                .iter()
                .filter(|binding| binding.enabled)
            {
                let mut label = binding.id.clone();
                let handle = match &binding.source {
                    DesignReferenceSource::Association { handle } => handle.clone(),
                    DesignReferenceSource::Artwork {
                        artwork_id,
                        expected_revision,
                    } => match super::record_in(&tx, &artwork_key(artwork_id))? {
                        Some(PluginRecord::Artwork(artwork))
                            if artwork.revision == *expected_revision =>
                        {
                            label = artwork.name;
                            artwork.reference.ok_or(Error::NotFound)?
                        }
                        _ => return Err(Error::Revoked),
                    },
                };
                if !handle.characters.contains(&captured.design.character_id) {
                    return Err(Error::Invalid("design_reference_character"));
                }
                characters::assets::authorized_in(store, &tx, &handle)?;
                references.push(BoundReference {
                    character_id: captured.design.character_id.clone(),
                    design_id: captured.design.id.clone(),
                    design_revision: captured.design.revision,
                    design_generation: captured.design.generation,
                    design_name: captured.design.name.clone(),
                    binding_id: binding.id.clone(),
                    label,
                    purpose: binding.purpose.clone(),
                    handle,
                });
            }
        }
        drop(tx);
        if !self.current(store) {
            return Err(Error::Revoked);
        }
        Ok(references)
    }

    pub(crate) fn current(&self, store: &Store) -> bool {
        let Ok(conn) = knowledge::open(store) else {
            return false;
        };
        let Ok(tx) = conn.unchecked_transaction() else {
            return false;
        };
        if !self.empty_defaults.iter().all(|(character, expected)| {
            match super::record_in(&tx, &default_key(character)) {
                Ok(Some(PluginRecord::Default(current))) => expected.as_ref() == Some(&current),
                Ok(None) => expected.is_none(),
                _ => false,
            }
        }) {
            return false;
        }
        let registry = if self
            .captured
            .iter()
            .any(|captured| !captured.plugins.is_empty())
        {
            match super::registry_in(&tx) {
                Ok(Some(registry)) => Some(registry),
                _ => return false,
            }
        } else {
            None
        };
        self.captured.iter().all(|captured| {
            let same_design = matches!(super::record_in(&tx, &design_key(&captured.design.id)),
                Ok(Some(PluginRecord::Design(current))) if !current.deleted && current.enabled
                    && current.revision == captured.design.revision && current.generation == captured.design.generation);
            let same_default = captured.default.as_ref().is_none_or(|(character, revision, generation)| {
                matches!(super::record_in(&tx, &default_key(character)),
                    Ok(Some(PluginRecord::Default(current))) if current.revision == *revision && current.generation == *generation
                        && current.design_id.as_deref() == Some(captured.design.id.as_str()))
            });
            same_design && same_default
                && captured.references.iter().all(|(handle, stamp, availability)| {
                    characters::assets::authorized_in(store, &tx, handle).is_ok_and(|current| current == *stamp)
                        && availability.as_ref().is_none_or(|value| value.is_current(store))
                })
                && captured.plugins.iter().all(|(id, generation)| registry.as_ref()
                    .and_then(|registry| registry.plugins.get(id))
                    .is_some_and(|plugin| plugin.installed && plugin.enabled && plugin.generation == *generation))
                && captured.dependencies.iter().all(|(id, revision, generation)| {
                    matches!(super::record_in(&tx, &artwork_key(id)),
                        Ok(Some(PluginRecord::Artwork(current))) if !current.deleted && current.enabled
                            && current.revision == *revision && current.generation == *generation)
                })
        })
    }

    pub(crate) fn guard(&self, store: Arc<Store>) -> live::Guard {
        let snapshot = self.clone();
        Arc::new(move || snapshot.current(&store))
    }
}
