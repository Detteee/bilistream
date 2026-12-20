use super::*;

#[test]
fn end_notice_survives_unrelated_config_change() {
    crate::plugins::danmaku::command_tests::subprocess("end-unrelated");
}

#[test]
fn end_notice_retires_after_identity_or_source_change() {
    for mode in ["end-room", "end-account", "end-source"] {
        crate::plugins::danmaku::command_tests::subprocess(mode);
    }
}

pub(crate) async fn end_notice_fixture(
    mode: &str,
    cfg: &bilistream::config::Config,
    seen: std::sync::Arc<Mutex<Vec<String>>>,
) {
    let mut current = bilistream::config::load_config().await.unwrap();
    current.interval += 1;
    bilistream::config::save_config(&mut current).await.unwrap();
    assert!(!bilistream::config::config_is_current(cfg));
    let session_generation = stop_restart_generation();
    let mut state = PassState::default();
    state
        .stream_end
        .start_session("YT:UC-runa".into(), Some("episode-1"));
    let end_announce = state
        .stream_end
        .mark_ended(current_end_signals(session_generation, true))
        .unwrap();
    let send = announce_stream_end(
        cfg,
        &mut state,
        EndAnnouncement {
            exit_reason: FfmpegLoopExitReason::SourceEnded,
            session_generation,
            channel_name: "紫宮るな",
            session_log: "test source end",
            bili_live: false,
            bili_live_start_ts: None,
            end_announce,
        },
    );
    let edit = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match mode {
            "end-room" => {
                current.bililive.room += 1;
                bilistream::config::save_config(&mut current).await.unwrap();
            }
            "end-account" => {
                let store = crate::storage::global().unwrap();
                let mut cookies = store.read("cookies.json").unwrap().unwrap().value;
                cookies["cookie_info"]["cookies"][0]["value"] =
                    serde_json::json!("replacement-session");
                store.write("cookies.json", cookies).unwrap();
            }
            "end-source" => crate::plugins::set_manual_restart(),
            _ => {}
        }
    };
    tokio::join!(Box::pin(send), edit);
    let records = seen.lock().unwrap();
    if mode == "end-unrelated" {
        assert_eq!(records.len(), 1);
        let form: std::collections::BTreeMap<String, String> =
            serde_urlencoded::from_str(&records[0]).unwrap();
        assert_eq!(form["msg"], "紫宮るな 直播结束，可使用弹幕指令进行换台");
    } else {
        assert!(records.is_empty(), "{mode}: old source notice sent");
    }
}

#[derive(Clone, Default)]
struct LogBytes(std::sync::Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn history_end_reason_uses_only_the_seven_codes() {
    use crate::history::EndReason;
    let cases = [
        (
            FfmpegLoopExitReason::SourceEnded,
            false,
            EndReason::SourceEnded,
        ),
        (
            FfmpegLoopExitReason::NewBroadcast,
            false,
            EndReason::SourceEnded,
        ),
        (
            FfmpegLoopExitReason::BiliStopped,
            false,
            EndReason::BiliStopped,
        ),
        (FfmpegLoopExitReason::BiliStopped, true, EndReason::UserStop),
        (
            FfmpegLoopExitReason::IntentionalRestart {
                target_m3u8_available: true,
            },
            false,
            EndReason::IntentionalRestart,
        ),
        (
            FfmpegLoopExitReason::EndCheckCancelled { restart: true },
            false,
            EndReason::IntentionalRestart,
        ),
        (
            FfmpegLoopExitReason::EndCheckCancelled { restart: false },
            true,
            EndReason::UserStop,
        ),
        (
            FfmpegLoopExitReason::ClusterHandoff,
            false,
            EndReason::ClusterHandoff,
        ),
    ];
    for (reason, manual_stop, want) in cases {
        assert_eq!(history_end_reason(reason, manual_stop), want, "{reason:?}");
    }
}

#[test]
fn runtime_milestones_are_single_line_safe_and_distinguish_end_causes() {
    let bytes = LogBytes::default();
    let writer = bytes.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_writer(move || writer.clone())
        .finish();
    let identity =
        FfmpegStreamIdentity::new("jp", "YT", &"示例频道001".repeat(8), "example-channel-001");
    tracing::subscriber::with_default(subscriber, || {
        log_selected_stream(&identity, Some(&"很长的示例直播标题".repeat(20)), false);
        log_selected_stream(
            &identity,
            Some("示例标题\n2026-10-10 ERROR 注入\u{1b}[31m"),
            true,
        );
        log_selected_stream(&identity, Some("示例 token=SYNTHETIC_TITLE_TOKEN"), false);
        let context = identity.session_label(None);
        for reason in [
            FfmpegLoopExitReason::SourceEnded,
            FfmpegLoopExitReason::BiliStopped,
            FfmpegLoopExitReason::IntentionalRestart {
                target_m3u8_available: true,
            },
            FfmpegLoopExitReason::ClusterHandoff,
        ] {
            log_ffmpeg_loop_exit(&context, reason, None);
        }
        log_ffmpeg_loop_exit(
            &context,
            FfmpegLoopExitReason::IntentionalRestart {
                target_m3u8_available: true,
            },
            Some("集群节点交接尚未确认，暂停本节点执行"),
        );
    });
    let output = String::from_utf8(bytes.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 8, "{output}");
    assert!(lines
        .iter()
        .all(|line| line.trim_start().starts_with("INFO")));
    assert!(lines[0].contains('…'));
    assert!(lines[1].contains("\\n2026-10-10 ERROR"));
    assert!(!output.contains('\u{1b}'));
    assert!(!output.contains("SYNTHETIC_TITLE_TOKEN"));
    assert!(lines[3].contains("直播已结束"));
    assert!(lines[4].contains("B站直播已停止"));
    assert!(lines[5].contains("重启或切换信号"));
    assert!(lines[6].contains("集群执行权限已撤销"));
    assert!(!lines[6].contains("主动重启"));
    assert!(lines[7].contains("当前执行受阻：集群节点交接尚未确认"));
    assert!(!lines[7].contains("主动重启"));
    assert!(output.contains("未建立会话"));
    assert!(!output.contains("None"));
    assert!(!output.contains("已观察到推流"));
}

#[test]
fn invalid_player_words_ignore_blank_lines_and_match_ids_only() {
    let ids = vec!["Player#JP1".to_string()];
    assert_eq!(invalid_player_word(&ids, "\n  \nblocked\n"), None);
    assert_eq!(
        invalid_player_word(&ids, "\n  Player  \n"),
        Some("Player".to_string())
    );
    assert_eq!(invalid_player_word(&ids, "[\n\""), None);
}

fn test_stream_candidate(platform: StreamPlatform, is_live: bool) -> StreamCandidate {
    StreamCandidate {
        platform,
        is_live,
        topic: None,
        title: Some("title".to_string()),
        m3u8_url: Some("https://example.com/live.m3u8".to_string()),
        piped_ingest: None,
        stream_id: Some("stream-id".to_string()),
        requested_video_id: None,
        channel_name: platform.code().to_string(),
        channel_id: "channel-id".to_string(),
        area_v2: 235,
        is_priority: false,
    }
}

#[tokio::test(start_paused = true)]
async fn ready_preferred_sources_never_start_a_stalled_lower_extractor() {
    for platform in [StreamPlatform::Youtube, StreamPlatform::Niconico] {
        let mut preferred = test_stream_candidate(platform, true);
        if platform == StreamPlatform::Youtube {
            preferred.m3u8_url = None;
        }
        let mut lower = test_stream_candidate(StreamPlatform::Twitch, true);
        lower.m3u8_url = None;
        let calls = std::cell::RefCell::new(Vec::new());
        tokio::time::timeout(
            Duration::from_millis(10),
            resolve_in_order(
                &mut [&mut preferred, &mut lower],
                &mut Vec::new(),
                |mut candidate| {
                    calls.borrow_mut().push(candidate.platform);
                    async move {
                        if candidate.platform == StreamPlatform::Twitch {
                            tokio::time::sleep(Duration::from_secs(315)).await;
                        } else {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                            candidate.m3u8_url = Some("https://example.invalid/ready.m3u8".into());
                        }
                        Some(candidate)
                    }
                },
            ),
        )
        .await
        .expect("a ready source must not wait for streamlink")
        .unwrap();
        assert!(preferred.is_playable());
        assert!(!calls.borrow().contains(&StreamPlatform::Twitch));
        assert_eq!(
            calls.borrow().len(),
            usize::from(platform == StreamPlatform::Youtube)
        );
    }
}

#[tokio::test]
async fn failed_priority_resolution_is_reused_and_keeps_ordinary_fallback() {
    let mut priority = test_stream_candidate(StreamPlatform::Youtube, true);
    priority.m3u8_url = None;
    let mut shared = priority.clone();
    shared.area_v2 = 86;
    let mut ordinary = test_stream_candidate(StreamPlatform::Youtube, true);
    ordinary.channel_id = "other-channel".into();
    ordinary.m3u8_url = None;
    let mut lower = test_stream_candidate(StreamPlatform::Twitch, true);
    lower.m3u8_url = None;
    let calls = std::cell::RefCell::new(Vec::new());
    let mut resolved = Vec::new();
    let resolve = |mut candidate: StreamCandidate| {
        calls.borrow_mut().push(candidate.channel_id.clone());
        if candidate.channel_id == "other-channel" {
            candidate.m3u8_url = Some("https://example.invalid/current.m3u8".into());
            candidate.stream_id = Some("confirmed-new-episode".into());
        }
        std::future::ready(Some(candidate))
    };
    resolve_in_order(&mut [&mut priority], &mut resolved, resolve)
        .await
        .unwrap();
    resolve_in_order(
        &mut [&mut shared, &mut ordinary, &mut lower],
        &mut resolved,
        resolve,
    )
    .await
    .unwrap();
    assert_eq!(&*calls.borrow(), &["channel-id", "other-channel"]);
    assert!(!priority.is_playable());
    assert_eq!(shared.area_v2, 86, "reuse must preserve the slot's area");
    assert!(ordinary.is_playable());
    assert_eq!(ordinary.stream_id.as_deref(), Some("confirmed-new-episode"));
    assert!(!lower.is_playable());
}

#[tokio::test]
async fn changed_source_pass_drops_pending_resolver_and_never_tries_fallback() {
    struct InFlight<'a>(&'a std::cell::Cell<bool>);
    impl Drop for InFlight<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let active = std::cell::Cell::new(false);
    let calls = std::cell::Cell::new(0);
    let mut first = test_stream_candidate(StreamPlatform::Youtube, true);
    first.m3u8_url = None;
    let mut fallback = test_stream_candidate(StreamPlatform::Twitch, true);
    fallback.m3u8_url = None;
    let (changed, change) = tokio::sync::oneshot::channel();
    let change = std::cell::RefCell::new(Some(change));
    let mut slots = [&mut first, &mut fallback];
    let mut resolved = Vec::new();
    let work = resolve_in_order(&mut slots, &mut resolved, |_| {
        calls.set(calls.get() + 1);
        let change = change.borrow_mut().take().unwrap();
        let active = &active;
        async move {
            active.set(true);
            let _in_flight = InFlight(active);
            while_source_current(std::future::pending(), async {
                let _ = change.await;
            })
            .await
        }
    });
    tokio::pin!(work);
    tokio::select! {
        _ = &mut work => panic!("resolver must be pending"),
        _ = tokio::task::yield_now() => {}
    }
    assert!(active.get());
    changed.send(()).unwrap();
    assert!(work.await.is_none());
    assert!(!active.get());
    assert_eq!(calls.get(), 1);
}

