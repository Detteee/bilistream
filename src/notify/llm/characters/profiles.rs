use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::{identities, knowledge};
use super::{storage, Authorship, Error, Status};
use crate::notify::assistant_operations as receipts;
use crate::storage::Store;

mod catalogue;
mod operations;
#[cfg(test)]
mod tests;
pub(crate) use catalogue::{catalogue, CatalogueQuery};
pub(crate) use operations::{
    delete_guarded, delete_preview, edit_guarded, retire_profile_in, save_guarded, save_profile_in,
    DeleteRequest, SaveRequest, Target,
};

pub(crate) const MAX_PROFILES: usize = 256;
const MAX_NAMES_BYTES: usize = 1024 * 1024;
const MAX_PROFILE_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub id: String,
    pub url: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Variant {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source_ids: Vec<String>,
    pub reference: Option<Reference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub context_aliases: Vec<String>,
    pub description: String,
    pub sources: Vec<Source>,
    pub variants: Vec<Variant>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn text(value: &str, max: usize, empty: bool) -> bool {
    (empty || !value.trim().is_empty())
        && value.chars().count() <= max
        && !value
            .chars()
            .any(|character| character.is_control() && character != '\n')
}

fn url(value: &str) -> bool {
    value.len() <= 2048
        && reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && !url
                    .as_str()
                    .split('/')
                    .nth(2)
                    .is_some_and(|authority| authority.contains('@'))
        })
}

impl Profile {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let sources = self
            .sources
            .iter()
            .map(|source| &source.id)
            .collect::<BTreeSet<_>>();
        let variants = self
            .variants
            .iter()
            .map(|variant| &variant.id)
            .collect::<BTreeSet<_>>();
        let names = std::iter::once(&self.name)
            .chain(&self.aliases)
            .chain(&self.context_aliases)
            .map(|name| identities::normalized(name).len())
            .sum::<usize>();
        if !valid_id(&self.id)
            || !text(&self.name, 128, false)
            || !text(&self.description, MAX_PROFILE_BYTES, false)
            || self.aliases.len() > 32
            || self.context_aliases.len() > 8
            || names > 2048
            || self
                .aliases
                .iter()
                .chain(&self.context_aliases)
                .any(|alias| !text(alias, 64, false))
            || self.sources.is_empty()
            || self.sources.len() > 8
            || sources.len() != self.sources.len()
            || self.sources.iter().any(|source| {
                !valid_id(&source.id) || !url(&source.url) || !text(&source.version, 256, true)
            })
            || self.variants.len() > 8
            || variants.len() != self.variants.len()
            || self.variants.iter().any(|variant| {
                !valid_id(&variant.id)
                    || !text(&variant.name, 128, false)
                    || !text(&variant.description, MAX_PROFILE_BYTES, true)
                    || variant.source_ids.is_empty()
                    || variant.source_ids.len() > 8
                    || variant.source_ids.iter().collect::<BTreeSet<_>>().len()
                        != variant.source_ids.len()
                    || variant.source_ids.iter().any(|id| !sources.contains(id))
                    || variant.reference.as_ref().is_some_and(|reference| {
                        !url(&reference.url)
                            || reference.sha256.len() != 64
                            || !reference
                                .sha256
                                .bytes()
                                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                    })
            })
            || serde_json::to_vec(self)
                .map_err(|_| Error::Invalid("character_profile"))?
                .len()
                > MAX_PROFILE_BYTES
        {
            return Err(Error::Invalid("character_profile"));
        }
        Ok(())
    }
}

pub(crate) fn seeds() -> Vec<Profile> {
    super::catalog()
        .iter()
        .map(|character| Profile {
            id: character.id.clone(),
            name: character.name.clone(),
            aliases: character.aliases.clone(),
            context_aliases: character.context_aliases.clone(),
            description: character.description.clone(),
            sources: vec![Source {
                id: "original".into(),
                url: character.source.clone(),
                version: character.version.clone(),
            }],
            variants: character
                .reference
                .as_ref()
                .map(|reference| Variant {
                    id: "original".into(),
                    name: character.version.clone(),
                    description: String::new(),
                    source_ids: vec!["original".into()],
                    reference: Some(Reference {
                        url: reference.url.clone(),
                        sha256: reference.sha256.clone(),
                    }),
                })
                .into_iter()
                .collect(),
        })
        .collect()
}

