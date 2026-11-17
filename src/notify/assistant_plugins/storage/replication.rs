use super::*;

pub(crate) struct Baseline {
    records: Vec<PluginRecord>,
    registry: Option<PluginRegistry>,
    pristine: bool,
}

pub(crate) fn pristine_in(conn: &Connection) -> Result<bool, Error> {
    let count: u64 = conn.query_row("SELECT COUNT(*) FROM plugin_inventory", [], |row| {
        row.get(0)
    })?;
    Ok(count == 1
        && registry_in(conn)? == Some(initial_registry(0, false, ImageSettings::default())))
}

pub(crate) fn baseline_in(conn: &Connection, pristine: bool) -> Result<Baseline, Error> {
    validate_inventory_in(conn)?;
    let mut statement =
        conn.prepare("SELECT id,kind,body,meta_json,digest FROM plugin_inventory ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut records = Vec::new();
    for row in rows {
        let (id, kind, body, raw, digest) = row?;
        let record: PluginRecord =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("plugin_record"))?;
        let expected = metadata(&record, &body);
        validate_record(&record)?;
        if id != expected.id
            || kind != record.kind()
            || serde_json::to_string(&expected).map_err(|_| Error::Invalid("plugin_metadata"))?
                != raw
            || serde_json::to_string(&record).map_err(|_| Error::Invalid("plugin_record"))? != body
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("plugin_metadata"));
        }
        records.push(record);
    }
    Ok(Baseline {
        records,
        registry: registry_in(conn)?,
        pristine: pristine && pristine_in(conn)?,
    })
}

pub(crate) fn adopt_pristine_in(
    tx: &rusqlite::Transaction<'_>,
    baseline: &Baseline,
) -> Result<(), Error> {
    if !baseline.pristine {
        return Ok(());
    }
    let current = baseline_in(tx, true)?;
    if !current.pristine || current.records != baseline.records {
        return Err(Error::Invalid("plugin_bootstrap_changed"));
    }
    let body: String = tx.query_row(
        "SELECT body FROM knowledge_staging WHERE id='plugin_plugin_registry'",
        [],
        |row| row.get(0),
    )?;
    let record: PluginRecord =
        serde_json::from_str(&body).map_err(|_| Error::Invalid("plugin_registry_missing"))?;
    if !matches!(record, PluginRecord::Registry(_)) {
        return Err(Error::Invalid("plugin_registry_missing"));
    }
    validate_record(&record)?;
    tx.execute("DELETE FROM plugin_registry", [])?;
    Ok(())
}

fn changed_owner<'registry>(
    previous: &'registry Baseline,
    current: &'registry Option<PluginRegistry>,
    id: &str,
) -> Result<(&'registry InstalledPlugin, &'registry InstalledPlugin), Error> {
    let old = previous
        .registry
        .as_ref()
        .and_then(|registry| registry.plugins.get(id))
        .ok_or(Error::Invalid("plugin_owner_missing"))?;
    let next = current
        .as_ref()
        .and_then(|registry| registry.plugins.get(id))
        .ok_or(Error::Invalid("plugin_tombstone_missing"))?;
    if next.revision <= old.revision || next.generation <= old.generation {
        return Err(Error::Invalid("plugin_owner_unchanged"));
    }
    Ok((old, next))
}

fn ownership_current(
    previous: &Baseline,
    registry: &Option<PluginRegistry>,
    old: &Option<String>,
    current: &Option<String>,
) -> Result<(), Error> {
    if old == current {
        return Ok(());
    }
    match (old, current) {
        (Some(id), None) => changed_owner(previous, registry, id).map(|_| ()),
        _ => Err(Error::Invalid("plugin_owner_changed")),
    }
}

pub(crate) fn validate_transition_in(conn: &Connection, previous: &Baseline) -> Result<(), Error> {
    let current_inventory = baseline_in(conn, false)?;
    if previous.pristine {
        return if current_inventory.registry.is_some() {
            Ok(())
        } else {
            Err(Error::Invalid("plugin_registry_missing"))
        };
    }
    let registry = &current_inventory.registry;
    let current_records = current_inventory
        .records
        .into_iter()
        .map(|record| (record.key(), record))
        .collect::<std::collections::BTreeMap<_, _>>();
    for old in &previous.records {
        let current = current_records.get(&old.key());
        if let PluginRecord::Source(source) = old {
            if current != Some(old) {
                let (old_owner, next_owner) = changed_owner(previous, registry, &source.plugin_id)?;
                match current {
                    None if !next_owner.installed || next_owner.digest != old_owner.digest => {
                        continue;
                    }
                    Some(PluginRecord::Source(next))
                        if next.plugin_id == source.plugin_id
                            && next.character_id == source.character_id
                            && next.revision <= next_owner.revision
                            && (next_owner.digest != old_owner.digest
                                || next.descriptor == source.descriptor
                                    && next.profile == source.profile
                                    && next.digest == source.digest) => {}
                    _ => return Err(Error::Invalid("plugin_source_changed")),
                }
            }
        }
        let current = current.ok_or(Error::Invalid("plugin_record_removed"))?;
        if current.revision() < old.revision()
            || current.revision() == old.revision() && current != old
        {
            return Err(Error::Invalid("plugin_record_downgrade"));
        }
        match (old, current) {
            (PluginRecord::Registry(old), PluginRecord::Registry(current)) => {
                for (id, plugin) in &old.plugins {
                    let next = current
                        .plugins
                        .get(id)
                        .ok_or(Error::Invalid("plugin_tombstone_missing"))?;
                    if next.kind != plugin.kind
                        || next.origin != plugin.origin
                        || next.revision < plugin.revision
                        || next.generation < plugin.generation
                        || next.revision == plugin.revision && next != plugin
                        || next != plugin && next.generation == plugin.generation
                    {
                        return Err(Error::Invalid("plugin_revision_downgrade"));
                    }
                }
            }
            (PluginRecord::Artwork(old), PluginRecord::Artwork(current)) => {
                if current.source_id != old.source_id
                    || current.work_id != old.work_id
                    || current.generation < old.generation
                    || current != old && current.generation == old.generation
                    || old.deleted && !current.deleted
                {
                    return Err(Error::Invalid("artwork_downgrade"));
                }
                ownership_current(previous, registry, &old.plugin_id, &current.plugin_id)?;
            }
            (PluginRecord::Design(old), PluginRecord::Design(current)) => {
                if current.character_id != old.character_id
                    || current.generation < old.generation
                    || current != old && current.generation == old.generation
                    || old.deleted && !current.deleted
                {
                    return Err(Error::Invalid("design_downgrade"));
                }
                ownership_current(previous, registry, &old.plugin_id, &current.plugin_id)?;
            }
            (PluginRecord::Default(old), PluginRecord::Default(current))
                if current.generation < old.generation
                    || current != old && current.generation == old.generation =>
            {
                return Err(Error::Invalid("design_default_downgrade"));
            }
            _ => {}
        }
    }
    Ok(())
}
