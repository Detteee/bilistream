//! Decoder for the installed predecessor only. Normal character reads never
//! inspect generic learning records or reconstruct a compiled fallback.
use super::*;
use crate::notify::assistant_transition::predecessor;
use crate::notify::llm::knowledge;
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterTransition {
    pub source_digest: String,
    pub target_digest: String,
    pub profiles: Vec<profiles::StoredProfile>,
    pub associations: Vec<AssociationRecord>,
    pub denials: Vec<storage::Denial>,
    pub initialized_at: u64,
    pub persona_rows: Vec<String>,
}

fn status(status: predecessor::Status) -> Result<Status, Error> {
    match status {
        predecessor::Status::UserConfirmed => Ok(Status::UserConfirmed),
        predecessor::Status::Disabled => Ok(Status::Disabled),
        predecessor::Status::Retracted => Ok(Status::Retracted),
        _ => Err(Error::Invalid("character_transition_status")),
    }
}

pub(crate) fn validate_profile_value(value: &predecessor::Value) -> Result<(), Error> {
    let profile: profiles::Profile =
        serde_json::from_str(&value.text).map_err(|_| Error::Invalid("character_profile"))?;
    profile.validate()?;
    status(value.status)?;
    if value.kind != predecessor::Kind::CharacterProfile
        || value.audience != Audience::Global
        || value.topic != profile.id
        || value.predicate != "character_profile"
        || value.valid_from.is_some()
        || value.expires_at.is_some()
    {
        return Err(Error::Invalid("character_profile_identity"));
    }
    Ok(())
}

fn authorship(conn: &Connection, entry: &predecessor::Entry) -> Result<Authorship, Error> {
    let fallback = Authorship {
        principal: "retained_record".into(),
        operation_id: entry.change_id.clone(),
    };
    if entry.value.evidence_ids.len() != 1 {
        return if entry.value.status == predecessor::Status::UserConfirmed {
            Err(Error::Invalid(
                "character_transition_source_requires_review",
            ))
        } else {
            Ok(fallback)
        };
    }
    let id = &entry.value.evidence_ids[0];
    let body:Option<String>=conn.query_row("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='evidence' AND id=?1",[format!("learning_{id}")],|row|row.get(0)).optional()?;
    let Some(body) = body else {
        return if entry.value.status == predecessor::Status::UserConfirmed {
            Err(Error::Invalid("character_transition_source_missing"))
        } else {
            Ok(fallback)
        };
    };
    let evidence: predecessor::Evidence =
        serde_json::from_str(&body).map_err(|_| Error::Invalid("character_transition_source"))?;
    if evidence.id != *id || evidence.audience != entry.value.audience {
        return Err(Error::Invalid("character_transition_source_scope"));
    }
    match evidence.source {
        predecessor::Source::Administrator {
            principal,
            operation_id,
        } => Ok(Authorship {
            principal,
            operation_id,
        }),
        _ if entry.value.status != predecessor::Status::UserConfirmed => Ok(fallback),
        _ => Err(Error::Invalid(
            "character_transition_source_requires_review",
        )),
    }
}

fn source_rows(conn: &Connection) -> Result<Vec<(String, String, String, String)>, Error> {
    let mut statement=conn.prepare("SELECT id,digest,body,meta_json FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind') IN ('character_profile','character_association') ORDER BY id LIMIT 4353")?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.len() > 4352 || rows.iter().map(|row| row.2.len()).sum::<usize>() > 8 * 1024 * 1024 {
        return Err(Error::Capacity("character_transition"));
    }
    Ok(rows)
}

fn digest(plan: &CharacterTransition) -> String {
    operations::hash_json(&(
        &plan.profiles,
        &plan.associations,
        &plan.denials,
        plan.initialized_at,
    ))
}