/// Stable IDs are retained through the one-time conversion, including handles
/// held by Gallery and plugins. The tuple is a fixed character-domain identity.
pub(crate) fn entry_id(id: &str) -> String {
    format!(
        "le_{}",
        receipts::hash_json(&(
            "character_profile",
            id,
            "character_profile",
            crate::notify::scope::Audience::Global
        ))
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredProfile {
    pub profile: Profile,
    pub entry_id: String,
    pub revision: u64,
    pub status: Status,
    pub created_at: u64,
    pub updated_at: u64,
    pub author: Authorship,
}

pub(crate) fn initialized(store: &Store) -> Result<bool, Error> {
    Ok(storage::state_in(&knowledge::open(store)?)?.is_some())
}

pub(crate) fn inventory_in(conn: &Connection) -> Result<Vec<(String, String)>, Error> {
    let mut statement = conn.prepare("SELECT id,digest FROM character_profiles ORDER BY id")?;
    let records = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(records)
}

#[cfg(test)]
pub(crate) fn stamp(store: &Store) -> Result<String, Error> {
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    stamp_in(&tx)
}

fn stamp_in(conn: &Connection) -> Result<String, Error> {
    Ok(receipts::hash_json(&(
        storage::state_in(conn)?,
        inventory_in(conn)?,
    )))
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Name {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub context_aliases: Vec<String>,
    pub entry_id: String,
    pub revision: u64,
    pub status: Status,
    pub digest: String,
    pub reference_hashes: Vec<String>,
    pub summary: String,
    pub source_count: usize,
    pub variant_count: usize,
}

fn name(record: &StoredProfile, digest: String) -> Name {
    let profile = &record.profile;
    Name {
        id: profile.id.clone(),
        name: profile.name.clone(),
        aliases: profile.aliases.clone(),
        context_aliases: profile.context_aliases.clone(),
        entry_id: record.entry_id.clone(),
        revision: record.revision,
        status: record.status,
        digest,
        reference_hashes: profile
            .variants
            .iter()
            .filter_map(|variant| {
                variant
                    .reference
                    .as_ref()
                    .map(|reference| reference.sha256.clone())
            })
            .collect(),
        summary: profile.description.chars().take(120).collect(),
        source_count: profile.sources.len(),
        variant_count: profile.variants.len(),
    }
}

#[derive(Debug)]
pub(crate) struct Names {
    pub initialized: bool,
    pub stamp: String,
    pub items: Vec<Name>,
}

type CachedNames = Option<(PathBuf, Arc<Names>)>;
static NAMES: Mutex<CachedNames> = Mutex::new(None);
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReadMetrics {
    pub cold_profile_rows: usize,
    pub cold_payload_bytes: usize,
    pub cold_sql_body_bytes: usize,
    pub selected_profile_rows: usize,
    pub selected_payload_bytes: usize,
    pub selected_sql_body_bytes: usize,
}

#[cfg(test)]
thread_local! {
    static READ_METRICS: std::cell::Cell<Option<ReadMetrics>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn measure_reads<Output>(read: impl FnOnce() -> Output) -> (Output, ReadMetrics) {
    let previous = READ_METRICS.replace(Some(ReadMetrics::default()));
    let output = read();
    let metrics = READ_METRICS.replace(previous).unwrap_or_default();
    (output, metrics)
}

fn measured_read(cold: bool, payload: usize, body: usize) {
    #[cfg(test)]
    READ_METRICS.with(|metrics| {
        if let Some(mut counts) = metrics.get() {
            if cold {
                counts.cold_profile_rows += 1;
                counts.cold_payload_bytes += payload;
                counts.cold_sql_body_bytes += body;
            } else {
                counts.selected_profile_rows += 1;
                counts.selected_payload_bytes += payload;
                counts.selected_sql_body_bytes += body;
            }
            metrics.set(Some(counts));
        }
    });
    #[cfg(not(test))]
    let _ = (cold, payload, body);
}

fn names_in(conn: &Connection, retired: bool) -> Result<Vec<Name>, Error> {
    let mut statement=conn.prepare("SELECT body,digest,bytes FROM character_profiles WHERE (status='\"retracted\"')=?1 ORDER BY id LIMIT ?2")?;
    let maximum = if retired { 4096 } else { MAX_PROFILES };
    let mut items = Vec::new();
    let mut payload_bytes = 0;
    for row in statement.query_map(rusqlite::params![retired, maximum + 1], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, usize>(2)?,
        ))
    })? {
        let (body, digest, bytes) = row?;
        payload_bytes += body.len();
        if items.len() == maximum || payload_bytes > 8 * 1024 * 1024 {
            return Err(Error::Capacity("character_profiles"));
        }
        let record: StoredProfile =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("character_profile"))?;
        storage::validate_profile(&record)?;
        measured_read(true, storage::encode(&record.profile)?.len(), bytes);
        items.push(name(&record, digest));
    }
    if !retired
        && serde_json::to_vec(&items)
            .map_err(|_| Error::Invalid("character_names"))?
            .len()
            > MAX_NAMES_BYTES
    {
        return Err(Error::Capacity("character_names"));
    }
    Ok(items)
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    storage::validate_inventory_in(conn)?;
    names_in(conn, false)?;
    Ok(())
}