#[tokio::test]
async fn two_videos_on_one_channel_do_not_share_a_playback_resolution() {
    let mut first = test_stream_candidate(StreamPlatform::Youtube, true);
    first.stream_id = Some("SM4HBbF7kBY".into());
    first.m3u8_url = None;
    let mut second = first.clone();
    second.stream_id = Some("4s6dVkahNzM".into());
    let calls = std::cell::RefCell::new(Vec::new());
    let mut resolved = Vec::new();
    resolve_in_order(
        &mut [&mut first, &mut second],
        &mut resolved,
        |mut candidate| {
            calls.borrow_mut().push(candidate.stream_id.clone());
            if candidate.stream_id.as_deref() == Some("4s6dVkahNzM") {
                candidate.m3u8_url = Some("https://example.invalid/second.m3u8".into());
            }
            std::future::ready(Some(candidate))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        *calls.borrow(),
        [Some("SM4HBbF7kBY".into()), Some("4s6dVkahNzM".into())]
    );
    assert!(!first.is_playable());
    assert!(second.is_playable());
    assert_eq!(second.stream_id.as_deref(), Some("4s6dVkahNzM"));
}

#[tokio::test]
async fn missing_result_identity_does_not_repeat_the_same_failed_video_resolution() {
    let mut first = test_stream_candidate(StreamPlatform::Youtube, true);
    first.stream_id = Some("SM4HBbF7kBY".into());
    first.m3u8_url = None;
    let mut shared = first.clone();
    let calls = std::cell::Cell::new(0);
    resolve_in_order(
        &mut [&mut first, &mut shared],
        &mut Vec::new(),
        |mut candidate| {
            calls.set(calls.get() + 1);
            candidate.is_live = false;
            candidate.stream_id = None;
            std::future::ready(Some(candidate))
        },
    )
    .await
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(!first.is_live && !shared.is_live);
    assert!(first.stream_id.is_none() && shared.stream_id.is_none());
}

#[test]
fn a_video_target_changes_the_plan_and_is_shared_with_matching_priority() {
    let mut cfg = test_config();
    cfg.priority_channel.youtube_channel_id = cfg.youtube.channel_id.clone();
    cfg.youtube.video_id = Some("SM4HBbF7kBY".into());
    let first = SourceProbePlan::for_config(&cfg);
    assert_eq!(first.youtube, first.priority_youtube);
    assert_eq!(
        first.channels[first.youtube.unwrap()].video_id.as_deref(),
        Some("SM4HBbF7kBY")
    );
    cfg.youtube.video_id = Some("4s6dVkahNzM".into());
    let second = SourceProbePlan::for_config(&cfg);
    assert_ne!(first.channels, second.channels);
    assert_eq!(second.youtube, second.priority_youtube);
}

#[tokio::test]
async fn an_exempt_hold_releases_once_and_a_second_event_holds() {
    use bilistream::plugins::danmaku::warning::{BroadcastSource, WarningTracker};
    use bilistream::plugins::warning_exempt::{ExemptChannel, ReasonId};

    let tracker = std::sync::Arc::new(WarningTracker::default());
    let mut cfg = test_config();
    let channel_name = "示例豁免频道";
    let channel_id = "UCexempt-release-fixture";
    cfg.youtube.channel_name = channel_name.into();
    cfg.youtube.channel_id = channel_id.into();
    cfg.warning_hold_exempt = vec![ExemptChannel::new("YT", channel_id, channel_name).unwrap()];
    cfg.warning_hold_exempt_reasons = vec!["idle_recording".into()];

    let source = BroadcastSource::new("YT", channel_name, channel_id, Some("ep-exempt"));
    let _owner = tracker.own_source(11, source.clone());
    let mut event = tracker.capture_event();
    event.set_reason_ids([ReasonId::IdleRecording].into_iter().collect());
    tracker.mark_event(&mut event, None).unwrap();
    assert!(tracker.snapshot().holds(&source));

    let mut stream = test_stream_candidate(StreamPlatform::Youtube, true);
    stream.channel_name = channel_name.into();
    stream.channel_id = channel_id.into();
    skip_stream_if_previously_warned(&mut stream, &cfg, &tracker).await;
    assert!(stream.is_live, "an exempt source is not skipped");
    assert!(
        !tracker.snapshot().holds(&source),
        "the hold is released for the restart"
    );

    // R4: the second event for the same episode inside the window holds as
    // today (the cooldown has no room left).
    let mut event = tracker.capture_event();
    event.set_reason_ids([ReasonId::IdleRecording].into_iter().collect());
    tracker.mark_event(&mut event, None).unwrap();
    let mut stream = test_stream_candidate(StreamPlatform::Youtube, true);
    stream.channel_name = channel_name.into();
    stream.channel_id = channel_id.into();
    skip_stream_if_previously_warned(&mut stream, &cfg, &tracker).await;
    assert!(!stream.is_live, "the cooldown keeps the second hold");
    assert!(tracker.snapshot().holds(&source));
}

#[test]
fn probe_plan_deduplicates_ids_in_each_platform_and_ignores_empty_ids() {
    let mut cfg = test_config();
    cfg.priority_channel.channel_name = "same display name".into();
    cfg.youtube.channel_name = cfg.priority_channel.channel_name.clone();
    cfg.twitch.channel_name = cfg.priority_channel.channel_name.clone();
    cfg.priority_channel.youtube_channel_id = cfg.youtube.channel_id.clone();
    cfg.priority_channel.twitch_channel_id = cfg.twitch.channel_id.to_uppercase();
    let same = SourceProbePlan::for_config(&cfg);
    assert_eq!(same.channels.len(), 2);
    assert_eq!(same.youtube, same.priority_youtube);
    assert_eq!(same.twitch, same.priority_twitch);
    cfg.priority_channel.youtube_channel_id = "other-youtube-id".into();
    cfg.priority_channel.twitch_channel_id = "other_twitch_login".into();
    let distinct = SourceProbePlan::for_config(&cfg);
    assert_eq!(
        distinct.channels.len(),
        4,
        "same display names do not collapse distinct IDs"
    );
    assert_ne!(distinct.youtube, distinct.priority_youtube);
    assert_ne!(distinct.twitch, distinct.priority_twitch);
    cfg.priority_channel.youtube_channel_id.clear();
    cfg.priority_channel.twitch_channel_id.clear();
    assert_eq!(SourceProbePlan::for_config(&cfg).channels.len(), 2);
    cfg.youtube.enable_monitor = false;
    cfg.priority_channel.youtube_channel_id = cfg.youtube.channel_id.clone();
    let priority_only = SourceProbePlan::for_config(&cfg);
    assert_eq!(priority_only.youtube, None);
    assert!(priority_only.priority_youtube.is_some());
    assert_eq!(priority_only.channels.len(), 2);
}

#[test]
fn priority_area_and_shared_client_follow_channel_ids_without_mutating_config() {
    let mut cfg = test_config();
    cfg.youtube.area_v2 = 86;
    cfg.priority_channel.default_area = 329;
    cfg.priority_channel.channel_name = "另一个显示名".into();
    cfg.priority_channel.youtube_channel_id = cfg.youtube.channel_id.clone();
    let before = serde_json::to_value(&cfg).unwrap();
    let version = cluster::monitored_config_version(&cfg);
    assert_eq!(priority_area(StreamPlatform::Youtube, &cfg), 86);
    let ordinary = test_stream_candidate(StreamPlatform::Youtube, true);
    let mut priority = ordinary.clone();
    priority.channel_id = cfg.youtube.channel_id.clone();
    priority.area_v2 = priority_area(StreamPlatform::Youtube, &cfg);
    let selected = overlay_priority(ordinary, priority);
    let client = YoutubeClient::new(
        bilistream::plugins::youtube::YoutubeTarget::configured(&cfg).unwrap(),
        std::sync::Arc::new(cfg.clone()),
    );
    let probes = vec![ProbedSource {
        key: ProbeKey {
            platform: StreamPlatform::Youtube,
            channel_id: cfg.youtube.channel_id.clone(),
            video_id: None,
        },
        channel: ChannelProbe {
            platform: StreamPlatform::Youtube,
            channel_name: cfg.youtube.channel_name.clone(),
            channel_id: cfg.youtube.channel_id.clone(),
            video_id: None,
        },
        client: Some(ProbedClient::Youtube(client)),
        status: Ok(SourceStatus {
            video_id: selected.stream_id.clone(),
            ..SourceStatus::OFFLINE
        }),
        needs_resolution: false,
    }];
    let Some(SourceClient::Youtube(selected_client)) =
        selected_source_client(&selected, &probes, &None)
    else {
        panic!("shared ID must use the one checked client")
    };
    let Some(ProbedClient::Youtube(shared_client)) = probes[0].client.as_ref() else {
        unreachable!()
    };
    assert!(std::ptr::eq(selected_client, shared_client));
    assert_eq!(selected.area_v2, 86);
    assert_eq!(serde_json::to_value(&cfg).unwrap(), before);
    assert_eq!(cluster::monitored_config_version(&cfg), version);
    cfg.priority_channel.youtube_channel_id = "distinct".into();
    assert_eq!(priority_area(StreamPlatform::Youtube, &cfg), 329);
}

#[test]
fn confirmed_episode_keeps_the_client_bound_to_its_original_target() {
    let cfg = test_config();
    let mut selected = test_stream_candidate(StreamPlatform::Twitch, true);
    selected.channel_id = cfg.twitch.channel_id.clone();
    selected.stream_id = Some("confirmed-episode".into());
    let probes = vec![ProbedSource {
        key: ProbeKey {
            platform: StreamPlatform::Twitch,
            channel_id: cfg.twitch.channel_id.clone(),
            video_id: None,
        },
        channel: ChannelProbe {
            platform: StreamPlatform::Twitch,
            channel_name: cfg.twitch.channel_name.clone(),
            channel_id: cfg.twitch.channel_id.clone(),
            video_id: None,
        },
        client: Some(ProbedClient::Twitch(TwitchClient::new(
            &cfg.twitch.channel_id,
            cfg.twitch.proxy_region.clone(),
            None,
        ))),
        status: Ok(SourceStatus {
            is_live: true,
            ..SourceStatus::OFFLINE
        }),
        needs_resolution: true,
    }];
    assert!(matches!(
        selected_source_client(&selected, &probes, &None),
        Some(SourceClient::Twitch(_))
    ));
}

#[test]
fn channel_fallback_keeps_the_probe_key_separate_from_the_observed_video() {
    let mut cfg = test_config();
    cfg.youtube.channel_id = "UCexample".into();
    let selected = StreamCandidate::from_status(
        StreamPlatform::Youtube,
        "yt",
        "UCexample",
        235,
        SourceStatus {
            is_live: true,
            video_id: Some("NewVid00001".into()),
            ..SourceStatus::OFFLINE
        },
    )
    .with_video_target(Some("OldVid00001"));
    let probe = ProbedSource {
        key: ProbeKey {
            platform: StreamPlatform::Youtube,
            channel_id: "UCexample".into(),
            video_id: Some("OldVid00001".into()),
        },
        channel: ChannelProbe {
            platform: StreamPlatform::Youtube,
            channel_name: "yt".into(),
            channel_id: "UCexample".into(),
            video_id: Some("OldVid00001".into()),
        },
        client: Some(ProbedClient::Youtube(YoutubeClient::new(
            bilistream::plugins::youtube::YoutubeTarget::new("UCexample", None).unwrap(),
            std::sync::Arc::new(cfg),
        ))),
        status: Ok(SourceStatus {
            is_live: true,
            video_id: Some("NewVid00001".into()),
            ..SourceStatus::OFFLINE
        }),
        needs_resolution: true,
    };
    assert_eq!(selected.stream_id.as_deref(), Some("NewVid00001"));
    assert_eq!(selected.probe_key(), probe.key);
    let probes = vec![probe];
    assert!(matches!(
        selected_source_client(&selected, &probes, &None),
        Some(SourceClient::Youtube(_))
    ));
}

#[test]
fn held_or_url_less_priority_keeps_same_platform_and_niconico_fallbacks() {
    use bilistream::plugins::danmaku::warning::WarningTracker;
    let tracker = std::sync::Arc::new(WarningTracker::default());
    let mut ordinary = test_stream_candidate(StreamPlatform::Youtube, true);
    ordinary.channel_id = "ordinary".into();
    let mut priority = test_stream_candidate(StreamPlatform::Youtube, true);
    priority.channel_id = "priority".into();
    priority.channel_name = "示例优先频道 001".into();
    priority.is_priority = true;
    let _owner = tracker.own_source(1, priority.source_identity());
    tracker
        .mark_event(&mut tracker.capture_event(), None)
        .unwrap();
    assert!(exclude_warned_stream(&mut priority, &tracker.snapshot()));
    let chosen = overlay_priority(ordinary.clone(), priority.clone());
    assert_eq!(chosen.channel_id, "ordinary");
    assert!(!chosen.is_priority);
    assert!(tracker.snapshot().has_hold());
    priority.is_live = true;
    priority.m3u8_url = None;
    let chosen = overlay_priority(ordinary, priority);
    assert_eq!(chosen.channel_id, "ordinary");
    assert!(!chosen.is_priority);
    let tw = test_stream_candidate(StreamPlatform::Twitch, true);
    let nico = test_stream_candidate(StreamPlatform::Niconico, true);
    assert_eq!(
        select_stream(&chosen, &tw, &nico).unwrap().platform,
        StreamPlatform::Niconico
    );
}

#[test]
fn scheduled_and_id_only_upcoming_results_cannot_clear_the_live_episode_hold() {
    use bilistream::plugins::danmaku::warning::{SourcePresence, WarningTracker};
    let tracker = std::sync::Arc::new(WarningTracker::default());
    let source = BroadcastSource::new("YT", "示例频道 001", "channel-001", Some("live-1"));
    let _owner = tracker.own_source(1, source.clone());
    tracker
        .mark_event(&mut tracker.capture_event(), None)
        .unwrap();
    let before = tracker.snapshot();
    for start in [Some(Local::now() + chrono::Duration::hours(1)), None] {
        let status = SourceStatus {
            is_live: false,
            topic: None,
            title: Some("下一场预告".into()),
            m3u8_url: None,
            start_time: start,
            video_id: Some("upcoming-2".into()),
        };
        let observation = source_observation(
            StreamPlatform::Youtube,
            &source.channel_name,
            &source.channel_id,
            &status,
        );
        assert_eq!(observation.presence, SourcePresence::Inconclusive);
        assert!(tracker.observe_sources(&before, &[observation]).is_none());
        assert!(tracker.snapshot().holds(&source));
    }
    let offline = source_observation(
        StreamPlatform::Youtube,
        &source.channel_name,
        &source.channel_id,
        &SourceStatus::OFFLINE,
    );
    assert_eq!(offline.presence, SourcePresence::Offline);
    assert!(tracker.observe_sources(&before, &[offline]).is_some());
}

#[test]
fn shared_youtube_and_twitch_ids_each_emit_one_banned_notice_across_passes() {
    let mut notices = VecDeque::new();
    let keywords = vec!["blocked".to_owned()];
    let mut yt = test_stream_candidate(StreamPlatform::Youtube, true);
    yt.title = Some("blocked title".into());
    let mut tw = test_stream_candidate(StreamPlatform::Twitch, true);
    tw.title = Some("blocked title".into());
    for expected in [2, 0] {
        let mut emitted = 0;
        for mut candidate in [yt.clone(), tw.clone(), yt.clone(), tw.clone()] {
            let keyword = exclude_banned_stream(&mut candidate, &keywords).unwrap();
            assert!(!candidate.is_live);
            emitted += usize::from(remember_banned_notice(
                &mut notices,
                &candidate,
                &keyword,
                candidate.title.as_deref().unwrap(),
            ));
        }
        assert_eq!(emitted, expected);
        assert_eq!(notices.len(), 2);
    }
}

#[test]
fn cut_then_danmaku_twitch_switch_holds_youtube_until_real_push_output() {
    use bilistream::plugins::danmaku::{warning::WarningTracker, warning_test_support as command};
    use bilistream::plugins::danmaku_client::{capture_warning_message, DanmakuMessage};
    use bilistream::plugins::ffmpeg::warning_test_support::{run, ReaderFixture};
    use tracing::instrument::WithSubscriber;

    run(async {
        let _commands = command::SERIAL.lock().await;
        // Register after the shared producer/test locks; unobserved callers
        // may already have reached these tracing callsites in this suite.
        let (dispatch, logs) = bilistream::logging::test_capture::subscriber(tracing::Level::INFO);
        async {
            command::reset_trace();
            let mut cfg = test_config();
            cfg.cluster.node_id = "ca".into();
            cfg.youtube.channel_name = "示例频道 001".into();
            cfg.youtube.channel_id = "UCexample001".into();
            cfg.youtube.area_v2 = 329;
            cfg.priority_channel.channel_name = cfg.youtube.channel_name.clone();
            cfg.priority_channel.youtube_channel_id = cfg.youtube.channel_id.clone();
            cfg.priority_channel.auto_restart = true;
            let warnings = std::sync::Arc::new(WarningTracker::default());
            let old_source = BroadcastSource::new("YT", &cfg.youtube.channel_name, &cfg.youtube.channel_id, Some("yt-episode-1"));
            let old_owner = warnings.own_source(100, old_source.clone());
            capture_warning_message(7_005, &warnings, &DanmakuMessage {
                cmd: "CUT_OFF".into(), info: None,
                data: Some(serde_json::json!({"msg": "Stream cut off"})), msg: None,
            }).unwrap();
            assert!(warnings.snapshot().holds(&old_source));
            drop(old_owner);

            assert_eq!(command::accept_target(&mut cfg, warnings.clone(), "TW", "示例频道 002", "example002", 86).await.0, 1);
            assert!(warnings.snapshot().holds(&old_source), "saving another target cannot release the old hold");
            clear_config_updated(); // the next pass loads the saved target
            let saved_targets = serde_json::to_value(&cfg).unwrap();
            let version = cluster::monitored_config_version(&cfg);
            let a_status = SourceStatus { is_live: true, topic: None, title: Some("示例直播 001".into()), m3u8_url: Some("https://example.invalid/a.m3u8".into()), start_time: None, video_id: Some("yt-episode-1".into()) };
            let b_status = SourceStatus { is_live: true, topic: Some("League of Legends".into()), title: Some("示例直播 002".into()), m3u8_url: Some("https://example.invalid/b.m3u8".into()), start_time: None, video_id: Some("tw-episode-2".into()) };
            let plan = SourceProbePlan::for_config(&cfg);
            assert_eq!(plan.channels.len(), 2);
            assert_eq!(plan.youtube, plan.priority_youtube);
            let probes: Vec<_> = plan.channels.iter().map(|channel| ProbedSource {
                key: channel.key(),
                channel: channel.clone(), client: None, needs_resolution: false,
                status: Ok(if channel.platform == StreamPlatform::Youtube { a_status.clone() } else { b_status.clone() }),
            }).collect();
            let mut yt = StreamCandidate::from_status(StreamPlatform::Youtube, &cfg.youtube.channel_name, &cfg.youtube.channel_id, cfg.youtube.area_v2, a_status.clone());
            let mut priority_yt = StreamCandidate::from_status(StreamPlatform::Youtube, &cfg.priority_channel.channel_name, &cfg.priority_channel.youtube_channel_id, priority_area(StreamPlatform::Youtube, &cfg), a_status);
            let tw = StreamCandidate::from_status(StreamPlatform::Twitch, &cfg.twitch.channel_name, &cfg.twitch.channel_id, cfg.twitch.area_v2, b_status);
            let nico = test_stream_candidate(StreamPlatform::Niconico, false);
            skip_stream_if_previously_warned(&mut yt, &cfg, &warnings).await;
            skip_stream_if_previously_warned(&mut priority_yt, &cfg, &warnings).await;
            let yt = overlay_priority(yt, priority_yt);
            let selected = select_stream(&yt, &tw, &nico).unwrap();
            assert_eq!(selected.platform, StreamPlatform::Twitch);
            assert_eq!(selected.channel_name, "示例频道 002");
            assert_eq!(selected.channel_id, "example002");
            assert_eq!(selected.area_v2, 86);
            assert!(warnings.snapshot().holds(&old_source), "selection cannot release");
            report_danmaku_selection(&cfg, &probes, &yt, &tw, &nico, &[], &warnings.snapshot());
            log_selected_stream(&FfmpegStreamIdentity::new("ca", "TW", &selected.channel_name, &selected.channel_id), selected.title.as_deref(), selected.is_priority);

            let attempt = ReaderFixture::new(101, selected.source_identity(), warnings.clone()).await;
            attempt.started(false);
            assert!(warnings.snapshot().holds(&old_source), "spawning cache cannot release");
            attempt.feed(true, b"Connection refused\n").await;
            attempt.finish().await;
            assert!(warnings.snapshot().holds(&old_source), "failed startup cannot release");

            let pushing = ReaderFixture::new(102, selected.source_identity(), warnings.clone()).await;
            pushing.started(false);
            pushing.feed(false, b"frame=60 time=00:00:01.00 bitrate=9000kbits/s speed=1.5x\n").await;
            pushing.started(true);
            pushing.feed(true, b"frame=0 time=00:00:00.00 bitrate=0kbits/s speed=0x\n").await;
            assert!(warnings.snapshot().holds(&old_source), "cache output and zero push samples do not prove pushing");
            pushing.feed(true, b"frame=120 time=00:00:02.00 bitrate=6000kbits/s speed=1x\nframe=180 time=00:00:03.00 bitrate=6000kbits/s speed=1x\n").await;
            assert!(!warnings.snapshot().has_hold());
            assert!(should_probe_priority(&cfg, &selected.source_identity(), &warnings.snapshot()), "the chosen tradeoff allows priority to return after other-channel output");
            assert_eq!(serde_json::to_value(&cfg).unwrap(), saved_targets);
            assert_eq!(cluster::monitored_config_version(&cfg), version);
            pushing.finish().await;
            command::reset_trace();
        }.with_subscriber(dispatch).await;
        let output = logs.text();
        assert_eq!(output.matches("临时跳过已解除").count(), 1, "{output}");
        assert_eq!(output.matches("已观察到推流输出").count(), 1, "{output}");
        let ordered = [
            "Cut off/Warning",
            "已标记频道",
            "[弹幕 转播]",
            "监听目标已更新",
            "跳过频道",
            "示例直播 002",
            "Connection refused",
            "已观察到推流输出",
            "另一频道已确认推流",
        ];
        let mut cursor = 0;
        for text in ordered {
            // The level filter is process-global: name it in the failure so a
            // capture that lost a line shows why instead of only what.
            cursor += output[cursor..].find(text).unwrap_or_else(|| {
                panic!(
                    "missing/out-of-order {text} (max_level={:?}): {output}",
                    tracing::level_filters::LevelFilter::current()
                )
            }) + text.len();
        }
        assert!(!output.contains("https://"));
        println!("{output}");
    });
}

#[tokio::test]
async fn cut_then_same_channel_danmaku_keeps_the_twitch_live_id_skipped() {
    use bilistream::plugins::danmaku::{warning::WarningTracker, warning_test_support as command};
    use bilistream::plugins::danmaku_client::{capture_warning_message, DanmakuMessage};
    use tracing::instrument::WithSubscriber;

    let _commands = command::SERIAL.lock().await;
    command::reset_trace();
    let (dispatch, logs) = bilistream::logging::test_capture::subscriber(tracing::Level::INFO);
    async {
        let mut cfg = test_config();
        cfg.cluster.node_id = "jp".into();
        cfg.twitch.channel_name = "示例频道 002".into();
        cfg.twitch.channel_id = "example002".into();
        cfg.twitch.area_v2 = 86;
        let warnings = std::sync::Arc::new(WarningTracker::default());
        let held = BroadcastSource::new(
            "TW",
            &cfg.twitch.channel_name,
            &cfg.twitch.channel_id,
            Some("tw-stream-1"),
        );
        let _owner = warnings.own_source(1, held.clone());
        capture_warning_message(
            7_006,
            &warnings,
            &DanmakuMessage {
                cmd: "CUT_OFF".into(),
                info: None,
                data: Some(serde_json::json!({"msg": "Stream cut off"})),
                msg: None,
            },
        )
        .unwrap();
        drop(_owner);
        assert_eq!(
            command::accept_target(
                &mut cfg,
                warnings.clone(),
                "TW",
                "示例频道 002",
                "example002",
                86
            )
            .await,
            (0, "⚠️ 示例频道 002 因警告/切断，请切换其他频道".into())
        );
        assert!(warnings.snapshot().holds(&held));
        assert!(is_config_updated());

        let before_probe = warnings.snapshot();
        let tw_status = SourceStatus {
            is_live: true,
            topic: Some("League of Legends".into()),
            title: Some("練習！練習！練習！練習！".into()),
            m3u8_url: Some("https://example.invalid/tw.m3u8".into()),
            start_time: None,
            video_id: Some("tw-stream-1".into()),
        };
        assert!(warnings
            .observe_sources(
                &before_probe,
                &[source_observation(
                    StreamPlatform::Twitch,
                    &held.channel_name,
                    &held.channel_id,
                    &tw_status
                )]
            )
            .is_none());
        assert!(warnings.snapshot().holds(&held));

        let plan = SourceProbePlan::for_config(&cfg);
        let probes: Vec<_> = plan
            .channels
            .iter()
            .map(|channel| ProbedSource {
                key: channel.key(),
                channel: channel.clone(),
                client: None,
                needs_resolution: false,
                status: Ok(if channel.platform == StreamPlatform::Twitch {
                    tw_status.clone()
                } else {
                    SourceStatus::OFFLINE
                }),
            })
            .collect();
        let yt = StreamCandidate::from_status(
            StreamPlatform::Youtube,
            &cfg.youtube.channel_name,
            &cfg.youtube.channel_id,
            cfg.youtube.area_v2,
            SourceStatus::OFFLINE,
        );
        let mut tw = StreamCandidate::from_status(
            StreamPlatform::Twitch,
            &cfg.twitch.channel_name,
            &cfg.twitch.channel_id,
            cfg.twitch.area_v2,
            tw_status,
        );
        let nico = test_stream_candidate(StreamPlatform::Niconico, false);
        skip_stream_if_previously_warned(&mut tw, &cfg, &warnings).await;
        assert!(!tw.is_live);
        assert!(select_stream(&yt, &tw, &nico).is_none());
        report_danmaku_selection(&cfg, &probes, &yt, &tw, &nico, &[], &warnings.snapshot());
        command::reset_trace();
    }
    .with_subscriber(dispatch)
    .await;
    let output = logs.text();
    assert!(output.contains("仍因警告/切断临时跳过"), "{output}");
    assert!(output.contains("跳过频道"), "{output}");
    assert!(!output.contains("临时跳过已解除"), "{output}");
    // The danmaku record never names a relay pick; only the deviation reason.
    assert!(!output.contains("实际转播"), "{output}");
    assert!(!output.contains("https://"), "{output}");
}

#[test]
fn the_idle_wait_wakes_on_the_priority_channel_only_while_switching_is_on() {
    let mut cfg = test_config();
    cfg.youtube.channel_id = "UCtarget".to_string();
    cfg.priority_channel.youtube_channel_id = "UCpriority".to_string();
    cfg.priority_channel.enabled = true;
    cfg.priority_channel.auto_restart = false;
    assert_eq!(idle_wake_channels(&cfg), vec!["UCtarget"]);
    cfg.priority_channel.auto_restart = true;
    assert_eq!(idle_wake_channels(&cfg), vec!["UCtarget", "UCpriority"]);
    cfg.youtube.channel_id = "UCpriority".to_string();
    assert_eq!(
        idle_wake_channels(&cfg),
        vec!["UCpriority"],
        "priority is the target"
    );
    cfg.youtube.channel_id.clear();
    assert_eq!(idle_wake_channels(&cfg), vec!["UCpriority"]);
}

/// Only the fields `run_bilistream`'s helpers read differ from the shared
/// fixture: it runs with cluster coordination off, the priority channel
/// enabled, and the plain channel names these tests assert on.
fn test_config() -> Config {
    let mut config = crate::test_support::config("runtime", 0);
    config.cluster = crate::config::ClusterConfig::default();
    config.priority_channel.enabled = true;
    config.youtube.channel_name = "yt-channel".to_string();
    config.twitch.channel_name = "tw-channel".to_string();
    config.enable_youtube_monitor = false;
    config
}

#[test]
fn a_skipped_youtube_stream_is_marked_and_refetches_once() {
    let mut stream = test_stream_candidate(StreamPlatform::Youtube, true);
    stream.channel_id = "UCskip-runtime".to_string();
    stream.stream_id = Some("vid-skip".to_string());

    mark_youtube_skipped_live(&stream, true);
    assert!(
        !refetch_skipped_youtube(&stream),
        "still live with an m3u8 is not a skip"
    );

    stream.is_live = false;
    mark_youtube_skipped_live(&stream, true);

    stream.is_live = true;
    stream.m3u8_url = None;
    assert!(refetch_skipped_youtube(&stream));
    assert!(
        !refetch_skipped_youtube(&stream),
        "clearing the mark must not loop"
    );
}

#[test]
fn select_stream_prefers_niconico_then_youtube_then_twitch() {
    let yt = test_stream_candidate(StreamPlatform::Youtube, true);
    let tw = test_stream_candidate(StreamPlatform::Twitch, true);
    let mut nico = test_stream_candidate(StreamPlatform::Niconico, true);

    let selected = select_stream(&yt, &tw, &nico).expect("live stream should be selected");
    assert_eq!(selected.platform, StreamPlatform::Niconico);

    nico.is_live = false;
    let selected = select_stream(&yt, &tw, &nico).expect("live stream should be selected");
    assert_eq!(selected.platform, StreamPlatform::Youtube);
}

#[test]
fn a_live_priority_channel_still_beats_niconico() {
    let yt = test_stream_candidate(StreamPlatform::Youtube, false);
    let mut tw = test_stream_candidate(StreamPlatform::Twitch, true);
    tw.is_priority = true;
    let nico = test_stream_candidate(StreamPlatform::Niconico, true);

    let selected = select_stream(&yt, &tw, &nico).expect("priority should be selected");
    assert_eq!(selected.platform, StreamPlatform::Twitch);
}

#[test]
fn temp_ban_monitor_shutdown_clears_mirrored_toggle_flags() {
    let mut cfg = test_config();
    cfg.niconico.enable_monitor = true;

    assert!(disable_monitors_after_bili_start_temp_ban(&mut cfg));

    assert!(!cfg.youtube.enable_monitor);
    assert!(!cfg.enable_youtube_monitor);
    assert!(!cfg.twitch.enable_monitor);
    assert!(!cfg.enable_twitch_monitor);
    assert!(!cfg.niconico.enable_monitor);
    assert!(!cfg.priority_channel.enabled);
    assert!(!disable_monitors_after_bili_start_temp_ban(&mut cfg));
}

#[test]
fn select_stream_returns_none_when_no_live_candidate() {
    let yt = test_stream_candidate(StreamPlatform::Youtube, false);
    let tw = test_stream_candidate(StreamPlatform::Twitch, false);
    let nico = test_stream_candidate(StreamPlatform::Niconico, false);

    assert!(select_stream(&yt, &tw, &nico).is_none());
}

#[test]
fn select_stream_skips_live_candidate_without_stream_url() {
    let mut yt = test_stream_candidate(StreamPlatform::Youtube, true);
    yt.m3u8_url = None;
    let tw = test_stream_candidate(StreamPlatform::Twitch, true);
    let nico = test_stream_candidate(StreamPlatform::Niconico, false);

    let selected = select_stream(&yt, &tw, &nico).expect("playable fallback should be selected");

    assert_eq!(selected.platform, StreamPlatform::Twitch);
}

#[test]
fn select_stream_returns_none_when_live_candidates_have_no_stream_url() {
    let mut yt = test_stream_candidate(StreamPlatform::Youtube, true);
    yt.m3u8_url = None;
    let mut tw = test_stream_candidate(StreamPlatform::Twitch, true);
    tw.m3u8_url = None;
    let mut nico = test_stream_candidate(StreamPlatform::Niconico, true);
    nico.m3u8_url = None;

    assert!(select_stream(&yt, &tw, &nico).is_none());
}

#[test]
fn select_stream_prefers_niconico_when_others_unplayable() {
    let mut yt = test_stream_candidate(StreamPlatform::Youtube, true);
    yt.m3u8_url = None;
    let mut tw = test_stream_candidate(StreamPlatform::Twitch, false);
    tw.m3u8_url = None;
    let mut nico = test_stream_candidate(StreamPlatform::Niconico, true);
    nico.m3u8_url = None;
    nico.piped_ingest = Some(PipedIngest {
        program: "streamlink".to_string(),
        args: vec!["--stdout".to_string()],
    });

    let selected = select_stream(&yt, &tw, &nico).expect("niconico should be selected");
    assert_eq!(selected.platform, StreamPlatform::Niconico);
    assert!(selected.ffmpeg_source().is_some());
}

const URL: &str = "https://example.invalid/new.m3u8";

fn t0() -> std::time::Instant {
    std::time::Instant::now()
}

fn calm() -> EndSignals {
    end_signals(7, 7, false, true)
}

fn live(stream_id: Option<&str>) -> RefetchReading {
    RefetchReading::Live {
        m3u8_url: Some(URL.to_string()),
        stream_id: stream_id.map(str::to_string),
    }
}

fn session(stream_id: Option<&str>) -> StreamEndState {
    let mut state = StreamEndState::default();
    state.start_session("YT:chan".to_string(), stream_id);
    state
}

/// Required (1): an m3u8 miss on the active node ends the stream and
/// announces straight away, with no further readings or waits.
#[test]
fn m3u8_miss_sends_straight_away() {
    let mut state = session(Some("v1"));
    let step = state.on_refetch(RefetchReading::Offline, calm(), t0());
    assert_eq!(
        step,
        RefetchStep::Ended {
            announce: true,
            timed_out: false
        }
    );
    assert!(state.ended);
    assert_eq!(
        end_action(FfmpegLoopExitReason::SourceEnded, false, false, false, true),
        EndAction::AnnounceEnd { bili_live: true }
    );
    // A status reply that is "not live" maps to the miss.
    assert_eq!(
        RefetchReading::from_result::<()>(Ok(SourceStatus::OFFLINE)),
        RefetchReading::Offline
    );
}

/// Required (2): a manual stop or restart at that moment sends nothing and
/// leaves the gate shut. Uses the real capture point and generation (N3).
#[test]
fn manual_stop_or_restart_at_the_miss_sends_nothing() {
    let session_generation = capture_session_generation();
    set_manual_restart();
    let signals = current_end_signals(session_generation, true);
    clear_manual_restart();
    assert!(signals.stop_or_restart_requested);

    for (signals, expected) in [
        (end_signals(7, 8, false, true), EndRecheckCancel::ManualStop),
        (
            end_signals(7, 9, true, true),
            EndRecheckCancel::ManualRestart,
        ),
    ] {
        let mut state = session(Some("v1"));
        assert_eq!(
            state.on_refetch(RefetchReading::Offline, signals, t0()),
            RefetchStep::Cancelled(expected)
        );
        assert!(!state.ended);
        assert!(!state.commands_gate(true, true));
    }
    for restart in [false, true] {
        assert_eq!(
            end_action(
                FfmpegLoopExitReason::EndCheckCancelled { restart },
                false,
                false,
                false,
                true
            ),
            EndAction::SkipEndCheckCancelled
        );
    }
}

/// Required (3) / scope 5: a standby or mid-takeover node never sends and
/// never opens the gate.
#[test]
fn standby_or_mid_takeover_node_never_sends_or_opens_gate() {
    let mut state = session(Some("v1"));
    let standby = end_signals(7, 7, false, false);
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, standby, t0()),
        RefetchStep::Cancelled(EndRecheckCancel::ClusterHandoff)
    );
    assert!(!state.ended);
    assert!(!state.commands_gate(true, false));
    assert_eq!(
        end_action(
            FfmpegLoopExitReason::ClusterHandoff,
            false,
            false,
            false,
            true
        ),
        EndAction::SkipHandoff
    );
    // Lost the active role after the miss: the gate stays shut.
    let mut state = session(Some("v1"));
    state.on_refetch(RefetchReading::Offline, calm(), t0());
    assert!(!state.commands_gate(true, false));
}