fn denials(conn: &Connection) -> Result<Vec<storage::Denial>, Error> {
    // The compact predecessor retirement identity no longer carries a domain
    // kind. Retain the exact opaque IDs conservatively; no text is imported.
    let mut statement=conn.prepare("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='retired' ORDER BY id LIMIT 8193")?;
    let mut result = Vec::new();
    for body in statement.query_map([], |row| row.get::<_, String>(0))? {
        let retired: predecessor::RetiredEntry =
            serde_json::from_str(&body?).map_err(|_| Error::Invalid("character_retirement"))?;
        if retired.reopened_revision.is_none() {
            result.push(storage::Denial {
                entry_id: retired.entry_id,
                revision: retired.retired_revision,
                at: retired.retired_at,
            });
        }
    }
    if result.len() > 8192 {
        return Err(Error::Capacity("character_denials"));
    }
    Ok(result)
}

pub(crate) fn preview_in(conn: &Connection, at: u64) -> Result<Option<CharacterTransition>, Error> {
    let rows = source_rows(conn)?;
    if storage::state_in(conn)?.is_some() {
        if !rows.is_empty() {
            return Err(Error::Invalid("character_transition_mixed"));
        }
        return Ok(None);
    }
    let old_initialized:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='lifecycle' AND json_extract(body,'$.value.data.characters_initialized')=1)",[],|row|row.get(0))?;
    let denials = denials(conn)?;
    let mut profiles = Vec::new();
    let mut associations = Vec::new();
    let mut persona_rows = Vec::new();
    for (key, held_digest, body, raw) in &rows {
        let meta: knowledge::DocMeta = serde_json::from_str(raw)
            .map_err(|_| Error::Invalid("character_transition_metadata"))?;
        if meta.id != *key
            || meta.kind != knowledge::DocKind::Learning
            || knowledge::replication::document_digest(raw, body) != *held_digest
        {
            return Err(Error::Invalid("character_transition_metadata"));
        }
        let outer: serde_json::Value =
            serde_json::from_str(body).map_err(|_| Error::Invalid("character_transition_entry"))?;
        if outer["schema"] != 3 || outer["value"]["record"] != "entry" {
            return Err(Error::Invalid("character_transition_entry"));
        }
        let entry: predecessor::Entry = serde_json::from_value(outer["value"]["data"].clone())
            .map_err(|_| Error::Invalid("character_transition_entry"))?;
        if entry.id != entry.value.identity() || key != &format!("learning_{}", entry.id) {
            return Err(Error::Invalid("character_transition_identity"));
        }
        match entry.value.kind {
            predecessor::Kind::CharacterProfile => {
                let author = authorship(conn, &entry)?;
                validate_profile_value(&entry.value)?;
                let profile = serde_json::from_str(&entry.value.text)
                    .map_err(|_| Error::Invalid("character_transition_profile"))?;
                profiles.push(profiles::StoredProfile {
                    profile,
                    entry_id: entry.id,
                    revision: entry.revision,
                    status: status(entry.value.status)?,
                    created_at: entry.created_at,
                    updated_at: entry.updated_at,
                    author,
                });
            }
            predecessor::Kind::CharacterAssociation => {
                let association: Association = serde_json::from_str(&entry.value.text)
                    .map_err(|_| Error::Invalid("character_transition_association"))?;
                if !association.valid() {
                    return Err(Error::Invalid("character_transition_association"));
                }
                if matches!(association, Association::Persona { .. }) {
                    persona_rows.push(key.clone());
                    continue;
                }
                let author = authorship(conn, &entry)?;
                if entry.value.valid_from.is_some() || entry.value.expires_at.is_some() {
                    return Err(Error::Invalid("character_transition_time"));
                }
                associations.push(AssociationRecord {
                    id: entry.id,
                    revision: entry.revision,
                    audience: entry.value.audience,
                    status: status(entry.value.status)?,
                    association,
                    created_at: entry.created_at,
                    updated_at: entry.updated_at,
                    author,
                });
            }
            _ => return Err(Error::Invalid("character_transition_entry")),
        }
    }
    if !old_initialized {
        if !profiles.is_empty() {
            return Err(Error::Invalid(
                "character_transition_uninitialized_profiles",
            ));
        }
        profiles = profiles::seeds()
            .into_iter()
            .map(|profile| profiles::StoredProfile {
                entry_id: profiles::entry_id(&profile.id),
                profile,
                revision: 1,
                status: Status::UserConfirmed,
                created_at: at,
                updated_at: at,
                author: Authorship {
                    principal: "retained_builtin".into(),
                    operation_id: "character_transition".into(),
                },
            })
            .collect();
    }
    for record in &profiles {
        storage::validate_profile(record)?;
    }
    for record in &associations {
        storage::validate_association(record)?;
    }
    let mut plan = CharacterTransition {
        source_digest: operations::hash_json(&(&rows, &denials)),
        target_digest: String::new(),
        profiles,
        associations,
        denials,
        initialized_at: at,
        persona_rows,
    };
    plan.target_digest = digest(&plan);
    Ok(Some(plan))
}

