//! Only room-scoped opening marks cross this boundary; no QQ delivery state.
use crate::danmaku_bot::{account, sync::Stamp};
use crate::notify::ledger::{IncidentMark, MAX_WATCH_MARKS};
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io};

pub(crate) const RECORD: &str = "bilibili-watch-notices-v1";
pub(crate) const MAX_BYTES: usize = 128 * 1024;
const MAX_KEY_BYTES: usize = 512;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub schema: u8,
    pub stamp: Stamp,
    pub room_id: u64,
    pub marks: Vec<IncidentMark>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 1,
            stamp: Stamp::default(),
            room_id: 0,
            marks: Vec::new(),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "直播间开播通知记录无效")
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let mut keys = HashSet::new();
        if self.schema != 1
            || self.stamp.writer.len() > 128
            || self.marks.len() > MAX_WATCH_MARKS
            || (self.room_id == 0 && !self.marks.is_empty())
            || self.marks.iter().any(|mark| {
                mark.key.len() > MAX_KEY_BYTES
                    || mark.key.chars().any(char::is_control)
                    || !keys.insert(&mark.key)
                    || !mark
                        .key
                        .strip_prefix("stream.live:")
                        .and_then(|key| key.split_once(':'))
                        .is_some_and(|(kind, name)| {
                            matches!(kind, "configured" | "youtube" | "twitch" | "niconico")
                                && !name.is_empty()
                        })
            })
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > MAX_BYTES
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(crate) fn parse(doc: Option<Document>) -> io::Result<Option<Record>> {
    doc.filter(|doc| !doc.value.is_null())
        .map(|doc| {
            let record: Record = serde_json::from_value(doc.value).map_err(|_| invalid())?;
            record.validate()?;
            Ok(record)
        })
        .transpose()
}

/// Coalesced checkpoint. Source revisions and active authority are checked in
/// the same transaction as CAS, so an old room/list cannot publish late.
pub(super) fn save(
    store: &Store,
    expected: Option<u64>,
    room_id: u64,
    marks: Vec<IncidentMark>,
    inputs: [Option<u64>; 3],
    guard: account::WriterGuard,
) -> io::Result<u64> {
    store.transaction(move |tx| {
        guard.check(tx)?;
        if tx.revision(RECORD)? != expected
            || room_id == 0
            || u64::try_from(guard.config().bililive.room).ok() != Some(room_id)
            || super::INPUT_NAMES
                .iter()
                .zip(inputs)
                .any(|(name, revision)| tx.revision(name).ok() != Some(revision))
        {
            return Err(account::conflict());
        }
        let held = parse(tx.read(RECORD)?)?.unwrap_or_default();
        let record = Record {
            schema: 1,
            stamp: held.stamp.next(&guard.node)?,
            room_id,
            marks,
        };
        record.validate()?;
        tx.write(RECORD, serde_json::to_value(record).map_err(|_| invalid())?)
    })
}

pub(crate) fn forget_tx(tx: &mut Transaction<'_>) -> io::Result<()> {
    if tx.read(RECORD)?.is_some_and(|doc| !doc.value.is_null()) {
        tx.write(RECORD, serde_json::Value::Null)?;
    }
    Ok(())
}