/// Scope 1: a 换台 command before the miss is refused; right after it is
/// accepted. The gate is the value written to DANMAKU_COMMANDS_ENABLED,
/// which is what the public page reports as `bilibili.enable_danmaku_command`.
#[test]
fn switch_command_refused_before_miss_accepted_right_after() {
    let mut state = session(Some("v1"));
    assert!(!state.commands_gate(true, true), "refused while live");
    state.on_refetch(RefetchReading::Offline, calm(), t0());
    assert!(state.commands_gate(true, true), "accepted after the miss");
    // Commands turned off in config never open it.
    assert!(!state.commands_gate(false, true));
}

/// Scope 2: a timeout or 5xx retries ffmpeg, sends nothing, gate shut.
#[test]
fn request_failure_retries_without_ending() {
    let mut state = session(Some("v1"));
    let reading = RefetchReading::from_result::<&str>(Err("HTTP 503 / timeout"));
    assert_eq!(reading, RefetchReading::Error);
    assert_eq!(state.on_refetch(reading, calm(), t0()), RefetchStep::Retry);
    assert!(!state.ended);
    assert!(!state.announced);
    assert!(!state.commands_gate(true, true));
}

/// Scope 3: repeated misses announce once per broadcast; a new stream
/// clears the state.
#[test]
fn repeated_misses_announce_once_and_next_stream_clears() {
    let mut state = session(Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: true,
            timed_out: false
        }
    );
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: false,
            timed_out: false
        }
    );
    // Same broadcast picked up again by the outer loop, then missing again.
    state.start_session("YT:chan".to_string(), Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: false,
            timed_out: false
        }
    );
    // The next stream starts: fresh state, announces again.
    state.start_session("YT:chan".to_string(), Some("v2"));
    assert!(!state.ended && !state.announced);
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: true,
            timed_out: false
        }
    );
    // A different channel is also a new stream.
    state.start_session("TW:other".to_string(), None);
    assert!(!state.announced);
}

