use super::*;

pub(super) fn save(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    artwork: &AdoptedArtwork,
) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let at = edit.at;
    if artwork.id != artwork_id(&artwork.source_id, &artwork.work_id) {
        return Err(learning::Error::Invalid("artwork_identity"));
    }
    let before = artwork_in(tx, &artwork.id)?;
    check_revision(
        before.as_ref().map_or(0, |value| value.revision),
        edit.expected_revision,
    )?;
    if before.as_ref().is_some_and(|value| value.deleted) {
        return Err(learning::Error::Revoked);
    }
    let mut value = artwork.clone();
    let unlink_owned = before.as_ref().is_some_and(|before| before.reference_owned)
        && value.reference.is_none()
        && !value.reference_owned;
    if before.as_ref().is_some_and(|before| {
        before.plugin_id != value.plugin_id
            || before.source_id != value.source_id
            || before.work_id != value.work_id
            || !unlink_owned
                && (before.reference_owned != value.reference_owned
                    || before.reference_owned
                        && (before.reference != value.reference || before.roles != value.roles))
    }) {
        return Err(learning::Error::Invalid("artwork_identity"));
    }
    if before.is_none() && value.reference_owned {
        return Err(learning::Error::Invalid("artwork_owned_reference"));
    }
    if unlink_owned {
        references::retire_owned_in(
            tx,
            &[before.as_ref().ok_or(learning::Error::NotFound)?],
            edit.operation,
        )?;
    }
    verify_owner(registry, value.plugin_id.as_deref())?;
    validate_artwork_source(store, tx, &value, before.as_ref())?;
    value.revision = advance(edit.expected_revision)?;
    value.generation = advance(before.as_ref().map_or(0, |value| value.generation))?;
    value.updated_at = at;
    value.deleted = false;
    if let Some(handle) = &value.reference {
        if handle.audience != learning::Audience::Global
            || value.roles.is_empty()
            || value
                .roles
                .iter()
                .any(|role| !handle.characters.contains(&role.character_id))
        {
            return Err(learning::Error::Invalid("artwork_reference_character"));
        }
        if !before
            .as_ref()
            .is_some_and(|before| before.reference.as_ref() == Some(handle))
        {
            if !reference_stamp(store, handle)?.is_empty() {
                return Err(learning::Error::Invalid(
                    "artwork_reference_owned_elsewhere",
                ));
            }
            crate::notify::llm::characters::assets::authorized(store, handle)?;
        }
    }
    let id = value
        .plugin_id
        .clone()
        .unwrap_or_else(|| "independent".into());
    let generation = value.generation;
    save_in(tx, PluginRecord::Artwork(Box::new(value)))?;
    Ok((id, generation, 1))
}

