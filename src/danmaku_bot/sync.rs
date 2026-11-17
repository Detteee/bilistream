//! Active-owned account, policy and notice copies on authenticated member routes.
use super::{account, notices::state as notices, policy};
use crate::{config::Config, storage::Store};
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{LazyLock, Mutex},
};

pub(crate) const MAX_BYTES: usize = 64 * 1024 + notices::MAX_BYTES + 8192;

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stamp {
    pub sequence: u64,
    pub writer: String,
}
impl Stamp {
    pub(crate) fn next(&self, writer: &str) -> io::Result<Self> {
        if writer.is_empty() || writer.len() > 128 {
            return Err(invalid());
        }
        Ok(Self {
            sequence: self.sequence.checked_add(1).ok_or_else(invalid)?,
            writer: writer.to_string(),
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Copy {
    pub version: u8,
    pub account: Option<account::Record>,
    pub policy: Option<policy::Record>,
    pub notices: Option<notices::Record>,
}
impl std::fmt::Debug for Copy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BiliCopy")
            .field("version", &self.version)
            .field("account", &self.account.as_ref().map(|r| &r.stamp))
            .field("policy", &self.policy.as_ref().map(|r| &r.stamp))
            .field("notices", &self.notices.as_ref().map(|r| &r.stamp))
            .finish()
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "弹幕助手同步记录无效")
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Readiness {
    membership: Option<u64>,
    local: Option<u64>,
    node: String,
    owner: Option<String>,
}
static READY: LazyLock<Mutex<Option<Readiness>>> = LazyLock::new(|| Mutex::new(None));

pub(crate) fn stamp(cfg: &Config) -> Option<Readiness> {
    let store = crate::storage::global().ok()?;
    let docs = store
        .read_many(&[
            crate::cluster::membership::MANIFEST_RECORD,
            crate::cluster::membership::LOCAL_RECORD,
        ])
        .ok()?;
    Some(Readiness {
        membership: docs
            .get(crate::cluster::membership::MANIFEST_RECORD)
            .map(|d| d.revision),
        local: docs
            .get(crate::cluster::membership::LOCAL_RECORD)
            .map(|d| d.revision),
        node: cfg.cluster.node_id.clone(),
        owner: crate::cluster::cluster_state_read().active_owner.clone(),
    })
}

pub(crate) fn ready(cfg: &Config) -> bool {
    if !cfg.cluster.enabled {
        return crate::cluster::membership::membership_block_reason().is_none();
    }
    let mut ready = READY.lock().unwrap_or_else(|p| p.into_inner());
    let Some(held) = ready.as_ref() else {
        return false;
    };
    if held.node != cfg.cluster.node_id
        || held.owner != crate::cluster::cluster_state_read().active_owner
    {
        *ready = None;
        return false;
    }
    let current = crate::storage::global().is_ok_and(|store| {
        matches!(
            store.read_many_if_changed(
                &[
                    crate::cluster::membership::MANIFEST_RECORD,
                    crate::cluster::membership::LOCAL_RECORD
                ],
                Some(&[held.membership, held.local]),
            ),
            Ok(None)
        )
    });
    if !current {
        *ready = None;
    }
    current
}
pub(crate) fn mark_ready(cfg: &Config, captured: Readiness) {
    let mut ready = READY.lock().unwrap_or_else(|p| p.into_inner());
    if stamp(cfg).as_ref() == Some(&captured) {
        // Store the round's original identity, never a replacement observed
        // after the network work completed. ready() fences any later change.
        *ready = Some(captured);
    }
}
pub(crate) fn mark_pending() {
    *READY.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

pub(crate) fn export(store: &Store) -> io::Result<Copy> {
    let docs = store.read_many(&[
        account::RECORD,
        policy::RECORD,
        notices::RECORD,
        crate::notify::bot_profile::RECORD,
        crate::notify::assistant_transition::RECORD,
    ])?;
    if crate::notify::assistant_transition::pending_document(
        docs.get(crate::notify::assistant_transition::RECORD)
            .cloned(),
    )? {
        return Err(account::conflict());
    }
    crate::notify::bot_profile::parse_meta(docs.get(crate::notify::bot_profile::RECORD).cloned())?;
    Ok(Copy {
        version: super::PROTOCOL_VERSION,
        account: docs
            .get(account::RECORD)
            .filter(|doc| !doc.value.is_null())
            .cloned()
            .map(|d| account::parse(Some(d)).map(|r| r.0))
            .transpose()?,
        policy: docs
            .get(policy::RECORD)
            .filter(|doc| !doc.value.is_null())
            .cloned()
            .map(policy::export)
            .transpose()?,
        notices: notices::parse(docs.get(notices::RECORD).cloned())?,
    })
}

pub(crate) fn accept(
    store: &Store,
    incoming: Copy,
    from: &str,
    membership_revision: Option<u64>,
) -> io::Result<bool> {
    if incoming.version != super::PROTOCOL_VERSION
        || serde_json::to_vec(&incoming).map_err(|_| invalid())?.len() > MAX_BYTES
    {
        return Err(invalid());
    }
    if let Some(record) = &incoming.account {
        record.validate()?;
    }
    if let Some(record) = &incoming.policy {
        record.validate()?;
    }
    if let Some(record) = &incoming.notices {
        record.validate()?;
    }
    let membership =
        crate::notify::openid_sync::MemberGuard::capture(store, from, membership_revision)?;
    for stamp in incoming
        .account
        .as_ref()
        .map(|r| &r.stamp)
        .into_iter()
        .chain(incoming.policy.as_ref().map(|r| &r.stamp))
        .chain(incoming.notices.as_ref().map(|r| &r.stamp))
    {
        if stamp.sequence == 0 || stamp.writer.is_empty() || stamp.writer.len() > 128 {
            return Err(invalid());
        }
    }
    let config_doc = store.read("config.json")?;
    let config_revision = config_doc.as_ref().map(|doc| doc.revision);
    let config: Option<Config> = config_doc
        .map(|doc| serde_json::from_value(doc.value).map_err(|_| invalid()))
        .transpose()?;
    if config.is_none() {
        return Err(invalid());
    }
    let owner = crate::cluster::current_active_owner();
    let from = from.to_string();
    let admitted = |cfg: &Config, from: &str, owner: &Option<String>| {
        !cfg.cluster.enabled
            || owner.as_deref() == Some(from)
            || (owner.as_deref() == Some(cfg.cluster.node_id.as_str())
                && crate::cluster::local_monitoring_allowed(cfg)
                && !ready(cfg))
    };
    if config
        .as_ref()
        .is_some_and(|cfg| !admitted(cfg, &from, &owner))
    {
        return Err(account::conflict());
    }
    let _publication = incoming
        .policy
        .as_ref()
        .map(|_| crate::notify::llm::knowledge::replication::publication(store))
        .transpose()?;
    // A stamp records historical provenance, not current authority. A current
    // active may serve its predecessor's accepted copy even after removal;
    // another current member may relay it only to the reconciling successor.
    // Signed sender membership and current-role admission are rechecked in COMMIT.
    // Absence never clears a local copy; clears travel as stamped tombstones.
    store.transaction(move |tx| {
        if crate::notify::assistant_transition::pending_document(
            tx.read(crate::notify::assistant_transition::RECORD)?,
        )? {
            return Err(account::conflict());
        }
        membership.check(tx)?;
        crate::notify::bot_profile::parse_meta(tx.read(crate::notify::bot_profile::RECORD)?)?;
        if tx.revision("config.json")? != config_revision
            || config.as_ref().is_some_and(|cfg| {
                cfg.cluster.enabled
                    && (crate::cluster::current_active_owner() != owner
                        || !admitted(cfg, &from, &owner))
            })
        {
            return Err(account::conflict());
        }
        let mut changed = false;
        if let Some(incoming) = incoming.account {
            let (held, _) = account::parse(tx.read(account::RECORD)?)?;
            if incoming.stamp > held.stamp {
                tx.write(
                    account::RECORD,
                    serde_json::to_value(incoming).map_err(|_| invalid())?,
                )?;
                changed = true;
            }
        }
        if let Some(incoming) = incoming.policy {
            let (held, _) = policy::parse(tx.read(policy::RECORD)?)?;
            if incoming.stamp > held.stamp {
                tx.write(
                    policy::RECORD,
                    serde_json::to_value(incoming).map_err(|_| invalid())?,
                )?;
                changed = true;
            }
        }
        if let Some(incoming) = incoming.notices {
            let held = notices::parse(tx.read(notices::RECORD)?)?;
            if held.as_ref().is_none_or(|held| incoming.stamp > held.stamp) {
                tx.write(
                    notices::RECORD,
                    serde_json::to_value(incoming).map_err(|_| invalid())?,
                )?;
                changed = true;
            }
        }
        Ok(changed)
    })
}

/// Departure forgets this node's replicas; it is not a shared account unbind.
/// A local erase must never outrank the surviving writer when this node rejoins.
/// Membership holds revoke old work, and a rejoined node reconciles before use.
pub(crate) fn forget_tx(tx: &mut crate::storage::Transaction<'_>) -> io::Result<()> {
    for name in [account::RECORD, policy::RECORD] {
        if tx.read(name)?.is_some_and(|doc| !doc.value.is_null()) {
            tx.write(name, serde_json::Value::Null)?;
        }
    }
    notices::forget_tx(tx)?;
    Ok(())
}
