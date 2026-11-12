mod image;
pub(crate) mod assets;
pub(crate) mod profiles;
mod runtime;
pub(crate) mod generation_refs;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod live_tests;

use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{learning, memory, Image, Picture};
use crate::notify::{stickers, store};
use crate::storage::Store;

pub(crate) use runtime::{Plan, Snapshot};
#[cfg(test)]
use runtime::{context, plan, self_context};

const CATALOG: &str = include_str!("characters/catalog.json");
const MAX_CANDIDATES: usize = 3;
const MAX_REFERENCES: usize = 4;
const PROMPT_VERSION: &str = "character-evidence-1";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Character {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub context_aliases: Vec<String>,
    pub description: String,
    pub source: String,
    pub version: String,
    reference: Option<PublicReference>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicReference {
    url: String,
    sha256: String,
}

static CHARACTERS: LazyLock<Vec<Character>> =
    LazyLock::new(|| serde_json::from_str(CATALOG).expect("bundled character catalog is valid"));

pub(crate) fn catalog() -> &'static [Character] {
    &CHARACTERS
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Depiction {
    pub character_id: String,
    pub region: String,
    pub role: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Association {
    Asset {
        sha256: String,
        depicted: Vec<Depiction>,
        variant: String,
        source: String,
        reference: bool,
    },
    Persona {
        persona_id: String,
        character_id: String,
    },
}

impl Association {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::Asset {
                sha256,
                depicted,
                variant,
                source,
                ..
            } => {
                sha256.len() == 64
                    && sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && !depicted.is_empty()
                    && depicted.len() <= MAX_REFERENCES
                    && depicted.iter().all(|depiction| {
                        profiles::valid_id(&depiction.character_id)
                            && !depiction.region.trim().is_empty()
                            && depiction.region.len() <= 128
                            && depiction.role.len() <= 128
                    })
                    && variant.len() <= 128
                    && !source.trim().is_empty()
                    && source.len() <= 512
                    && !source.chars().any(char::is_control)
            }
            Self::Persona {
                persona_id,
                character_id,
            } => {
                !persona_id.is_empty()
                    && persona_id.len() <= 128
                    && profiles::valid_id(character_id)
            }
        }
    }

    pub(crate) fn character_ids(&self) -> Vec<&str> {
        match self {
            Self::Asset { depicted, .. } => depicted
                .iter()
                .map(|depiction| depiction.character_id.as_str())
                .collect(),
            Self::Persona { character_id, .. } => vec![character_id],
        }
    }
}

#[cfg(test)]
pub(crate) fn save(
    store: &Store,
    association: Association,
    audience: learning::Audience,
    expected_revision: u64,
    operation_id: &str,
    enabled: bool,
) -> Result<learning::Entry, learning::Error> {
    save_guarded(
        store,
        association,
        audience,
        expected_revision,
        operation_id,
        enabled,
        &|| true,
    )
}

pub(crate) fn save_guarded(
    store: &Store,
    association: Association,
    audience: learning::Audience,
    expected_revision: u64,
    operation_id: &str,
    enabled: bool,
    current: &dyn Fn() -> bool,
) -> Result<learning::Entry, learning::Error> {
    let available = association.clone();
    let scope = audience.clone();
    let (value, evidence) =
        prepare_association(store, association, audience, operation_id, enabled)?;
    let identity = value.identity();
    if !crate::notify::assistant_plugins::association_edit_allowed(store, &identity) {
        return Err(learning::Error::Invalid("use_plugin_reference_editor"));
    }
    learning::update_guarded(
        store,
        &identity,
        expected_revision,
        value,
        evidence,
        (learning::Author::Operator, operation_id),
        &|| current() && crate::notify::assistant_plugins::association_edit_allowed(store, &identity)
            && (!enabled || assets::association_available(store, &available, &scope)),
    )
}