pub(super) fn bind(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    artwork_id: &str,
    character_id: &str,
    sha256: &str,
) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let at = edit.at;
    let mut artwork = artwork_in(tx, artwork_id)?.ok_or(learning::Error::NotFound)?;
    check_revision(artwork.revision, edit.expected_revision)?;
    if artwork.deleted
        || !artwork.enabled
        || artwork.roles.is_empty()
        || artwork.roles.len() > 4
        || !artwork
            .roles
            .iter()
            .any(|role| role.character_id == *character_id)
        || !knowledge::replication::valid_receipt(sha256)
    {
        return Err(learning::Error::Invalid("artwork_reference_character"));
    }
    verify_owner(registry, artwork.plugin_id.as_deref())?;
    let uploaded = crate::notify::stickers::references::uploaded(store, &format!("r{sha256}"))
        .map_err(|_| learning::Error::Invalid("character_asset_unavailable"))?
        .ok_or(learning::Error::NotFound)?;
    if crate::notify::stickers::read(store, &uploaded.file).is_none() {
        return Err(learning::Error::Invalid("character_asset_unavailable"));
    }
    let mut depicted = Vec::new();
    for role in &artwork.roles {
        let entry = learning::entry_in(tx, &profiles::entry_id(&role.character_id))?
            .ok_or(learning::Error::NotFound)?;
        if entry.value.kind != learning::Kind::CharacterProfile
            || entry.value.status == learning::Status::Retracted
            || retired(tx, &role.character_id)?
        {
            return Err(learning::Error::Revoked);
        }
        depicted.push(crate::notify::llm::characters::Depiction {
            character_id: role.character_id.to_owned(),
            region: "图中人物".into(),
            role: "外观参考".into(),
        });
    }
    let association = crate::notify::llm::characters::Association::Asset {
        sha256: sha256.to_owned(),
        depicted,
        variant: String::new(),
        source: format!("插件作品 {}", artwork.id),
        reference: true,
    };
    let (mut value, evidence) = crate::notify::llm::characters::prepare_association(
        store,
        association,
        learning::Audience::Global,
        &edit.operation.id,
        false,
    )?;
    value.status = learning::Status::UserConfirmed;
    let existing = learning::entry_in(tx, &value.identity())?;
    let (entry, owned) = if let Some(entry) = existing {
        for record in records_in(tx, "plugin_artwork", 4097)? {
            if let PluginRecord::Artwork(other) = record {
                if other.id != artwork.id
                    && other.reference_owned
                    && other
                        .reference
                        .as_ref()
                        .is_some_and(|handle| handle.entry_id == entry.id)
                {
                    return Err(learning::Error::Invalid(
                        "artwork_reference_owned_elsewhere",
                    ));
                }
            }
        }
        let saved: crate::notify::llm::characters::Association =
            serde_json::from_str(&entry.value.text)
                .map_err(|_| learning::Error::Invalid("character_association"))?;
        let desired_ids = artwork
            .roles
            .iter()
            .map(|role| role.character_id.as_str())
            .collect::<Vec<_>>();
        if entry.value.kind != learning::Kind::CharacterAssociation
            || entry.value.status != learning::Status::UserConfirmed
            || !matches!(&saved, crate::notify::llm::characters::Association::Asset { sha256: hash, reference: true, .. } if hash == sha256)
            || saved.character_ids() != desired_ids
        {
            return Err(learning::Error::Invalid("artwork_reference_conflict"));
        }
        let owned = artwork.reference_owned
            && artwork
                .reference
                .as_ref()
                .is_some_and(|handle| handle.entry_id == entry.id);
        (entry, owned)
    } else {
        (
            learning::update_typed_in(tx, 0, value, evidence, edit.operation)?,
            true,
        )
    };
    let handle = crate::notify::llm::characters::assets::Handle {
        entry_id: entry.id,
        revision: entry.revision,
        sha256: sha256.to_owned(),
        audience: entry.value.audience,
        characters: artwork
            .roles
            .iter()
            .map(|role| role.character_id.to_owned())
            .collect(),
    };
    if artwork.reference.as_ref() == Some(&handle) {
        return Ok((
            artwork.plugin_id.unwrap_or_else(|| "independent".into()),
            artwork.generation,
            0,
        ));
    }
    references::retire_owned_in(tx, &[&artwork], edit.operation)?;
    artwork.reference = Some(handle);
    artwork.reference_owned = owned;
    artwork.revision = advance(artwork.revision)?;
    artwork.generation = advance(artwork.generation)?;
    artwork.updated_at = at;
    let owner = artwork
        .plugin_id
        .clone()
        .unwrap_or_else(|| "independent".into());
    let generation = artwork.generation;
    save_in(tx, PluginRecord::Artwork(Box::new(artwork)))?;
    Ok((owner, generation, 1))
}

pub(super) fn import(
    edit: &Edit<'_, '_>,
    registry: &mut PluginRegistry,
    artwork: &AdoptedArtwork,
    import: &crate::notify::stickers::plugin::ImportIdentity,
) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let plugin = registry
        .plugins
        .get(&import.plugin_id)
        .filter(|plugin| {
            plugin.installed && plugin.enabled && plugin.generation == import.plugin_generation
        })
        .ok_or(learning::Error::Revoked)?;
    if !import.valid()
        || artwork.plugin_id.as_deref() != Some(plugin.id.as_str())
        || artwork.id != import.artwork_id
        || artwork.source_id != import.source_id
        || artwork.work_id != import.work_id
        || artwork.content_digest != import.content_digest
        || artwork.deleted
        || !artwork.enabled
    {
        return Err(learning::Error::Invalid("plugin_sticker_identity"));
    }
    let before = artwork_in(tx, &artwork.id)?;
    check_revision(
        before.as_ref().map_or(0, |value| value.revision),
        edit.expected_revision,
    )?;
    validate_artwork_source(store, tx, artwork, before.as_ref())?;
    if let Some(before) = before {
        if before.deleted
            || !before.enabled
            || before.plugin_id != artwork.plugin_id
            || artwork_provenance(&before) != artwork_provenance(artwork)
            || before.roles != artwork.roles
        {
            return Err(learning::Error::Invalid("plugin_sticker_artwork_changed"));
        }
        return Ok((plugin.id.clone(), before.generation, 0));
    }
    save(edit, registry, artwork)
}

