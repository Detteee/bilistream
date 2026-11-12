use super::*;

pub(super) fn save(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    design: &CharacterDesign,
) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let at = edit.at;
    let before = design_in(tx, &design.id)?;
    check_revision(
        before.as_ref().map_or(0, |value| value.revision),
        edit.expected_revision,
    )?;
    if before.as_ref().is_some_and(|value| value.deleted) {
        return Err(learning::Error::Revoked);
    }
    if before.as_ref().is_some_and(|value| {
        value.character_id != design.character_id || value.plugin_id != design.plugin_id
    }) {
        return Err(learning::Error::Invalid("design_identity"));
    }
    verify_owner(registry, design.plugin_id.as_deref())?;
    if learning::entry_in(tx, &profiles::entry_id(&design.character_id))?.is_none_or(|entry| {
        entry.value.kind != learning::Kind::CharacterProfile
            || entry.value.status == learning::Status::Retracted
    }) || retired(tx, &design.character_id)?
    {
        return Err(learning::Error::Revoked);
    }
    let mut value = design.clone();
    value.revision = advance(edit.expected_revision)?;
    value.generation = advance(before.as_ref().map_or(0, |value| value.generation))?;
    value.updated_at = at;
    value.deleted = false;
    for binding in &value.reference_bindings {
        match &binding.source {
            DesignReferenceSource::Association { handle } => {
                if handle.audience != learning::Audience::Global
                    || !handle.characters.contains(&value.character_id)
                {
                    return Err(learning::Error::Invalid("design_reference_character"));
                }
                if !before.as_ref().is_some_and(|before| {
                    before
                        .reference_bindings
                        .iter()
                        .any(|old| old.source == binding.source)
                }) {
                    crate::notify::llm::characters::assets::authorized(store, handle)?;
                }
            }
            DesignReferenceSource::Artwork {
                artwork_id,
                expected_revision,
            } => {
                let artwork = artwork_in(tx, artwork_id)?.ok_or(learning::Error::NotFound)?;
                check_revision(artwork.revision, *expected_revision)?;
                if artwork.deleted
                    || !artwork
                        .roles
                        .iter()
                        .any(|role| role.character_id == value.character_id)
                {
                    return Err(learning::Error::Invalid("design_artwork"));
                }
            }
        }
    }
    if !value.enabled {
        clear_default_in(tx, &value.character_id, &value.id)?;
    }
    let owner = value
        .plugin_id
        .clone()
        .unwrap_or_else(|| "independent".into());
    let generation = value.generation;
    save_in(tx, PluginRecord::Design(value))?;
    Ok((owner, generation, 1))
}

pub(super) fn delete(edit: &Edit<'_, '_>, id: &str) -> Result<Change, learning::Error> {
    let tx = edit.tx;
    let at = edit.at;
    let mut value = design_in(tx, id)?.ok_or(learning::Error::NotFound)?;
    check_revision(value.revision, edit.expected_revision)?;
    clear_default_in(tx, &value.character_id, id)?;
    value.deleted = true;
    value.enabled = false;
    value.revision = advance(value.revision)?;
    value.generation = advance(value.generation)?;
    value.updated_at = at;
    let owner = value
        .plugin_id
        .clone()
        .unwrap_or_else(|| "independent".into());
    let generation = value.generation;
    save_in(tx, PluginRecord::Design(value))?;
    Ok((owner, generation, 1))
}

pub(super) fn set_default(
    edit: &Edit<'_, '_>,
    character_id: &str,
    design_id: &Option<String>,
) -> Result<Change, learning::Error> {
    let tx = edit.tx;
    let at = edit.at;
    let before = default_in(tx, character_id)?;
    check_revision(
        before.as_ref().map_or(0, |value| value.revision),
        edit.expected_revision,
    )?;
    if let Some(id) = design_id {
        let design = design_in(tx, id)?.ok_or(learning::Error::NotFound)?;
        if design.character_id != *character_id || design.deleted || !design.enabled {
            return Err(learning::Error::Invalid("default_design_unavailable"));
        }
        if retired(tx, character_id)? {
            return Err(learning::Error::Revoked);
        }
    }
    let value = DesignDefault {
        character_id: character_id.to_owned(),
        design_id: design_id.to_owned(),
        revision: advance(edit.expected_revision)?,
        generation: advance(before.map_or(0, |value| value.generation))?,
        updated_at: at,
    };
    let generation = value.generation;
    save_in(tx, PluginRecord::Default(value))?;
    Ok(("independent".into(), generation, 1))
}

pub(super) fn clear_default_in(
    tx: &Transaction<'_>,
    character: &str,
    id: &str,
) -> Result<(), learning::Error> {
    if let Some(mut default) =
        default_in(tx, character)?.filter(|default| default.design_id.as_deref() == Some(id))
    {
        default.design_id = None;
        default.revision = advance(default.revision)?;
        default.generation = advance(default.generation)?;
        default.updated_at = crate::storage::now();
        save_in(tx, PluginRecord::Default(default))?;
    }
    Ok(())
}
