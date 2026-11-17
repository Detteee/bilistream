//! Off-path replication for the independent Bilibili conversation target.
//! Small revision probes avoid copying memory or credentials when unchanged.
//! This module never grants, queues or forwards an individual send.

use crate::config::Config;
use crate::danmaku_bot::{
    account, events, notices::state as notices, policy, sync as account_sync,
};
use crate::notify::{
    bilibili::sync as conversation_sync, openid_sync, stickers::bilibili as emotes,
};
use crate::storage::Store;
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

// Account/policy + watch marks + 256 KiB memory + 512 KiB meanings, with room
// for bounded outcomes and envelope. No image bytes cross this channel.
pub(crate) const MAX_WIRE_BYTES: usize = 1280 * 1024;
const PERIOD: Duration = Duration::from_secs(5);
const PEER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Head {
    version: u8,
    boot: String,
    revisions: [Option<u64>; 5],
    outcomes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pull {
    known: Option<Head>,
}

// Deliberately no Debug: this authenticated peer response contains credentials.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Copy {
    head: Head,
    account: Option<account_sync::Copy>,
    conversation: Option<conversation_sync::Copy>,
    emotes: Option<emotes::Record>,
    outcomes: Vec<events::Accepted>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "弹幕助手同步响应无效")
}

fn boot_id() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(|| {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{}-{started}", std::process::id())
    })
}

pub(crate) fn head(store: &Store) -> io::Result<Head> {
    Ok(Head {
        version: crate::danmaku_bot::PROTOCOL_VERSION,
        boot: boot_id().to_owned(),
        revisions: [
            store.revision(account::RECORD)?,
            store.revision(policy::RECORD)?,
            conversation_sync::revision(store)?,
            store.revision(emotes::RECORD)?,
            store.revision(notices::RECORD)?,
        ],
        outcomes: events::outcome_revision(),
    })
}

pub(crate) fn export(store: &Store, request: Pull) -> io::Result<Copy> {
    let before = head(store)?;
    let known = request
        .known
        .filter(|h| h.version == before.version && h.boot == before.boot);
    let account_changed = known.as_ref().is_none_or(|h| {
        h.revisions[..2] != before.revisions[..2] || h.revisions[4] != before.revisions[4]
    });
    let conversation_changed = known
        .as_ref()
        .is_none_or(|h| h.revisions[2] != before.revisions[2]);
    let emotes_changed = known
        .as_ref()
        .is_none_or(|h| h.revisions[3] != before.revisions[3]);
    let outcomes_changed = known.as_ref().is_none_or(|h| h.outcomes != before.outcomes);
    let copy = Copy {
        head: before.clone(),
        account: account_changed
            .then(|| account_sync::export(store))
            .transpose()?,
        conversation: if conversation_changed {
            conversation_sync::export(store)?
        } else {
            None
        },
        emotes: if emotes_changed {
            emotes::load(store)?
        } else {
            None
        },
        outcomes: if outcomes_changed {
            events::export_outcomes()
        } else {
            Vec::new()
        },
    };
    // Child repositories use committed snapshots. A concurrent domain change
    // asks the peer to retry instead of labelling a mixed copy as coherent.
    if head(store)?.revisions != before.revisions {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "弹幕助手状态正在更新",
        ));
    }
    if serde_json::to_vec(&copy).map_err(|_| invalid())?.len() > MAX_WIRE_BYTES {
        return Err(invalid());
    }
    Ok(copy)
}

/// Every potential active candidate must understand the selected account.
/// Checking this once at bind/enable avoids any per-message cluster request.
pub(crate) fn takeover_ready(cfg: &Config) -> bool {
    if !cfg.cluster.enabled {
        return true;
    }
    let state = super::cluster_state_read();
    let version = crate::danmaku_bot::PROTOCOL_VERSION;
    cfg.cluster
        .peers
        .iter()
        .filter(|p| p.node_id != cfg.cluster.node_id)
        .all(|peer| {
            state
                .nodes
                .get(&peer.node_id)
                .is_some_and(|node| node.draining || node.danmaku_bot_version == Some(version))
        })
}

fn outcome_allowed(
    origin: events::Origin,
    from: &str,
    active: Option<&str>,
    ai: Option<&str>,
) -> bool {
    match origin {
        events::Origin::Mechanical => active == Some(from),
        events::Origin::Ai => ai == Some(from),
    }
}

