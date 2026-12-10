use super::{profiles, storage, Authorship, Status};
use crate::notify::llm::knowledge;
use crate::storage::Store;

pub(crate) fn profiles() -> Vec<profiles::Profile> {
    serde_json::from_str(include_str!(
        "../../../../tests/fixtures/character-profiles.json"
    ))
    .unwrap()
}

pub(crate) fn install(store: &Store) {
    let mut conn = knowledge::open(store).unwrap();
    if profiles()
        .iter()
        .all(|profile| storage::profile_in(&conn, &profile.id).unwrap().is_some())
    {
        return;
    }
    if crate::notify::bot_profile::load(store).unwrap().is_some() {
        drop(conn);
        knowledge::replication::edit_with::<_, crate::notify::assistant_error::Error>(
            store,
            |tx| {
                insert(tx);
                Ok(())
            },
        )
        .unwrap();
        return;
    }
    let tx = conn.transaction().unwrap();
    insert(&tx);
    knowledge::replication::refresh_receipt(&tx).unwrap();
    tx.commit().unwrap();
}

fn insert(tx: &rusqlite::Transaction<'_>) {
    let at = storage::state_in(tx).unwrap().unwrap().initialized_at;
    for profile in profiles() {
        if storage::profile_in(tx, &profile.id).unwrap().is_some() {
            continue;
        }
        storage::write_profile_in(
            tx,
            &profiles::StoredProfile {
                entry_id: profiles::entry_id(&profile.id),
                profile,
                revision: 1,
                status: Status::UserConfirmed,
                created_at: at,
                updated_at: at,
                author: Authorship {
                    principal: "fixture".into(),
                    operation_id: "synthetic_profiles".into(),
                },
            },
        )
        .unwrap();
    }
}