pub(crate) fn apply_in(tx: &Transaction<'_>, plan: &CharacterTransition) -> Result<(), Error> {
    if !knowledge::replication::valid_receipt(&plan.source_digest)
        || plan.target_digest != digest(plan)
    {
        return Err(Error::Invalid("character_transition_plan"));
    }
    if storage::state_in(tx)?.is_some() {
        let expected = plan.profiles.iter().all(|record| {
            storage::profile_in(tx, &record.profile.id)
                .is_ok_and(|current| current.as_ref() == Some(record))
        }) && plan.associations.iter().all(|record| {
            storage::association_in(tx, &record.id)
                .is_ok_and(|current| current.as_ref() == Some(record))
        }) && plan
            .denials
            .iter()
            .all(|denial| storage::denied_in(tx, &denial.entry_id).unwrap_or(false));
        let count: usize = tx.query_row("SELECT COUNT(*) FROM character_inventory", [], |row| {
            row.get(0)
        })?;
        if !expected
            || count != 1 + plan.profiles.len() + plan.associations.len() + plan.denials.len()
            || !source_rows(tx)?.is_empty()
        {
            return Err(Error::Invalid("character_transition_occupied"));
        }
        return Ok(());
    }
    if preview_in(tx, plan.initialized_at)?.as_ref() != Some(plan) {
        return Err(Error::Invalid("character_transition_changed"));
    }
    storage::write_state_in(
        tx,
        &storage::State {
            initialized_at: plan.initialized_at,
        },
    )?;
    for record in &plan.profiles {
        storage::write_profile_in(tx, record)?;
    }
    for record in &plan.associations {
        storage::write_association_in(tx, record)?;
    }
    for denial in &plan.denials {
        storage::write_denial_in(tx, denial)?;
    }
    tx.execute("DELETE FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind') IN ('character_profile','character_association')",[])?;
    storage::validate_inventory_in(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use rusqlite::params;

    fn predecessor() -> TestStore {
        let fixture = TestStore::new("character-transition");
        let conn = knowledge::open(&fixture.1).unwrap();
        crate::notify::assistant_transition::predecessor::initialize_fixture(&conn).unwrap();
        conn.execute_batch("DELETE FROM character_profiles;DELETE FROM character_associations;DELETE FROM character_denials;DELETE FROM character_state;").unwrap();
        fixture
    }
    fn row(conn: &Connection, id: &str, kind: &str, data: serde_json::Value) {
        let body = serde_json::to_string(
            &serde_json::json!({"schema":3,"value":{"record":kind,"data":data}}),
        )
        .unwrap();
        let mut meta = storage::metadata(format!("learning_{id}"), &body, 1, 1, 1);
        meta.kind = knowledge::DocKind::Learning;
        let raw = serde_json::to_string(&meta).unwrap();
        let digest = knowledge::replication::document_digest(&raw, &body);
        conn.execute("INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body) VALUES(?1,?2,?3,'','', '',1,?4,?5,?6,?7)",params![meta.id,kind,id,body.len(),raw,digest,body]).unwrap();
    }
    #[test]
    fn initialized_empty_predecessor_remains_empty_and_conversion_is_exact() {
        let fixture = predecessor();
        let mut conn = knowledge::open(&fixture.1).unwrap();
        row(
            &conn,
            "lifecycle",
            "lifecycle",
            serde_json::json!({"characters_initialized":true}),
        );
        let plan = preview_in(&conn, 3).unwrap().unwrap();
        assert!(plan.profiles.is_empty());
        assert!(storage::state_in(&conn).unwrap().is_none());
        let tx = conn.transaction().unwrap();
        apply_in(&tx, &plan).unwrap();
        tx.commit().unwrap();
        assert!(profiles::names_snapshot(&fixture.1)
            .unwrap()
            .items
            .is_empty());
        let tx = conn.transaction().unwrap();
        apply_in(&tx, &plan).unwrap();
        tx.commit().unwrap();
        let mut changed = plan.clone();
        changed.initialized_at = 4;
        assert!(apply_in(&conn.transaction().unwrap(), &changed).is_err());
    }
    #[test]
    fn retained_profile_preserves_id_content_status_and_operator_source() {
        let fixture = predecessor();
        let mut conn = knowledge::open(&fixture.1).unwrap();
        row(
            &conn,
            "lifecycle",
            "lifecycle",
            serde_json::json!({"characters_initialized":true}),
        );
        let mut profile = profiles::seeds().remove(0);
        profile.description = "保留完整条件和来源".into();
        let value = predecessor::Value {
            kind: predecessor::Kind::CharacterProfile,
            topic: profile.id.clone(),
            predicate: "character_profile".into(),
            text: serde_json::to_string(&profile).unwrap(),
            context: String::new(),
            audience: Audience::Global,
            status: predecessor::Status::UserConfirmed,
            evidence_ids: vec!["source".into()],
            valid_from: None,
            expires_at: None,
        };
        let entry = predecessor::Entry {
            id: value.identity(),
            revision: 3,
            change_id: "change".into(),
            batch_id: String::new(),
            created_at: 1,
            updated_at: 2,
            value,
        };
        row(
            &conn,
            "source",
            "evidence",
            serde_json::json!({"id":"source","source":{"kind":"administrator","principal":"operator","operation_id":"original_save"},"audience":{"kind":"global"},"public_topic":false,"observed_at":2,"occurred_at":2,"excerpt":"管理员保存角色资料"}),
        );
        row(
            &conn,
            &entry.id,
            "entry",
            serde_json::to_value(&entry).unwrap(),
        );
        let plan = preview_in(&conn, 3).unwrap().unwrap();
        assert_eq!(plan.profiles[0].profile, profile);
        assert_eq!(plan.profiles[0].revision, 3);
        assert_eq!(plan.profiles[0].author.operation_id, "original_save");
        let tx = conn.transaction().unwrap();
        apply_in(&tx, &plan).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            profiles::lookup(&fixture.1, &profile.id)
                .unwrap()
                .unwrap()
                .profile,
            profile
        );
        assert!(source_rows(&conn).unwrap().is_empty());
    }
    #[test]
    fn unproven_enabled_source_cannot_become_an_operator_profile() {
        let fixture = predecessor();
        let conn = knowledge::open(&fixture.1).unwrap();
        row(
            &conn,
            "lifecycle",
            "lifecycle",
            serde_json::json!({"characters_initialized":true}),
        );
        let profile = profiles::seeds().remove(0);
        let value = predecessor::Value {
            kind: predecessor::Kind::CharacterProfile,
            topic: profile.id.clone(),
            predicate: "character_profile".into(),
            text: serde_json::to_string(&profile).unwrap(),
            context: String::new(),
            audience: Audience::Global,
            status: predecessor::Status::UserConfirmed,
            evidence_ids: vec!["missing".into()],
            valid_from: None,
            expires_at: None,
        };
        let entry = predecessor::Entry {
            id: value.identity(),
            revision: 1,
            change_id: "change".into(),
            batch_id: String::new(),
            created_at: 1,
            updated_at: 1,
            value,
        };
        row(
            &conn,
            &entry.id,
            "entry",
            serde_json::to_value(&entry).unwrap(),
        );
        assert!(matches!(
            preview_in(&conn, 3),
            Err(Error::Invalid("character_transition_source_missing"))
        ));
        assert!(storage::state_in(&conn).unwrap().is_none());
    }
}
