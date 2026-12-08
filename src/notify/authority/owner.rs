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
                && input.profile.schema == Some(crate::notify::bot_profile::SCHEMA)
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
                    profile.schema == Some(crate::notify::bot_profile::SCHEMA)
                        && profile.profile_current
                        && profile.revision > 0
                        && profile_key(profile) == latest_profile
                })
        })
    };
    let available = |id: &str| {
        if !d.members.is_empty() && !d.members.iter().any(|member| member == id) {
            return false;
        }
        if id == d.local {
            !d.local_draining && !d.local_fault_latched
        } else {
            d.node(id)
                .is_some_and(|node| member(node) && !node.draining)
        }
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
        .filter(|id| available(id))
        .chain(recovery.released_to.as_deref().filter(|id| available(id)))
        .collect();
    let holders: std::collections::BTreeSet<&str> = d
        .nodes
        .iter()
        .filter(|node| {
            node.id != d.local
                && member(node)
                && (node.notify_authority
                    || (node.gateway_held == Some(true) && eligible(&node.id)))
        })
        .filter(|node| available(&node.id))
        .map(|node| node.id.as_str())
        .chain(
            (input.was_holder && available(&d.local) && recovery.released_to.is_none())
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
            eligible(target),
            None,
            recovery.released_to.clone(),
        );
    }
    if let Some(holder) = holders.first().copied() {
        if holder == d.local && !input.capable && preferred != holder && available(preferred) {
            recovery.released_to = Some(preferred.into());
            return resolved(
                &input,
                Some(preferred.into()),
                eligible(preferred),
                None,
                recovery.released_to.clone(),
            );
        }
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
        return resolved(&input, Some(holder.into()), eligible(holder), None, None);
    }
    recovery.preferred_since = None;
    if recovery
        .released_to
        .as_ref()
        .is_some_and(|id| !available(id))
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
        if available(hint) {
            return resolved(&input, Some(hint.into()), eligible(hint), None, None);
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
    let candidate = d
        .nodes
        .iter()
        .map(|node| node.id.as_str())
        .chain(std::iter::once(d.local.as_str()))
        .filter(|id| available(id))
        .min_by_key(|id| {
            (
                if *id == preferred {
                    0
                } else if Some(*id) == d.owner.as_deref() {
                    1
                } else {
                    2
                },
                *id,
            )
        });
    if let Some(selected) = candidate.filter(|id| eligible(id)) {
        return resolved(&input, Some(selected.to_owned()), true, None, None);
    }
    // Repair must be possible before a model/key/profile exists. Do not let a
    // new empty peer seed over a former holder's missing canonical profile.
    let holder = d
        .nodes
        .iter()
        .filter(|node| member(node) && !node.draining)
        .filter(|node| node.notify_authority || node.gateway_held == Some(true))
        .map(|node| node.id.clone())
        .min();
    // A stale peer cannot run the bot, but its known newer canonical stamp
    // still prevents a repair writer from publishing over that profile.
    let latest_known_profile = d
        .nodes
        .iter()
        .filter_map(|node| node.bot_profile.as_ref())
        .map(profile_key)
        .chain(std::iter::once(profile_key(input.profile)))
        .max()
        .unwrap_or_default();
    let pinned = d.notify_node.trim();
    let source = latest_known_profile.1;
    let source_profile = if source == d.local {
        Some(input.profile)
    } else {
        d.node(source).and_then(|node| node.bot_profile.as_ref())
    };
    let canonical_source = source_profile.is_some_and(|profile| {
        profile.schema == Some(crate::notify::bot_profile::SCHEMA)
            && profile.revision > 0
            && profile.writer == source
            && profile_key(profile) == latest_known_profile
    });
    // Repair belongs to the current canonical source, even when the preferred
    // node has an older profile. Missing/predecessor metadata uses the explicit
    // transition authority and cannot seed this ordinary runtime path.
    if holder.is_none() && latest_generation > 0 && !pinned.is_empty() {
        let candidate = canonical_source
            && (d.members.is_empty() || d.members.iter().any(|id| id == source))
            && if source == d.local {
                input.generation >= latest_generation && !d.local_draining && !d.local_fault_latched
            } else {
                d.node(source).is_some_and(|node| {
                    member(node)
                        && !node.draining
                        && node
                            .credentials_generation
                            .is_some_and(|generation| generation >= latest_generation)
                })
            };
        // An unready/missing canonical source must wait. Falling through to an
        // empty stream owner would permit two seeds under lagging heartbeats.
        // Writer-only: notification enablement, missing QQ keys and binding
        // are precisely the settings this node must remain able to repair.
        // Do not advertise a runtime owner hint or open a gateway before the
        // canonical profile actually commits.
        return Resolution {
            writer: candidate.then(|| source.to_owned()),
            reason: Some("profile_pending"),
            ..Default::default()
        };
    }
    let writer = holder.or_else(|| {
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
    if candidate.is_some_and(|id| id != d.local) {
        Resolution {
            writer,
            reason: Some("qq_owner_pending"),
            ..Default::default()
        }
    } else {
        resolved(&input, writer, false, reason, None)
    }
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
            schema: Some(crate::notify::bot_profile::SCHEMA),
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
        let local_node = nodes.iter().find(|node| node.id == local);
        let local_profile = local_node
            .and_then(|node| node.bot_profile.clone())
            .unwrap_or_default();
        let capable = local_node.is_some_and(|node| node.notify_capable);
        let generation = local_node
            .and_then(|node| node.credentials_generation)
            .unwrap_or(0);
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
                capable,
                credentials_ready: capable,
                generation,
                profile: &local_profile,
                was_holder: held,
                recovery_secs: 30,
                observed_at: *CLOCK + std::time::Duration::from_secs(now),
            },
            state,
        )
    }

    #[test]
    fn newly_enabled_nodes_do_not_each_elect_themselves_from_older_heartbeats() {
        for (preferred, owner, expected) in [("a", "b", "a"), ("", "b", "b")] {
            for change in ["profile", "credentials", "capability", "readiness"] {
                let mut senders = Vec::new();
                for local in ["a", "b", "c"] {
                    let mut latest = profile();
                    let generation = if change == "credentials" { 2 } else { 1 };
                    if change == "profile" {
                        latest.revision += 1;
                    }
                    let digest = ClusterDigest {
                        enabled: true,
                        local: local.into(),
                        owner: Some(owner.into()),
                        notify_node: preferred.into(),
                        quorum: true,
                        owner_agreed: Some(true),
                        members: ["a", "b", "c"].map(str::to_owned).to_vec(),
                        nodes: ["a", "b", "c"]
                            .into_iter()
                            .map(|id| {
                                let mut member = node(id, false);
                                member.notify_capable = change == "readiness";
                                if change == "readiness" {
                                    member.bot_profile.as_mut().unwrap().profile_current = false;
                                }
                                member
                            })
                            .collect(),
                        ..Default::default()
                    };
                    let result = resolve(
                        OwnerInput {
                            digest: &digest,
                            membership_blocked: false,
                            capable: true,
                            credentials_ready: true,
                            generation,
                            profile: &latest,
                            was_holder: false,
                            recovery_secs: 30,
                            observed_at: std::time::Instant::now(),
                        },
                        &mut Recovery::default(),
                    );
                    if result.send {
                        senders.push(local);
                    } else {
                        assert!(
                            !result.gateway && !result.assistant,
                            "{preferred}/{change}/{local}"
                        );
                    }
                }
                assert_eq!(senders, [expected], "{preferred}/{change}");
            }
        }
    }

    #[test]
    fn an_older_preferred_profile_waits_for_evidence_without_blocking_real_failover() {
        let mut nodes = vec![node("a", false), node("b", false), node("c", false)];
        nodes[0].notify_capable = false;
        nodes[1].bot_profile.as_mut().unwrap().revision = 2;
        let waiting = run("b", 100, nodes.clone(), &mut Recovery::default(), false);
        assert!(!waiting.send && !waiting.gateway && !waiting.assistant);

        let mut unavailable = nodes.clone();
        unavailable[0].bot_profile.as_mut().unwrap().revision = 2;
        assert!(
            !run(
                "b",
                101,
                unavailable.clone(),
                &mut Recovery::default(),
                false
            )
            .send
        );
        unavailable[0].draining = true;
        assert!(run("b", 102, unavailable, &mut Recovery::default(), false).send);

        let mut offline = nodes.clone();
        offline[0].fresh = false;
        offline[0].stale = true;
        assert!(run("b", 101, offline, &mut Recovery::default(), false).send);

        nodes[0].bot_profile.as_mut().unwrap().revision = 2;
        nodes[0].notify_capable = true;
        let synchronized = run("b", 101, nodes, &mut Recovery::default(), false);
        assert_eq!(synchronized.selected.as_deref(), Some("a"));
        assert!(!synchronized.send && !synchronized.gateway);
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
        assert_eq!(waiting.selected.as_deref(), Some("a"));
        assert!(!waiting.send && !waiting.assistant);
        nodes[0].gateway_held = Some(false);
        nodes[0].notify_authority = false;
        nodes[0].draining = true;
        assert!(run("b", 101, nodes, &mut Recovery::default(), false).send);
    }

    #[test]
    fn blank_setup_has_one_repair_writer_and_no_send_admission() {
        let mut nodes = vec![node("a", false), node("b", false), node("c", false)];
        for node in &mut nodes {
            node.bot_profile = None;
            node.notify_capable = false;
            node.credentials_generation = Some(0);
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

    fn unavailable_current_profile(local: &str) -> ClusterDigest {
        let mut canonical = profile();
        canonical.schema = Some(crate::notify::bot_profile::SCHEMA);
        canonical.writer = "ny".into();
        canonical.credentials_generation = 7;
        canonical.profile_current = false;
        let nodes = ["ny", "ca", "jp"]
            .into_iter()
            .map(|id| NodeSlot {
                id: id.into(),
                fresh: true,
                notify_capable: true,
                credentials_generation: Some(7),
                gateway_held: Some(false),
                bot_profile: (id == "ny").then(|| canonical.clone()),
                ..Default::default()
            })
            .collect();
        ClusterDigest {
            enabled: true,
            local: local.into(),
            now: 100,
            owner: Some("ca".into()),
            notify_node: "ny".into(),
            quorum: true,
            owner_agreed: Some(true),
            members: vec!["ny".into(), "ca".into(), "jp".into()],
            nodes,
            ..Default::default()
        }
    }

    fn resolve_rollout(digest: &ClusterDigest, blocked: bool, capable: bool) -> Resolution {
        let local_profile = digest
            .node(&digest.local)
            .and_then(|node| node.bot_profile.clone())
            .unwrap_or_default();
        let generation = digest
            .node(&digest.local)
            .and_then(|node| node.credentials_generation)
            .unwrap_or(0);
        resolve(
            OwnerInput {
                digest,
                membership_blocked: blocked,
                capable,
                credentials_ready: capable,
                generation,
                profile: &local_profile,
                was_holder: false,
                recovery_secs: 30,
                observed_at: std::time::Instant::now(),
            },
            &mut Recovery::default(),
        )
    }

    #[test]
    fn a_current_canonical_pin_repairs_before_runtime_admission() {
        for local in ["ny", "ca", "jp"] {
            let digest = unavailable_current_profile(local);
            let repair = resolve_rollout(&digest, false, true);
            assert_eq!(repair.writer.as_deref(), Some("ny"), "{local}");
            assert!(repair.selected.is_none() && repair.view.selected.is_none());
            assert!(!repair.send && !repair.gateway && !repair.assistant);
        }
        let mut seeded = unavailable_current_profile("ny");
        let mut published = profile();
        published.writer = "ny".into();
        published.credentials_generation = 7;
        seeded.nodes[0].bot_profile = Some(published);
        let ready = resolve_rollout(&seeded, false, true);
        assert_eq!(ready.writer.as_deref(), Some("ny"));
        assert!(ready.send && ready.gateway && ready.assistant);
    }

    #[test]
    fn rollout_repair_does_not_claim_a_holder_or_let_a_lagging_observer_seed_elsewhere() {
        let ny = unavailable_current_profile("ny");
        let initial = resolve_rollout(&ny, false, true);
        let mut ca = unavailable_current_profile("ca");
        ca.nodes[0].notify_capable = false; // Older heartbeat has not caught up.
        ca.nodes[0].bot_owner = Some(initial.view.clone());
        let observer = resolve_rollout(&ca, false, true);
        assert_eq!(observer.writer.as_deref(), Some("ny"));
        assert!(!observer.gateway && !observer.send && !observer.assistant);
        ca.nodes[0].credentials_generation = None;
        let unconfirmed = resolve_rollout(&ca, false, true);
        assert!(
            unconfirmed.writer.is_none(),
            "a lagging observer must not seed ca instead"
        );
        let mut echoed = ny;
        echoed.nodes[1].bot_owner = Some(observer.view);
        let retried = resolve_rollout(&echoed, false, true);
        assert_eq!(retried.writer.as_deref(), Some("ny"));
        assert_eq!(retried.reason, Some("profile_pending"));
        assert!(retried.view.selected.is_none());
    }

    #[test]
    fn rollout_repair_obeys_hard_holds_and_current_source_evidence() {
        for condition in [
            "quorum",
            "membership",
            "handoff",
            "agreement",
            "drain",
            "fault",
            "credentials",
            "removed",
        ] {
            let mut digest = unavailable_current_profile("ny");
            match condition {
                "quorum" => digest.quorum = false,
                "handoff" => digest.handoff_pending = true,
                "agreement" => digest.owner_agreed = Some(false),
                "drain" => digest.local_draining = true,
                "fault" => digest.local_fault_latched = true,
                "credentials" => digest.nodes[1].credentials_generation = Some(8),
                "removed" => digest.members.retain(|id| id != "ny"),
                _ => {}
            }
            let result = resolve_rollout(&digest, condition == "membership", true);
            assert!(result.writer.is_none(), "{condition}: {:?}", result.writer);
            assert!(
                !result.send && !result.gateway && !result.assistant,
                "{condition}"
            );
        }
        for condition in [
            "offline",
            "stale",
            "draining",
            "old_credentials",
            "unknown_credentials",
            "missing",
        ] {
            let mut digest = unavailable_current_profile("ca");
            match condition {
                "offline" => digest.nodes[0].fresh = false,
                "stale" => digest.nodes[0].stale = true,
                "draining" => digest.nodes[0].draining = true,
                "old_credentials" => digest.nodes[0].credentials_generation = Some(6),
                "unknown_credentials" => digest.nodes[0].credentials_generation = None,
                "missing" => {
                    digest.nodes.remove(0);
                }
                _ => {}
            }
            assert!(
                resolve_rollout(&digest, false, true).writer.is_none(),
                "{condition}"
            );
        }
    }

    #[test]
    fn rollout_repair_does_not_override_a_holder_or_known_canonical_profile() {
        let mut held = unavailable_current_profile("ny");
        held.nodes[1].gateway_held = Some(true);
        held.nodes[1].notify_authority = true;
        assert_eq!(
            resolve_rollout(&held, false, true).writer.as_deref(),
            Some("ca")
        );

        let mut known = unavailable_current_profile("ny");
        let mut canonical = profile();
        canonical.revision = 9;
        canonical.writer = "ca".into();
        canonical.profile_current = false;
        known.nodes[1].bot_profile = Some(canonical);
        assert_eq!(
            resolve_rollout(&known, false, true).writer.as_deref(),
            Some("ca")
        );
    }

    #[test]
    fn existing_pinned_credentials_can_be_repaired_without_notification_or_binding_readiness() {
        let mut digest = unavailable_current_profile("ny");
        for node in &mut digest.nodes {
            node.notify_capable = false;
            node.appid_set = Some(false);
            node.appsecret_set = Some(false);
            node.openid_set = Some(false);
        }
        let local = resolve_rollout(&digest, false, false);
        assert_eq!(local.writer.as_deref(), Some("ny"));
        assert!(!local.send && !local.gateway && !local.assistant);
        assert!(local.selected.is_none());
        digest.local = "ca".into();
        let remote = resolve_rollout(&digest, false, false);
        assert_eq!(remote.writer, local.writer);
        assert!(!remote.send && !remote.gateway && !remote.assistant);

        // Seeding must not move the unfinished installation's repair surface
        // back to the unrelated stream owner.
        let mut canonical = profile();
        canonical.writer = "ny".into();
        canonical.credentials_generation = 7;
        canonical.text_configured = false;
        digest.nodes[0].bot_profile = Some(canonical.clone());
        let after_seed = resolve_rollout(&digest, false, false);
        assert_eq!(after_seed.writer.as_deref(), Some("ny"));
        assert!(!after_seed.send && !after_seed.gateway && !after_seed.assistant);
        digest.local = "ny".into();
        let local_after_seed = resolve_rollout(&digest, false, false);
        assert_eq!(local_after_seed.writer, after_seed.writer);

        // A newer copy elsewhere cannot be overwritten by an older local pin.
        canonical.revision += 1;
        digest.nodes[1].bot_profile = Some(canonical);
        assert_ne!(
            resolve_rollout(&digest, false, false).writer.as_deref(),
            Some("ny")
        );
    }

    #[test]
    fn canonical_repair_preserves_known_profile_order_even_for_stale_peers() {
        for (revision, writer, expected_pin) in
            [(9, "jp", false), (1, "ny", false), (1, "ca", true)]
        {
            let mut digest = unavailable_current_profile("ca");
            digest.notify_node = "ca".into();
            digest.owner = Some("jp".into());
            for node in &mut digest.nodes {
                node.notify_capable = false;
            }
            let mut canonical = profile();
            canonical.writer = "ca".into();
            canonical.credentials_generation = 7;
            digest.nodes[1].bot_profile = Some(canonical.clone());
            canonical.revision = revision;
            canonical.writer = writer.into();
            digest.nodes[0].bot_profile = Some(canonical);
            digest.nodes[0].fresh = false;
            digest.nodes[0].stale = true;

            let repair = resolve_rollout(&digest, false, false);
            assert_eq!(
                repair.writer.as_deref() == Some("ca"),
                expected_pin,
                "known profile ({revision}, {writer})"
            );
            assert!(!repair.send && !repair.gateway && !repair.assistant);
        }
    }
}
