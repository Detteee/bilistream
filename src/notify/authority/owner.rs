//! QQ ownership is resolved once; sending, gateway and repair writes consume
//! the same result. Recovery belongs to the current holder, never a returning
//! preferred node's private timer.

use super::*;
use crate::notify::bot_profile::Status;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerView {
    pub selected: Option<String>,
    /// Only the old holder publishes this, after retiring its send permit.
    pub relinquish_to: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Recovery {
    preferred_since: Option<(String, std::time::Instant)>,
    released_to: Option<String>,
}

pub(crate) struct OwnerInput<'a> {
    pub digest: &'a ClusterDigest,
    pub membership_blocked: bool,
    pub capable: bool,
    pub credentials_ready: bool,
    pub generation: u64,
    pub profile: &'a Status,
    pub was_holder: bool,
    pub recovery_secs: u64,
    pub observed_at: std::time::Instant,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Resolution {
    pub selected: Option<String>,
    pub writer: Option<String>,
    pub send: bool,
    pub gateway: bool,
    pub assistant: bool,
    pub reason: Option<&'static str>,
    pub view: OwnerView,
}

fn profile_key(status: &Status) -> (u64, &str) {
    (status.revision, status.writer.as_str())
}

pub(crate) fn resolve(input: OwnerInput<'_>, recovery: &mut Recovery) -> Resolution {
    let d = input.digest;
    let blocked = common_writer_block(d, input.membership_blocked);
    if let Some(reason) = blocked {
        *recovery = Recovery::default();
        return Resolution {
            reason: Some(reason),
            ..Default::default()
        };
    }
    if !d.enabled {
        return resolved(&input, Some(d.local.clone()), input.capable, None, None);
    }
    let member = |node: &NodeSlot| {
        (d.members.is_empty() || d.members.contains(&node.id)) && node.fresh && !node.stale
    };
    let latest_generation = latest_generation(d, input.generation);
    let latest_profile = d
        .nodes
        .iter()
        .filter(|node| member(node))
        .filter(|node| node.id != d.local)
        .filter_map(|node| node.bot_profile.as_ref())
        .map(profile_key)
        .chain(std::iter::once(profile_key(input.profile)))
        .max()
        .unwrap_or_default();
    let eligible = |id: &str| {
        if id == d.local {
            return input.capable
                && !d.local_draining
                && !d.local_fault_latched
                && input.generation >= latest_generation
                && input.profile.profile_current
                && input.profile.revision > 0
                && profile_key(input.profile) == latest_profile;
        }
        d.node(id).is_some_and(|node| {
            member(node)
                && !node.draining
                && node.notify_capable
                && credentials_current(node, latest_generation)
                && node.bot_profile.as_ref().is_some_and(|profile| {
                    profile.profile_current
                        && profile.revision > 0
                        && profile_key(profile) == latest_profile
                })
        })
    };
    // Empty retains the operator's existing “follow the stream owner” choice;
    // it observes the same stable recovery and close-before-identify boundary.
    let preferred = if d.notify_node.trim().is_empty() {
        d.owner.as_deref().unwrap_or_default()
    } else {
        d.notify_node.trim()
    };
    let preferred_ready = !preferred.is_empty() && eligible(preferred);
    // A release is evidence from the old holder, not an observer's proposed
    // assignment. It remains authoritative while its heartbeat is fresh.
    let releases: std::collections::BTreeSet<&str> = d
        .nodes
        .iter()
        .filter(|node| node.id != d.local && member(node) && node.gateway_held == Some(false))
        .filter_map(|node| node.bot_owner.as_ref()?.relinquish_to.as_deref())
        .filter(|id| eligible(id))
        .chain(recovery.released_to.as_deref().filter(|id| eligible(id)))
        .collect();
    let holders: std::collections::BTreeSet<&str> = d
        .nodes
        .iter()
        .filter(|node| {
            node.id != d.local
                && member(node)
                && (node.notify_authority || node.gateway_held == Some(true))
        })
        .filter(|node| eligible(&node.id))
        .map(|node| node.id.as_str())
        .chain(
            (input.was_holder && eligible(&d.local) && recovery.released_to.is_none())
                .then_some(d.local.as_str()),
        )
        .collect();
    if releases.len() > 1 || holders.len() > 1 {
        recovery.preferred_since = None;
        return Resolution {
            reason: Some("qq_owner_conflict"),
            ..Default::default()
        };
    }
    if let Some(target) = releases.first().copied() {
        if holders.iter().any(|holder| *holder != target) {
            return Resolution {
                reason: Some("qq_owner_conflict"),
                ..Default::default()
            };
        }
        return resolved(
            &input,
            Some(target.into()),
            true,
            None,
            recovery.released_to.clone(),
        );
    }
    if let Some(holder) = holders.first().copied() {
        if holder == d.local && preferred_ready && preferred != holder {
            let since = match &recovery.preferred_since {
                Some((id, since)) if id == preferred => *since,
                _ => {
                    recovery.preferred_since = Some((preferred.into(), input.observed_at));
                    input.observed_at
                }
            };
            if input.observed_at.saturating_duration_since(since).as_secs() >= input.recovery_secs {
                recovery.released_to = Some(preferred.into());
                return resolved(
                    &input,
                    Some(preferred.into()),
                    true,
                    None,
                    recovery.released_to.clone(),
                );
            }
        } else {
            recovery.preferred_since = None;
        }
        return resolved(&input, Some(holder.into()), true, None, None);
    }
    recovery.preferred_since = None;
    if recovery
        .released_to
        .as_ref()
        .is_some_and(|id| !eligible(id))
    {
        recovery.released_to = None;
    }
    // A fresh observer can still know the current holder before this process
    // has received that holder's heartbeat. Wait rather than self-promoting.
    let hints: std::collections::BTreeSet<&str> = d
        .nodes
        .iter()
        .filter(|node| member(node) && node.id != d.local)
        .filter_map(|node| node.bot_owner.as_ref()?.selected.as_deref())
        .collect();
    if hints.len() > 1 {
        return Resolution {
            reason: Some("qq_owner_conflict"),
            ..Default::default()
        };
    }
    if let Some(hint) = hints.first().copied() {
        if eligible(hint) {
            return resolved(&input, Some(hint.into()), true, None, None);
        }
        // A known stale source can be replaced; an unknown source requires its
        // existing source-fence proof before another node identifies.
        if d.node(hint).is_none() || d.node(hint).is_some_and(|node| node.fresh && !node.stale) {
            return Resolution {
                reason: Some("qq_owner_pending"),
                ..Default::default()
            };
        }
    }
    let selected = if preferred_ready {
        Some(preferred.to_owned())
    } else if d.owner.as_deref().is_some_and(eligible) {
        d.owner.clone()
    } else {
        d.nodes
            .iter()
            .filter(|node| eligible(&node.id))
            .map(|node| node.id.clone())
            .min()
    };
    if selected.is_some() {
        return resolved(&input, selected, true, None, None);
    }
    // Repair must be possible before a model/key/profile exists. Do not let a
    // new empty peer seed over a former holder's missing canonical profile.
    let writer = d
        .nodes
        .iter()
        .filter(|node| member(node) && !node.draining)
        .filter(|node| node.notify_authority || node.gateway_held == Some(true))
        .map(|node| node.id.clone())
        .min()
        .or_else(|| {
            d.owner
                .as_ref()
                .filter(|id| {
                    if *id == &d.local {
                        execution_primary(d, input.membership_blocked)
                            && !d.local_draining
                            && !d.local_fault_latched
                    } else {
                        d.node(id)
                            .is_some_and(|node| member(node) && !node.draining)
                    }
                })
                .cloned()
        });
    let reason = if writer.is_some() {
        Some("profile_pending")
    } else {
        super::sender_block_reason(d, input.membership_blocked, false)
    };
    resolved(&input, writer, false, reason, None)
}

fn resolved(
    input: &OwnerInput<'_>,
    selected: Option<String>,
    ready: bool,
    reason: Option<&'static str>,
    relinquish_to: Option<String>,
) -> Resolution {
    let local = selected.as_deref() == Some(input.digest.local.as_str());
    let gateway_clear = !local || super::may_identify(input.digest).is_ok();
    Resolution {
        writer: selected.clone(),
        selected: selected.clone(),
        send: local && ready && input.capable && gateway_clear,
        gateway: local && input.credentials_ready,
        assistant: local
            && ready
            && gateway_clear
            && input.profile.text_data_current
            && input.profile.text_configured
            && input.profile.assistant_enabled,
        reason: if !gateway_clear && input.digest.source_fence_pending.is_some() {
            Some("qq_source_fence_pending")
        } else if !gateway_clear {
            Some("qq_gateway_pending")
        } else {
            reason
        },
        view: OwnerView {
            selected,
            relinquish_to,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Status {
        Status {
            revision: 1,
            writer: "a".into(),
            send_revision: 1,
            credentials_generation: 1,
            profile_current: true,
            assistant_enabled: true,
            text_configured: true,
            text_data_current: true,
            ..Default::default()
        }
    }
    fn node(id: &str, holder: bool) -> NodeSlot {
        NodeSlot {
            id: id.into(),
            fresh: true,
            notify_capable: true,
            notify_authority: holder,
            gateway_held: Some(holder),
            bot_profile: Some(profile()),
            credentials_generation: Some(1),
            ..Default::default()
        }
    }
    fn run(
        local: &str,
        now: u64,
        nodes: Vec<NodeSlot>,
        state: &mut Recovery,
        held: bool,
    ) -> Resolution {
        static CLOCK: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        let local_profile = nodes
            .iter()
            .find(|node| node.id == local)
            .and_then(|node| node.bot_profile.clone())
            .unwrap_or_default();
        let digest = ClusterDigest {
            enabled: true,
            local: local.into(),
            now,
            notify_node: "a".into(),
            owner: Some("b".into()),
            quorum: true,
            nodes,
            ..Default::default()
        };
        resolve(
            OwnerInput {
                digest: &digest,
                membership_blocked: false,
                capable: true,
                credentials_ready: true,
                generation: 1,
                profile: &local_profile,
                was_holder: held,
                recovery_secs: 30,
                observed_at: *CLOCK + std::time::Duration::from_secs(now),
            },
            state,
        )
    }

    #[test]
    fn recovered_preferred_waits_for_current_holders_release() {
        let mut b = Recovery::default();
        let mut a = Recovery::default();
        let nodes = || vec![node("a", false), node("b", true), node("c", false)];
        assert_eq!(
            run("b", 100, nodes(), &mut b, true).selected.as_deref(),
            Some("b")
        );
        assert!(!run("a", 200, nodes(), &mut a, false).send);
        let released = run("b", 130, nodes(), &mut b, true);
        assert!(!released.send);
        assert_eq!(released.view.relinquish_to.as_deref(), Some("a"));
        let mut received = nodes();
        received[1].notify_authority = false;
        received[1].gateway_held = Some(false);
        received[1].bot_owner = Some(released.view);
        assert!(run("a", 131, received, &mut a, false).send);
    }

    #[test]
    fn stale_preferred_and_old_peer_leave_only_current_backup() {
        let mut nodes = vec![node("a", false), node("b", false), node("c", false)];
        nodes[0].fresh = false;
        nodes[0].stale = true;
        nodes[2].bot_profile = None;
        assert!(run("b", 100, nodes.clone(), &mut Recovery::default(), false).send);
        assert!(!run("c", 100, nodes, &mut Recovery::default(), false).send);
    }

    #[test]
    fn restart_and_flap_restart_holder_observation_and_conflict_pauses() {
        let mut state = Recovery::default();
        let nodes = || vec![node("a", false), node("b", true), node("c", false)];
        run("b", 100, nodes(), &mut state, true);
        let mut gap = nodes();
        gap[0].fresh = false;
        run("b", 120, gap, &mut state, true);
        assert!(run("b", 140, nodes(), &mut state, true).send);
        assert!(run("b", 170, nodes(), &mut Recovery::default(), true).send);
        let mut conflict = nodes();
        conflict[0].notify_authority = true;
        assert_eq!(
            run("b", 171, conflict, &mut state, true).reason,
            Some("qq_owner_conflict")
        );
    }

    #[test]
    fn an_old_profile_gateway_blocks_new_http_until_it_is_closed() {
        let mut nodes = vec![node("a", true), node("b", false), node("c", false)];
        nodes[0].bot_profile.as_mut().unwrap().profile_current = false;
        let waiting = run("b", 100, nodes.clone(), &mut Recovery::default(), false);
        assert_eq!(waiting.selected.as_deref(), Some("b"));
        assert!(!waiting.send && !waiting.assistant);
        assert_eq!(waiting.reason, Some("qq_gateway_pending"));
        nodes[0].gateway_held = Some(false);
        assert!(run("b", 101, nodes, &mut Recovery::default(), false).send);
    }

    #[test]
    fn blank_setup_has_one_repair_writer_and_no_send_admission() {
        let mut nodes = vec![node("a", false), node("b", false), node("c", false)];
        for node in &mut nodes {
            node.bot_profile = None;
            node.notify_capable = false;
        }
        let mut writers = Vec::new();
        for id in ["a", "b", "c"] {
            let selected = run(id, 100, nodes.clone(), &mut Recovery::default(), false);
            assert!(!selected.send && !selected.assistant);
            writers.push(selected.writer);
        }
        assert_eq!(writers, vec![Some("b".into()); 3]);
    }

    #[test]
    fn quorum_membership_handoff_and_drain_never_create_chat_authority() {
        let profile = profile();
        for kind in ["quorum", "membership", "handoff", "drain"] {
            let digest = ClusterDigest {
                enabled: true,
                local: "a".into(),
                now: 100,
                quorum: kind != "quorum",
                handoff_pending: kind == "handoff",
                local_draining: kind == "drain",
                owner: Some("a".into()),
                notify_node: "a".into(),
                nodes: vec![node("a", false)],
                ..Default::default()
            };
            let result = resolve(
                OwnerInput {
                    digest: &digest,
                    membership_blocked: kind == "membership",
                    capable: true,
                    credentials_ready: true,
                    generation: 1,
                    profile: &profile,
                    was_holder: true,
                    recovery_secs: 30,
                    observed_at: std::time::Instant::now(),
                },
                &mut Recovery::default(),
            );
            assert!(!result.send && !result.assistant, "{kind}");
        }
    }
}