async fn pull_peer(
    store: Arc<Store>,
    cfg: &Config,
    from: String,
    membership_revision: u64,
    known: Option<Head>,
) -> io::Result<(String, Head)> {
    let membership = super::membership::Membership::new(Arc::clone(&store));
    let client = super::peer_call::peer_client()?;
    openid_sync::MemberGuard::capture(&store, &from, Some(membership_revision))?;
    let response = super::peer_call::send_ordinary_with(
        &membership,
        &client,
        &from,
        super::peer_call::routes::DANMAKU_BOT_HEAD,
        Vec::new(),
        PEER_TIMEOUT,
    )
    .await?;
    if response.status != 200 {
        return Err(invalid());
    }
    let remote: Head = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
    let version = crate::danmaku_bot::PROTOCOL_VERSION;
    if remote.version != version || remote.boot.len() > 128 {
        return Err(invalid());
    }
    if known.as_ref() == Some(&remote) {
        openid_sync::MemberGuard::capture(&store, &from, Some(membership_revision))?;
        return Ok((from, remote));
    }
    let request = serde_json::to_vec(&Pull { known }).map_err(|_| invalid())?;
    let response = super::peer_call::send_ordinary_with(
        &membership,
        &client,
        &from,
        super::peer_call::routes::DANMAKU_BOT_PULL,
        request,
        PEER_TIMEOUT,
    )
    .await?;
    if response.status != 200 || response.body.len() > MAX_WIRE_BYTES {
        return Err(invalid());
    }
    let body = zeroize::Zeroizing::new(response.body);
    let copy: Copy = serde_json::from_slice(&body).map_err(|_| invalid())?;
    if copy.head.version != version || copy.head.boot.len() > 128 || copy.outcomes.len() > 32 {
        return Err(invalid());
    }
    let apply_store = Arc::clone(&store);
    let apply_from = from.clone();
    let active = super::current_active_owner();
    let ai = crate::notify::local_bot_owner().and_then(|owner| owner.selected);
    let recovering_account =
        active.as_deref() == Some(cfg.cluster.node_id.as_str()) && !account_sync::ready(cfg);
    let recovering_conversation =
        ai.as_deref() == Some(cfg.cluster.node_id.as_str()) && !conversation_sync::reconciled();
    let accept_account = active.as_deref() == Some(from.as_str()) || recovering_account;
    let accept_conversation = ai.as_deref() == Some(from.as_str()) || recovering_conversation;
    let outcomes = copy.outcomes;
    let captured_cfg = cfg.clone();
    tokio::task::spawn_blocking(move || {
        let same_active = super::current_active_owner() == active;
        let same_ai = crate::notify::local_bot_owner().and_then(|owner| owner.selected) == ai;
        if !crate::config::config_is_current(&captured_cfg) || !same_active || !same_ai {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "机器人执行节点已变化",
            ));
        }
        if accept_account {
            if let Some(account) = copy.account {
                account_sync::accept(
                    &apply_store,
                    account,
                    &apply_from,
                    Some(membership_revision),
                )?;
            }
        }
        if accept_conversation {
            if let Some(conversation) = copy.conversation {
                conversation_sync::accept(
                    &apply_store,
                    &conversation,
                    &apply_from,
                    Some(membership_revision),
                )?;
            }
            if let Some(emotes) = copy.emotes {
                conversation_sync::accept_emotes(
                    &apply_store,
                    &emotes,
                    &apply_from,
                    Some(membership_revision),
                )?;
            }
        }
        Ok::<_, io::Error>(())
    })
    .await
    .map_err(|_| invalid())??;
    // Observations cannot send or mutate credentials. Authentication and
    // current membership are checked again after the repository awaits.
    openid_sync::MemberGuard::capture(&store, &from, Some(membership_revision))?;
    let active = super::current_active_owner();
    let ai = crate::notify::local_bot_owner().and_then(|owner| owner.selected);
    events::accept_outcomes(
        outcomes
            .into_iter()
            .filter(|row| {
                outcome_allowed(row.origin, &from, active.as_deref(), ai.as_deref())
                    && row.room_id == u64::try_from(cfg.bililive.room).unwrap_or(0)
            })
            .collect(),
    );
    Ok((from, copy.head))
}

#[derive(Default)]
struct Driver {
    membership: Option<u64>,
    owners: (Option<String>, Option<String>),
    cursors: HashMap<String, Head>,
}

