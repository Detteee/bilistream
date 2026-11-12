//! Local verification only. Resource bytes stay on their installation; a
//! semantic fingerprint and the original scoped-group binding prevent a
//! received roster from silently relabelling an unrelated local gallery.
use super::{groups, invalid, Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io;

const RECORD: &str = "notify-bot-local-resources";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    fingerprint: String,
    scopes: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    stamp: Stamp,
    current: bool,
    scoped_ids: BTreeSet<u32>,
}

impl Stamp {
    pub(super) fn valid(&self) -> bool {
        super::valid_receipt(&self.fingerprint) && super::valid_receipt(&self.scopes)
    }
}

pub(super) struct Snapshot {
    fingerprint: String,
    scoped_ids: BTreeSet<u32>,
    available: bool,
}

fn digest(value: &Value) -> io::Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid())?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(super) fn snapshot(store: &Store) -> io::Result<Snapshot> {
    let library = crate::notify::stickers::library(store);
    let gallery_valid = library.is_ok();
    let library = library.unwrap_or_default();
    let mut scoped_ids: BTreeSet<u32> = library.rules.groups.keys().copied().collect();
    // Disabled or unselected meanings retain their original group. Otherwise
    // deselecting and then selecting a pack could silently rebind its rows.
    scoped_ids.extend(
        library
            .items
            .iter()
            .filter_map(|item| item.understanding.as_ref().map(|meaning| meaning.local_id)),
    );
    scoped_ids.extend(
        library
            .items
            .iter()
            .filter_map(|item| item.generated.as_ref().map(|generated| generated.local_id)),
    );
    let selected: BTreeSet<&str> = library
        .rules
        .default_packs
        .iter()
        .chain(library.rules.groups.values().flatten())
        .map(String::as_str)
        .collect();
    let packs: Vec<Value> = library
        .packs
        .iter()
        .filter(|pack| pack.enabled && selected.contains(pack.manifest.id.as_str()))
        .map(|pack| json!({"manifest":pack.manifest}))
        .collect();
    let mut available = gallery_valid;
    let items: Vec<Value> = library.items.iter().filter(|item| {
        !item.reference_only
            && library.packs.iter().any(|pack| pack.enabled && pack.manifest.id == item.pack_id)
            && selected.contains(item.pack_id.as_str())
    }).map(|item| {
        available &= std::fs::symlink_metadata(store.data_dir().join("stickers").join(&item.file))
            .is_ok_and(|meta| meta.is_file() && meta.len() == item.bytes);
        let mut value = json!({"id":item.id,"name":item.name,"pack":item.pack_id,"category":item.category,
            "sha256":item.sha256,"bytes":item.bytes,"tags":item.tags,"understanding":item.understanding});
        if let Some(generated) = &item.generated {
            value["generated"] = json!(generated);
        }
        if let Some(owner) = &item.plugin_owner {
            value["plugin_owner"] = json!(owner);
        }
        if item.disabled {
            value["disabled"] = json!(true);
        }
        if item.state_revision > 0 {
            value["state_revision"] = json!(item.state_revision);
        }
        value
    }).collect();
    let fonts = crate::notify::card_font::library(store).ok();
    available &= fonts.is_some();
    let active_fonts: Vec<Value> = fonts
        .iter()
        .flat_map(|fonts| &fonts.entries)
        .filter(|entry| entry.active)
        .map(|entry| {
            available &= matches!(
                entry.install_state,
                crate::notify::card_font::InstallState::Installed
            );
            json!({"id":entry.id,"sha256":entry.installed.as_ref().map(|asset| &asset.sha256),
            "bytes":entry.installed.as_ref().map(|asset| asset.bytes)})
        })
        .collect();
    if let Some(fonts) = &fonts {
        if fonts.emoji.active {
            available &= fonts.emoji.installed;
        }
    }
    let fingerprint = digest(&json!({"rules":library.rules,"packs":packs,"items":items,
        "fonts":active_fonts,"emoji":fonts.as_ref().filter(|fonts| fonts.emoji.active).map(|fonts| &fonts.emoji.id),
        "gallery_valid":gallery_valid,"fonts_valid":fonts.is_some()}))?;
    Ok(Snapshot {
        fingerprint,
        scoped_ids,
        available,
    })
}

impl Snapshot {
    pub(super) fn stamp(&self, roster: &groups::Roster) -> io::Result<Stamp> {
        Ok(Stamp {
            fingerprint: self.fingerprint.clone(),
            scopes: scope_digest(&self.scoped_ids, roster)?,
        })
    }

    pub(super) fn ensure_binding(&self, tx: &mut Transaction<'_>) -> io::Result<Stamp> {
        let current = self.stamp(&groups::parse_roster(tx.read(groups::GROUPS_RECORD)?)?)?;
        if tx.read(RECORD)?.is_none() {
            tx.write(
                RECORD,
                serde_json::to_value(Proof {
                    stamp: current.clone(),
                    current: true,
                    scoped_ids: self.scoped_ids.clone(),
                })
                .map_err(|_| invalid())?,
            )?;
        }
        Ok(current)
    }

