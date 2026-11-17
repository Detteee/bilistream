//! Canonical character data. Profiles and exact image associations own their
//! tables; the finite inventory is only the replication boundary.
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::{profiles, Association, AssociationRecord, Authorship, Error, Status};
use crate::notify::llm::knowledge;
use crate::notify::scope::Audience;

mod replication;
pub(crate) use replication::{
    adopt_pristine_in, baseline_in, pristine_in, restore_in, retain_staged_in,
    validate_transition_in,
};

const MAX_ASSOCIATIONS: usize = 4096;
const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub initialized_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Denial {
    pub entry_id: String,
    pub revision: u64,
    pub at: u64,
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS character_state (
        id TEXT PRIMARY KEY, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS character_profiles (
        id TEXT PRIMARY KEY, character_id TEXT UNIQUE NOT NULL, status TEXT NOT NULL,
        revision INTEGER NOT NULL, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS character_profiles_status ON character_profiles(status,character_id);
      CREATE TABLE IF NOT EXISTS character_associations (
        id TEXT PRIMARY KEY, entry_id TEXT UNIQUE NOT NULL, audience TEXT NOT NULL, status TEXT NOT NULL,
        revision INTEGER NOT NULL, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS character_associations_scope ON character_associations(audience,status);
      CREATE TABLE IF NOT EXISTS character_denials (
        id TEXT PRIMARY KEY, entry_id TEXT UNIQUE NOT NULL, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
      );
      CREATE VIEW IF NOT EXISTS character_inventory AS
        SELECT id,bytes,meta_json,digest,body FROM character_state UNION ALL
        SELECT id,bytes,meta_json,digest,body FROM character_profiles UNION ALL
        SELECT id,bytes,meta_json,digest,body FROM character_associations UNION ALL
        SELECT id,bytes,meta_json,digest,body FROM character_denials;")?;
    Ok(())
}

pub(super) fn encode(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Invalid("character_encoding"))
}

pub(super) fn advance(revision: u64) -> Result<u64, Error> {
    revision
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("character_revision"))
}

pub(crate) fn state_in(conn: &Connection) -> Result<Option<State>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM character_state WHERE id='character_state'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| serde_json::from_str(&body).map_err(|_| Error::Invalid("character_state")))
        .transpose()
}

pub(crate) fn denied_in(conn: &Connection, id: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM character_denials WHERE entry_id=?1)",
        [id],
        |row| row.get(0),
    )?)
}
pub(crate) fn write_denial_in(tx: &Transaction<'_>, denial: &Denial) -> Result<(), Error> {
    validate_denial(denial)?;
    let body = encode(denial)?;
    let meta = metadata(
        format!("character_denial_{}", denial.entry_id),
        &body,
        denial.revision,
        denial.at,
        denial.at,
    );
    let previous: Option<String> = tx
        .query_row(
            "SELECT body FROM character_denials WHERE id=?1",
            [&meta.id],
            |row| row.get(0),
        )
        .optional()?;
    if previous.as_ref().is_some_and(|previous| previous != &body) {
        return Err(Error::Invalid("character_denial_changed"));
    }
    let (raw, digest) = encoded_meta(&meta, &body)?;
    tx.execute("INSERT INTO character_denials(id,entry_id,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO NOTHING",params![meta.id,denial.entry_id,body.len(),raw,digest,body])?;
    Ok(())
}

fn validate_denial(denial: &Denial) -> Result<(), Error> {
    if !denial.entry_id.starts_with("le_")
        || !knowledge::replication::valid_receipt(&denial.entry_id[3..])
        || denial.revision == 0
        || denial.at == 0
        || denial.revision > i64::MAX as u64
        || denial.at > i64::MAX as u64
    {
        return Err(Error::Invalid("character_denial"));
    }
    Ok(())
}

pub(crate) fn profile_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<profiles::StoredProfile>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM character_profiles WHERE character_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: profiles::StoredProfile =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("character_profile"))?;
        validate_profile(&record)?;
        if record.profile.id != id {
            return Err(Error::Invalid("character_identity"));
        }
        Ok(record)
    })
    .transpose()
}

pub(crate) fn association_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<AssociationRecord>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM character_associations WHERE entry_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: AssociationRecord =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("character_association"))?;
        validate_association(&record)?;
        if record.id != id {
            return Err(Error::Invalid("character_identity"));
        }
        Ok(record)
    })
    .transpose()
}

