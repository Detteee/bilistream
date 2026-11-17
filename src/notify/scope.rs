//! Source audience and conversation identity shared by assistant domains.
//! These types carry no learning lifecycle or storage authority.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Domain {
    QqGroup { local_id: u32, binding: String },
    BiliRoom { room_id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Origin {
    QqGroup { local_id: u32, binding: String },
    BiliRoom { room_id: u64, binding: String },
    Direct { binding: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Audience {
    Global,
    Community {
        domain: Domain,
    },
    Member {
        domain: Domain,
        origin: Origin,
        key: String,
    },
    Conversation {
        origin: Origin,
    },
}

impl Audience {
    pub(crate) fn permits(&self, requested: &Audience) -> bool {
        self == requested
            || matches!(self, Self::Global)
            || matches!((self, requested),
                (Self::Community { domain }, Self::Member { domain: other, .. }) if domain == other)
    }

    pub(crate) fn domain(&self) -> Option<&Domain> {
        match self {
            Self::Community { domain } | Self::Member { domain, .. } => Some(domain),
            _ => None,
        }
    }
}

fn binding_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
}

impl Domain {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::QqGroup { local_id, binding } => {
                *local_id > 0 && crate::notify::llm::knowledge::replication::valid_receipt(binding)
            }
            Self::BiliRoom { room_id } => *room_id > 0,
        }
    }
}

impl Origin {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::QqGroup { local_id, binding } => {
                *local_id > 0 && crate::notify::llm::knowledge::replication::valid_receipt(binding)
            }
            Self::BiliRoom { room_id, binding } => *room_id > 0 && binding_id(binding),
            Self::Direct { binding } => binding_id(binding),
        }
    }
}

impl Audience {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Global => true,
            Self::Community { domain } => domain.valid(),
            Self::Member {
                domain,
                origin,
                key,
            } => domain.valid() && origin.valid() && binding_id(key),
            Self::Conversation { origin } => origin.valid(),
        }
    }
}

pub(crate) fn origin_current(store: &crate::storage::Store, origin: &Origin) -> bool {
    use crate::notify::llm::{memory::Scope, memory_binding};
    let scope = match origin {
        Origin::QqGroup { local_id, .. } => {
            if !crate::notify::groups::load(store).is_ok_and(|roster| {
                roster.groups.iter().any(|group| {
                    group.local_id == *local_id && group.present && group.enabled && group.assistant
                })
            }) {
                return false;
            }
            Scope::Group(*local_id)
        }
        Origin::BiliRoom { room_id, .. } => {
            if !domain_current(store, &Domain::BiliRoom { room_id: *room_id }) {
                return false;
            }
            Scope::Bilibili(*room_id)
        }
        Origin::Direct { .. } => Scope::Direct,
    };
    memory_binding::origin_for_scope(store, scope).is_ok_and(|current| &current == origin)
}

pub(crate) fn domain_current(store: &crate::storage::Store, domain: &Domain) -> bool {
    match domain {
        Domain::QqGroup { local_id, binding } => origin_current(
            store,
            &Origin::QqGroup {
                local_id: *local_id,
                binding: binding.clone(),
            },
        ),
        Domain::BiliRoom { room_id } => store.read("config.json").is_ok_and(|document| {
            document.and_then(|doc| {
                doc.value
                    .pointer("/bililive/room")
                    .and_then(serde_json::Value::as_u64)
            }) == Some(*room_id)
        }),
    }
}

pub(crate) fn audience_current(store: &crate::storage::Store, audience: &Audience) -> bool {
    if !audience.valid() {
        return false;
    }
    match audience {
        Audience::Global => true,
        Audience::Community { domain } => domain_current(store, domain),
        Audience::Member { domain, origin, .. } => {
            domain_current(store, domain) && origin_current(store, origin)
        }
        Audience::Conversation { origin } => origin_current(store, origin),
    }
}

/// A source's location and the destination for its learned content are separate
/// identities. A Bili room can be relinked to the same group later; its old
/// evidence must still stay revoked after that link generation changes.
pub(crate) fn source_binding_current(
    store: &crate::storage::Store,
    origin: &Origin,
    domain: &Domain,
    link_generation: u64,
) -> bool {
    use crate::notify::llm::{memory::Scope, memory_binding};
    let source_scope = match origin {
        Origin::QqGroup { local_id, .. } => Scope::Group(*local_id),
        Origin::BiliRoom { room_id, .. } => Scope::Bilibili(*room_id),
        Origin::Direct { .. } => return false,
    };
    origin_current(store, origin)
        && memory_binding::snapshot(store, source_scope, (0, 0, 0, 0)).is_ok_and(|binding| {
            &binding.domain == domain && binding.link_generation == link_generation
        })
}

/// Only a guarded publication transaction may use this while its own pending
/// marker fences ordinary retrieval. Origin, domain and link epoch still match.
pub(crate) fn source_binding_current_for_publication(
    store: &crate::storage::Store,
    origin: &Origin,
    domain: &Domain,
    link_generation: u64,
) -> bool {
    use crate::notify::llm::{memory::Scope, memory_binding};
    let source_scope = match origin {
        Origin::QqGroup { local_id, .. } => Scope::Group(*local_id),
        Origin::BiliRoom { room_id, .. } => Scope::Bilibili(*room_id),
        Origin::Direct { .. } => return false,
    };
    origin_current(store, origin)
        && memory_binding::snapshot_for_publication(store, source_scope, (0, 0, 0, 0)).is_ok_and(
            |binding| &binding.domain == domain && binding.link_generation == link_generation,
        )
}
