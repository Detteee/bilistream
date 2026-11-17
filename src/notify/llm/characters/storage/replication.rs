//! Character replica adoption and rollback guards. Only untouched installation
//! defaults may yield their initialization timestamp to the selected writer.
use std::collections::BTreeMap;

use super::*;

pub(crate) struct Baseline {
    state: Option<State>,
    records: BTreeMap<String, (u64, String)>,
    denials: BTreeMap<String, (u64, String)>,
    pristine: bool,
}

fn state_metadata(body: &str) -> Result<knowledge::DocMeta, Error> {
    let state: State = serde_json::from_str(body).map_err(|_| Error::Invalid("character_state"))?;
    if state.initialized_at == 0
        || state.initialized_at > i64::MAX as u64
        || encode(&state)? != body
    {
        return Err(Error::Invalid("character_state"));
    }
    Ok(metadata(
        "character_state".into(),
        body,
        1,
        state.initialized_at,
        state.initialized_at,
    ))
}

fn validated_metadata(id: &str, body: &str) -> Result<knowledge::DocMeta, Error> {
    if id == "character_state" {
        return state_metadata(body);
    }
    let (entry_id, revision, created_at, updated_at, canonical) =
        if id.starts_with("character_profile_") {
            let record: profiles::StoredProfile =
                serde_json::from_str(body).map_err(|_| Error::Invalid("character_profile"))?;
            validate_profile(&record)?;
            (
                format!("character_profile_{}", record.entry_id),
                record.revision,
                record.created_at,
                record.updated_at,
                encode(&record)?,
            )
        } else if id.starts_with("character_association_") {
            let record: AssociationRecord =
                serde_json::from_str(body).map_err(|_| Error::Invalid("character_association"))?;
            validate_association(&record)?;
            (
                format!("character_association_{}", record.id),
                record.revision,
                record.created_at,
                record.updated_at,
                encode(&record)?,
            )
        } else if id.starts_with("character_denial_") {
            let denial: Denial =
                serde_json::from_str(body).map_err(|_| Error::Invalid("character_denial"))?;
            validate_denial(&denial)?;
            (
                format!("character_denial_{}", denial.entry_id),
                denial.revision,
                denial.at,
                denial.at,
                encode(&denial)?,
            )
        } else {
            return Err(Error::Invalid("character_identity"));
        };
    if entry_id != id || canonical != body {
        return Err(Error::Invalid("character_encoding"));
    }
    Ok(metadata(entry_id, body, revision, created_at, updated_at))
}

pub(super) fn validate_stored_in(conn: &Connection) -> Result<(), Error> {
    let mut statement =
        conn.prepare("SELECT id,bytes,meta_json,digest,body FROM character_inventory")?;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, usize>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })? {
        let (id, bytes, raw, digest, body) = row?;
        let meta = validated_metadata(&id, &body)?;
        if bytes != body.len()
            || encode(&meta)? != raw
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("character_metadata"));
        }
    }
    let resurrected: bool = conn.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM character_profiles p JOIN character_denials d
             ON d.entry_id=json_extract(p.body,'$.entry_id') WHERE p.status!='\"retracted\"'
           UNION ALL SELECT 1 FROM character_associations a JOIN character_denials d
             ON d.entry_id=a.entry_id WHERE a.status!='\"retracted\"'
         )",
        [],
        |row| row.get(0),
    )?;
    if resurrected {
        return Err(Error::Invalid("character_retired_identity"));
    }
    Ok(())
}

pub(crate) fn pristine_in(conn: &Connection) -> Result<bool, Error> {
    Ok(baseline_in(conn, true)?.pristine)
}

pub(crate) fn baseline_in(conn: &Connection, pristine: bool) -> Result<Baseline, Error> {
    validate_inventory_in(conn)?;
    let state = state_in(conn)?;
    let mut records = BTreeMap::new();
    let mut denials = BTreeMap::new();
    let mut statement = conn.prepare(
        "SELECT id,meta_json,digest FROM character_profiles UNION ALL
         SELECT id,meta_json,digest FROM character_associations UNION ALL
         SELECT id,meta_json,digest FROM character_denials ORDER BY id",
    )?;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (id, raw, digest) = row?;
        let meta: knowledge::DocMeta =
            serde_json::from_str(&raw).map_err(|_| Error::Invalid("character_metadata"))?;
        if id.starts_with("character_denial_") {
            denials.insert(id, (meta.revision, digest));
        } else {
            records.insert(id, (meta.revision, digest));
        }
    }
    let mut default_only = false;
    if let Some(state) = &state {
        let seeds = profiles::seeds();
        if pristine && denials.is_empty() && records.len() == seeds.len() {
            default_only = true;
            for profile in seeds {
                let expected = profiles::StoredProfile {
                    entry_id: profiles::entry_id(&profile.id),
                    profile,
                    revision: 1,
                    status: Status::UserConfirmed,
                    created_at: state.initialized_at,
                    updated_at: state.initialized_at,
                    author: Authorship {
                        principal: "installation".into(),
                        operation_id: "initial_characters".into(),
                    },
                };
                if profile_in(conn, &expected.profile.id)?.as_ref() != Some(&expected) {
                    default_only = false;
                    break;
                }
            }
        }
    }
    Ok(Baseline {
        state,
        records,
        denials,
        pristine: default_only,
    })
}

