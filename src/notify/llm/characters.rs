pub(crate) mod assets;
pub(crate) mod generation_refs;
mod image;
#[cfg(test)]
mod live_tests;
pub(crate) mod profiles;
mod runtime;
pub(crate) mod storage;
#[cfg(test)]
mod tests;
pub(crate) mod transition;

use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{memory, Image, Picture};
use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations as operations;
use crate::notify::scope::{Audience, Domain};
use crate::notify::{stickers, store};
use crate::storage::Store;

#[cfg(test)]
use runtime::{context, plan, self_context};
pub(crate) use runtime::{Plan, Snapshot};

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    UserConfirmed,
    Disabled,
    Retracted,
}
impl Status {
    pub(crate) fn usable(self) -> bool {
        self == Self::UserConfirmed
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Authorship {
    pub principal: String,
    pub operation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssociationRecord {
    pub id: String,
    pub revision: u64,
    pub audience: Audience,
    pub status: Status,
    pub association: Association,
    pub created_at: u64,
    pub updated_at: u64,
    pub author: Authorship,
}

pub(crate) fn association_id(
    association: &Association,
    audience: &Audience,
) -> Result<String, Error> {
    let Association::Asset { sha256, .. } = association else {
        return Err(Error::Invalid("persona_editor_required"));
    };
    Ok(asset_association_id(sha256, audience))
}

fn asset_association_id(sha256: &str, audience: &Audience) -> String {
    format!(
        "le_{}",
        operations::hash_json(&(
            "character_association",
            sha256,
            "asset_characters",
            audience
        ))
    )
}

#[cfg(test)]
pub(crate) fn save(
    store: &Store,
    association: Association,
    audience: Audience,
    expected_revision: u64,
    operation_id: &str,
    enabled: bool,
) -> Result<AssociationRecord, Error> {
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

#[cfg(test)]
pub(crate) fn save_guarded(
    store: &Store,
    association: Association,
    audience: Audience,
    expected_revision: u64,
    operation_id: &str,
    enabled: bool,
    current: &dyn Fn() -> bool,
) -> Result<AssociationRecord, Error> {
    let operation = operations::OperationKey {
        epoch: operations::epoch_in(&super::knowledge::open(store)?)?,
        id: operation_id.into(),
    };
    save_managed_guarded(
        store,
        association.clone(),
        audience.clone(),
        expected_revision,
        &operation,
        enabled,
        current,
    )?;
    storage::association_in(
        &super::knowledge::open(store)?,
        &association_id(&association, &audience)?,
    )?
    .ok_or(Error::NotFound)
}

pub(crate) fn save_association_in(
    tx: &rusqlite::Transaction<'_>,
    association: Association,
    audience: Audience,
    expected: u64,
    operation: &operations::OperationKey,
    enabled: bool,
) -> Result<AssociationRecord, Error> {
    let id = association_id(&association, &audience)?;
    if storage::denied_in(tx, &id)? {
        return Err(Error::Revoked);
    }
    let before = storage::association_in(tx, &id)?;
    let revision = before.as_ref().map_or(0, |record| record.revision);
    if revision != expected {
        return Err(Error::Conflict(revision));
    }
    if before
        .as_ref()
        .is_some_and(|record| record.status == Status::Retracted)
    {
        return Err(Error::Revoked);
    }
    let at = crate::storage::now();
    let record = AssociationRecord {
        id,
        revision: storage::advance(revision)?,
        audience,
        status: if enabled {
            Status::UserConfirmed
        } else {
            Status::Disabled
        },
        association,
        created_at: before.as_ref().map_or(at, |record| record.created_at),
        updated_at: at,
        author: Authorship {
            principal: "webui_operator".into(),
            operation_id: operation.id.clone(),
        },
    };
    storage::write_association_in(tx, &record)?;
    storage::validate_inventory_in(tx)?;
    Ok(record)
}

pub(crate) fn save_managed_guarded(
    store: &Store,
    association: Association,
    audience: Audience,
    expected_revision: u64,
    operation: &operations::OperationKey,
    enabled: bool,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    prepare_association(store, &association, &audience, enabled)?;
    let id = association_id(&association, &audience)?;
    if !crate::notify::assistant_plugins::association_edit_allowed(store, &id) {
        return Err(Error::Invalid("use_plugin_reference_editor"));
    }
    let payload = (&association, &audience, expected_revision, enabled);
    operations::ensure_operation_capacity(store, operation, current)?;
    profiles::edit_guarded(
        store,
        &|| {
            current()
                && crate::notify::assistant_plugins::association_edit_allowed(store, &id)
                && (!enabled || assets::association_available(store, &association, &audience))
        },
        |tx| {
            if let Some(receipt) = operations::operation_begin_in(
                tx,
                operation,
                "character_association_save",
                &payload,
            )? {
                return Ok(receipt);
            }
            prepare_association(store, &association, &audience, enabled)?;
            let record = save_association_in(
                tx,
                association.clone(),
                audience.clone(),
                expected_revision,
                operation,
                enabled,
            )?;
            operations::operation_finish_in(
                tx,
                operation,
                "character_association_save",
                &payload,
                operations::OperationResult::Entries {
                    entries: vec![operations::EntryVersion {
                        id: record.id,
                        revision: record.revision,
                    }],
                },
            )
        },
    )
}

pub(crate) fn prepare_association(
    store: &Store,
    association: &Association,
    audience: &Audience,
    enabled: bool,
) -> Result<(), Error> {
    if !association.valid()
        || !audience.valid()
        || !matches!(audience, Audience::Global | Audience::Community { .. })
    {
        return Err(Error::Invalid("character_association"));
    }
    let Association::Asset {
        sha256, reference, ..
    } = association
    else {
        return Err(Error::Invalid("persona_editor_required"));
    };
    if enabled {
        if !crate::notify::scope::audience_current(store, audience) {
            return Err(Error::Revoked);
        }
        for id in association.character_ids() {
            if !profiles::lookup(store, id)?.is_some_and(|record| record.usable) {
                return Err(Error::Invalid("character_profile_unavailable"));
            }
        }
        let scope = match audience {
            Audience::Global => memory::Scope::Direct,
            Audience::Community {
                domain: Domain::QqGroup { local_id, .. },
            } => memory::Scope::Group(*local_id),
            Audience::Community {
                domain: Domain::BiliRoom { room_id },
            } => memory::Scope::Bilibili(*room_id),
            _ => return Err(Error::Invalid("character_scope")),
        };
        let eligible = if *reference {
            assets::eligible_item(store, sha256, audience).is_some()
        } else {
            selected_items(store, scope)
                .iter()
                .any(|item| item.sha256 == *sha256)
        };
        let referenced = profiles::names_snapshot(store)?
            .items
            .iter()
            .any(|name| name.reference_hashes.contains(sha256));
        if !eligible && !referenced {
            return Err(Error::Invalid("character_asset_unavailable"));
        }
    }
    Ok(())
}

pub(crate) fn view(store: &Store) -> Result<serde_json::Value, Error> {
    let associations = associations(store)?;
    let names = profiles::names_snapshot(store)?;
    let identity = runtime::persona_identity(store)?;
    let ids = associations
        .iter()
        .flat_map(|(_, association)| association.character_ids())
        .chain(identity.as_deref())
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let references = profiles::reference_summaries(store, &ids)?;
    Ok(json!({
        "cards": [],
        "initialized": names.initialized,
        "identity": identity,
        "references": references,
        "associations": associations.into_iter().map(|(entry, association)| json!({"entry":entry,"association":association})).collect::<Vec<_>>(),
    }))
}

fn associations(store: &Store) -> Result<Vec<(AssociationRecord, Association)>, Error> {
    Ok(storage::associations_in(&super::knowledge::open(store)?)?
        .into_iter()
        .filter(|record| record.status != Status::Retracted)
        .map(|record| {
            let association = record.association.clone();
            (record, association)
        })
        .collect())
}

fn audience(store: &Store, scope: memory::Scope) -> Option<Audience> {
    super::memory_binding::snapshot(store, scope, (0, 0, 0, 0))
        .ok()
        .map(|binding| Audience::Community {
            domain: binding.domain,
        })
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
                    observation.character_id.as_deref().unwrap_or("无法确认"),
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
