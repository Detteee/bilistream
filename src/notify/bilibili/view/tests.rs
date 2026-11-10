use super::*;
use crate::plugins::danmaku::warning::BroadcastSource;
use crate::plugins::ffmpeg::{frame::CapturedFrame, FfmpegSession};

fn cursor(sequence: u64) -> FrameCursor {
    FrameCursor {
        boot_id: "boot".into(),
        session: FfmpegSession { run: 1, ordinal: 1 },
        room_id: 42,
        crop: None,
        sequence,
        discontinuity: 0,
    }
}

fn ready(sequence: u64) -> Capture {
    Capture::Ready(CapturedFrame {
        cursor: cursor(sequence),
        origin: FrameOrigin {
            node_id: "producer".into(),
            source: BroadcastSource::new("YT", "actual source", "channel", Some("episode")),
        },
        jpeg: vec![1; 32],
        sampled_at_ms: 100_000,
        width: 4,
        height: 4,
    })
}

#[test]
fn sparse_ring_requires_progress_and_stalled_reads_never_renew_frame_age() {
    let start = Instant::now();
    let mut state = Inner {
        enabled: true,
        ..Default::default()
    };
    state.apply(Ok(Capture::Warming(cursor(1))), start, start);
    assert!(state.frames.is_empty());
    state.apply(Ok(ready(2)), start + PERIOD, start + PERIOD);
    let original = state.frames[0].observed_at;
    state.apply(
        Ok(Capture::Unchanged(cursor(2))),
        start + PERIOD * 2,
        start + PERIOD * 2,
    );
    assert_eq!(state.frames[0].observed_at, original);
    for step in 3..=7 {
        state.apply(
            Ok(Capture::Unchanged(cursor(2))),
            start + PERIOD * step,
            start + PERIOD * step,
        );
    }
    assert!(
        state.frames.is_empty(),
        "unchanged progress cannot refresh JPEG TTL"
    );
    assert_eq!(
        state.cursor,
        Some(cursor(2)),
        "watermark survives image expiry"
    );
    state.apply(Ok(ready(3)), start + PERIOD * 8, start + PERIOD * 8);
    assert_eq!(state.frames.len(), 1);
}

#[test]
fn sliding_discontinuity_tag_does_not_hide_newer_sequence() {
    let at = Instant::now();
    let mut baseline = cursor(29);
    baseline.discontinuity = 1;
    let mut state = Inner::default();
    state.apply(Ok(Capture::Warming(baseline)), at, at);
    state.apply(Ok(ready(30)), at + PERIOD, at + PERIOD);
    assert_eq!(state.frames.len(), 1);
    assert_eq!(state.cursor.as_ref().unwrap().sequence, 30);
    assert_eq!(state.cursor.as_ref().unwrap().discontinuity, 0);
}

#[test]
fn backwards_playlist_keeps_watermark_instead_of_rejuvenating_old_segments() {
    let at = Instant::now();
    let mut state = Inner::default();
    state.apply(Ok(Capture::Warming(cursor(20))), at, at);
    state.apply(Ok(Capture::Warming(cursor(2))), at + PERIOD, at + PERIOD);
    assert_eq!(state.cursor.as_ref().unwrap().sequence, 20);
    state.apply(Ok(ready(3)), at + PERIOD * 2, at + PERIOD * 2);
    assert!(state.frames.is_empty());
    assert_eq!(state.cursor.as_ref().unwrap().sequence, 20);
}

#[test]
fn lost_observation_continuity_and_changed_generation_reject_late_ready() {
    let start = Instant::now();
    let mut state = Inner {
        enabled: true,
        ..Default::default()
    };
    state.apply(Ok(Capture::Warming(cursor(1))), start, start);
    let old_epoch = state.generation;
    state.apply(Ok(ready(2)), start + TTL + PERIOD, start + TTL + PERIOD);
    assert!(state.frames.is_empty());
    assert!(state.observed.is_none());
    assert_eq!(
        state.generation, old_epoch,
        "gap only retires fresh selection, not adopted evidence"
    );
    let mut replacement = cursor(1);
    replacement.session.run = 2;
    state.apply(
        Ok(Capture::Warming(replacement.clone())),
        start + TTL + PERIOD,
        start + TTL + PERIOD,
    );
    state.apply(
        Ok(ready(3)),
        start + TTL + PERIOD * 2,
        start + TTL + PERIOD * 2,
    );
    assert!(
        state.frames.is_empty(),
        "old-session pixels cannot fill replacement ring"
    );
}

