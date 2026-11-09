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
        node.notify_bot_profile_sync_version = Some(crate::notify::bot_profile::SUPPORTED_SCHEMA);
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
        let heartbeat = crate::cluster::collect_local_snapshot(&ca, String::new()).await;
        let now = now_secs();
        let peers = [
            snapshot(&a, now, false),
            snapshot(&b, now, false),
            snapshot(&c, now, true),
        ];
        for (peer, store) in peers.iter().zip([&sa, &sb]) {
            assert_eq!(
                bot_profile::published_schema(store).unwrap(),
                bot_profile::SCHEMA
            );
            assert!(peer.notify_bot_profile.as_ref().unwrap().schema.is_none());
            assert_eq!(
                peer.notify_bot_profile_sync_version,
                heartbeat.notify_bot_profile_sync_version,
                "current peer must advertise the real heartbeat reader capability independently of its active profile"
            );
        }
        assert!(peers[2].notify_bot_profile_sync_version.is_none());
        assert!(peers[2].notify_bot_profile.is_none());
        install_view(&ca, &peers);
        let view_installed = std::time::Instant::now();
        let now = now_secs();
        let digest = a.digest(now);
        assert!(digest.quorum && digest.source_fence_pending.is_none());
        a.apply_digest(&digest, false, now);
        a.manage_gateway(now);
        assert!(a.gateway.is_some() && a.bot_resolution.assistant);
        assert_eq!(a.writer.as_ref().unwrap().node_id, "a");
        let old_permit = a.owner_permit.clone().unwrap().assistant();
        let started = (std::time::Instant::now(), qa.state.lock().unwrap().token_calls);
        let permit_before = old_permit.is_current();
        a.handle_gateway_event(at("合成首条消息", "source-message", now))
            .await;
        let messages = wait_messages(&qa, 1).await;
        let diagnostic = json!({
            "worker": worker_wait_diagnostics(&a, &relay, &qa, started),
            "installed_view_elapsed_ms": view_installed.elapsed().as_millis(),
            "assistant_permit_before": permit_before,
        });
        eprintln!("worker_wait original_owner {diagnostic}");
        assert_eq!(messages.len(), 1, "{diagnostic}");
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

        let now = now_secs();
        let peers = [
            snapshot(&a, now, false),
            snapshot(&b, now, false),
            snapshot(&c, now, true),
        ];
        install_view(&cb, &peers);
        let now = now_secs();
        let digest = b.digest(now);
        assert!(digest.quorum && digest.owner_agreed == Some(true), "{digest:?}");
        assert_eq!(
            digest.node("a").unwrap().bot_profile.as_ref(),
            Some(&a.bot_profile)
        );
        assert_eq!(
            digest.node("b").unwrap().bot_profile.as_ref(),
            Some(&b.bot_profile)
        );
        assert!(digest.node("c").unwrap().bot_profile.is_none());
        let previous_resolution = json!({
            "selected": b.bot_resolution.selected,
            "reason": b.bot_resolution.reason,
            "gateway_owner": b.gateway_owner,
        });
        let was_holder = b.gateway_owner;
        b.apply_digest(&digest, false, now);
        let diagnostic = json!({
            "now": digest.now,
            "local": digest.local,
            "owner": digest.owner,
            "notify_node": digest.notify_node,
            "members": digest.members,
            "quorum": digest.quorum,
            "owner_agreed": digest.owner_agreed,
            "fence_block": digest.fence_block,
            "handoff_pending": digest.handoff_pending,
            "local_draining": digest.local_draining,
            "local_fault_latched": digest.local_fault_latched,
            "source_fence_pending": digest.source_fence_pending,
            "membership_blocked": false,
            "was_holder": was_holder,
            "local_worker": {
                "capable": b.capable(),
                "credentials_ready": b.credentials_ready(),
                "generation": b.cred_meta.generation,
                "profile": {
                    "revision": b.bot_profile.revision,
                    "writer": b.bot_profile.writer,
                    "profile_current": b.bot_profile.profile_current,
                    "schema": b.bot_profile.schema,
                    "reason": b.bot_profile.reason,
                },
            },
            "nodes": digest.nodes.iter().map(|node| json!({
                "id": node.id,
                "fresh": node.fresh,
                "stale": node.stale,
                "draining": node.draining,
                "notify_capable": node.notify_capable,
                "notify_authority": node.notify_authority,
                "gateway_held": node.gateway_held,
                "credentials_generation": node.credentials_generation,
                "profile": node.bot_profile.as_ref().map(|profile| json!({
                    "revision": profile.revision,
                    "writer": profile.writer,
                    "profile_current": profile.profile_current,
                    "schema": profile.schema,
                    "reason": profile.reason,
                })),
                "owner": node.bot_owner,
            })).collect::<Vec<_>>(),
            "previous_resolution": previous_resolution,
            "resolution": {
                "selected": b.bot_resolution.selected,
                "writer": b.bot_resolution.writer,
                "reason": b.bot_resolution.reason,
                "send": b.bot_resolution.send,
                "gateway": b.bot_resolution.gateway,
                "assistant": b.bot_resolution.assistant,
            },
        });
        assert_eq!(b.bot_resolution.selected.as_deref(), Some("a"), "{diagnostic}");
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

        let now = now_secs();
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
        let now = now_secs();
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