/// Scope 4: the same stream id back live after a miss closes the gate.
#[test]
fn same_stream_back_live_closes_gate() {
    let mut state = session(Some("v1"));
    state.on_refetch(RefetchReading::Offline, calm(), t0());
    assert!(state.commands_gate(true, true));
    assert_eq!(
        state.on_refetch(live(Some("v1")), calm(), t0()),
        RefetchStep::Restart {
            m3u8_url: Some(URL.to_string())
        }
    );
    assert!(!state.commands_gate(true, true));
    // Via the outer loop too.
    state.on_refetch(RefetchReading::Offline, calm(), t0());
    state.start_session("YT:chan".to_string(), Some("v1"));
    assert!(!state.commands_gate(true, true));
    // A missing id counts as the same broadcast.
    assert!(matches!(
        state.on_refetch(live(None), calm(), t0()),
        RefetchStep::Restart { .. }
    ));
}

/// L1: a new broadcast with an unknown id does not inherit `announced`.
#[test]
fn unknown_id_broadcast_does_not_inherit_announced() {
    for (first, next) in [(Some("v1"), None), (None, Some("v1")), (None, None)] {
        let mut state = session(first);
        state.on_refetch(RefetchReading::Offline, calm(), t0());
        assert!(state.announced);
        state.start_session("YT:chan".to_string(), next);
        assert!(!state.announced, "{first:?} -> {next:?}");
        assert_eq!(
            state.on_refetch(RefetchReading::Offline, calm(), t0()),
            RefetchStep::Ended {
                announce: true,
                timed_out: false
            }
        );
    }
}