#[test]
fn expiring_ring_and_capture_failures_do_not_retire_frozen_historical_evidence() {
    let start = Instant::now();
    let mut state = Inner {
        enabled: true,
        ..Default::default()
    };
    state.apply(Ok(Capture::Warming(cursor(1))), start, start);
    state.apply(
        Ok(ready(2)),
        start + Duration::from_secs(1),
        start + Duration::from_secs(1),
    );
    let adopted_epoch = state.generation;
    let selected_at = start + Duration::from_secs(56);
    state.expire(selected_at);
    assert_eq!(state.frames.len(), 1, "55s-old frame is selectable");
    state.expire(selected_at + Duration::from_secs(10));
    assert!(state.frames.is_empty());
    assert_eq!(state.generation, adopted_epoch);
    state.apply(
        Err(io::Error::from(io::ErrorKind::NotFound)),
        selected_at,
        selected_at + Duration::from_secs(11),
    );
    assert_eq!(
        state.generation, adopted_epoch,
        "transient missing segment is not a source switch"
    );
    let mut replacement = cursor(1);
    replacement.session.run = 2;
    state.apply(
        Ok(Capture::Warming(replacement)),
        selected_at,
        selected_at + Duration::from_secs(12),
    );
    assert_ne!(
        state.generation, adopted_epoch,
        "actual observed session replacement retires evidence"
    );
}

#[test]
fn bounded_window_replaces_old_frames_and_cancel_signals_owned_flight() {
    let start = Instant::now();
    let state = State::default();
    {
        let mut held = state.inner.lock().unwrap();
        held.enabled = true;
        held.apply(Ok(Capture::Warming(cursor(0))), start, start);
        for i in 1..=7 {
            held.apply(
                Ok(ready(i)),
                start + Duration::from_secs(i),
                start + Duration::from_secs(i),
            );
        }
        assert_eq!(held.frames.len(), MAX_FRAMES);
        let (tx, rx) = watch::channel(false);
        held.flight = Some((7, tx));
        drop(held);
        state.stop("disabled");
        assert!(*rx.borrow(), "owned task is signalled, never abort-dropped");
    }
    let held = state.inner.lock().unwrap();
    assert!(held.frames.is_empty());
    assert!(
        held.flight.is_some(),
        "next capture must wait for old owner settlement"
    );
}

#[test]
fn source_replacement_invalidates_adopted_guard_but_normal_guard_survives() {
    let state = State::default();
    let original: Guard = Arc::new(|| true);
    let epoch = state.inner.lock().unwrap().generation;
    let live = Arc::clone(&state.inner);
    let adopted: Guard = Arc::new(move || live.lock().unwrap().generation == epoch);
    let composed = super::super::turn::with_live_guard(Arc::clone(&original), Some(adopted));
    assert!(composed());
    state.stop("source_changed");
    assert!(
        !composed(),
        "checks after generation and pacing retain visual invalidation"
    );
    assert!(super::super::turn::with_live_guard(original, None)());
}

