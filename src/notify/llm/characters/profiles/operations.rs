use super::*;
use learning::{
    Audience, EntryVersion, Error, Kind, OperationKey, OperationReceipt, OperationResult, Status,
};
use rusqlite::{params, Transaction};
use super::super::Association;
use std::cell::{Cell, RefCell};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRequest {
    pub profile: Profile,
    pub expected_revision: u64,
    pub operation: OperationKey,
    pub enabled: bool,
    #[serde(default)]
    pub impact_hash: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub id: String,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRequest {
    pub id: String,
    pub expected_revision: u64,
    pub impact_hash: String,
    pub operation: OperationKey,
}

#[derive(Debug, Serialize)]
pub(crate) struct Impact {
    pub id: String,
    pub expected_revision: u64,
    pub impact_hash: String,
    pub references: Vec<serde_json::Value>,
}

fn material(
    profile: &Profile,
    enabled: bool,
    operation: &OperationKey,
) -> Result<(learning::Value, Vec<learning::Evidence>), Error> {
    profile.validate()?;
    let at = crate::storage::now();
    let value = learning::Value {
        kind: Kind::CharacterProfile,
        topic: profile.id.clone(),
        predicate: "character_profile".into(),
        text: serde_json::to_string(profile).map_err(|_| Error::Invalid("character_profile"))?,
        context: String::new(),
        audience: Audience::Global,
        status: if enabled {
            Status::UserConfirmed
        } else {
            Status::Disabled
        },
        evidence_ids: vec!["operator".into()],
        valid_from: None,
        expires_at: None,
    };
    let evidence = vec![learning::Evidence {
        id: "operator".into(),
        source: learning::Source::Administrator {
            principal: "webui_operator".into(),
            operation_id: operation.id.clone(),
        },
        audience: Audience::Global,
        public_topic: false,
        observed_at: at,
        occurred_at: Some(at),
        excerpt: "管理员保存角色资料".into(),
    }];
    Ok((value, evidence))
}

fn versions(entries: Vec<learning::Entry>) -> OperationResult {
    OperationResult::Entries {
        entries: entries
            .into_iter()
            .map(|entry| EntryVersion {
                id: entry.id,
                revision: entry.revision,
            })
            .collect(),
    }
}

fn replay(
    store: &Store,
    operation: &OperationKey,
    kind: &str,
    request: &impl Serialize,
    current: &dyn Fn() -> bool,
) -> Result<Option<OperationReceipt>, Error> {
    if !current() {
        return Err(Error::Revoked);
    }
    match learning::operation_receipt(store, operation) {
        Ok(receipt)
            if receipt.operation_kind == kind
                && receipt.request_digest == learning::hash_json(&(kind, request)) =>
        {
            Ok(Some(receipt))
        }
        Ok(_) => Err(Error::OperationReused),
        Err(Error::NotFound) => Ok(None),
        Err(problem) => Err(problem),
    }
}

pub(crate) fn edit_guarded<Output>(
    store: &Store,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&Transaction<'_>) -> Result<Output, Error>,
) -> Result<Output, Error> {
    let checked = Cell::new(false);
    let refusal = RefCell::new(None);
    let result = knowledge::replication::edit_with_guarded(
        store,
        &|| {
            if !current() {
                return false;
            }
            if checked.replace(true) {
                return true;
            }
            match knowledge::replication::receipt(store).and_then(|receipt| {
                crate::notify::bot_profile::check_accounting_edit(store, &receipt)
            }) {
                Ok(()) => true,
                Err(problem) => {
                    *refusal.borrow_mut() = Some(problem);
                    false
                }
            }
        },
        change,
    );
    match refusal.into_inner() {
        Some(problem) => Err(Error::Knowledge(knowledge::Error::Sync(problem))),
        None => result,
    }
}

pub(crate) fn implicit_persona_in(conn: &Connection) -> Result<Option<String>, Error> {
    let persona = crate::notify::store::BUILTIN_CARD_ID;
    let identity = format!(
        "le_{}",
        learning::hash_json(&(
            Kind::CharacterAssociation,
            persona,
            "persona_identity",
            Audience::Global
        ))
    );
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE (kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_association' AND topic=?1 AND json_extract(body,'$.value.data.value.predicate')='persona_identity' AND audience=?2) OR (kind='retired' AND target=?3))", params![persona,serde_json::to_string(&Audience::Global).map_err(|_| Error::Invalid("audience"))?,identity], |row| row.get(0))?;
    Ok((!exists).then(|| persona.to_string()))
}

pub(crate) fn initialize_in(
    tx: &Transaction<'_>,
    operation: &OperationKey,
) -> Result<OperationReceipt, Error> {
    if let Some(receipt) =
        learning::operation_begin_in(tx, operation, "character_initialize", operation)?
    {
        return Ok(receipt);
    }
    let state = learning::lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    if state.characters_initialized {
        return learning::operation_finish_in(
            tx,
            operation,
            "character_initialize",
            operation,
            versions(Vec::new()),
        );
    }
    let implicit = implicit_persona_in(tx)?;
    learning::initialize_characters_in(tx)?;
    let mut entries = Vec::new();
    for profile in seeds() {
        let (value, evidence) = material(&profile, true, operation)?;
        entries.push(learning::update_typed_in(
            tx, 0, value, evidence, operation,
        )?);
    }
    if let Some(persona_id) = implicit {
        let association = Association::Persona {
            persona_id: persona_id.clone(),
            character_id: "deepseek.whale".into(),
        };
        let (_, evidence) = material(&seeds()[0], true, operation)?;
        let value = learning::Value {
            kind: Kind::CharacterAssociation,
            topic: persona_id,
            predicate: "persona_identity".into(),
            text: serde_json::to_string(&association)
                .map_err(|_| Error::Invalid("character_association"))?,
            context: "保留原内置人格的角色身份".into(),
            audience: Audience::Global,
            status: Status::UserConfirmed,
            evidence_ids: vec!["operator".into()],
            valid_from: None,
            expires_at: None,
        };
        entries.push(learning::update_typed_in(
            tx, 0, value, evidence, operation,
        )?);
    }
    validate_inventory_in(tx)?;
    learning::operation_finish_in(
        tx,
        operation,
        "character_initialize",
        operation,
        versions(entries),
    )
}

pub(crate) fn save_guarded(
    store: &Store,
    request: &SaveRequest,
    current: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    request.profile.validate()?;
    if let Some(receipt) = replay(
        store,
        &request.operation,
        "character_profile_save",
        request,
        current,
    )? {
        return Ok(receipt);
    }
    learning::ensure_operation_capacity(store, &request.operation, current)?;
    edit_guarded(store, current, |tx| {
        if let Some(receipt) =
            learning::operation_begin_in(tx, &request.operation, "character_profile_save", request)?
        {
            return Ok(receipt);
        }
        if !learning::lifecycle_state_in(tx)?.is_some_and(|state| state.characters_initialized) {
            return Err(Error::Invalid("characters_not_initialized"));
        }
        let id = entry_id(&request.profile.id);
        let retired: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='retired' AND target=?1)",
            [&id],
            |row| row.get(0),
        )?;
        if retired {
            return Err(Error::Revoked);
        }
        let before = learning::entry_in(tx, &id)?;
        if before
            .as_ref()
            .is_some_and(|entry| entry.value.status.usable())
            && !request.enabled
        {
            let impact = impact_in(
                tx,
                &Target {
                    id: request.profile.id.clone(),
                    expected_revision: request.expected_revision,
                },
            )?;
            if request.impact_hash.as_ref() != Some(&impact.impact_hash) {
                return Err(Error::ImpactChanged);
            }
        }
        let effective = crate::notify::assistant_plugins::effective_character_enabled_in(tx, &request.profile.id, request.enabled)?;
        let (value, evidence) = material(&request.profile, effective, &request.operation)?;
        let entry = learning::update_typed_in(
            tx,
            request.expected_revision,
            value,
            evidence,
            &request.operation,
        )?;
        if effective
            && !learning::entry_eligible_in(store, tx, &entry, crate::storage::now())?
        {
            return Err(Error::Revoked);
        }
        validate_inventory_in(tx)?;
        learning::operation_finish_in(
            tx,
            &request.operation,
            "character_profile_save",
            request,
            versions(vec![entry]),
        )
    })
}