pub(crate) fn names_snapshot(store: &Store) -> Result<Arc<Names>, Error> {
    names_snapshot_with(store, None)
}

pub(crate) fn names_snapshot_with(
    store: &Store,
    previous: Option<&Arc<Names>>,
) -> Result<Arc<Names>, Error> {
    #[cfg(test)]
    tests::names_read_checkpoint(tests::NameReadStage::BeforeOpen);
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let stamp = stamp_in(&tx)?;
    if let Some(previous) = previous.filter(|previous| previous.stamp == stamp) {
        return Ok(Arc::clone(previous));
    }
    let cached = NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .filter(|(path, names)| path == store.data_dir() && names.stamp == stamp)
        .map(|(_, names)| Arc::clone(names));
    if let Some(names) = cached {
        return Ok(names);
    }
    let initialized = storage::state_in(&tx)?.is_some();
    let items = if initialized {
        names_in(&tx, false)?
    } else {
        Vec::new()
    };
    let names = Arc::new(Names {
        initialized,
        stamp,
        items,
    });
    drop(tx);
    #[cfg(test)]
    tests::names_read_checkpoint(tests::NameReadStage::BeforePublish);
    let old = NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .replace((store.data_dir().to_path_buf(), Arc::clone(&names)));
    drop(old);
    Ok(names)
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Record {
    pub profile: Profile,
    pub entry_id: String,
    pub revision: u64,
    pub status: Status,
    pub usable: bool,
    pub digest: String,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Qualification {
    digest: String,
    revision: u64,
    status: Status,
    usable: bool,
}

impl Record {
    pub(crate) fn qualification(&self) -> Qualification {
        Qualification {
            digest: self.digest.clone(),
            revision: self.revision,
            status: self.status,
            usable: self.usable,
        }
    }
}

pub(crate) fn lookup(store: &Store, id: &str) -> Result<Option<Record>, Error> {
    if !valid_id(id) {
        return Err(Error::Invalid("character_id"));
    }
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let Some(stored) = storage::profile_in(&tx, id)? else {
        return Ok(None);
    };
    let (digest, bytes): (String, usize) = tx.query_row(
        "SELECT digest,bytes FROM character_profiles WHERE character_id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    measured_read(false, storage::encode(&stored.profile)?.len(), bytes);
    Ok(Some(Record {
        profile: stored.profile,
        entry_id: stored.entry_id,
        revision: stored.revision,
        status: stored.status,
        usable: stored.status.usable() && storage::state_in(&tx)?.is_some(),
        digest,
    }))
}

/// Authorization needs the canonical presence/status, not the profile body.
pub(crate) fn usable_in(conn: &Connection, id: &str) -> Result<bool, Error> {
    if !valid_id(id) {
        return Err(Error::Invalid("character_id"));
    }
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM character_profiles WHERE character_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let status = status
        .map(|status| serde_json::from_str::<Status>(&status))
        .transpose()
        .map_err(|_| Error::Invalid("character_status"))?;
    Ok(status.is_some_and(Status::usable) && storage::state_in(conn)?.is_some())
}

pub(crate) fn qualifications_current(
    store: &Store,
    records: &BTreeMap<String, Option<Qualification>>,
) -> Result<bool, Error> {
    if records.len() > 8 {
        return Err(Error::Capacity("character_selection"));
    }
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let initialized = storage::state_in(&tx)?.is_some();
    for (id, record) in records {
        let current: Option<(String, u64, String)> = tx
            .query_row(
                "SELECT digest,revision,status FROM character_profiles WHERE character_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let expected = record
            .as_ref()
            .map(|record| {
                Ok::<_, Error>((
                    record.digest.clone(),
                    record.revision,
                    storage::encode(&record.status)?,
                ))
            })
            .transpose()?;
        if current != expected
            || record
                .as_ref()
                .is_some_and(|record| record.usable != (record.status.usable() && initialized))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn eligible_in(
    _store: &Store,
    conn: &Connection,
    id: &str,
    _at: u64,
) -> Result<bool, Error> {
    Ok(storage::profile_in(conn, id)?.is_some_and(|record| record.status.usable()))
}

pub(crate) fn reference_summaries(
    store: &Store,
    ids: &[String],
) -> Result<Vec<serde_json::Value>, Error> {
    if ids.len() > 4096 * 4 {
        return Err(Error::Capacity("character_references"));
    }
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    ids.iter().collect::<BTreeSet<_>>().into_iter().map(|id|{
        Ok(match storage::profile_in(&tx,id)? {
            Some(record)=>json!({"id":record.profile.id,"name":record.profile.name,"status":record.status,"usable":record.status.usable(),"revision":record.revision,"entry_id":record.entry_id}),
            None=>json!({"id":id,"name":id,"status":"missing","usable":false,"revision":0,"entry_id":null})
        })
    }).collect()
}