#[tokio::test]
async fn adopted_source_retired_during_pacing_prevents_later_physical_fragments() {
    use crate::danmaku_bot::transport;
    use crate::notify::test_support::TestStore;
    use crate::plugins::bilibili::{LoginInfo, TokenInfo};
    use axum::{extract::State as AxumState, routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn sent(AxumState(count): AxumState<Arc<AtomicUsize>>) -> Json<serde_json::Value> {
        count.fetch_add(1, Ordering::AcqRel);
        Json(
            serde_json::json!({"code":0,"data":{"mode_info":{"extra":"{\"id_str\":\"first-fragment\"}"}}}),
        )
    }
    crate::install_crypto_provider();
    let temp = TestStore::new("live-frame-late-send");
    let mut cfg = crate::test_support::config("live-frame-late-send", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 42;
    cfg.bililive.credentials.dede_user_id = "111".into();
    let uid = 908812;
    let record = account::Record {
        stamp: crate::danmaku_bot::sync::Stamp {
            sequence: 1,
            writer: "live-frame-late-send".into(),
        },
        generation: 1,
        credential_revision: 1,
        identity: Some(account::Identity {
            uid,
            name: "fixture".into(),
        }),
        health: account::Health::Valid,
        login: Some(LoginInfo {
            cookie_info: serde_json::json!({"cookies":[
                {"name":"SESSDATA","value":"fixture-session"},{"name":"bili_jct","value":"fixture-csrf"},
                {"name":"DedeUserID","value":uid.to_string()},{"name":"DedeUserID__ckMd5","value":"md5"}
            ]}),
            sso: vec![],
            token_info: TokenInfo {
                access_token: "fixture".into(),
                refresh_token: "fixture".into(),
                expires_in: 3600,
                mid: uid,
            },
            platform: None,
        }),
        checked_at: 1,
        refreshed_at: 1,
    };
    temp.1
        .write(account::RECORD, serde_json::to_value(record).unwrap())
        .unwrap();
    let snapshot = account::snapshot_from(&temp.1, &cfg).unwrap().unwrap();
    assert!(snapshot.dedicated);
    let count = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/send", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/send", post(sent))
        .with_state(Arc::clone(&count));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let state = Arc::new(State::default());
    let epoch = state.inner.lock().unwrap().generation;
    let source = Arc::clone(&state);
    let adopted: Guard = Arc::new(move || source.inner.lock().unwrap().generation == epoch);
    let guard = super::super::turn::with_live_guard(Arc::new(|| true), Some(adopted));
    let retire = Arc::clone(&state);
    let accepted: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |_| {
        let retire = Arc::clone(&retire);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            retire.stop("source_changed");
        });
    });
    let report = transport::TEST_REQUEST
        .scope(
            transport::TestRequest {
                store: Arc::clone(&temp.1),
                cfg,
                url,
            },
            transport::send_ai(
                snapshot,
                &"x".repeat(crate::danmaku_bot::text::UNKNOWN_LENGTH + 1),
                Instant::now() + Duration::from_secs(6),
                guard,
                transport::AiOptions {
                    native: None,
                    accepted: Some(accepted),
                },
            ),
        )
        .await;
    assert_eq!(
        count.load(Ordering::Acquire),
        1,
        "source retired during the pacing wait cannot issue another POST"
    );
    assert_eq!(report.accepted.len(), 1);
    assert_eq!(report.failure, Some(transport::DeliveryState::Retired));
    server.abort();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "real local FFmpeg cache and signed two-member router; isolated process"]
fn signed_peer_reads_real_cached_pixels_and_rejects_tampering_and_retired_holder() {
    const CHILD: &str = "BILISTREAM_LIVE_FRAME_PEER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "notify::bilibili::view::tests::signed_peer_reads_real_cached_pixels_and_rejects_tampering_and_retired_holder", "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
            .process_group(0);
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                panic!("signed cache fixture exceeded60s");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("bilistream-unit-store-{pid}")),
        );
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for line in String::from_utf8_lossy(&output.stderr)
            .lines()
            .filter(|line| line.starts_with("signed frame membership wait"))
        {
            eprintln!("{line}");
        }
        return;
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(signed_cached_frame());
}