impl Driver {
    async fn round(&mut self, store: Arc<Store>, cfg: &Config) -> io::Result<()> {
        let account_stamp = account_sync::stamp(cfg).ok_or_else(invalid)?;
        let conversation_stamp = conversation_sync::stamp();
        if !cfg.cluster.enabled {
            self.cursors.clear();
            self.membership = None;
            account_sync::mark_ready(cfg, account_stamp);
            conversation_sync::note_reconciled(conversation_stamp);
            return Ok(());
        }
        let (revision, members) = openid_sync::current_members(&store)?;
        let owners = (
            super::current_active_owner(),
            crate::notify::local_bot_owner().and_then(|owner| owner.selected),
        );
        if self.membership != Some(revision) || self.owners != owners {
            account_sync::mark_pending();
            self.cursors.clear();
            self.membership = Some(revision);
            self.owners = owners;
        }
        self.cursors.retain(|id, _| members.contains(id));
        let (peers, fresh): (Vec<_>, HashSet<_>) = {
            let state = super::cluster_state_read();
            let version = crate::danmaku_bot::PROTOCOL_VERSION;
            let mut peers = Vec::new();
            let mut fresh = HashSet::new();
            for id in members.iter().filter(|id| *id != &cfg.cluster.node_id) {
                if let Some(node) = state.nodes.get(id) {
                    if node.danmaku_bot_version == Some(version) {
                        peers.push(id.clone());
                        if !node.draining
                            && node.last_seen.is_some_and(|at| {
                                !super::election::last_seen_is_stale(at, cfg, crate::storage::now())
                            })
                        {
                            fresh.insert(id.clone());
                        }
                    }
                }
            }
            (peers, fresh)
        };
        let requests = peers
            .into_iter()
            .map(|peer| {
                let known = self.cursors.get(&peer).cloned();
                pull_peer(Arc::clone(&store), cfg, peer, revision, known)
            })
            .collect::<Vec<_>>();
        let results = stream::iter(requests)
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;
        let current_owners = (
            super::current_active_owner(),
            crate::notify::local_bot_owner().and_then(|owner| owner.selected),
        );
        if openid_sync::current_members(&store)?.0 != revision
            || current_owners != self.owners
            || !crate::config::config_is_current(cfg)
            || account_sync::stamp(cfg).as_ref() != Some(&account_stamp)
            || conversation_sync::stamp() != conversation_stamp
        {
            account_sync::mark_pending();
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "机器人执行节点正在变化",
            ));
        }
        let mut received = HashSet::new();
        for (peer, head) in results.into_iter().flatten() {
            received.insert(peer.clone());
            self.cursors.insert(peer, head);
        }
        let quorum = received.len() + 1 > members.len() / 2;
        if quorum && fresh.is_subset(&received) && takeover_ready(cfg) {
            account_sync::mark_ready(cfg, account_stamp);
            conversation_sync::note_reconciled(conversation_stamp);
        } else if !takeover_ready(cfg) {
            account_sync::mark_pending();
        }
        Ok(())
    }
}