pub(crate) fn associations_in(conn: &Connection) -> Result<Vec<AssociationRecord>, Error> {
    let mut statement =
        conn.prepare("SELECT body FROM character_associations ORDER BY id LIMIT ?1")?;
    let records = statement
        .query_map([MAX_ASSOCIATIONS + 1], |row| row.get::<_, String>(0))?
        .map(|body| {
            let record: AssociationRecord = serde_json::from_str(&body?)
                .map_err(|_| Error::Invalid("character_association"))?;
            validate_association(&record)?;
            Ok(record)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    if records.len() > MAX_ASSOCIATIONS {
        return Err(Error::Capacity("character_associations"));
    }
    Ok(records)
}

fn validate_time(
    revision: u64,
    created_at: u64,
    updated_at: u64,
    author: &Authorship,
) -> Result<(), Error> {
    if revision == 0
        || revision > i64::MAX as u64
        || created_at == 0
        || updated_at < created_at
        || updated_at > i64::MAX as u64
        || author.principal.is_empty()
        || author.principal.len() > 128
        || author.operation_id.is_empty()
        || author.operation_id.len() > 128
        || author
            .principal
            .chars()
            .chain(author.operation_id.chars())
            .any(char::is_control)
    {
        return Err(Error::Invalid("character_record"));
    }
    Ok(())
}

pub(super) fn validate_profile(record: &profiles::StoredProfile) -> Result<(), Error> {
    record.profile.validate()?;
    validate_time(
        record.revision,
        record.created_at,
        record.updated_at,
        &record.author,
    )?;
    if record.entry_id != profiles::entry_id(&record.profile.id) {
        return Err(Error::Invalid("character_identity"));
    }
    Ok(())
}

pub(super) fn validate_association(record: &AssociationRecord) -> Result<(), Error> {
    validate_time(
        record.revision,
        record.created_at,
        record.updated_at,
        &record.author,
    )?;
    if !record.association.valid()
        || !record.audience.valid()
        || !matches!(
            record.audience,
            Audience::Global | Audience::Community { .. }
        )
        || !matches!(record.association, Association::Asset { .. })
        || record.id != super::association_id(&record.association, &record.audience)?
        || encode(record)?.len() > 8192
    {
        return Err(Error::Invalid("character_association"));
    }
    Ok(())
}

pub(super) fn metadata(
    id: String,
    body: &str,
    revision: u64,
    created_at: u64,
    updated_at: u64,
) -> knowledge::DocMeta {
    knowledge::DocMeta {
        id,
        title: String::new(),
        filename: String::new(),
        created_at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(Vec::new()),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Character,
        revision,
        updated_at,
        publication: None,
    }
}

fn encoded_meta(meta: &knowledge::DocMeta, body: &str) -> Result<(String, String), Error> {
    let raw = encode(meta)?;
    let digest = knowledge::replication::document_digest(&raw, body);
    Ok((raw, digest))
}

pub(crate) fn write_profile_in(
    tx: &Transaction<'_>,
    record: &profiles::StoredProfile,
) -> Result<(), Error> {
    validate_profile(record)?;
    let body = encode(record)?;
    let meta = metadata(
        format!("character_profile_{}", record.entry_id),
        &body,
        record.revision,
        record.created_at,
        record.updated_at,
    );
    let (raw, digest) = encoded_meta(&meta, &body)?;
    tx.execute("INSERT INTO character_profiles(id,character_id,status,revision,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
      ON CONFLICT(id) DO UPDATE SET status=excluded.status,revision=excluded.revision,bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",
      params![meta.id, record.profile.id, encode(&record.status)?, record.revision,body.len(),raw,digest,body])?;
    Ok(())
}

pub(crate) fn write_association_in(
    tx: &Transaction<'_>,
    record: &AssociationRecord,
) -> Result<(), Error> {
    validate_association(record)?;
    let body = encode(record)?;
    let meta = metadata(
        format!("character_association_{}", record.id),
        &body,
        record.revision,
        record.created_at,
        record.updated_at,
    );
    let (raw, digest) = encoded_meta(&meta, &body)?;
    tx.execute("INSERT INTO character_associations(id,entry_id,audience,status,revision,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
      ON CONFLICT(id) DO UPDATE SET audience=excluded.audience,status=excluded.status,revision=excluded.revision,bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",
      params![meta.id, record.id,encode(&record.audience)?,encode(&record.status)?,record.revision,body.len(),raw,digest,body])?;
    Ok(())
}

pub(crate) fn write_state_in(tx: &Transaction<'_>, state: &State) -> Result<(), Error> {
    if state.initialized_at == 0 || state.initialized_at > i64::MAX as u64 {
        return Err(Error::Invalid("character_state"));
    }
    let body = encode(state)?;
    let meta = metadata(
        "character_state".into(),
        &body,
        1,
        state.initialized_at,
        state.initialized_at,
    );
    let (raw, digest) = encoded_meta(&meta, &body)?;
    tx.execute(
        "INSERT INTO character_state(id,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5)",
        params![meta.id, body.len(), raw, digest, body],
    )?;
    Ok(())
}

pub(crate) fn initialize_fresh_in(tx: &Transaction<'_>) -> Result<(), Error> {
    if state_in(tx)?.is_some() {
        return Ok(());
    }
    let occupied:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM character_profiles UNION ALL SELECT 1 FROM character_associations)",[],|row|row.get(0))?;
    if occupied {
        return Err(Error::Invalid("character_initialization_occupied"));
    }
    let at = crate::storage::now();
    write_state_in(tx, &State { initialized_at: at })?;
    for profile in profiles::seeds() {
        write_profile_in(
            tx,
            &profiles::StoredProfile {
                entry_id: profiles::entry_id(&profile.id),
                profile,
                revision: 1,
                status: Status::UserConfirmed,
                created_at: at,
                updated_at: at,
                author: Authorship {
                    principal: "installation".into(),
                    operation_id: "initial_characters".into(),
                },
            },
        )?;
    }
    validate_inventory_in(tx)
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    let (count, bytes): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM character_inventory",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let profiles: usize = conn.query_row(
        "SELECT COUNT(*) FROM character_profiles WHERE status!='\"retracted\"'",
        [],
        |row| row.get(0),
    )?;
    let associations: usize =
        conn.query_row("SELECT COUNT(*) FROM character_associations", [], |row| {
            row.get(0)
        })?;
    if count > 16385
        || profiles > profiles::MAX_PROFILES
        || associations > MAX_ASSOCIATIONS
        || bytes > MAX_TOTAL_BYTES
    {
        return Err(Error::Capacity("character_inventory"));
    }
    if count > 0 && state_in(conn)?.is_none() {
        return Err(Error::Invalid("characters_not_initialized"));
    }
    replication::validate_stored_in(conn)?;
    Ok(())
}