/// Drive the real writer publication/permit/seed chain. The command receiver
/// models a live supervisor channel; Shared is populated only by Worker::publish.
#[test]
fn a_legacy_pinned_installation_bootstraps_and_keeps_its_repair_writer() {
    // Existing Worker tests also publish Shared without the cluster guard.
    // Reexecute this exact test alone before touching process-wide state.
    const FIXTURE_ENV: &str = "BILISTREAM_NOTIFY_BOOTSTRAP_FIXTURE";
    if std::env::var(FIXTURE_ENV).as_deref() != Ok("1") {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "notify::worker::tests::llm::bot_failover::a_legacy_pinned_installation_bootstraps_and_keeps_its_repair_writer",
                "--nocapture",
            ])
            .env(FIXTURE_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated bootstrap fixture failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let _cluster = crate::cluster::tests::ClusterStateGuard::new();
    struct PublicationGuard {
        commands: Option<tokio::sync::mpsc::Sender<crate::notify::Command>>,
        shared: crate::notify::Shared,
    }
    impl Drop for PublicationGuard {
        fn drop(&mut self) {
            *crate::notify::COMMANDS
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = self.commands.take();
            *crate::notify::shared() = std::mem::take(&mut self.shared);
        }
    }
    let (sender, _receiver) = tokio::sync::mpsc::channel(1);
    let _publication = PublicationGuard {
        commands: crate::notify::COMMANDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(sender),
        shared: std::mem::take(&mut *crate::notify::shared()),
    };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        for enabled in [true, false] {
            crate::install_crypto_provider();
            let qq = MockQq::start().await;
            let relay = Relay::start([]).await;
            let (_source_dir, source) = store();
            configure(&source, &qq, OPENID);
            configure_assistant(&source, &relay, true);
            tick_the_assistant(&source);
            let (mut notify, revision) = store::load_config(&source).unwrap();
            notify.enabled = enabled;
            store::save_config(&source, &notify, revision).unwrap();

            // A pre-profile installation has the canonical notification records
            // and QQ generation, but no profile metadata at all.
            let (_target_dir, target) = store();
            for (name, doc) in source.read_many(store::EXPORT_RECORDS).unwrap() {
                if !name.starts_with("notify-bot-profile") && name != bot_control::RECORD {
                    target.write(&name, doc.value).unwrap();
                }
            }
            assert!(target.read(bot_profile::RECORD).unwrap().is_none());
            let generation = crate::notify::credentials::load_meta(&target)
                .unwrap()
                .generation;
            assert!(generation > 0);
            let original_secret = target.read(store::SECRETS_RECORD).unwrap().unwrap().value;
            let original_binding = store::load_openid(&target).unwrap();

            let mut cfg = crate::test_support::config("ny", 0);
            cfg.cluster.notify_node = "ny".into();
            cfg.cluster.heartbeat_interval_secs = 1;
            cfg.cluster.failover_timeout_secs = 10;
            cfg.cluster.peers = ["ca", "jp"]
                .into_iter()
                .map(|id| crate::config::ClusterPeer {
                    node_id: id.into(),
                    name: id.into(),
                    api_url: "http://127.0.0.1:9".into(),
                    priority: 0,
                })
                .collect();
            target
                .write(
                    crate::cluster::membership::LOCAL_RECORD,
                    serde_json::to_value(crate::cluster::membership::LocalState {
                        lifecycle: crate::cluster::membership::Lifecycle::Managed,
                        ..Default::default()
                    })
                    .unwrap(),
                )
                .unwrap();
            target
                .write("config.json", serde_json::to_value(&cfg).unwrap())
                .unwrap();
            let now = now_secs();
            let nodes: Vec<_> = ["ny", "ca", "jp"]
                .into_iter()
                .map(|id| {
                    let mut node = crate::cluster::empty_node(id, id, "", 0, id == "ny", now);
                    node.last_seen = Some(now);
                    node.health = ClusterHealth::healthy();
                    node.notify_capable = id != "ny" || enabled;
                    node.notify_credentials_generation = Some(generation);
                    node.notify_gateway_held = Some(false);
                    node
                })
                .collect();
            *crate::cluster::cluster_state_write() = ClusterState {
                active_owner: Some("ca".into()),
                local_execution_held: true,
                nodes: nodes
                    .iter()
                    .cloned()
                    .map(|node| (node.node_id.clone(), node))
                    .collect(),
                ..Default::default()
            };
            for peer in ["ca", "jp"] {
                crate::cluster::merge_direct_peer_status(
                    ClusterStatus {
                        enabled: true,
                        local_node_id: peer.into(),
                        active_owner: Some("ca".into()),
                        lease_until: None,
                        config_version: "legacy-rollout".into(),
                        auto_failover: true,
                        public_status: Default::default(),
                        nodes: nodes.clone(),
                    },
                    peer,
                    &cfg,
                    true,
                );
            }
            let mut worker = Worker::new(target.clone(), "ny".into());
            worker.cluster_cfg = Some(cfg);
            worker.started_at = 0;
            worker.refresh_profile(now).await;
            assert_eq!(
                worker.bot_profile.reason.as_deref(),
                Some("profile_missing")
            );
            let digest = worker.digest(now);
            assert!(digest.quorum && digest.owner_agreed != Some(false));
            worker.apply_digest(&digest, false, now);
            worker.publish(now, &digest);
            assert!(worker
                .writer
                .as_ref()
                .is_some_and(|writer| writer.is_local && writer.node_id == "ny"));
            assert!(
                !worker.gateway_owner
                    && !worker.bot_resolution.send
                    && !worker.bot_resolution.assistant
            );
            crate::notify::check_writer("迁移测试").unwrap();

            // Same cache interval used by the production supervisor; heartbeat
            // time stays fresh while the domain refresh is explicitly due.
            worker.bot_profile_checked.2 = 0;
            worker.refresh_profile(now).await;
            let meta = bot_profile::load(&target)
                .unwrap()
                .expect("selected writer seeded metadata");
            assert_eq!(meta.schema, bot_profile::SCHEMA);
            assert_eq!(meta.stamp.writer, "ny");
            assert!(worker.bot_profile.profile_current && worker.bot_profile.text_data_current);
            worker.apply_digest(&worker.digest(now), false, now);
            worker.publish(now, &worker.digest(now));
            crate::notify::check_writer("修复设置").unwrap();
            if enabled {
                assert!(
                    worker.gateway_owner
                        && worker.bot_resolution.send
                        && worker.bot_resolution.assistant
                );
            } else {
                assert!(
                    !worker.gateway_owner
                        && !worker.bot_resolution.send
                        && !worker.bot_resolution.assistant
                );
            }
            let (mut saved, expected) = store::load_config(&target).unwrap();
            saved.enabled = true;
            store::save_config(&target, &saved, expected).unwrap();
            assert_eq!(
                target.read(store::SECRETS_RECORD).unwrap().unwrap().value,
                original_secret
            );
            assert_eq!(
                store::load_openid(&target).unwrap().openid,
                original_binding.openid
            );
            assert_eq!(store::load_config(&target).unwrap().0.llm.model, "m-1");
        }
    });
}