/// Backend-owned loop. It is independent of both the heartbeat task and sends.
pub(crate) async fn run() {
    let mut driver = Driver::default();
    let mut maintenance = tokio::time::Instant::now() - Duration::from_secs(60);
    let mut interval = tokio::time::interval(PERIOD);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let Ok(store) = crate::storage::global() else {
            continue;
        };
        let cfg = match crate::config::load_config().await {
            Ok(cfg) => cfg,
            Err(_) => {
                account_sync::mark_pending();
                continue;
            }
        };
        if driver.round(store, &cfg).await.is_err() {
            account_sync::mark_pending();
        }
        if maintenance.elapsed() >= Duration::from_secs(60) {
            maintenance = tokio::time::Instant::now();
            crate::danmaku_bot::transport::maintain_length(&cfg).await;
            if account::maintain(&cfg).await.is_err() {
                tracing::debug!("弹幕机器人账号检查暂未完成");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku_bot::PROTOCOL_VERSION;
    use crate::notify::test_support::TestStore;

    #[test]
    fn unchanged_heads_skip_all_document_bodies_and_each_domain_changes_independently() {
        let temp = TestStore::new("bili-sync-deltas");
        let store = &temp.1;
        let baseline = head(store).unwrap();
        let empty = export(
            store,
            Pull {
                known: Some(baseline.clone()),
            },
        )
        .unwrap();
        assert!(empty.account.is_none());
        assert!(empty.conversation.is_none());
        assert!(empty.emotes.is_none());
        assert!(empty.outcomes.is_empty());
        store
            .write(
                policy::RECORD,
                serde_json::json!({
                    "schema":2,"memory_link_generation":0,
                    "stamp":{"sequence":1,"writer":"source"},
                    "policy":{"enabled":false,"mode":"off","memory_link":null,"talk":37}
                }),
            )
            .unwrap();
        let delta = export(
            store,
            Pull {
                known: Some(baseline),
            },
        )
        .unwrap();
        assert_eq!(
            delta.account.unwrap().policy.unwrap().policy.talk.value(),
            37
        );
        assert!(delta.conversation.is_none());
        assert!(delta.emotes.is_none());
        assert!(delta.outcomes.is_empty());
        let new_head = delta.head;
        let unchanged = export(
            store,
            Pull {
                known: Some(new_head),
            },
        )
        .unwrap();
        assert!(unchanged.account.is_none());
    }

    #[test]
    fn a_peer_restart_requires_a_complete_snapshot_even_when_revision_numbers_match() {
        let temp = TestStore::new("bili-sync-restart");
        let mut old = head(&temp.1).unwrap();
        old.boot = "previous-process".into();
        let copy = export(&temp.1, Pull { known: Some(old) }).unwrap();
        assert!(
            copy.account.is_some(),
            "empty initial inventory is explicit"
        );
    }

    #[test]
    fn emote_semantics_have_an_independent_delta_without_permission_or_image_data() {
        let temp = TestStore::new("bili-emote-sync-delta");
        let before = head(&temp.1).unwrap();
        temp.1
            .write(
                emotes::RECORD,
                serde_json::json!({
                    "schema":1, "stamp":{"revision":7,"writer":"qq"},
                    "room_id":42, "updated_at":100, "entries":[], "meanings":[]
                }),
            )
            .unwrap();
        let copy = export(
            &temp.1,
            Pull {
                known: Some(before),
            },
        )
        .unwrap();
        assert!(copy.account.is_none());
        assert!(copy.conversation.is_none());
        let body = serde_json::to_value(&copy).unwrap();
        assert_eq!(body["emotes"]["stamp"]["revision"], 7);
        assert_eq!(body["emotes"]["room_id"], 42);
        assert!(body["emotes"].get("permissions").is_none());
        assert!(body["emotes"].get("images").is_none());
        assert!(export(
            &temp.1,
            Pull {
                known: Some(copy.head)
            }
        )
        .unwrap()
        .emotes
        .is_none());
    }

    #[test]
    fn watched_episode_checkpoint_is_an_active_owned_delta_with_versioned_shape() {
        let temp = TestStore::new("bili-watch-sync-delta");
        let initial = head(&temp.1).unwrap();
        temp.1
            .write(
                notices::RECORD,
                serde_json::json!({
                    "schema":1, "stamp":{"sequence":3,"writer":"active"},
                    "room_id":42,"marks":[]
                }),
            )
            .unwrap();
        let copy = export(
            &temp.1,
            Pull {
                known: Some(initial),
            },
        )
        .unwrap();
        let checkpoint = copy.account.as_ref().unwrap().notices.as_ref().unwrap();
        assert_eq!(checkpoint.room_id, 42);
        assert_eq!(checkpoint.stamp.sequence, 3);
        assert_eq!(copy.head.version, PROTOCOL_VERSION);
        assert_eq!(copy.head.revisions.len(), 5);
        assert!(copy.conversation.is_none());
        assert!(copy.emotes.is_none());
        assert!(export(
            &temp.1,
            Pull {
                known: Some(copy.head)
            }
        )
        .unwrap()
        .account
        .is_none());
        assert!(
            serde_json::from_value::<Head>(serde_json::json!({
                "version":1,"boot":"old","revisions":[null,null,null,null],"outcomes":0
            }))
            .is_err(),
            "wire v1 is never parsed as the new five-domain head"
        );
    }

    #[test]
    fn outcomes_cannot_cross_mechanical_and_ai_authorities() {
        assert!(outcome_allowed(
            events::Origin::Mechanical,
            "active",
            Some("active"),
            Some("qq")
        ));
        assert!(outcome_allowed(
            events::Origin::Ai,
            "qq",
            Some("active"),
            Some("qq")
        ));
        assert!(!outcome_allowed(
            events::Origin::Ai,
            "active",
            Some("active"),
            Some("qq")
        ));
        assert!(!outcome_allowed(
            events::Origin::Mechanical,
            "qq",
            Some("active"),
            Some("qq")
        ));
        assert!(!outcome_allowed(
            events::Origin::Ai,
            "retired",
            Some("active"),
            Some("qq")
        ));
    }
}

#[cfg(test)]
#[path = "danmaku_bot/review_tests.rs"]
mod review_tests;