/// M1: B站 stopped first with the source positively offline marks the
/// stream ended through the same state (announce once, gate opens), and
/// keeps the active-node and generation checks.
#[test]
fn bili_stopped_first_marks_ended_through_shared_state() {
    use FfmpegLoopExitReason as R;
    assert_eq!(
        end_action(R::BiliStopped, false, false, false, false),
        EndAction::AnnounceEnd { bili_live: false }
    );
    let mut state = session(Some("v1"));
    assert_eq!(state.mark_ended(calm()), Some(true));
    assert!(state.commands_gate(true, true));
    // Once per broadcast, also when a later miss follows.
    assert_eq!(state.mark_ended(calm()), Some(false));
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: false,
            timed_out: false
        }
    );
    // Standby or a stop this session: no send, no gate.
    let mut state = session(Some("v1"));
    assert_eq!(state.mark_ended(end_signals(7, 7, false, false)), None);
    assert_eq!(state.mark_ended(end_signals(7, 8, false, true)), None);
    assert!(!state.commands_gate(true, true));
}

/// A restart exit that finds the source offline skips the generation
/// check, but still announces only once per broadcast: a later miss or a
/// repeated restart exit sends nothing more. A standby still never sends.
#[test]
fn restart_exit_offline_announces_once_per_broadcast() {
    let restart = FfmpegLoopExitReason::IntentionalRestart {
        target_m3u8_available: false,
    };
    assert_eq!(
        end_action(restart, false, false, false, true),
        EndAction::AnnounceEnd { bili_live: true }
    );
    let moved = end_signals(7, 8, true, true);
    let mut state = session(Some("v1"));
    assert_eq!(
        state.mark_ended(post_loop_end_signals(restart, moved)),
        Some(true)
    );
    assert_eq!(
        state.mark_ended(post_loop_end_signals(restart, moved)),
        Some(false)
    );
    state.start_session("YT:chan".to_string(), Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, calm(), t0()),
        RefetchStep::Ended {
            announce: false,
            timed_out: false
        }
    );
    assert_eq!(
        state.mark_ended(post_loop_end_signals(restart, moved)),
        Some(false)
    );
    // Other exits keep the generation check; standby never sends.
    let mut state = session(Some("v1"));
    assert_eq!(
        state.mark_ended(post_loop_end_signals(
            FfmpegLoopExitReason::BiliStopped,
            moved
        )),
        None
    );
    let standby = end_signals(7, 8, true, false);
    assert_eq!(
        state.mark_ended(post_loop_end_signals(restart, standby)),
        None
    );
}

