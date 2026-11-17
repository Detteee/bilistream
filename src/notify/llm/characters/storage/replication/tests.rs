use super::*;

fn database() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    initialize(&conn).unwrap();
    conn.execute_batch(
        "CREATE TABLE knowledge_staging(id TEXT PRIMARY KEY,meta_json TEXT NOT NULL,digest TEXT NOT NULL,body TEXT NOT NULL)",
    )
    .unwrap();
    conn
}

fn install(tx: &Transaction<'_>, at: u64) -> profiles::StoredProfile {
    write_state_in(tx, &State { initialized_at: at }).unwrap();
    let records = profiles::seeds()
        .into_iter()
        .map(|profile| profiles::StoredProfile {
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
        })
        .collect::<Vec<_>>();
    for record in &records {
        write_profile_in(tx, record).unwrap();
    }
    records[0].clone()
}

fn staged(
    tx: &Transaction<'_>,
    id: &str,
    record: &impl Serialize,
) -> (knowledge::DocMeta, String, String) {
    let body = encode(record).unwrap();
    let meta = validated_metadata(id, &body).unwrap();
    let raw = encode(&meta).unwrap();
    let digest = knowledge::replication::document_digest(&raw, &body);
    tx.execute(
        "INSERT INTO knowledge_staging(id,meta_json,digest,body) VALUES(?1,?2,?3,?4)
         ON CONFLICT(id) DO UPDATE SET meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",
        params![id, raw, digest, body],
    )
    .unwrap();
    (meta, body, digest)
}

fn restore_profile(tx: &Transaction<'_>, record: &profiles::StoredProfile) -> Result<(), Error> {
    let (meta, body, digest) = staged(
        tx,
        &format!("character_profile_{}", record.entry_id),
        record,
    );
    restore_in(tx, &meta, &body, &digest)
}

#[test]
fn only_explicit_pristine_adoption_replaces_installation_defaults() {
    let mut conn = database();
    let tx = conn.transaction().unwrap();
    install(&tx, 10);
    let before = baseline_in(&tx, true).unwrap();
    assert!(before.pristine);
    let (meta, body, digest) = staged(&tx, "character_state", &State { initialized_at: 20 });
    assert!(restore_in(&tx, &meta, &body, &digest).is_err());
    adopt_pristine_in(&tx, &before).unwrap();
    restore_in(&tx, &meta, &body, &digest).unwrap();
    // A writer can have removed every builtin, leaving its explicit initialized
    // empty catalogue. Fresh defaults cannot survive that authoritative copy.
    retain_staged_in(&tx).unwrap();
    validate_transition_in(&tx, &before).unwrap();
    assert_eq!(state_in(&tx).unwrap().unwrap().initialized_at, 20);
    assert!(before.records.keys().all(|id| tx
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM character_inventory WHERE id=?1)",
            [id],
            |row| row.get::<_, bool>(0)
        )
        .unwrap()));
}

#[test]
fn changed_profiles_or_external_use_never_get_bootstrap_adoption() {
    for external_use in [false, true] {
        let mut conn = database();
        let tx = conn.transaction().unwrap();
        let mut profile = install(&tx, 10);
        if !external_use {
            profile.revision = 2;
            profile.profile.description.push_str("保留人工修改");
            profile.updated_at = 11;
            profile.author.principal = "operator".into();
            write_profile_in(&tx, &profile).unwrap();
        }
        let before = baseline_in(&tx, !external_use).unwrap();
        assert!(!before.pristine);
        let (meta, body, digest) = staged(&tx, "character_state", &State { initialized_at: 20 });
        adopt_pristine_in(&tx, &before).unwrap();
        assert!(restore_in(&tx, &meta, &body, &digest).is_err());
        assert_eq!(profile_in(&tx, &profile.profile.id).unwrap(), Some(profile));
        assert_eq!(state_in(&tx).unwrap().unwrap().initialized_at, 10);
    }
}