pub(crate) fn adopt_pristine_in(tx: &Transaction<'_>, before: &Baseline) -> Result<(), Error> {
    if !before.pristine {
        return Ok(());
    }
    let held = baseline_in(tx, true)?;
    if !held.pristine
        || held.state != before.state
        || held.records != before.records
        || held.denials != before.denials
    {
        return Err(Error::Invalid("character_bootstrap_changed"));
    }
    let incoming: Option<String> = tx
        .query_row(
            "SELECT body FROM knowledge_staging WHERE id='character_state'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    state_metadata(
        incoming
            .as_deref()
            .ok_or(Error::Invalid("character_state_missing"))?,
    )?;
    tx.execute("DELETE FROM character_profiles", [])?;
    tx.execute("DELETE FROM character_state", [])?;
    Ok(())
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    if validated_metadata(&meta.id, body)? != *meta
        || knowledge::replication::document_digest(&encode(meta)?, body) != digest
    {
        return Err(Error::Invalid("character_metadata"));
    }
    let previous: Option<(String, String)> = tx
        .query_row(
            "SELECT meta_json,body FROM character_inventory WHERE id=?1",
            [&meta.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((raw, old_body)) = previous {
        let old: knowledge::DocMeta =
            serde_json::from_str(&raw).map_err(|_| Error::Invalid("character_metadata"))?;
        if meta.id == "character_state" || meta.id.starts_with("character_denial_") {
            if old_body != body {
                return Err(Error::Invalid("character_immutable_record"));
            }
            return Ok(());
        }
        if meta.revision < old.revision
            || meta.revision == old.revision && old_body != body
            || meta.created_at != old.created_at
        {
            return Err(Error::Invalid("character_record_downgrade"));
        }
        let old_status = if meta.id.starts_with("character_profile_") {
            serde_json::from_str::<profiles::StoredProfile>(&old_body)
                .map_err(|_| Error::Invalid("character_profile"))?
                .status
        } else {
            serde_json::from_str::<AssociationRecord>(&old_body)
                .map_err(|_| Error::Invalid("character_association"))?
                .status
        };
        if old_status == Status::Retracted && old_body != body {
            return Err(Error::Invalid("character_retired_identity"));
        }
    }
    if meta.id == "character_state" {
        let state: State =
            serde_json::from_str(body).map_err(|_| Error::Invalid("character_state"))?;
        write_state_in(tx, &state)
    } else if meta.id.starts_with("character_profile_") {
        let record: profiles::StoredProfile =
            serde_json::from_str(body).map_err(|_| Error::Invalid("character_profile"))?;
        if record.status != Status::Retracted && denied_in(tx, &record.entry_id)? {
            return Err(Error::Invalid("character_retired_identity"));
        }
        write_profile_in(tx, &record)
    } else if meta.id.starts_with("character_association_") {
        let record: AssociationRecord =
            serde_json::from_str(body).map_err(|_| Error::Invalid("character_association"))?;
        if record.status != Status::Retracted && denied_in(tx, &record.id)? {
            return Err(Error::Invalid("character_retired_identity"));
        }
        write_association_in(tx, &record)
    } else {
        let denial: Denial =
            serde_json::from_str(body).map_err(|_| Error::Invalid("character_denial"))?;
        write_denial_in(tx, &denial)
    }
}

pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let removed_guard: bool = tx.query_row(
        "SELECT EXISTS(
          SELECT 1 FROM character_state WHERE id NOT IN(SELECT id FROM knowledge_staging)
          UNION ALL SELECT 1 FROM character_denials WHERE id NOT IN(SELECT id FROM knowledge_staging)
        )",
        [],
        |row| row.get(0),
    )?;
    if removed_guard {
        return Err(Error::Invalid("character_guard_removed"));
    }
    let removed_live: bool = tx.query_row(
        "SELECT EXISTS(
          SELECT 1 FROM character_profiles p WHERE p.id NOT IN(SELECT id FROM knowledge_staging)
            AND NOT EXISTS(SELECT 1 FROM character_denials d
              WHERE d.entry_id=json_extract(p.body,'$.entry_id') AND json_extract(d.body,'$.revision')>=p.revision)
          UNION ALL SELECT 1 FROM character_associations a WHERE a.id NOT IN(SELECT id FROM knowledge_staging)
            AND NOT EXISTS(SELECT 1 FROM character_denials d
              WHERE d.entry_id=a.entry_id AND json_extract(d.body,'$.revision')>=a.revision)
        )",
        [],
        |row| row.get(0),
    )?;
    if removed_live {
        return Err(Error::Invalid("character_record_removed"));
    }
    for table in ["character_profiles", "character_associations"] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE id NOT IN(SELECT id FROM knowledge_staging)"),
            [],
        )?;
    }
    Ok(())
}

pub(crate) fn validate_transition_in(conn: &Connection, before: &Baseline) -> Result<(), Error> {
    let after = baseline_in(conn, false)?;
    if before.state.is_none() {
        return Ok(());
    }
    if before.state.is_some() && after.state.is_none() {
        return Err(Error::Invalid("character_state_missing"));
    }
    if before.pristine {
        return Ok(());
    }
    if before.state != after.state {
        return Err(Error::Invalid("character_state_changed"));
    }
    if before
        .denials
        .iter()
        .any(|(id, guard)| after.denials.get(id) != Some(guard))
    {
        return Err(Error::Invalid("character_denial_changed"));
    }
    for (id, (revision, digest)) in &before.records {
        if let Some((next_revision, next_digest)) = after.records.get(id) {
            if next_revision < revision || next_revision == revision && next_digest != digest {
                return Err(Error::Invalid("character_record_downgrade"));
            }
        } else {
            let entry_id = id
                .strip_prefix("character_profile_")
                .or_else(|| id.strip_prefix("character_association_"))
                .ok_or(Error::Invalid("character_identity"))?;
            if after
                .denials
                .get(&format!("character_denial_{entry_id}"))
                .is_none_or(|(retired_revision, _)| retired_revision < revision)
            {
                return Err(Error::Invalid("character_record_removed"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
