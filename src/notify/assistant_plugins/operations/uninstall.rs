use super::*;
use crate::notify::llm::characters::Association;
use crate::notify::stickers::plugin::DeleteDependency;

// One bounded SQL snapshot serves both the preview and its guarded execution.
// Retained references are examined before any owned record is changed.
struct Inventory {
    characters: BTreeMap<String, learning::Entry>,
    artworks: Vec<AdoptedArtwork>,
    designs: Vec<CharacterDesign>,
    defaults: BTreeMap<String, DesignDefault>,
    associations: Vec<(learning::Entry, Association)>,
    gallery: Vec<DeleteDependency>,
}

#[derive(Serialize)]
struct Impact {
    plugin_id: String,
    expected_revision: u64,
    impact_hash: String,
    affected_count: usize,
    members: Vec<Value>,
    references: Vec<Value>,
    gallery_references: Vec<DeleteDependency>,
}

impl Inventory {
    fn load(
        store: &Store,
        conn: &Connection,
        plugin: &InstalledPlugin,
    ) -> Result<Self, learning::Error> {
        let mut characters = BTreeMap::new();
        for member in plugin.characters.values().filter(|member| !member.deleted) {
            let entry = learning::entry_in(conn, &profiles::entry_id(&member.character_id))?
                .ok_or(learning::Error::NotFound)?;
            characters.insert(member.character_id.clone(), entry);
        }
        let artworks = records_in(conn, "plugin_artwork", 4097)?
            .into_iter()
            .filter_map(|record| match record {
                PluginRecord::Artwork(artwork) if !artwork.deleted => Some(*artwork),
                _ => None,
            })
            .collect();
        let designs = records_in(conn, "character_design", 1025)?
            .into_iter()
            .filter_map(|record| match record {
                PluginRecord::Design(design) if !design.deleted => Some(design),
                _ => None,
            })
            .collect();
        let defaults = records_in(conn, "design_default", 1025)?
            .into_iter()
            .filter_map(|record| match record {
                PluginRecord::Default(default) => Some((default.character_id.clone(), default)),
                _ => None,
            })
            .collect();
        let mut statement = conn.prepare("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_association' AND status!='\"retracted\"' ORDER BY id LIMIT 4097")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut associations = Vec::new();
        for row in rows {
            let entry: learning::Entry = serde_json::from_str(&row?)
                .map_err(|_| learning::Error::Invalid("character_association"))?;
            let association: Association = serde_json::from_str(&entry.value.text)
                .map_err(|_| learning::Error::Invalid("character_association"))?;
            if association
                .character_ids()
                .iter()
                .any(|id| characters.contains_key(*id))
            {
                associations.push((entry, association));
            }
        }
        let gallery = crate::notify::stickers::plugin::delete_impact(store, &plugin.id)
            .map_err(|_| learning::Error::Invalid("plugin_gallery_impact_unavailable"))?;
        Ok(Self {
            characters,
            artworks,
            designs,
            defaults,
            associations,
            gallery,
        })
    }

    fn impact(
        &self,
        plugin: &InstalledPlugin,
        conn: &Connection,
    ) -> Result<Impact, learning::Error> {
        let owned_artworks = self
            .artworks
            .iter()
            .filter(|artwork| artwork.plugin_id.as_deref() == Some(&plugin.id))
            .collect::<Vec<_>>();
        let mut members = Vec::new();
        for (id, entry) in &self.characters {
            let member = &plugin.characters[id];
            members.push(json!({"kind":"character","id":id,"revision":entry.revision,"enabled":member.enabled,"modified":learning::hash_json(&entry.value.text)!=member.imported_digest}));
        }
        for artwork in &owned_artworks {
            members.push(json!({"kind":"artwork","id":artwork.id,"revision":artwork.revision,"enabled":artwork.enabled}));
        }
        for design in &self.designs {
            if design.plugin_id.as_deref() == Some(&plugin.id) {
                members.push(json!({"kind":"design","id":design.id,"revision":design.revision,"enabled":design.enabled}));
            }
        }
        let mut references = self.associations.iter().map(|(entry, association)| {
            json!({"kind":"association","id":entry.id,"revision":entry.revision,"association":association})
        }).collect::<Vec<_>>();
        let artwork_ids = owned_artworks
            .iter()
            .map(|artwork| artwork.id.as_str())
            .collect::<BTreeSet<_>>();
        let owned_handles = owned_artworks
            .iter()
            .filter(|artwork| artwork.reference_owned)
            .filter_map(|artwork| artwork.reference.as_ref())
            .collect::<Vec<_>>();
        for design in &self.designs {
            let uses_artworks =
                design
                    .reference_bindings
                    .iter()
                    .any(|binding| match &binding.source {
                        DesignReferenceSource::Artwork { artwork_id, .. } => {
                            artwork_ids.contains(artwork_id.as_str())
                        }
                        DesignReferenceSource::Association { handle } => {
                            owned_handles.contains(&handle)
                        }
                    });
            if self.characters.contains_key(&design.character_id)
                || uses_artworks
                || design.plugin_id.as_deref() == Some(&plugin.id)
            {
                references.push(json!({"kind":"design","id":design.id,"character_id":design.character_id,"revision":design.revision,"plugin_id":design.plugin_id,"reference_bindings":design.reference_bindings,"default":self.defaults.get(&design.character_id)}));
            }
        }
        for artwork in owned_artworks
            .iter()
            .filter(|artwork| artwork.reference_owned)
        {
            if let Some(handle) = &artwork.reference {
                let current = learning::entry_in(conn, &handle.entry_id)?;
                references.push(json!({"kind":"owned_reference","id":handle.entry_id,"artwork_id":artwork.id,"revision":current.as_ref().map(|entry| entry.revision),"status":current.as_ref().map(|entry| entry.value.status),"handle":handle}));
            }
        }
        Ok(Impact {
            plugin_id: plugin.id.clone(),
            expected_revision: plugin.revision,
            impact_hash: learning::hash_json(&(plugin, &members, &references, &self.gallery)),
            affected_count: members.len(),
            members,
            references,
            gallery_references: self.gallery.clone(),
        })
    }
}