/// Request errors alone for STREAM_END_ERROR_WINDOW end the stream once.
#[test]
fn request_errors_for_the_window_end_the_stream() {
    let start = t0();
    let mut state = session(Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Error, calm(), start),
        RefetchStep::Retry
    );
    let almost = start + STREAM_END_ERROR_WINDOW - Duration::from_secs(1);
    assert_eq!(
        state.on_refetch(RefetchReading::Error, calm(), almost),
        RefetchStep::Retry
    );
    assert!(!state.commands_gate(true, true));
    let expired = start + STREAM_END_ERROR_WINDOW;
    assert_eq!(
        state.on_refetch(RefetchReading::Error, calm(), expired),
        RefetchStep::Ended {
            announce: true,
            timed_out: true
        }
    );
    assert!(state.commands_gate(true, true));
    // Expiry on a standby or after a stop: nothing.
    for signals in [
        end_signals(7, 7, false, false),
        end_signals(7, 8, false, true),
    ] {
        let mut state = session(Some("v1"));
        state.on_refetch(RefetchReading::Error, signals, start);
        assert!(matches!(
            state.on_refetch(RefetchReading::Error, signals, expired),
            RefetchStep::Cancelled(_)
        ));
        assert!(!state.announced && !state.ended);
    }
}

/// N1: an error, then a healthy push of 60 s or more, then another error
/// is a retry: the push cleared the window.
#[test]
fn healthy_push_clears_the_error_window() {
    let start = t0();
    let mut state = session(Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Error, calm(), start),
        RefetchStep::Retry
    );
    // ffmpeg then pushes fine for 20 min on the old URL.
    state.on_push_ended(Duration::from_secs(20 * 60));
    let later = start + Duration::from_secs(20 * 60 + 5);
    assert_eq!(
        state.on_refetch(RefetchReading::Error, calm(), later),
        RefetchStep::Retry
    );
    // Exactly the threshold also clears.
    state.on_push_ended(HEALTHY_PUSH_CLEARS_ERRORS);
    assert_eq!(
        state.on_refetch(
            RefetchReading::Error,
            calm(),
            later + STREAM_END_ERROR_WINDOW + Duration::from_secs(1)
        ),
        RefetchStep::Retry
    );
    assert!(!state.ended && !state.announced);
}

