//! Combined profile, control, owner and HTTP coverage for a synthetic takeover.

use super::*;
use crate::cluster::{ClusterHealth, ClusterNodeSnapshot, ClusterState, ClusterStatus};
use crate::notify::{bot_control, bot_profile, openid_sync};
use crate::notify::test_support::{fast_policy, MemCluster};

const PERSONA: &str = "合成接管人格：称自己为小灯，说话简洁温和";

fn config_for(local: &str) -> crate::config::Config {
    let mut cfg = crate::test_support::config(local, 0);
    cfg.cluster.notify_node = "a".into();
    cfg.cluster.heartbeat_interval_secs = 1;
    cfg.cluster.failover_timeout_secs = 2;
    cfg.cluster.peers = ["a", "b", "c"]
        .into_iter()
        .filter(|id| *id != local)
        .map(|id| crate::config::ClusterPeer {
            node_id: id.into(),
            name: id.into(),
            api_url: "http://127.0.0.1:9".into(),
            priority: 0,
        })
        .collect();
    cfg
}

fn snapshot(worker: &Worker, now: u64, legacy: bool) -> ClusterNodeSnapshot {
    let mut node = crate::cluster::empty_node(&worker.node_id, &worker.node_id, "", 0, false, now);
    node.last_seen = Some(now);
    node.health = ClusterHealth::healthy();
    node.notify_capable = worker.capable();
    node.notify_authority = matches!(worker.authority, Authority::Primary | Authority::Delegate);
    node.notify_gateway_held = Some(worker.gateway.is_some());
    node.notify_credentials_generation = Some(worker.cred_meta.generation);
    if !legacy {
        node.notify_bot_profile_sync_version = Some(crate::notify::bot_profile::SCHEMA);
        node.notify_bot_profile = Some(worker.bot_profile.clone());
        node.notify_bot_owner = Some(worker.bot_resolution.view.clone());
    }
    node
}

fn pulse(cfg: &crate::config::Config, peer: &str, nodes: &[ClusterNodeSnapshot]) {
    crate::cluster::merge_direct_peer_status(
        ClusterStatus {
            enabled: true,
            local_node_id: peer.into(),
            active_owner: Some("b".into()),
            lease_until: None,
            config_version: "synthetic".into(),
            auto_failover: true,
            public_status: Default::default(),
            nodes: nodes.to_vec(),
        },
        peer,
        cfg,
        true,
    );
}

/// Three independent stores/workers share only the existing synthetic signed
/// receiver fixture. Heartbeats enter the real direct-peer merge path.
fn install_view(cfg: &crate::config::Config, nodes: &[ClusterNodeSnapshot]) {
    let mut state = ClusterState {
        active_owner: Some("b".into()),
        local_execution_held: cfg.cluster.node_id != "b",
        ..Default::default()
    };
    for node in nodes {
        let mut node = node.clone();
        node.is_local = node.node_id == cfg.cluster.node_id;
        state.nodes.insert(node.node_id.clone(), node);
    }
    *crate::cluster::cluster_state_write() = state;
    for peer in &cfg.cluster.peers {
        pulse(cfg, &peer.node_id, nodes);
    }
}