pub(in super::super) fn impact_in(
    store: &Store,
    conn: &Connection,
    id: &str,
) -> Result<Value, learning::Error> {
    let registry = registry_in(conn)?.ok_or(learning::Error::Invalid("plugins_not_initialized"))?;
    let plugin = registry
        .plugins
        .get(id)
        .filter(|plugin| plugin.installed)
        .ok_or(learning::Error::NotFound)?;
    let inventory = Inventory::load(store, conn, plugin)?;
    serde_json::to_value(inventory.impact(plugin, conn)?)
        .map_err(|_| learning::Error::Invalid("plugin_impact"))
}

fn protect_gallery(
    gallery: &[DeleteDependency],
    artworks: &[AdoptedArtwork],
    removed: &BTreeSet<String>,
) -> Result<(), learning::Error> {
    for reference in gallery {
        if reference.independent_copy
            || reference.artwork_ids.iter().any(|id| !removed.contains(id))
        {
            continue;
        }
        let retiring_reference = artworks
            .iter()
            .filter(|artwork| removed.contains(&artwork.id))
            .any(|artwork| {
                artwork.reference_owned
                    && artwork.reference.as_ref().is_some_and(|handle| {
                        handle.entry_id == reference.entry_id
                            && handle.revision == reference.revision
                    })
            });
        if !retiring_reference {
            return Err(learning::Error::Invalid("plugin_gallery_reference_pinned"));
        }
    }
    Ok(())
}

