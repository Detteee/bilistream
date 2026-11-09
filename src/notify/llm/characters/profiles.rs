use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::{identities, knowledge, learning};
use crate::storage::Store;

mod operations;
mod catalogue;
#[cfg(test)]
mod tests;
pub(crate) use operations::{
    delete_guarded, delete_preview, edit_guarded, initialize_in, implicit_persona_in, save_guarded,
    DeleteRequest, SaveRequest, Target,
};
pub(crate) use catalogue::{catalogue, CatalogueQuery};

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
    pub(crate) fn validate(&self) -> Result<(), learning::Error> {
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
                .map_err(|_| learning::Error::Invalid("character_profile"))?
                .len()
                > MAX_PROFILE_BYTES
        {
            return Err(learning::Error::Invalid("character_profile"));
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

pub(crate) fn validate_value(value: &learning::Value) -> Result<(), learning::Error> {
    let profile: Profile = serde_json::from_str(&value.text)
        .map_err(|_| learning::Error::Invalid("character_profile"))?;
    validate_parsed_value(value, &profile)
}

fn validate_parsed_value(
    value: &learning::Value,
    profile: &Profile,
) -> Result<(), learning::Error> {
    profile.validate()?;
    if value.audience != learning::Audience::Global
        || value.topic != profile.id
        || value.predicate != "character_profile"
        || value.valid_from.is_some()
        || value.expires_at.is_some()
        || !matches!(
            value.status,
            learning::Status::UserConfirmed
                | learning::Status::Disabled
                | learning::Status::Retracted
        )
    {
        return Err(learning::Error::Invalid("character_profile_identity"));
    }
    Ok(())
}

pub(crate) fn search_text(value: &learning::Value) -> Result<String, learning::Error> {
    let profile: Profile = serde_json::from_str(&value.text)
        .map_err(|_| learning::Error::Invalid("character_profile"))?;
    Ok(format!(
        "{} {} {} {}",
        profile.name,
        profile.aliases.join(" "),
        profile.context_aliases.join(" "),
        profile.description
    ))
}

pub(crate) fn entry_id(id: &str) -> String {
    format!(
        "le_{}",
        learning::hash_json(&(
            learning::Kind::CharacterProfile,
            id,
            "character_profile",
            learning::Audience::Global
        ))
    )
}

pub(crate) fn initialized(store: &Store) -> Result<bool, learning::Error> {
    Ok(learning::lifecycle_state(store)?.is_some_and(|state| state.characters_initialized))
}

pub(crate) fn inventory_in(conn: &Connection) -> Result<Vec<(String, String)>, learning::Error> {
    let mut statement = conn.prepare("SELECT id,digest FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_profile' AND status!='\"retracted\"' ORDER BY id LIMIT 257")?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > MAX_PROFILES {
        return Err(learning::Error::Capacity("character_profiles"));
    }
    Ok(rows)
}

pub(crate) fn stamp(store: &Store) -> Result<String, learning::Error> {
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    stamp_in(&tx)
}

fn stamp_in(conn: &Connection) -> Result<String, learning::Error> {
    let initialized =
        learning::lifecycle_state_in(conn)?.is_some_and(|state| state.characters_initialized);
    Ok(learning::hash_json(&(initialized, inventory_in(conn)?)))
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Name {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub context_aliases: Vec<String>,
    pub entry_id: String,
    pub revision: u64,
    pub status: learning::Status,
    pub digest: String,
    pub reference_hashes: Vec<String>,
    pub summary: String,
    pub source_count: usize,
    pub variant_count: usize,
}

fn name(profile: &Profile, revision: u64, status: learning::Status, digest: String) -> Name {
    Name {
        id: profile.id.clone(),
        name: profile.name.clone(),
        aliases: profile.aliases.clone(),
        context_aliases: profile.context_aliases.clone(),
        entry_id: entry_id(&profile.id),
        revision,
        status,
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

fn names_in(conn: &Connection) -> Result<Vec<Name>, learning::Error> {
    let mut statement = conn.prepare("SELECT json_extract(body,'$.value.data.value.text'),json_extract(body,'$.value.data.revision'),json_extract(body,'$.value.data.value.status'),digest,topic,target,bytes FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_profile' AND status!='\"retracted\"' ORDER BY id LIMIT 257")?;
    let mut items = Vec::new();
    let mut payload_bytes = 0;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, usize>(6)?,
        ))
    })?;
    for row in rows {
        let (payload, revision, status, digest, topic, target, body_bytes) = row?;
        payload_bytes += payload.len();
        if items.len() == MAX_PROFILES || payload_bytes > MAX_PROFILES * MAX_PROFILE_BYTES {
            return Err(learning::Error::Capacity("character_profiles"));
        }
        measured_read(true, payload.len(), body_bytes);
        let profile: Profile = serde_json::from_str(&payload)
            .map_err(|_| learning::Error::Invalid("character_profile"))?;
        profile.validate()?;
        if profile.id != topic || entry_id(&profile.id) != target {
            return Err(learning::Error::Invalid("character_profile_identity"));
        }
        let status = serde_json::from_value(serde_json::Value::String(status))
            .map_err(|_| learning::Error::Invalid("character_profile_status"))?;
        items.push(name(&profile, revision, status, digest));
    }
    if serde_json::to_vec(&items)
        .map_err(|_| learning::Error::Invalid("character_names"))?
        .len()
        > MAX_NAMES_BYTES
    {
        return Err(learning::Error::Capacity("character_names"));
    }
    Ok(items)
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), learning::Error> {
    names_in(conn)?;
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_profile')",[],|row| row.get(0))?;
    if exists
        && !learning::lifecycle_state_in(conn)?.is_some_and(|state| state.characters_initialized)
    {
        return Err(learning::Error::Invalid("characters_not_initialized"));
    }
    Ok(())
}

pub(crate) fn names_snapshot(store: &Store) -> Result<Arc<Names>, learning::Error> {
    #[cfg(test)]
    tests::names_read_checkpoint(tests::NameReadStage::BeforeOpen);
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let stamp = stamp_in(&tx)?;
    let cached = NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .filter(|(path, names)| path == store.data_dir() && names.stamp == stamp)
        .map(|(_, names)| Arc::clone(names));
    if let Some(names) = cached {
        return Ok(names);
    }
    let initialized =
        learning::lifecycle_state_in(&tx)?.is_some_and(|state| state.characters_initialized);
    let items = if initialized {
        names_in(&tx)?
    } else {
        seeds()
            .iter()
            .map(|profile| {
                name(
                    profile,
                    0,
                    learning::Status::UserConfirmed,
                    learning::hash_json(profile),
                )
            })
            .collect()
    };
    let names = Arc::new(Names {
        initialized,
        stamp,
        items,
    });
    drop(tx);
    #[cfg(test)]
    tests::names_read_checkpoint(tests::NameReadStage::BeforePublish);
    let previous = NAMES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .replace((store.data_dir().to_path_buf(), Arc::clone(&names)));
    drop(previous);
    Ok(names)
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Record {
    pub profile: Profile,
    pub entry_id: String,
    pub revision: u64,
    pub status: learning::Status,
    pub usable: bool,
    pub digest: String,
    #[serde(skip)]
    qualification: Option<learning::Entry>,
}

pub(crate) fn lookup(store: &Store, id: &str) -> Result<Option<Record>, learning::Error> {
    if !valid_id(id) {
        return Err(learning::Error::Invalid("character_id"));
    }
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    if !learning::lifecycle_state_in(&tx)?.is_some_and(|state| state.characters_initialized) {
        return Ok(seeds()
            .into_iter()
            .find(|profile| profile.id == id)
            .map(|profile| Record {
                entry_id: entry_id(id),
                revision: 0,
                status: learning::Status::UserConfirmed,
                usable: true,
                digest: learning::hash_json(&profile),
                profile,
                qualification: None,
            }));
    }
    let Some(entry) = learning::entry_in(&tx, &entry_id(id))? else {
        return Ok(None);
    };
    let profile = serde_json::from_str(&entry.value.text)
        .map_err(|_| learning::Error::Invalid("character_profile"))?;
    validate_parsed_value(&entry.value, &profile)?;
    let (digest, body_bytes) = tx.query_row(
        "SELECT digest,bytes FROM learning_records WHERE id=?1",
        [format!("learning_{}", entry.id)],
        |row| Ok((row.get(0)?, row.get::<_, usize>(1)?)),
    )?;
    measured_read(false, entry.value.text.len(), body_bytes);
    let usable = learning::entry_eligible_in(store, &tx, &entry, crate::storage::now())?;
    Ok(Some(Record {
        profile,
        entry_id: entry.id.clone(),
        revision: entry.revision,
        status: entry.value.status,
        usable,
        digest,
        qualification: Some(entry),
    }))
}

pub(crate) fn qualifications_current(
    store: &Store,
    records: &[Record],
) -> Result<bool, learning::Error> {
    if records.len() > 8 {
        return Err(learning::Error::Capacity("character_selection"));
    }
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let initialized =
        learning::lifecycle_state_in(&tx)?.is_some_and(|state| state.characters_initialized);
    for record in records {
        if !record.usable {
            return Ok(false);
        }
        if let Some(entry) = &record.qualification {
            let digest: Option<String> = tx
                .query_row(
                    "SELECT digest FROM learning_records WHERE id=?1",
                    [format!("learning_{}", entry.id)],
                    |row| row.get(0),
                )
                .optional()?;
            if !initialized
                || digest.as_ref() != Some(&record.digest)
                || !learning::entry_eligible_in(store, &tx, entry, crate::storage::now())?
            {
                return Ok(false);
            }
        } else if initialized {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn eligible_in(
    store: &Store,
    conn: &Connection,
    id: &str,
    at: u64,
) -> Result<bool, learning::Error> {
    if !learning::lifecycle_state_in(conn)?.is_some_and(|state| state.characters_initialized) {
        return Ok(super::catalog().iter().any(|profile| profile.id == id));
    }
    let Some(entry) = learning::entry_in(conn, &entry_id(id))? else {
        return Ok(false);
    };
    learning::entry_eligible_in(store, conn, &entry, at)
}

pub(crate) fn validate_association_in(
    store: &Store,
    conn: &Connection,
    value: &learning::Value,
) -> Result<(), learning::Error> {
    if value.kind != learning::Kind::CharacterAssociation || !value.status.usable() {
        return Ok(());
    }
    let association: super::Association = serde_json::from_str(&value.text)
        .map_err(|_| learning::Error::Invalid("character_association"))?;
    if !association.valid() {
        return Err(learning::Error::Invalid("character_association"));
    }
    for id in association.character_ids() {
        if !eligible_in(store, conn, id, crate::storage::now())? {
            return Err(learning::Error::Invalid("character_unavailable"));
        }
    }
    Ok(())
}

pub(crate) fn reference_summaries(
    store: &Store,
    ids: &[String],
) -> Result<Vec<serde_json::Value>, learning::Error> {
    if ids.len() > learning::MAX_ENTRIES * 4 {
        return Err(learning::Error::Capacity("character_references"));
    }
    let names = names_snapshot(store)?;
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    if stamp_in(&tx)? != names.stamp {
        return Err(learning::Error::Revoked);
    }
    let retired = if names.initialized {
        catalogue::retired_names(&tx)?
    } else {
        Vec::new()
    };
    let mut summaries = Vec::new();
    for id in ids.iter().collect::<BTreeSet<_>>() {
        let Some(name) = names
            .items
            .iter()
            .chain(&retired)
            .find(|name| &name.id == id)
        else {
            summaries.push(json!({"id":id,"name":id,"status":"missing","usable":false,"revision":0,"entry_id":null}));
            continue;
        };
        summaries.push(json!({"id":name.id,"name":name.name,"status":name.status,"usable":name.status.usable() && eligible_in(store,&tx,id,crate::storage::now())?,"revision":name.revision,"entry_id":name.entry_id}));
    }
    Ok(summaries)
}