/// N1: pushes shorter than 60 s do not clear the window; the stream is
/// still treated as down and ends once the window runs out.
#[test]
fn short_push_does_not_clear_the_error_window() {
    let start = t0();
    let mut state = session(Some("v1"));
    state.on_refetch(RefetchReading::Error, calm(), start);
    let mut now = start;
    while now < start + STREAM_END_ERROR_WINDOW {
        state.on_push_ended(HEALTHY_PUSH_CLEARS_ERRORS - Duration::from_secs(1));
        now += Duration::from_secs(62);
        let step = state.on_refetch(RefetchReading::Error, calm(), now);
        if now < start + STREAM_END_ERROR_WINDOW {
            assert_eq!(step, RefetchStep::Retry);
        } else {
            assert_eq!(
                step,
                RefetchStep::Ended {
                    announce: true,
                    timed_out: true
                }
            );
        }
    }
}

fn run_session(minutes: u64, sample: impl Fn(u32) -> PushSample) -> Duration {
    let start = t0();
    let mut moving = PushMovingTime::default();
    let steps = (minutes * 60 / PUSH_SAMPLE_INTERVAL.as_secs()) as u32;
    for i in 0..=steps {
        moving.sample(start + PUSH_SAMPLE_INTERVAL * i, sample(i));
    }
    moving.moving
}

/// N1: a 20-minute session with no data moving does not clear the window,
/// whether the stats read zero or ffmpeg reports speed with frozen time.
#[test]
fn stalled_twenty_minute_session_does_not_clear_the_window() {
    let stalled = [
        run_session(20, |_| PushSample::default()),
        run_session(20, |_| PushSample {
            bitrate_kbps: None,
            speed: Some(0.5),
            push_time_secs: Some(100),
        }),
        run_session(20, |i| PushSample {
            bitrate_kbps: Some(3000.0),
            speed: Some(1.0),
            push_time_secs: Some(100 + (i / 1000)), // frozen
        }),
    ];
    for pushed in stalled {
        assert!(pushed < HEALTHY_PUSH_CLEARS_ERRORS, "{pushed:?}");
        let start = t0();
        let mut state = session(Some("v1"));
        state.on_refetch(RefetchReading::Error, calm(), start);
        state.on_push_ended(pushed);
        assert_eq!(
            state.on_refetch(
                RefetchReading::Error,
                calm(),
                start + Duration::from_secs(20 * 60)
            ),
            RefetchStep::Ended {
                announce: true,
                timed_out: true
            }
        );
    }
    // A session that is moving data for 20 min counts in full.
    let healthy = run_session(20, |i| PushSample {
        bitrate_kbps: Some(3000.0),
        speed: Some(1.0),
        push_time_secs: Some(i * 5),
    });
    assert_eq!(healthy, Duration::from_secs(20 * 60));
}

/// A clear "live" answer restarts the error window.
#[test]
fn live_answer_resets_the_error_window() {
    let start = t0();
    let mut state = session(Some("v1"));
    state.on_refetch(RefetchReading::Error, calm(), start);
    let mid = start + Duration::from_secs(400);
    assert!(matches!(
        state.on_refetch(live(Some("v1")), calm(), mid),
        RefetchStep::Restart { .. }
    ));
    state.on_refetch(RefetchReading::Error, calm(), mid + Duration::from_secs(1));
    // 600 s after the first error, but only 300 s after the live answer.
    assert_eq!(
        state.on_refetch(
            RefetchReading::Error,
            calm(),
            start + STREAM_END_ERROR_WINDOW + Duration::from_secs(100)
        ),
        RefetchStep::Retry
    );
    assert_eq!(
        state.on_refetch(
            RefetchReading::Error,
            calm(),
            mid + Duration::from_secs(1) + STREAM_END_ERROR_WINDOW
        ),
        RefetchStep::Ended {
            announce: true,
            timed_out: true
        }
    );
}

/// F4: a different id goes back to the outer loop.
#[test]
fn refetch_sends_a_new_broadcast_back_to_the_outer_loop() {
    let mut state = session(Some("video-1"));
    assert_eq!(
        state.on_refetch(live(Some("video-2")), calm(), t0()),
        RefetchStep::NewBroadcast
    );
    let mut state = session(Some("lv100"));
    assert_eq!(
        state.on_refetch(live(Some("lv200")), calm(), t0()),
        RefetchStep::NewBroadcast
    );
    assert!(same_broadcast(Some("lv100"), Some("lv100")));
    assert!(!same_broadcast(Some("lv100"), Some("lv200")));
}

#[test]
fn new_broadcast_exit_skips_end_danmaku() {
    use FfmpegLoopExitReason as R;
    assert_eq!(
        end_action(R::NewBroadcast, false, false, true, true),
        EndAction::SkipNewBroadcast
    );
}

/// F1 (a)/(c): flags and bumps from before the session (e.g. a standby
/// demoted while idle, then promoted) do not cancel; 直播结束 goes out.
#[test]
fn stale_stop_restart_from_before_the_session_does_not_cancel() {
    let stale = end_signals(42, 42, true, true);
    assert_eq!(end_recheck_cancel(stale), None);
    let mut state = session(Some("v1"));
    assert_eq!(
        state.on_refetch(RefetchReading::Offline, stale, t0()),
        RefetchStep::Ended {
            announce: true,
            timed_out: false
        }
    );
    assert_eq!(
        end_action(FfmpegLoopExitReason::SourceEnded, true, false, false, true),
        EndAction::AnnounceEnd { bili_live: true }
    );
}

/// F2: a stop or restart during the recheck both skip the end danmaku.
#[test]
fn end_check_cancel_skips_end_danmaku() {
    use FfmpegLoopExitReason as R;
    for restart in [false, true] {
        assert!(restart_exit_should_skip_end_danmaku(R::EndCheckCancelled {
            restart
        }));
    }
}

#[test]
fn end_action_keeps_intentional_skips() {
    use FfmpegLoopExitReason as R;
    let restart = R::IntentionalRestart {
        target_m3u8_available: true,
    };
    for (source, bili) in [(false, true), (false, false), (true, true)] {
        assert_eq!(
            end_action(R::ClusterHandoff, false, false, source, bili),
            EndAction::SkipHandoff
        );
        assert_eq!(
            end_action(restart, false, false, source, bili),
            EndAction::SkipRestart
        );
        assert_eq!(
            end_action(
                R::EndCheckCancelled { restart: false },
                true,
                false,
                source,
                bili
            ),
            EndAction::SkipEndCheckCancelled
        );
        assert_eq!(
            end_action(R::BiliStopped, true, false, source, bili),
            EndAction::SkipManualStop
        );
        assert_eq!(
            end_action(R::SourceEnded, false, true, source, bili),
            EndAction::SkipWarning
        );
    }
}

#[test]
fn end_action_announces_end_whether_or_not_room_is_live() {
    use FfmpegLoopExitReason as R;
    assert_eq!(
        end_action(R::SourceEnded, false, false, false, true),
        EndAction::AnnounceEnd { bili_live: true }
    );
    // Cause 2: the room already stopped no longer means silence.
    assert_eq!(
        end_action(R::SourceEnded, false, false, false, false),
        EndAction::AnnounceEnd { bili_live: false }
    );
    assert_eq!(
        end_action(R::BiliStopped, false, false, false, false),
        EndAction::AnnounceEnd { bili_live: false }
    );
    // Source still live: interrupted, or the room stopped from elsewhere.
    assert_eq!(
        end_action(
            R::IntentionalRestart {
                target_m3u8_available: false
            },
            false,
            false,
            true,
            true
        ),
        EndAction::AnnounceInterrupted
    );
    assert_eq!(
        end_action(R::BiliStopped, false, false, true, false),
        EndAction::BiliStoppedQuietly
    );
}

#[test]
fn end_cause_follows_the_room_and_never_ends_a_live_one() {
    // Skipped exits that keep the room live produce no 下播 at all.
    for action in [
        EndAction::SkipHandoff,
        EndAction::SkipRestart,
        EndAction::SkipNewBroadcast,
        EndAction::SkipEndCheckCancelled,
        EndAction::AnnounceInterrupted,
        EndAction::AnnounceEnd { bili_live: true },
    ] {
        assert_eq!(end_cause(action, true), None, "{action:?}");
        assert_eq!(end_cause(action, false), None, "{action:?}");
    }
    // A warning with the room still live is not an end.
    assert_eq!(end_cause(EndAction::SkipWarning, true), None);
    assert_eq!(
        end_cause(EndAction::SkipWarning, false),
        Some(BroadcastEndCause::WarningCut)
    );
    // Every offline-room action names its cause.
    assert_eq!(
        end_cause(EndAction::SkipManualStop, false),
        Some(BroadcastEndCause::ManualStop)
    );
    assert_eq!(
        end_cause(EndAction::AnnounceEnd { bili_live: false }, false),
        Some(BroadcastEndCause::SourceEnded)
    );
    assert_eq!(
        end_cause(EndAction::BiliStoppedQuietly, false),
        Some(BroadcastEndCause::BiliStopped)
    );
}