#[test]
fn synchronized_backup_keeps_model_persona_and_controls_while_old_nodes_cannot_send() {
    let _guard = crate::cluster::tests::ClusterStateGuard::new();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        crate::install_crypto_provider();
        let qa = MockQq::start().await;
        let qb = MockQq::start().await;
        let qc = MockQq::start().await;
        let relay =
            Relay::start([(200, answer("原节点回答")), (200, answer("接管节点回答"))]).await;
        let (_ta, sa) = store();
        let (_tb, sb) = store();
        let (_tc, sc) = store();
        for (store, qq) in [(&sa, &qa), (&sb, &qb), (&sc, &qc)] {
            configure(store, qq, OPENID);
        }
        configure_assistant(&sa, &relay, true);
        tick_the_assistant(&sa);
        let (mut cfg, revision) = store::load_config(&sa).unwrap();
        cfg.qq.keep_online = true;
        store::save_config(&sa, &cfg, revision).unwrap();
        store::save_personas(
            &sa,
            &store::Personas {
                default_id: Some("takeover".into()),
                cards: vec![store::PersonaCard {
                    id: "takeover".into(),
                    name: "接管测试人格".into(),
                    content: PERSONA.into(),
                    updated_at: 0,
                }],
            },
            None,
            "a",
            now_secs(),
        )
        .unwrap();
        let network = MemCluster::new(&[("a", sa.clone()), ("b", sb.clone()), ("c", sc.clone())]);
        network.legacy.lock().unwrap().insert("c".into());
        assert_eq!(
            openid_sync::push_all(&sa, &network.link("a"), fast_policy(1))
                .await
                .unwrap()
                .acked
                .len(),
            2
        );
        assert_eq!(
            store::load_config(&sa).unwrap().0.llm,
            store::load_config(&sb).unwrap().0.llm
        );
        assert_eq!(store::default_card(&sb).unwrap(), PERSONA);
        assert!(!store::load_config(&sc).unwrap().0.llm.enabled);

        let mut a = ready_worker(&sa, "a").await;
        let mut b = ready_worker(&sb, "b").await;
        let mut c = ready_worker(&sc, "c").await;
        let ca = config_for("a");
        let cb = config_for("b");
        let cc = config_for("c");
        a.cluster_cfg = Some(ca.clone());
        b.cluster_cfg = Some(cb.clone());
        c.cluster_cfg = Some(cc.clone());
        let now = now_secs();
        install_view(
            &ca,
            &[
                snapshot(&a, now, false),
                snapshot(&b, now, false),
                snapshot(&c, now, true),
            ],
        );
        let digest = a.digest(now);
        assert!(digest.quorum && digest.source_fence_pending.is_none());
        a.apply_digest(&digest, false, now);
        a.manage_gateway(now);
        assert!(a.gateway.is_some() && a.bot_resolution.assistant);
        assert_eq!(a.writer.as_ref().unwrap().node_id, "a");
        let old_permit = a.owner_permit.clone().unwrap().assistant();
        a.handle_gateway_event(at("合成首条消息", "source-message", now))
            .await;
        assert_eq!(wait_messages(&qa, 1).await.len(), 1);
        wait_ours(&a, GROUP, now).await;
        let now = now_secs();
        a.control_saved_at = 0;
        a.publish_controls(now);
        assert!(a.control_save.take().unwrap().await.unwrap().unwrap());
        let control = bot_control::export(&sa).unwrap().unwrap();
        assert_eq!(control.groups[&1].tasks.len(), 1);
        assert_eq!(control.groups[&1].asked.len(), 1);
        openid_sync::push_all(&sa, &network.link("a"), fast_policy(1))
            .await
            .unwrap();
        b.reload_settings();
        b.refresh_profile(now).await;
        assert_eq!(bot_control::export(&sb).unwrap().unwrap(), control);
        assert!(b
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now)
            .is_empty());

        let peers = [
            snapshot(&a, now, false),
            snapshot(&b, now, false),
            snapshot(&c, now, true),
        ];
        install_view(&cb, &peers);
        b.apply_digest(&b.digest(now), false, now);
        assert_eq!(b.bot_resolution.selected.as_deref(), Some("a"));
        assert!(!b.gateway_owner && b.gateway.is_none());
        // Lose A after the existing source fence. Advance only its recorded
        // observations; no wall sleep or display lease creates takeover proof.
        let fence = crate::cluster::source_fence_deadline_secs(&cb.cluster, None);
        {
            let mut state = crate::cluster::cluster_state_write();
            let old = state.nodes.get_mut("a").unwrap();
            old.health.stale = true;
            old.last_seen = Some(now.saturating_sub(fence + 1));
            state.peer_heartbeat_acks.remove("a");
            state.peer_qq.get_mut("a").unwrap().observed_at -= Duration::from_secs(fence + 1);
        }
        network.set_down("a", u32::MAX);
        let digest = b.digest(now);
        assert!(digest.quorum && digest.source_fence_pending.is_none());
        b.apply_digest(&digest, false, now);
        b.manage_gateway(now);
        assert_eq!(
            b.writer
                .as_ref()
                .map(|writer| (&*writer.node_id, writer.is_local)),
            Some(("b", true))
        );
        assert!(b.gateway.is_some() && b.bot_resolution.assistant);
        assert_eq!(b.bot_profile.control_current, Some(true));
        assert_eq!(
            b.llm_tasks.lock().unwrap()[GROUP].control(now),
            control.groups[&1].tasks
        );
        assert!(b.llm_memory.lock().unwrap().was_asked_at(
            memory::Scope::Group(1),
            "source-message",
            now
        ));
        b.handle_gateway_event(at("重送已处理的消息", "source-message", now))
            .await;
        assert_eq!(
            relay.calls(),
            1,
            "replicated asked ids suppress duplicate model calls"
        );
        b.handle_gateway_event(private("合成接管消息", "backup-message", now))
            .await;
        assert_eq!(wait_messages(&qb, 1).await.len(), 1);
        let requests = relay.requests();
        assert_eq!(requests.len(), 2);
        for (_, request) in requests {
            assert_eq!(request["model"], "m-1");
            assert!(request.to_string().contains(PERSONA));
            for id in [OPENID, GROUP] {
                assert!(!request.to_string().contains(id));
            }
        }

        let mut live = crate::cluster::cluster_state_read()
            .nodes
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let current = snapshot(&b, now, false);
        *live.iter_mut().find(|node| node.node_id == "b").unwrap() = current.clone();
        crate::cluster::cluster_state_write()
            .nodes
            .insert("b".into(), current);
        pulse(&cc, "b", &live);
        assert!(
            !old_permit.is_current(),
            "the old process cannot use its captured send permit"
        );
        a.handle_gateway_event(private("旧节点迟到输入", "old-input", now))
            .await;
        c.apply_digest(&c.digest(now), false, now);
        c.manage_gateway(now);
        assert!(!c.gateway_owner && c.gateway.is_none() && !c.bot_resolution.assistant);
        c.handle_gateway_event(private("旧版本节点输入", "legacy-input", now))
            .await;
        assert_eq!(relay.calls(), 2);
        assert_eq!(qa.messages().len(), 1);
        assert!(qc.messages().is_empty());
        assert!(bot_profile::status(&sb).unwrap().profile_current);
    });
}