pub(crate) fn save_managed_guarded(
    store: &Store,
    association: Association,
    audience: learning::Audience,
    expected_revision: u64,
    operation: &learning::OperationKey,
    enabled: bool,
    current: &dyn Fn() -> bool,
) -> Result<learning::OperationReceipt, learning::Error> {
    let available = association.clone();
    let scope = audience.clone();
    let (value, evidence) =
        prepare_association(store, association, audience, &operation.id, enabled)?;
    let identity = value.identity();
    if !crate::notify::assistant_plugins::association_edit_allowed(store, &identity) {
        return Err(learning::Error::Invalid("use_plugin_reference_editor"));
    }
    learning::update_managed_guarded(
        store,
        &identity,
        expected_revision,
        value,
        evidence,
        (learning::Author::Operator, operation),
        &|| current() && crate::notify::assistant_plugins::association_edit_allowed(store, &identity)
            && (!enabled || assets::association_available(store, &available, &scope)),
    )
}

pub(crate) fn prepare_association(
    store: &Store,
    association: Association,
    audience: learning::Audience,
    operation_id: &str,
    enabled: bool,
) -> Result<(learning::Value, Vec<learning::Evidence>), learning::Error> {
    if !association.valid()
        || !matches!(
            audience,
            learning::Audience::Global | learning::Audience::Community { .. }
        )
    {
        return Err(learning::Error::Invalid("character_association"));
    }
    if enabled {
        for id in association.character_ids() {
            if !profiles::lookup(store, id)?.is_some_and(|record| record.usable) {
                return Err(learning::Error::Invalid("character_profile_unavailable"));
            }
        }
    }
    let (topic, predicate) = match &association {
        Association::Asset {
            sha256, reference, ..
        } => {
            let scope = match &audience {
                learning::Audience::Global => memory::Scope::Direct,
                learning::Audience::Community {
                    domain: learning::Domain::QqGroup { local_id, .. },
                } => memory::Scope::Group(*local_id),
                learning::Audience::Community {
                    domain: learning::Domain::BiliRoom { room_id },
                } => memory::Scope::Bilibili(*room_id),
                _ => return Err(learning::Error::Invalid("character_scope")),
            };
            if enabled {
                let eligible = if *reference {
                    assets::eligible_item(store, sha256, &audience).is_some()
                } else {
                    selected_items(store, scope)
                        .iter()
                        .any(|item| item.sha256 == *sha256)
                };
                let referenced = profiles::names_snapshot(store)?.items.iter().any(|name| {
                    name.reference_hashes.contains(sha256)
                });
                if !eligible && !referenced {
                    return Err(learning::Error::Invalid("character_asset_unavailable"));
                }
            }
            (sha256.clone(), "asset_characters")
        }
        Association::Persona { persona_id, .. } if audience == learning::Audience::Global => {
            (persona_id.clone(), "persona_identity")
        }
        _ => return Err(learning::Error::Invalid("persona_scope")),
    };
    let at = crate::storage::now();
    let value = learning::Value {
        kind: learning::Kind::CharacterAssociation,
        topic,
        predicate: predicate.into(),
        text: serde_json::to_string(&association)
            .map_err(|_| learning::Error::Invalid("character_association"))?,
        context: "管理员审核的具体角色关联；图片台词不改变身份和权限。".into(),
        audience: audience.clone(),
        status: if enabled {
            learning::Status::UserConfirmed
        } else {
            learning::Status::Disabled
        },
        evidence_ids: vec!["operator".into()],
        valid_from: None,
        expires_at: None,
    };
    Ok((
        value,
        vec![learning::Evidence {
            id: "operator".into(),
            source: learning::Source::Administrator {
                principal: "webui_operator".into(),
                operation_id: operation_id.into(),
            },
            audience,
            public_topic: true,
            observed_at: at,
            occurred_at: Some(at),
            excerpt: "管理员保存角色关联".into(),
        }],
    ))
}

pub(crate) fn view(store: &Store) -> Result<serde_json::Value, learning::Error> {
    let associations = associations(store)?;
    let names = profiles::names_snapshot(store)?;
    let identity = runtime::persona_identity(store, &associations, names.initialized)?;
    let ids = associations.iter().flat_map(|(_, association)| association.character_ids())
        .chain(identity.as_deref()).map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    let references = profiles::reference_summaries(store, &ids)?;
    Ok(json!({
        "cards": [],
        "initialized": names.initialized,
        "identity": identity,
        "references": references,
        "associations": associations.into_iter().map(|(entry, association)| json!({"entry":entry,"association":association})).collect::<Vec<_>>(),
    }))
}