pub(super) fn delete(edit: &Edit<'_, '_>, id: &str) -> Result<Change, learning::Error> {
    let store = edit.store;
    let tx = edit.tx;
    let at = edit.at;
    let mut value = artwork_in(tx, id)?.ok_or(learning::Error::NotFound)?;
    check_revision(value.revision, edit.expected_revision)?;
    if let Some(plugin_id) = &value.plugin_id {
        protect_gallery_deletions(store, tx, plugin_id, &BTreeSet::from([id.to_owned()]))?;
    }
    for record in records_in(tx, "character_design", 1025)? {
        if let PluginRecord::Design(design) = record {
            if !design.deleted
                && design.reference_bindings.iter().any(|binding| {
                    matches!(&binding.source, DesignReferenceSource::Artwork { artwork_id, .. } if artwork_id == id)
                })
            {
                return Err(learning::Error::Invalid("artwork_design_reference"));
            }
        }
    }
    references::retire_owned_in(tx, &[&value], edit.operation)?;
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
    save_in(tx, PluginRecord::Artwork(Box::new(value)))?;
    Ok((owner, generation, 1))
}

fn artwork_provenance(value: &AdoptedArtwork) -> String {
    learning::hash_json(
        &json!({"source":value.source_id,"work":value.work_id,"slug":value.slug,"catalogue":value.catalogue_stamp,"content":value.content_digest,"name":value.name,"description":value.description,"types":value.types,"tags":value.tags,"author":value.author,"credit":value.submission_credit,"rights":value.rights,"work_url":value.work_url,"source_url":value.original_source_url,"preview":value.preview_url,"original":value.original_url,"license":value.license,"note":value.license_note}),
    )
}

fn validate_artwork_source(
    store: &Store,
    conn: &Connection,
    value: &AdoptedArtwork,
    before: Option<&AdoptedArtwork>,
) -> Result<(), learning::Error> {
    if before.is_some_and(|before| {
        artwork_provenance(before) == artwork_provenance(value)
            && value.roles.iter().all(|role| {
                before
                    .roles
                    .iter()
                    .any(|old| old.character_id == role.character_id)
            })
    }) {
        return Ok(());
    }
    let plugin = value
        .plugin_id
        .as_deref()
        .ok_or(learning::Error::Invalid("artwork_source_required"))?;
    let source = source_in(conn, plugin, "")?.ok_or(learning::Error::NotFound)?;
    if source.descriptor.id != value.source_id {
        return Err(learning::Error::Invalid("artwork_source_identity"));
    }
    let work = source::cached_work(
        store,
        &source.descriptor,
        &value.work_id,
        &value.catalogue_stamp,
        &value.content_digest,
    )
    .map_err(|_| learning::Error::CatalogueChanged)?;
    if value.slug != work.slug
        || value.name != work.title
        || value.description != work.description
        || value.types != work.types
        || value.tags != work.tags
        || value.author != work.author
        || value.submission_credit != work.submission_credit
        || value.rights != work.rights
        || value.work_url != work.work_url
        || value.original_source_url != work.source_url.unwrap_or_default()
        || value.preview_url != work.preview_url
        || value.original_url != work.original_url
        || value.license != work.license_kind
        || value.license_note != work.license_note
        || value
            .roles
            .iter()
            .any(|role| !work.character_ids.contains(&role.character_id))
    {
        return Err(learning::Error::Invalid("artwork_source_changed"));
    }
    Ok(())
}