fn impact_in(conn: &Connection, target: &Target) -> Result<Impact, Error> {
    if !valid_id(&target.id) {
        return Err(Error::Invalid("character_id"));
    }
    let entry = learning::entry_in(conn, &entry_id(&target.id))?.ok_or(Error::NotFound)?;
    if entry.value.kind != Kind::CharacterProfile {
        return Err(Error::Invalid("character_profile"));
    }
    if entry.revision != target.expected_revision {
        return Err(Error::Conflict(entry.revision));
    }
    let mut statement = conn.prepare("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_association' AND status!='\"retracted\"' ORDER BY id LIMIT 4097")?;
    let mut references = Vec::new();
    let mut read = 0;
    for row in statement.query_map([], |row| row.get::<_, String>(0))? {
        read += 1;
        if read > learning::MAX_ENTRIES {
            return Err(Error::Capacity("character_associations"));
        }
        let entry: learning::Entry =
            serde_json::from_str(&row?).map_err(|_| Error::Invalid("character_association"))?;
        let association: Association = serde_json::from_str(&entry.value.text)
            .map_err(|_| Error::Invalid("character_association"))?;
        if association.character_ids().contains(&target.id.as_str()) {
            references.push(json!({"entry_id":entry.id,"revision":entry.revision,"status":entry.value.status,"association":association}));
        }
    }
    references.extend(crate::notify::assistant_plugins::character_dependencies_in(conn, &target.id)?);
    Ok(Impact {
        id: target.id.clone(),
        expected_revision: target.expected_revision,
        impact_hash: learning::hash_json(&(target, &references)),
        references,
    })
}

pub(crate) fn delete_preview(store: &Store, target: &Target) -> Result<Impact, Error> {
    impact_in(&knowledge::open(store)?, target)
}

pub(crate) fn delete_guarded(
    store: &Store,
    request: &DeleteRequest,
    current: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    if let Some(receipt) = replay(
        store,
        &request.operation,
        "character_profile_delete",
        request,
        current,
    )? {
        return Ok(receipt);
    }
    learning::ensure_operation_capacity(store, &request.operation, current)?;
    edit_guarded(store, current, |tx| {
        if let Some(receipt) = learning::operation_begin_in(
            tx,
            &request.operation,
            "character_profile_delete",
            request,
        )? {
            return Ok(receipt);
        }
        let impact = impact_in(
            tx,
            &Target {
                id: request.id.clone(),
                expected_revision: request.expected_revision,
            },
        )?;
        if impact.impact_hash != request.impact_hash {
            return Err(Error::ImpactChanged);
        }
        let entry = learning::entry_in(tx, &entry_id(&request.id))?.ok_or(Error::NotFound)?;
        if entry.value.status == Status::Retracted {
            return Err(Error::Revoked);
        }
        let after = learning::retire_character_in(tx, entry, &request.operation)?;
        crate::notify::assistant_plugins::character_deleted_in(tx, &request.id)?;
        learning::operation_finish_in(
            tx,
            &request.operation,
            "character_profile_delete",
            request,
            versions(vec![after]),
        )
    })
}