#[cfg(target_os = "linux")]
async fn signed_cached_frame() {
    use crate::cluster::{membership, peer_auth, peer_call};
    use crate::notify::test_support::TestStore;
    use futures_util::FutureExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn descriptor(
        store: &Arc<Store>,
        node: &str,
        endpoint: String,
    ) -> membership::Descriptor {
        let mut cfg = crate::test_support::config(node, 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 42;
        store
            .write("config.json", serde_json::to_value(cfg).unwrap())
            .unwrap();
        let member = membership::Membership::new(Arc::clone(store));
        member
            .setup(
                membership::SetupRequest {
                    operation_id: peer_auth::random_id().unwrap(),
                    expected_local_revision: 0,
                    node_id: node.into(),
                    name: node.into(),
                    api_url: endpoint,
                    priority: 1,
                },
                true,
                || async { Ok(()) },
            )
            .await
            .unwrap();
        member.local().unwrap().descriptor.unwrap()
    }

    crate::install_crypto_provider();
    let _roles = crate::cluster::tests::ClusterStateGuard::new();
    let active = crate::storage::global().unwrap();
    let holder = TestStore::new("live-frame-holder");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let active_desc = descriptor(&active, "local", endpoint.clone()).await;
    let holder_desc = descriptor(&holder.1, "holder", "http://127.0.0.1:9".into()).await;
    let manifest = membership::Manifest::new(
        peer_auth::random_id().unwrap(),
        2,
        vec![active_desc.clone(), holder_desc.clone()],
        None,
    )
    .unwrap();
    for (store, own, peer) in [
        (&active, &active_desc, &holder_desc),
        (&holder.1, &holder_desc, &active_desc),
    ] {
        let mut cfg = crate::test_support::config(&own.node_id, 1);
        cfg.cluster.enabled = true;
        cfg.cluster.failover_timeout_secs = 120;
        cfg.bililive.room = 42;
        cfg.cluster.peers = vec![crate::config::ClusterPeer {
            node_id: peer.node_id.clone(),
            name: peer.name.clone(),
            api_url: peer.api_url.clone(),
            priority: 1,
        }];
        store
            .write("config.json", serde_json::to_value(cfg).unwrap())
            .unwrap();
        store
            .write(
                membership::MANIFEST_RECORD,
                serde_json::to_value(&manifest).unwrap(),
            )
            .unwrap();
    }
    active
        .write(
            policy::RECORD,
            serde_json::json!({
                "stamp":{"sequence":1,"writer":"local"},"policy":{"enabled":true,"live_view":true}
            }),
        )
        .unwrap();
    crate::notify::shared().bot_owner = Some(crate::notify::authority::OwnerView {
        selected: Some("holder".into()),
        relinquish_to: None,
    });
    let now = crate::storage::now();
    {
        let mut cluster = crate::cluster::cluster_state_write();
        cluster.active_owner = Some("local".into());
        let mut peer =
            crate::cluster::empty_node("holder", "holder", "http://127.0.0.1:9", 1, false, now);
        peer.last_seen = Some(now);
        peer.health = crate::cluster::ClusterHealth::healthy();
        peer.notify_capable = true;
        peer.notify_authority = true;
        peer.danmaku_bot_version = Some(crate::danmaku_bot::PROTOCOL_VERSION);
        cluster.nodes.insert("holder".into(), peer);
        cluster.peer_heartbeat_acks.insert("holder".into(), now);
        cluster
            .peer_heartbeat_observed
            .insert("holder".into(), std::time::Instant::now());
        cluster.peer_owner_views.insert(
            "holder".into(),
            crate::cluster::PeerOwnerView {
                owner: Some("local".into()),
                received_at: now,
                members: ["local".into(), "holder".into()].into_iter().collect(),
                confirmed_by_heartbeat: true,
            },
        );
    }
    let output = holder.0.join("output.flv");
    let session = frame::tests::start_local_cache(42, Some((80, 90, 80, 0)), output).await;
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        std::panic::AssertUnwindSafe(async {
            let tamper = Arc::new(AtomicBool::new(false));
            let altered = Arc::clone(&tamper);
            let auth = crate::webui::listen::AuthState::open(Arc::clone(&active), None).unwrap();
            let app = crate::webui::server::build_app(crate::AppState::new(), auth).layer(
                axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let altered = Arc::clone(&altered);
                        async move {
                            let path = request.uri().path().to_owned();
                            let response = next.run(request).await;
                            if path == peer_call::routes::LIVE_FRAME.path
                                && altered.swap(false, Ordering::AcqRel)
                            {
                                let (parts, body) = response.into_parts();
                                let body = axum::body::to_bytes(
                                    body,
                                    crate::cluster::live_frame::RESPONSE_BYTES,
                                )
                                .await
                                .unwrap();
                                let mut bytes = body.to_vec();
                                bytes.push(b' '); // valid JSON, but no longer the signed response bytes.
                                axum::response::Response::from_parts(
                                    parts,
                                    axum::body::Body::from(bytes),
                                )
                            } else {
                                response
                            }
                        }
                    },
                ),
            );
            let server = tokio::spawn(async move {
                axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
                .unwrap();
            });
            let request = Request {
                room_id: 42,
                known: None,
            };
            let initial = crate::cluster::live_frame::fetch(
                Arc::clone(&holder.1),
                "local",
                request.clone(),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
            let Capture::Warming(baseline) = initial else {
                panic!("first read must establish baseline")
            };
            let mut request = Request {
                known: Some(baseline.clone()),
                ..request
            };
            let cutoff = Instant::now() + Duration::from_secs(15);
            let real = loop {
                let result = crate::cluster::live_frame::fetch(
                    Arc::clone(&holder.1),
                    "local",
                    request.clone(),
                    Duration::from_secs(10),
                )
                .await
                .unwrap();
                match result {
                    Capture::Ready(frame) => break frame,
                    Capture::Warming(cursor) => request.known = Some(cursor),
                    Capture::Unchanged(_) => {}
                }
                assert!(Instant::now() < cutoff, "cache never advanced");
                tokio::time::sleep(Duration::from_millis(250)).await;
            };
            assert_eq!(real.origin.node_id, "local");
            assert_eq!(real.cursor.crop, Some((80, 90, 80, 0)));
            assert_eq!(real.cursor.session, session);
            let pixels = image::load_from_memory(&real.jpeg).unwrap().to_rgb8();
            let center = pixels.get_pixel(pixels.width() / 2, pixels.height() / 2);
            assert!(
                center[2] > 170 && center[0] < 70,
                "captured actual right-side blue crop: {center:?}"
            );
            request.known = Some(real.cursor.clone());
            let expected_jpeg = real.jpeg.clone();
            let ring = State::default();
            {
                let mut held = ring.inner.lock().unwrap();
                held.enabled = true;
                held.producer = Some("local".into());
                let at = Instant::now();
                held.apply(Ok(Capture::Warming(baseline)), at, at);
                held.apply(Ok(Capture::Ready(real)), at, at);
            }
            let holder_cfg =
                serde_json::from_value(holder.1.read("config.json").unwrap().unwrap().value)
                    .unwrap();
            let handle = ring.handle(Arc::new(|| true), Arc::new(holder_cfg));
            let adopted = llm::complete::assert_live_frame_generation(handle, &expected_jpeg).await;
            ring.stop("source_changed");
            assert!(
                !adopted(),
                "generation retains the original ring source guard"
            );
            tamper.store(true, Ordering::Release);
            assert!(crate::cluster::live_frame::fetch(
                Arc::clone(&holder.1),
                "local",
                request.clone(),
                Duration::from_secs(10)
            )
            .await
            .is_err());
            assert!(crate::cluster::live_frame::fetch(
                Arc::clone(&holder.1),
                "local",
                Request {
                    room_id: 43,
                    known: None
                },
                Duration::from_secs(10)
            )
            .await
            .is_err());
            // Saturate the existing process gate so a real ready request waits inside
            // its finite helper owner. Caller cancellation cannot release membership
            // admission while that owner is still settling.
            let (release, _) = watch::channel(false);
            let mut blockers = Vec::new();
            for index in 0..4 {
                let mut signal = release.subscribe();
                let marker = holder.0.join(format!("slot-{index}.pid"));
                let mut command = std::process::Command::new("sleep");
                command.arg("20");
                blockers.push(tokio::spawn(async move {
                    crate::plugins::subprocess::command_output_cancellable(
                        command,
                        Instant::now() + Duration::from_secs(20),
                        "fixture process slot",
                        async move {
                            while !*signal.borrow_and_update() {
                                if signal.changed().await.is_err() {
                                    break;
                                }
                            }
                        },
                        Some(&marker),
                    )
                    .await
                }));
            }
            tokio::time::timeout(Duration::from_secs(3), async {
                while !(0..4).all(|index| holder.0.join(format!("slot-{index}.pid")).exists()) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            // Wait for the next completed segment, otherwise unchanged is correctly cheap.
            tokio::time::sleep(Duration::from_secs(2)).await;
            let saved_store = Arc::clone(&holder.1);
            let saved_request = request.clone();
            let client = tokio::spawn(async move {
                crate::cluster::live_frame::fetch(
                    saved_store,
                    "local",
                    saved_request,
                    Duration::from_secs(10),
                )
                .await
            });
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(permit) = crate::notify::media::try_acquire() {
                        drop(permit);
                    } else {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            client.abort();
            assert!(matches!(client.await, Err(error) if error.is_cancelled()));
            let gate_started = Instant::now();
            let mut membership = tokio::spawn(async {
                let _guard = crate::cluster::membership::MEMBERSHIP_GATE.write().await;
            });
            assert!(
                tokio::time::timeout(Duration::from_millis(80), &mut membership)
                    .await
                    .is_err(),
                "detached accepted capture still owns member read gate after client cancellation"
            );
            assert!(
                crate::notify::media::try_acquire().is_none(),
                "decoder permit stays with waiting owner"
            );
            release.send_replace(true);
            for blocker in blockers {
                let _ = blocker.await.unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), membership)
                .await
                .unwrap()
                .unwrap();
            assert!(
                crate::notify::media::try_acquire().is_some(),
                "capture owner settled before member change"
            );
            eprintln!(
                "signed frame membership wait including controlled80ms barrier: {:?}",
                gate_started.elapsed()
            );
            crate::notify::shared().bot_owner.as_mut().unwrap().selected =
                Some("replacement".into());
            assert!(crate::cluster::live_frame::fetch(
                Arc::clone(&holder.1),
                "local",
                request,
                Duration::from_secs(10)
            )
            .await
            .is_err());
            server.abort();
            let _ = server.await;
        })
        .catch_unwind(),
    )
    .await;
    crate::plugins::ffmpeg::stop_ffmpeg_session_with(session, async {}).await;
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(_) => panic!("signed peer fixture timed out after cancelling media"),
    }
}
