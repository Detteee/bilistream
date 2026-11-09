use super::*;
use crate::notify::llm::live;

const MAX_PER_GROUP: usize = 30;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageControl {
    pub(super) unknown_until: u64,
    pub(super) groups: BTreeMap<u32, Vec<Asked>>,
}

impl ImageControl {
    pub(super) fn validate(&self, at: u64) -> io::Result<()> {
        if self.unknown_until > at.saturating_add(HOUR)
            || self.groups.len() > MAX_GROUPS
            || self
                .groups
                .iter()
                .any(|(id, rows)| *id == 0 || rows.len() > MAX_PER_GROUP || !asked_valid(rows, at))
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn prune(&mut self, now: u64) {
        for rows in self.groups.values_mut() {
            rows.retain(|row| row.at <= now && now.saturating_sub(row.at) < HOUR);
        }
        self.groups.retain(|_, rows| !rows.is_empty());
    }
}

pub(crate) fn image_checkpoint(
    source: &str,
    previous: Option<&Snapshot>,
    schema: u8,
    now: u64,
) -> Option<ImageControl> {
    if schema < bot_profile::ROUTE_GROUP_SCHEMA {
        return None;
    }
    let mut images = previous
        .and_then(|previous| previous.images.clone())
        .unwrap_or_default();
    if let Some(previous) = previous {
        if previous.source != source {
            images.unknown_until = images.unknown_until.max(now.saturating_add(HOUR));
        } else if previous.images.is_none() {
            images.unknown_until = images.unknown_until.max(previous.at.saturating_add(HOUR));
        }
    }
    images.prune(now);
    Some(images)
}

pub(super) fn merge(next: &mut Option<ImageControl>, held: Option<&ImageControl>, now: u64) {
    let Some(held) = held else {
        return;
    };
    let next = next.get_or_insert_with(ImageControl::default);
    next.unknown_until = next.unknown_until.max(held.unknown_until);
    for (group, rows) in &held.groups {
        let entries = next.groups.entry(*group).or_default();
        merge_asked(entries, rows, now);
        if entries.len() > MAX_PER_GROUP {
            entries.drain(..entries.len() - MAX_PER_GROUP);
        }
    }
    next.prune(now);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageAdmission {
    Admitted,
    Duplicate,
    Limited,
    Unknown,
}

pub(crate) fn reserve_image(
    store: &Store,
    source: &str,
    local_id: u32,
    operation_digest: &str,
    hourly: u32,
    now: u64,
    current: live::Guard,
) -> io::Result<ImageAdmission> {
    if local_id == 0 || !(1..=30).contains(&hourly) || !bot_profile::valid_receipt(operation_digest)
    {
        return Err(invalid());
    }
    let source = source.to_owned();
    let operation_digest = operation_digest.to_owned();
    store.transaction(move |tx| {
        if !current()
            || bot_profile::pending_stamp(tx.read(bot_profile::PENDING_META_RECORD)?)?.is_some()
        {
            return Ok(ImageAdmission::Unknown);
        }
        let Some(meta) = tx.read(bot_profile::RECORD)? else {
            return Ok(ImageAdmission::Unknown);
        };
        let meta: bot_profile::Meta = serde_json::from_value(meta.value).map_err(|_| invalid())?;
        let Some(mut snapshot) = parse(tx.read(RECORD)?.as_ref())? else {
            return Ok(ImageAdmission::Unknown);
        };
        if meta.schema < bot_profile::ROUTE_GROUP_SCHEMA
            || !snapshot.same_bot(&Identity::of(&meta))
            || snapshot.source != source
            || snapshot.validate_at(now).is_err()
        {
            return Ok(ImageAdmission::Unknown);
        }
        let roster = groups::load_tx(tx)?;
        if !roster
            .groups
            .iter()
            .any(|group| group.local_id == local_id && group.present)
        {
            return Ok(ImageAdmission::Unknown);
        }
        let Some(images) = &mut snapshot.images else {
            return Ok(ImageAdmission::Unknown);
        };
        if images.unknown_until > now {
            return Ok(ImageAdmission::Unknown);
        }
        images.prune(now);
        let rows = images.groups.entry(local_id).or_default();
        if rows.iter().any(|row| row.hash == operation_digest) {
            return Ok(ImageAdmission::Duplicate);
        }
        if rows.len() >= hourly as usize {
            return Ok(ImageAdmission::Limited);
        }
        rows.push(Asked {
            hash: operation_digest,
            at: now,
        });
        snapshot.at = now;
        snapshot.sequence = snapshot.sequence.saturating_add(1);
        snapshot.prune(now);
        snapshot.validate_at(now)?;
        if !current() {
            return Ok(ImageAdmission::Unknown);
        }
        tx.write(
            RECORD,
            serde_json::to_value(snapshot).map_err(|_| invalid())?,
        )?;
        Ok(ImageAdmission::Admitted)
    })
}

#[cfg(test)]
mod tests;