pub(super) fn protect_gallery_deletions(
    store: &Store,
    conn: &Connection,
    plugin_id: &str,
    removed: &BTreeSet<String>,
) -> Result<(), learning::Error> {
    if removed.is_empty() {
        return Ok(());
    }
    let gallery = crate::notify::stickers::plugin::delete_impact(store, plugin_id)
        .map_err(|_| learning::Error::Invalid("plugin_gallery_impact_unavailable"))?;
    let artworks = removed
        .iter()
        .map(|id| artwork_in(conn, id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    protect_gallery(&gallery, &artworks, removed)
}

struct Removal {
    characters: BTreeSet<String>,
    artworks: BTreeSet<String>,
    designs: BTreeSet<String>,
}

impl Removal {
    fn plan(
        inventory: &Inventory,
        id: &str,
        mode: Disposition,
        choices: &BTreeMap<String, Disposition>,
    ) -> Result<Self, learning::Error> {
        let mut allowed = BTreeSet::new();
        let mut removed = Self {
            characters: BTreeSet::new(),
            artworks: BTreeSet::new(),
            designs: BTreeSet::new(),
        };
        for (kind, ids, destination) in [
            (
                "character",
                inventory.characters.keys().collect::<Vec<_>>(),
                &mut removed.characters,
            ),
            (
                "artwork",
                inventory
                    .artworks
                    .iter()
                    .filter(|artwork| artwork.plugin_id.as_deref() == Some(id))
                    .map(|artwork| &artwork.id)
                    .collect(),
                &mut removed.artworks,
            ),
            (
                "design",
                inventory
                    .designs
                    .iter()
                    .filter(|design| design.plugin_id.as_deref() == Some(id))
                    .map(|design| &design.id)
                    .collect(),
                &mut removed.designs,
            ),
        ] {
            for id in ids {
                let key = format!("{kind}:{id}");
                if choices.get(&key).copied().unwrap_or(mode) == Disposition::Delete {
                    destination.insert(id.clone());
                }
                allowed.insert(key);
            }
        }
        if choices.keys().any(|key| !allowed.contains(key)) {
            return Err(learning::Error::Invalid("plugin_disposition"));
        }
        for design in &inventory.designs {
            if removed.designs.contains(&design.id) {
                continue;
            }
            if removed.characters.contains(&design.character_id) {
                return Err(learning::Error::Invalid(
                    "uninstall_retained_character_design",
                ));
            }
            for binding in &design.reference_bindings {
                match &binding.source {
                    DesignReferenceSource::Artwork { artwork_id, .. }
                        if removed.artworks.contains(artwork_id) =>
                    {
                        return Err(learning::Error::Invalid(
                            "uninstall_retained_design_reference",
                        ));
                    }
                    DesignReferenceSource::Association { handle }
                        if inventory.artworks.iter().any(|artwork| {
                            removed.artworks.contains(&artwork.id)
                                && artwork.reference_owned
                                && artwork.reference.as_ref() == Some(handle)
                        }) =>
                    {
                        return Err(learning::Error::Invalid("artwork_design_reference"))
                    }
                    _ => {}
                }
            }
        }
        protect_gallery(&inventory.gallery, &inventory.artworks, &removed.artworks)?;
        Ok(removed)
    }
}

pub(super) fn execute(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    id: &str,
    hash: &str,
    mode: Disposition,
    choices: &BTreeMap<String, Disposition>,
) -> Result<Change, learning::Error> {
    let before = registry
        .plugins
        .get(id)
        .filter(|plugin| plugin.installed)
        .ok_or(learning::Error::NotFound)?;
    if before.origin == "system" {
        return Err(learning::Error::Invalid("system_plugin_reset_only"));
    }
    check_revision(before.revision, edit.expected_revision)?;
    let inventory = Inventory::load(edit.store, edit.tx, before)?;
    if inventory.impact(before, edit.tx)?.impact_hash != hash {
        return Err(learning::Error::ImpactChanged);
    }
    let removed = Removal::plan(&inventory, id, mode, choices)?;
    let mut retained_revisions = BTreeMap::new();
    for artwork in &inventory.artworks {
        if artwork.plugin_id.as_deref() == Some(id) && !removed.artworks.contains(&artwork.id) {
            retained_revisions.insert(
                artwork.id.as_str(),
                (artwork.revision, advance(artwork.revision)?),
            );
        }
    }
    let mut count = 0;
    for mut design in inventory.designs {
        let owned = design.plugin_id.as_deref() == Some(id);
        let mut changed = owned;
        if owned {
            design.plugin_id = None;
            design.deleted = removed.designs.contains(&design.id);
            design.enabled &= !design.deleted;
            if design.deleted {
                clear_default_in(edit.tx, &design.character_id, &design.id)?;
            }
            count += 1;
        }
        if !design.deleted {
            for binding in &mut design.reference_bindings {
                if let DesignReferenceSource::Artwork {
                    artwork_id,
                    expected_revision,
                } = &mut binding.source
                {
                    if let Some((previous, next)) = retained_revisions.get(artwork_id.as_str()) {
                        // Detachment preserves an exact current binding. It cannot
                        // authorize a previously stale source revision.
                        if expected_revision == previous {
                            *expected_revision = *next;
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            design.revision = advance(design.revision)?;
            design.generation = advance(design.generation)?;
            design.updated_at = edit.at;
            save_in(edit.tx, PluginRecord::Design(design))?;
        }
    }
    for (character, entry) in inventory.characters {
        if removed.characters.contains(&character) {
            learning::retire_character_in(edit.tx, entry, edit.operation)?;
        } else {
            set_character_status(
                edit.tx,
                &character,
                before.characters[&character].enabled,
                edit.operation,
            )?;
        }
        count += 1;
    }
    references::retire_owned_in(
        edit.tx,
        &inventory
            .artworks
            .iter()
            .filter(|artwork| removed.artworks.contains(&artwork.id))
            .collect::<Vec<_>>(),
        edit.operation,
    )?;
    for mut artwork in inventory.artworks {
        if artwork.plugin_id.as_deref() != Some(id) {
            continue;
        }
        if removed.artworks.contains(&artwork.id) {
            artwork.deleted = true;
            artwork.enabled = false;
        }
        artwork.plugin_id = None;
        artwork.revision = advance(artwork.revision)?;
        artwork.generation = advance(artwork.generation)?;
        artwork.updated_at = edit.at;
        save_in(edit.tx, PluginRecord::Artwork(Box::new(artwork)))?;
        count += 1;
    }
    remove_sources_in(edit.tx, id)?;
    let plugin = registry
        .plugins
        .get_mut(id)
        .ok_or(learning::Error::NotFound)?;
    plugin.installed = false;
    plugin.enabled = false;
    plugin.revision = advance(plugin.revision)?;
    plugin.generation = advance(plugin.generation)?;
    plugin.characters.clear();
    Ok((id.into(), plugin.generation, count))
}
