use super::*;
use crate::notify::scope::{Audience, Domain, Origin};
use std::io;

#[cfg(test)]
type Current = Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) fn generation(store: &Store, domain: &Domain) -> io::Result<u64> {
    if crate::notify::assistant_transition::pending(store)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "assistant_transition_pending",
        ));
    }
    sealed_generation(store, domain)
}

/// Current scoped member record generation.
pub(crate) fn sealed_generation(store: &Store, domain: &Domain) -> io::Result<u64> {
    match domain {
        Domain::QqGroup { .. } => Ok(store
            .read(MEMORY_RECORD)?
            .map(|doc| parse_record(doc.value))
            .transpose()?
            .map_or(0, |record| record.generation)),
        Domain::BiliRoom { .. } => Ok(bilibili::load(store)?.map_or(0, |record| record.generation)),
    }
}

pub(crate) fn ready(store: &Store, domain: &Domain) -> bool {
    generation(store, domain).is_ok()
}

fn source_scope(origin: &Origin) -> io::Result<Scope> {
    match origin {
        Origin::QqGroup { local_id, .. } if *local_id > 0 => Ok(Scope::Group(*local_id)),
        Origin::BiliRoom { room_id, .. } if *room_id > 0 => Ok(Scope::Bilibili(*room_id)),
        _ => Err(invalid("社区成员来源无效")),
    }
}

#[cfg(test)]
pub(crate) fn identity_key(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
    writer: &str,
    current: Current,
) -> io::Result<String> {
    let scope = source_scope(origin)?;
    if identity.is_empty() || !current() {
        return Err(invalid("成员身份不可用"));
    }
    let salt = match domain {
        Domain::QqGroup { .. } => store
            .read(MEMORY_RECORD)?
            .map(|doc| parse_record(doc.value))
            .transpose()?
            .map(|record| record.salt),
        Domain::BiliRoom { .. } => bilibili::load(store)?.map(|record| record.salt),
    };
    if let Some(key) = salt.and_then(|salt| member_key(&salt, scope, identity)) {
        return Ok(key);
    }
    let identity = identity.to_owned();
    match domain {
        Domain::QqGroup { .. } => crate::notify::bot_profile::mutate(store, move |tx| {
            if !current() {
                return Err(invalid("成员身份权限已失效"));
            }
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|doc| parse_record(doc.value))
                .transpose()?
                .unwrap_or_default();
            if record.salt.is_empty() {
                record.salt = new_salt()?;
            }
            let key = member_key(&record.salt, scope, &identity)
                .ok_or_else(|| invalid("成员身份无效"))?;
            record.revision = record.revision.saturating_add(1);
            tx.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(io::Error::other)?,
            )?;
            Ok(key)
        }),
        Domain::BiliRoom { .. } => bilibili::mutate(store, writer, current, move |record| {
            if record.salt.is_empty() {
                record.salt = new_salt()?;
            }
            member_key(&record.salt, scope, &identity).ok_or_else(|| invalid("成员身份无效"))
        }),
    }
}

pub(crate) fn profile(store: &Store, domain: &Domain, origin: &Origin, key: &str) -> Vec<String> {
    let audience = Audience::Member {
        domain: domain.clone(),
        origin: origin.clone(),
        key: key.into(),
    };
    curated::notes(store, &audience)
        .unwrap_or_default()
        .into_iter()
        .filter(|note| note.text.chars().count() <= MEMBER_CONTEXT_CHARS)
        .take(4)
        .map(|note| format!("管理员备注：{}", note.text))
        .collect()
}

pub(crate) fn profile_for(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
) -> Option<String> {
    let audience = member_audience_for(store, domain, origin, identity)?;
    if !crate::notify::scope::audience_current(store, &audience) {
        return None;
    }
    let Audience::Member { key, .. } = &audience else {
        return None;
    };
    let name = match domain {
        Domain::QqGroup { local_id, .. } => {
            let record = parse_record(store.read(MEMORY_RECORD).ok()??.value).ok()?;
            record
                .members
                .iter()
                .find(|member| {
                    member.local_id == *local_id
                        && member.key == *key
                        && member.origin.as_ref() == Some(origin)
                })
                .map(|member| member_line(member, crate::storage::now()))
        }
        Domain::BiliRoom { room_id } => bilibili::profile(store, *room_id, identity),
    };
    let mut lines = name
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    for note in profile(store, domain, origin, key) {
        if lines
            .iter()
            .map(|line| line.chars().count() + 1)
            .sum::<usize>()
            + note.chars().count()
            <= MEMBER_CONTEXT_CHARS
        {
            lines.push(note);
        }
    }
    let text = lines.join("；");
    (!text.is_empty()).then_some(text)
}

pub(crate) fn member_audience_for(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
) -> Option<Audience> {
    let scope = source_scope(origin).ok()?;
    let salt = match domain {
        Domain::QqGroup { .. } => {
            parse_record(store.read(MEMORY_RECORD).ok()??.value)
                .ok()?
                .salt
        }
        Domain::BiliRoom { .. } => bilibili::load(store).ok()??.salt,
    };
    Some(Audience::Member {
        domain: domain.clone(),
        origin: origin.clone(),
        key: member_key(&salt, scope, identity)?,
    })
}
