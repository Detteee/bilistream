use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations as operations;
use rusqlite::{Connection, Transaction};

use super::{registry_in, AdoptedArtwork, PluginRecord};
use crate::notify::llm::{characters::assets::Handle, knowledge};
use crate::storage::Store;

pub(crate) fn reference_stamp(store: &Store, handle: &Handle) -> Result<String, Error> {
    let database = knowledge::open(store)?;
    let conn = database.unchecked_transaction()?;
    reference_stamp_in(&conn, handle)
}

pub(crate) fn reference_stamp_in(conn: &Connection, handle: &Handle) -> Result<String, Error> {
    let mut statement = conn.prepare("SELECT json_extract(body,'$.value.id') FROM plugin_artworks WHERE json_extract(body,'$.value.reference_owned')=1 AND json_extract(body,'$.value.reference.entry_id')=?1 AND json_extract(body,'$.value.reference.revision')=?2 ORDER BY id LIMIT 4097")?;
    let keys = statement
        .query_map(rusqlite::params![handle.entry_id, handle.revision], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Ok(String::new());
    }
    if keys.len() > 4096 {
        return Err(Error::Capacity("plugin_artwork"));
    }
    let registry = registry_in(conn)?.ok_or(Error::Revoked)?;
    let mut dependencies = Vec::new();
    for key in keys {
        let Some(PluginRecord::Artwork(artwork)) =
            super::record_in(conn, &super::artwork_key(&key))?
        else {
            return Err(Error::Revoked);
        };
        if artwork.deleted || !artwork.enabled || artwork.reference.as_ref() != Some(handle) {
            return Err(Error::Revoked);
        }
        let generation = match &artwork.plugin_id {
            Some(id) => Some(
                registry
                    .plugins
                    .get(id)
                    .filter(|plugin| plugin.installed && plugin.enabled)
                    .ok_or(Error::Revoked)?
                    .generation,
            ),
            None => None,
        };
        dependencies.push((
            artwork.id,
            artwork.revision,
            artwork.generation,
            artwork.plugin_id,
            generation,
        ));
    }
    Ok(operations::hash_json(&dependencies))
}

pub(crate) fn association_edit_allowed(store: &Store, entry_id: &str) -> bool {
    knowledge::open(store).is_ok_and(|conn| conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM plugin_artworks WHERE json_extract(body,'$.value.reference_owned')=1 AND json_extract(body,'$.value.deleted')=0 AND json_extract(body,'$.value.reference.entry_id')=?1)",
        [entry_id], |row| row.get::<_, bool>(0),
    ).unwrap_or(false))
}

pub(super) fn retire_owned_in(
    tx: &Transaction<'_>,
    artworks: &[&AdoptedArtwork],
    operation: &operations::OperationKey,
) -> Result<(), Error> {
    if !artworks.iter().any(|artwork| artwork.reference_owned) {
        return Ok(());
    }
    let designs = super::records_in(tx, "character_design", 1025)?;
    for artwork in artworks.iter().filter(|artwork| artwork.reference_owned) {
        let handle = artwork
            .reference
            .as_ref()
            .ok_or(Error::Invalid("artwork_owned_reference"))?;
        let Some(entry) =
            crate::notify::llm::characters::storage::association_in(tx, &handle.entry_id)?
        else {
            continue;
        };
        if entry.revision != handle.revision || !entry.status.usable() {
            continue;
        }
        let used = designs.iter().any(|record| {
            let PluginRecord::Design(design) = record else {
                return false;
            };
            !design.deleted
                && design
                    .reference_bindings
                    .iter()
                    .any(|binding| match &binding.source {
                        super::DesignReferenceSource::Association { handle: reference } => {
                            reference == handle
                        }
                        super::DesignReferenceSource::Artwork { artwork_id, .. } => {
                            artwork_id == &artwork.id
                        }
                    })
        });
        if used {
            return Err(Error::Invalid("artwork_design_reference"));
        }
        crate::notify::llm::characters::save_association_in(
            tx,
            entry.association,
            entry.audience,
            entry.revision,
            operation,
            false,
        )?;
    }
    Ok(())
}