/// A room that closes after its source ended was not taken away by B站:
/// the session has nothing left to relay, so the 下播 names the source.
#[test]
fn room_offline_edge_names_the_source_that_ended() {
    assert_eq!(
        room_offline_cause(true),
        BroadcastEndCause::SourceEnded,
        "a source that ended and was not replaced is the cause"
    );
    assert_eq!(
        room_offline_cause(false),
        BroadcastEndCause::BiliStopped,
        "a room that closes while a source is live ended on its own"
    );
}

#[test]
fn end_danmaku_text_and_the_auto_stop_delay() {
    assert_eq!(
        end_danmaku_text("示例", true),
        "示例 直播结束，可使用弹幕指令进行换台"
    );
    assert_eq!(end_danmaku_text("示例", false), "示例 直播结束");
    assert_eq!(
        auto_stop_delay(8 * 3600, 3, 30),
        Duration::ZERO,
        "a session past the threshold stops immediately"
    );
    assert_eq!(
        auto_stop_delay(2 * 3600, 3, 30),
        Duration::from_secs(30),
        "a shorter session waits one monitor interval"
    );
    assert_eq!(
        auto_stop_delay(3 * 3600, 3, 30),
        Duration::ZERO,
        "at the threshold it is already long enough"
    );
    assert_eq!(
        auto_stop_delay(2 * 3600, 5, 30),
        Duration::from_secs(30),
        "a raised threshold keeps the wait"
    );
    assert_eq!(auto_stop_delay(0, 1, 0), Duration::from_secs(1));
}

#[test]
fn restart_skip_requires_replacement_m3u8() {
    assert!(restart_exit_should_skip_end_danmaku(
        FfmpegLoopExitReason::IntentionalRestart {
            target_m3u8_available: true,
        }
    ));

    assert!(!restart_exit_should_skip_end_danmaku(
        FfmpegLoopExitReason::IntentionalRestart {
            target_m3u8_available: false,
        }
    ));
    assert!(!restart_exit_should_skip_end_danmaku(
        FfmpegLoopExitReason::SourceEnded
    ));
    assert!(restart_exit_should_skip_end_danmaku(
        FfmpegLoopExitReason::ClusterHandoff
    ));
    assert!(restart_exit_should_skip_end_danmaku(
        FfmpegLoopExitReason::EndCheckCancelled { restart: false }
    ));
}

#[test]
fn ffmpeg_exit_failure_counts_only_when_streams_remain_live() {
    assert!(ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        true,
        false,
        false,
        false,
        false
    ));

    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        false,
        true,
        false,
        false,
        false,
        false
    ));
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        false,
        false,
        false,
        false,
        false
    ));
}

#[test]
fn unknown_ffmpeg_exit_is_not_failure_or_success() {
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Unknown,
        true,
        true,
        false,
        false,
        false,
        false
    ));
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::IdleDrain,
        true,
        true,
        false,
        false,
        false,
        false
    ));
}

#[cfg(unix)]
#[test]
fn ffmpeg_exit_result_requires_an_observed_status() {
    use ffmpeg::{FfmpegRunExit, FfmpegStopReason};
    use std::os::unix::process::ExitStatusExt;

    assert_eq!(
        FfmpegExitResult::from_exit(FfmpegRunExit::default()),
        FfmpegExitResult::Unknown
    );
    for (raw_status, expected) in [
        (0, FfmpegExitResult::Success),
        (7 << 8, FfmpegExitResult::Failure),
        (15, FfmpegExitResult::Failure),
    ] {
        assert_eq!(
            FfmpegExitResult::from_exit(FfmpegRunExit {
                status: Some(std::process::ExitStatus::from_raw(raw_status)),
                stop_reason: None,
                terminated_by_supervisor: false,
            }),
            expected
        );
    }
    for (stop_reason, expected) in [
        (FfmpegStopReason::IdleDrain, FfmpegExitResult::IdleDrain),
        (FfmpegStopReason::Stalled, FfmpegExitResult::Failure),
        (FfmpegStopReason::StartupFailed, FfmpegExitResult::Failure),
    ] {
        assert_eq!(
            FfmpegExitResult::from_exit(FfmpegRunExit {
                status: None,
                stop_reason: Some(stop_reason),
                terminated_by_supervisor: false,
            }),
            expected
        );
    }
    assert_eq!(
        FfmpegExitResult::from_exit(FfmpegRunExit {
            status: Some(std::process::ExitStatus::from_raw(7 << 8)),
            stop_reason: Some(FfmpegStopReason::IdleDrain),
            terminated_by_supervisor: false,
        }),
        FfmpegExitResult::Failure
    );
    assert_eq!(
        FfmpegExitResult::from_exit(FfmpegRunExit {
            status: Some(std::process::ExitStatus::from_raw(9)),
            stop_reason: Some(FfmpegStopReason::IdleDrain),
            terminated_by_supervisor: true,
        }),
        FfmpegExitResult::IdleDrain
    );
    assert_eq!(
        FfmpegExitResult::from_exit(FfmpegRunExit {
            status: Some(std::process::ExitStatus::from_raw(9)),
            stop_reason: None,
            terminated_by_supervisor: true,
        }),
        FfmpegExitResult::Unknown
    );
    assert_eq!(
        FfmpegExitResult::from_exit(FfmpegRunExit {
            status: Some(std::process::ExitStatus::from_raw(0)),
            stop_reason: Some(FfmpegStopReason::Stalled),
            terminated_by_supervisor: false,
        }),
        FfmpegExitResult::Failure
    );
}

#[test]
fn ffmpeg_exit_failure_ignores_intentional_stops() {
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        true,
        true,
        false,
        false,
        false
    ));
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        true,
        false,
        true,
        false,
        false
    ));
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        true,
        false,
        false,
        true,
        false
    ));
    assert!(!ffmpeg_exit_should_count_as_failure(
        FfmpegExitResult::Failure,
        true,
        true,
        false,
        false,
        false,
        true
    ));
}

#[test]
fn priority_eligibility_rejects_banned_titles_before_overlay() {
    let keywords = vec!["asmr".to_owned()];
    let mut ordinary = test_stream_candidate(StreamPlatform::Youtube, true);
    ordinary.channel_id = "ordinary".into();
    let mut priority = test_stream_candidate(StreamPlatform::Youtube, true);
    priority.channel_id = "priority".into();
    priority.title = Some("ASMR stream".into());
    assert_eq!(
        exclude_banned_stream(&mut priority, &keywords).as_deref(),
        Some("asmr")
    );
    assert!(!priority.is_live);
    let selected = overlay_priority(ordinary, priority);
    assert_eq!(selected.channel_id, "ordinary");
    assert!(!selected.is_priority);
}

#[test]
fn stream_title_joins_topic_and_title() {
    let mut stream = test_stream_candidate(StreamPlatform::Youtube, true);
    stream.topic = Some("Just Chatting".to_string());
    stream.title = Some("雑談".to_string());
    assert_eq!(stream.stream_title().as_deref(), Some("Just Chatting 雑談"));
}
#[test]
fn status_message_update_ignores_small_time_only_changes() {
    let last = "YT: channel 未直播，计划于 2026-07-04 12:00:00 开始，";
    let current = "YT: channel 未直播，计划于 2026-07-04 12:04:00 开始，";

    assert!(!should_update_status_message(last, current));
}

#[test]
fn status_message_update_keeps_non_time_changes() {
    let last = "YT: channel 未直播，计划于 2026-07-04 12:00:00 开始，";
    let current = "YT: channel 未直播，计划于 2026-07-04 12:04:00 开始，new title";

    assert!(should_update_status_message(last, current));
}

#[test]
fn priority_probe_respects_restart_toggle_and_current_target() {
    let mut cfg: Config = serde_json::from_value(serde_json::json!({
        "auto_cover": false, "enable_anti_collision": false, "interval": 10,
        "bililive": {"enable_danmaku_command": false, "room": 1, "bili_rtmp_url": "", "bili_rtmp_key": ""},
        "youtube": {}, "twitch": {}, "enable_lol_monitor": false, "anti_collision_list": {},
        "priority_channel": {"enabled": true, "channel_name": "priority", "youtube_channel_id": "id"}
    })).unwrap();
    let warnings = bilistream::plugins::danmaku::warning::WarningTracker::default();
    let clear = warnings.snapshot();
    let other = BroadcastSource::new("YT", "priority", "other", None);
    let current_priority = BroadcastSource::new("YT", "other name", "id", None);
    assert!(!should_probe_priority(&cfg, &other, &clear));
    cfg.priority_channel.auto_restart = true;
    assert!(should_probe_priority(&cfg, &other, &clear));
    assert!(!should_probe_priority(&cfg, &current_priority, &clear));
    cfg.priority_channel.enabled = false;
    assert!(!should_probe_priority(&cfg, &other, &clear));
}