fn associations(store: &Store) -> Result<Vec<(learning::Entry, Association)>, learning::Error> {
    Ok(learning::kind_entries(store, learning::Kind::CharacterAssociation, None, 4096)?
        .into_iter()
        .filter_map(|entry| {
            let association: Association = serde_json::from_str(&entry.value.text).ok()?;
            association.valid().then_some((entry, association))
        })
        .collect())
}

fn audience(store: &Store, scope: memory::Scope) -> Option<learning::Audience> {
    super::memory_binding::snapshot(store, scope, (0, 0, 0, 0))
        .ok()
        .map(|binding| learning::Audience::Community {
            domain: binding.domain,
        })
}

fn allowed(entry: &learning::Entry, requested: Option<&learning::Audience>) -> bool {
    entry.value.audience == learning::Audience::Global
        || requested.is_some_and(|requested| entry.value.audience.permits(requested))
}

#[derive(Clone, Serialize)]
enum Reference {
    Public {
        character_id: String,
        reference: profiles::Reference,
    },
    Shared {
        character_id: String,
        handle: assets::Handle,
    },
}

fn selected_items(store: &Store, scope: memory::Scope) -> Vec<stickers::Item> {
    if !crate::notify::bot_profile::resources_allowed(store) {
        return Vec::new();
    }
    let Ok(library) = stickers::library(store) else {
        return Vec::new();
    };
    let local_id = match scope {
        memory::Scope::Group(id) => Some(id),
        _ => None,
    };
    let selected = local_id
        .and_then(|id| library.rules.groups.get(&id))
        .unwrap_or(&library.rules.default_packs);
    library
        .items
        .iter()
        .filter(|item| {
            !item.reference_only
                && selected.contains(&item.pack_id)
                && library
                    .packs
                    .iter()
                    .any(|pack| pack.enabled && pack.manifest.id == item.pack_id)
                && item
                    .understanding
                    .as_ref()
                    .is_none_or(|meaning| Some(meaning.local_id) == local_id)
                && stickers::generated::visible(store, item.generated.as_ref(), local_id)
                && stickers::plugin::visible(store, item)
        })
        .cloned()
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Basis {
    ReferenceComparison,
    ModelPriorCandidate,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub character_id: Option<String>,
    pub region: String,
    pub basis: Basis,
    pub evidence: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Observations(pub Vec<Observation>);

impl Observations {
    pub(crate) fn validate(&self, plan: &Plan, references: &[String]) -> bool {
        self.0.len() <= 4
            && self.0.iter().all(|observation| {
                !observation.region.is_empty()
                    && observation.region.len() <= 128
                    && observation.evidence.len() <= 480
                    && match observation.basis {
                        Basis::Unknown => observation.character_id.is_none(),
                        Basis::ModelPriorCandidate => observation
                            .character_id
                            .as_ref()
                            .is_some_and(|id| !id.is_empty() && id.len() <= 128),
                        Basis::ReferenceComparison => {
                            observation.character_id.as_ref().is_some_and(|id| {
                                plan.candidates.contains(id) && references.contains(id)
                            })
                        }
                    }
            })
    }

    pub(crate) fn render(&self) -> String {
        self.0
            .iter()
            .map(|observation| {
                format!(
                    "区域{}：{}；依据{}；{}",
                    observation.region,
                    observation
                        .character_id
                        .as_deref()
                        .unwrap_or("无法确认"),
                    match observation.basis {
                        Basis::Unknown => "未知",
                        Basis::ModelPriorCandidate => "模型内建候选，未经审核",
                        Basis::ReferenceComparison => "本次真实参考图比对，未经人工审核",
                    },
                    observation.evidence
                )
            })
            .collect::<Vec<_>>()
            .join("；")
    }
}

pub(crate) struct Visual {
    pub image: Image,
    pub references: Vec<String>,
    pub layout: String,
}

pub(crate) async fn prepare_references(
    http: &reqwest::Client,
    store: &Arc<Store>,
    plan: &Plan,
    image: Image,
    slots: usize,
    deadline: tokio::time::Instant,
) -> Visual {
    image::prepare(http, store, plan, image, slots, deadline).await
}

pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