    pub(super) fn available(
        &self,
        store: &Store,
        roster: &groups::Roster,
        expected: &Stamp,
    ) -> io::Result<bool> {
        let current = self.stamp(roster)?;
        let held = parse(store.read(RECORD)?)?;
        Ok(self.available
            && held
                .as_ref()
                .is_some_and(|proof| proof.current && proof.stamp == current)
            && current == *expected)
    }
}

fn scope_digest(ids: &BTreeSet<u32>, roster: &groups::Roster) -> io::Result<String> {
    let bindings: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!([
                id,
                roster
                    .groups
                    .iter()
                    .find(|group| group.local_id == *id)
                    .map(|group| &group.openid)
            ])
        })
        .collect();
    digest(&json!(bindings))
}

fn parse(doc: Option<Document>) -> io::Result<Option<Proof>> {
    doc.map(|doc| serde_json::from_value(doc.value).map_err(|_| invalid()))
        .transpose()
}

/// Local edits preserve any unresolved original group binding. Once all
/// scoped rules and meanings are cleared, new scopes can bind to the current
/// roster without interpreting retained rows as belonging to a different group.
pub(crate) fn changed(store: &Store) -> io::Result<()> {
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    changed_locked(store)
}

pub(crate) fn changed_locked(store: &Store) -> io::Result<()> {
    let resources = snapshot(store)?;
    let roster = groups::load(store)?;
    let mut stamp = resources.stamp(&roster)?;
    let mut scoped_ids = resources.scoped_ids.clone();
    let previous = parse(store.read(RECORD)?)?;
    if let Some(previous) = &previous {
        if !scoped_ids.is_empty()
            && scope_digest(&previous.scoped_ids, &roster)? != previous.stamp.scopes
        {
            stamp.scopes = previous.stamp.scopes.clone();
            scoped_ids = previous.scoped_ids.clone();
        }
    }
    let changed = previous.as_ref().is_none_or(|proof| proof.stamp != stamp);
    if !changed && previous.is_some_and(|proof| proof.current) {
        return Ok(());
    }
    let guard = super::WriteGuard::capture(store);
    let receipt = crate::notify::llm::knowledge::replication::receipt(store)?;
    store.transaction(move |tx| {
        tx.write(
            RECORD,
            serde_json::to_value(Proof {
                stamp: stamp.clone(),
                current: true,
                scoped_ids,
            })
            .map_err(|_| invalid())?,
        )?;
        if let Some(guard) = guard.ok().filter(|_| changed) {
            guard.check(tx)?;
            if super::parse_meta(tx.read(super::RECORD)?)?.is_some() {
                super::bump_tx(
                    tx,
                    &guard.writer,
                    &receipt,
                    true,
                    Some(&resources),
                    None,
                    None,
                )?;
                let mut meta = super::parse_meta(tx.read(super::RECORD)?)?.ok_or_else(invalid)?;
                meta.resources = stamp;
                super::write_meta(tx, &meta)?;
            }
        }
        Ok(())
    })?;
    if changed {
        super::schedule_push(store)
    }
    Ok(())
}

/// A failed asset/manifest publication can restore its prior verified proof
/// only when the actual semantic fingerprint is unchanged. Preserve the old
/// group binding even when a newer profile has since replaced the roster.
pub(super) fn repair(store: &Store) -> io::Result<()> {
    let Some(mut proof) = parse(store.read(RECORD)?)? else {
        return Ok(());
    };
    if proof.current {
        return Ok(());
    }
    let resources = snapshot(store)?;
    if resources.available && resources.fingerprint == proof.stamp.fingerprint {
        proof.current = true;
        store.transaction(move |tx| {
            if parse(tx.read(RECORD)?)?
                .is_some_and(|current| !current.current && current.stamp == proof.stamp)
            {
                tx.write(RECORD, serde_json::to_value(proof).map_err(|_| invalid())?)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

pub(super) fn allowed(store: &Store) -> io::Result<bool> {
    let records = store.read_many(&[
        super::RECORD,
        super::PENDING_META_RECORD,
        RECORD,
        groups::GROUPS_RECORD,
    ])?;
    let Some(meta) = super::parse_meta(records.get(super::RECORD).cloned())? else {
        // Existing standalone installs have not received a foreign roster.
        return Ok(true);
    };
    let Some(proof) = parse(records.get(RECORD).cloned())? else {
        return Ok(false);
    };
    let roster = groups::parse_roster(records.get(groups::GROUPS_RECORD).cloned())?;
    Ok(
        super::pending_stamp(records.get(super::PENDING_META_RECORD).cloned())?.is_none()
            && proof.current
            && proof.stamp == meta.resources
            && scope_digest(&proof.scoped_ids, &roster)? == proof.stamp.scopes,
    )
}

pub(crate) fn changing(store: &Store) -> io::Result<()> {
    store.transaction(|tx| {
        if let Some(mut proof) = parse(tx.read(RECORD)?)? {
            proof.current = false;
            tx.write(RECORD, serde_json::to_value(proof).map_err(|_| invalid())?)?;
        }
        Ok(())
    })
}