#[test]
fn replica_refuses_record_rollback_equal_revision_rewrite_and_identity_rebirth() {
    let mut conn = database();
    let tx = conn.transaction().unwrap();
    let mut current = install(&tx, 10);
    let original = current.clone();
    current.revision = 3;
    current.updated_at = 12;
    current.status = Status::Disabled;
    write_profile_in(&tx, &current).unwrap();
    assert!(restore_profile(&tx, &original).is_err());
    let mut changed = current.clone();
    changed.profile.description.push_str("同版本改写");
    assert!(restore_profile(&tx, &changed).is_err());
    changed.revision = 4;
    changed.created_at = 11;
    assert!(restore_profile(&tx, &changed).is_err());
    assert_eq!(profile_in(&tx, &current.profile.id).unwrap(), Some(current));
}

#[test]
fn retired_denials_cannot_change_disappear_or_accept_a_returning_identity() {
    let mut conn = database();
    let tx = conn.transaction().unwrap();
    let mut profile = install(&tx, 10);
    profile.revision = 2;
    profile.updated_at = 12;
    profile.status = Status::Retracted;
    write_profile_in(&tx, &profile).unwrap();
    let denial = Denial {
        entry_id: profile.entry_id.clone(),
        revision: 2,
        at: 12,
    };
    write_denial_in(&tx, &denial).unwrap();
    let before = baseline_in(&tx, false).unwrap();
    tx.execute("INSERT INTO knowledge_staging SELECT id,meta_json,digest,body FROM character_inventory WHERE id NOT LIKE 'character_denial_%'", []).unwrap();
    assert!(retain_staged_in(&tx).is_err());
    let mut changed = denial.clone();
    changed.at = 13;
    assert!(write_denial_in(&tx, &changed).is_err());
    let (meta, body, digest) = staged(
        &tx,
        &format!("character_denial_{}", denial.entry_id),
        &changed,
    );
    assert!(restore_in(&tx, &meta, &body, &digest).is_err());
    profile.status = Status::UserConfirmed;
    profile.revision = 3;
    assert!(restore_profile(&tx, &profile).is_err());
    tx.execute(
        "DELETE FROM character_profiles WHERE character_id=?1",
        [&profile.profile.id],
    )
    .unwrap();
    assert!(restore_profile(&tx, &profile).is_err());
    tx.execute("DELETE FROM character_denials", []).unwrap();
    assert!(validate_transition_in(&tx, &before).is_err());
}

#[test]
fn replica_removal_requires_a_retained_denial_for_the_same_revision() {
    let mut conn = database();
    let tx = conn.transaction().unwrap();
    let profile = install(&tx, 10);
    let before = baseline_in(&tx, false).unwrap();
    tx.execute("INSERT INTO knowledge_staging SELECT id,meta_json,digest,body FROM character_inventory WHERE id!=?1", [format!("character_profile_{}", profile.entry_id)]).unwrap();
    assert!(retain_staged_in(&tx).is_err());
    let denial = Denial {
        entry_id: profile.entry_id.clone(),
        revision: 2,
        at: 12,
    };
    write_denial_in(&tx, &denial).unwrap();
    staged(
        &tx,
        &format!("character_denial_{}", profile.entry_id),
        &denial,
    );
    retain_staged_in(&tx).unwrap();
    validate_transition_in(&tx, &before).unwrap();
    assert!(profile_in(&tx, &profile.profile.id).unwrap().is_none());
    assert!(denied_in(&tx, &profile.entry_id).unwrap());
}

#[test]
fn bootstrap_refuses_a_missing_writer_initializer_without_deleting_local_data() {
    let mut conn = database();
    let tx = conn.transaction().unwrap();
    let profile = install(&tx, 10);
    let before = baseline_in(&tx, true).unwrap();
    assert!(adopt_pristine_in(&tx, &before).is_err());
    assert_eq!(profile_in(&tx, &profile.profile.id).unwrap(), Some(profile));
    assert_eq!(state_in(&tx).unwrap().unwrap().initialized_at, 10);
}
