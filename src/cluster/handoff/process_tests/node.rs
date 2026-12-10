use super::*;
use crate::cluster;
use crate::plugins::ffmpeg::{
    self, FfmpegCacheOptions, FfmpegRequest, FfmpegSource, FfmpegStreamIdentity, PipedIngest,
};

async fn publish(cfg: &Config, destination: &str) {
    let stream = ClusterStreamIdentity {
        platform: "YT".into(),
        channel_name: "synthetic".into(),
        channel_id: cfg.youtube.channel_id.clone(),
        stream_id: cfg.youtube.video_id.clone(),
        title: None,
    };
    if !cluster::local_may_push(cfg, Some(stream)) {
        return;
    }
    let args = [
        "-nostdin",
        "-loglevel",
        "error",
        "-re",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=20",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-tune",
        "zerolatency",
        "-threads",
        "1",
        "-g",
        "20",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "mpegts",
        "pipe:1",
    ];
    ffmpeg::ffmpeg(FfmpegRequest {
        rtmp_url: destination.to_owned(),
        rtmp_key: String::new(),
        source: FfmpegSource::Piped(PipedIngest {
            program: "ffmpeg".into(),
            args: args.into_iter().map(str::to_owned).collect(),
        }),
        proxy: None,
        log_level: "error".into(),
        crop: None,
        cache: FfmpegCacheOptions {
            enabled: false,
            latency_secs: 1,
        },
        identity: FfmpegStreamIdentity::new(
            &cfg.cluster.node_id,
            "YT",
            "synthetic",
            &cfg.youtube.channel_id,
        ),
        room_id: 0,
    })
    .await;
}

#[test]
#[ignore = "isolated node entry for the signed fault-injection lab"]
fn isolated_node() {
    let Ok(root) = std::env::var(ROOT) else {
        return;
    };
    let name = std::env::var(NODE).unwrap();
    let directory = PathBuf::from(root).join(&name);
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .try_init();
    crate::install_crypto_provider();
    crate::AppState::new().install();
    let store = Store::open(directory.join("data"), directory.join("key")).unwrap();
    crate::storage::install_test_store(store);
    tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().unwrap().block_on(async {
        let launch = read_json(&directory.join("launch.json"));
        let internal: SocketAddr = serde_json::from_value(launch["internal"].clone()).unwrap();
        let destination = launch["destination"].as_str().unwrap();
        let auth = crate::webui::listen::prepare_auth("127.0.0.1".parse().unwrap()).await.unwrap();
        initialize().await.unwrap();
        reconcile_startup().await.unwrap();
        let listener = tokio::net::TcpListener::bind(internal).await.unwrap();
        let app = crate::webui::server::build_app(crate::AppState::current(), auth);
        let server = tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap(); });
        cluster::start_execution_fence_watchdog();
        let heartbeat = cluster::heartbeat::start_heartbeat_worker();
        let mut handled = String::new();
        let deadline = Instant::now() + Duration::from_secs(420);
        loop {
            assert!(Instant::now() < deadline, "node fixture deadline");
            let cfg = crate::config::load_config().await.unwrap();
            let command = read_json(&directory.join("command.json"));
            if let Some(id) = command["id"].as_str().filter(|id| *id != handled) {
                handled = id.to_owned();
                let action = &command["action"];
                let mut data = Value::Null;
                match action["kind"].as_str().unwrap() {
                    "owner" => {
                        let mut state = cluster_state_write();
                        let owner = action["owner"].as_str().map(str::to_owned);
                        state.forced_owner = owner.clone();
                        state.set_active_owner(owner);
                        state.local_fault_latched = action["fault"] == true;
                    }
                    "release_owner" => { cluster_state_write().forced_owner = None; }
                    "fault" => { cluster::latch_local_fault("synthetic_failure"); }
                    "monitors_off" => {
                        cluster::apply_monitor_toggle_state(all_monitor_toggles_off()).await.unwrap();
                        ffmpeg::stop_ffmpeg().await;
                        let current = crate::config::load_config().await.unwrap();
                        cluster::push_active_monitor_state_to_peers(&current).await.unwrap();
                    }
                    "enable" => {
                        let reply = crate::webui::api::cluster_drain_for_config(&cfg, cluster::ClusterDrainRequest {
                            node_id: None, draining: false, propagate: Some(true),
                        }).await.unwrap();
                        let reply = serde_json::to_value(reply).unwrap();
                        assert_eq!(reply["success"], true, "enable failed: {reply}");
                    }
                    "switch" | "switch_uncertain" => {
                        let before = cluster::get_cluster_status_for_config(&cfg).await;
                        let result = cluster::finalize_cluster_node_switch(
                            &cfg, &before, before.active_owner.as_deref().unwrap(), action["target"].as_str().unwrap(), false,
                        ).await;
                        if action["kind"] == "switch_uncertain" {
                            data = json!({"success":result.is_ok(),"message":result.err()});
                        } else {
                            result.unwrap();
                        }
                    }
                    "replay" | "replay_handoff" => {
                        let route = if action["kind"] == "replay_handoff" {
                            cluster::peer_call::routes::HANDOFF
                        } else {
                            cluster::peer_call::routes::APPLY_NODE_MODE
                        };
                        let reply = cluster::peer_call::send_ordinary(
                            &cfg, action["target"].as_str().unwrap(), route,
                            serde_json::to_vec(&action["payload"]).unwrap(), Duration::from_secs(5),
                        ).await.unwrap();
                        assert_eq!(reply.status, 200);
                        data = serde_json::from_slice(&reply.body).unwrap();
                    }
                    "stop" => {
                        cluster::latch_local_fault("fixture_stop");
                        ffmpeg::stop_ffmpeg().await;
                        write_json(&directory.join("reply.json"), &json!({"id":id,"success":true}));
                        break;
                    }
                    _ => panic!("unknown fixture action"),
                }
                persist(&cfg).await.unwrap();
                write_json(&directory.join("reply.json"), &json!({"id":id,"success":true,"data":data}));
            }
            let cfg = crate::config::load_config().await.unwrap();
            let running = ffmpeg::is_ffmpeg_running().await;
            if !running && cfg.youtube.enable_monitor && cluster::local_monitoring_allowed(&cfg) {
                publish(&cfg, destination).await;
            }
            let snapshot = {
                let state = cluster_state_read();
                json!({"pid":std::process::id(),"boot":crate::runtime::restart::status().boot_id,
                    "owner":state.active_owner,"pending":state.pending_handoffs,"held":state.local_execution_held,
                    "epoch":state.execution_epoch,"operation":state.node_mode_receipt,"running":running,
                    "quorum":cluster::state_has_fresh_quorum(&state,&cfg,cluster::now_secs()),
                    "agreed":cluster::state_has_owner_agreement(&state,&cfg,cluster::now_secs()),
                    "monitor":cfg.youtube.enable_monitor,"checkpoint":checkpoint_current(&state,&cfg),
                    "cached_toggles":state.last_known_active_toggles,"cached_source":state.last_known_active_node,
                    "toggles":monitor_toggle_state_from_config(&cfg),"targets":channel_target_state_from_config(&cfg),
                    "prepared":state.prepared_handoff,"owed":state.unconfirmed_demotions,
                    "peers":state.nodes.iter().map(|(name,node)| (name.clone(),json!({"healthy":node.health.healthy,"fault":node.network_unstable,"reason":node.health.reason}))).collect::<HashMap<_,_>>()})
            };
            write_json(&directory.join("state.json"), &snapshot);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        heartbeat.abort();
        server.abort();
    });
}
