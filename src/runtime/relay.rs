use super::*;

/// The m3u8 refetch after ffmpeg exits. No client means no source: offline.
/// `video_id` is the stream being pushed; only YouTube uses it.
pub(super) async fn refetch_source(
    client: &Option<SourceClient<'_>>,
    video_id: Option<&str>,
) -> RefetchReading {
    match client {
        Some(client) => RefetchReading::from_result(client.try_status(video_id).await),
        None => RefetchReading::Offline,
    }
}

/// Updates the Bilibili live cover from the source stream's thumbnail in the
/// background.
pub(super) fn spawn_cover_update(
    cfg: &Config,
    platform: &str,
    channel_id: &str,
    channel_name: &str,
    stream_id: Option<String>,
) {
    let cfg = cfg.clone();
    // Owned identity: the spawned task outlives this pass's borrows.
    let identity = format!(
        "[{}] {}",
        safe_text(platform, 8),
        safe_text(channel_name, 64)
    );
    let platform = platform.to_string();
    let channel_id = channel_id.to_string();
    tokio::spawn(async move {
        let proxy = match platform.as_str() {
            "YT" => cfg.youtube.proxy.clone(),
            "TW" => cfg.twitch.proxy.clone(),
            "NC" => cfg.niconico.proxy.clone(),
            _ => None,
        };
        match get_thumbnail(&platform, &channel_id, stream_id.as_deref(), proxy).await {
            Ok(cover_path) if !cover_path.is_empty() => {
                if let Err(e) = bilibili::bili_change_cover(&cfg, &cover_path).await {
                    tracing::error!(
                        "{identity} B站直播间封面替换失败：{}",
                        safe_diagnostic(&e.to_string())
                    );
                } else {
                    tracing::info!("{identity} B站直播间封面替换成功");
                }
            }
            Ok(_) => {
                tracing::warn!("{identity} 跳过封面更新：缩略图下载失败");
            }
            Err(e) => {
                tracing::error!(
                    "{identity} 获取缩略图失败：{}",
                    safe_diagnostic(&e.to_string())
                );
            }
        }
    });
}

/// What [`align_bili_room`] needs of the selected source and the room this pass
/// already observed. Grouped so the helper does not take twelve parameters.
pub(super) struct BiliAlign<'a> {
    pub(super) is_live: bool,
    pub(super) title: &'a str,
    pub(super) area_id: u64,
    pub(super) area_v2: u64,
    pub(super) cfg_title: &'a str,
    pub(super) platform: &'a str,
    pub(super) channel_id: &'a str,
    pub(super) channel_name: &'a str,
    pub(super) video_id_changed: bool,
    pub(super) current_video_id: Option<&'a str>,
}

/// Match the B站 room to the source this pass selected: startLive if the room
/// is down, otherwise update title/area/cover.
///
/// `RestartPass` is the startLive failure paths that used to `continue 'outer`.
/// The config-changed check after this block stays at the call site.
pub(super) enum AlignBiliRoom {
    RestartPass,
    Ready { history_area_v2: Option<u64> },
}

pub(super) async fn align_bili_room(
    cfg: &mut bilistream::config::Config,
    stream_log: &FfmpegStreamIdentity,
    align: BiliAlign<'_>,
) -> AlignBiliRoom {
    let mut history_area_v2 = align.is_live.then_some(align.area_id);
    if !align.is_live {
        tracing::info!("{stream_log} B站房间未开播，准备开播");
        let area_name = area_label(align.area_v2);

        match bili_start_live(cfg, align.area_v2).await {
            Ok(_) => {
                history_area_v2 = Some(align.area_v2);
                if align.title != align.cfg_title {
                    if let Err(e) = bili_change_live_title(cfg, align.cfg_title).await {
                        tracing::error!("{stream_log} B站直播标题变更失败：{}", e);
                    }
                }
                // 开播 notice (Addendum A) is recorded once the source
                // for this pass is selected and the room is live (see
                // `notify::live_source` below), so it carries the same
                // source the push uses.
                tracing::info!(
                    "{stream_log} B站房间已开播；分区：{}，等待推流进程",
                    safe_text(&area_name, 48)
                );
                recover_mutex_lock(&LAST_BANNED_KEYWORD_WARNING, "last banned keyword warning")
                    .clear();
            }
            Err(e) => {
                let error = e.to_string();
                let message = error
                    .strip_prefix(BILI_START_TEMP_BAN_PREFIX)
                    .unwrap_or(&error);
                tracing::error!("{stream_log} B站开播失败；{}", safe_diagnostic(message));
                // 60031 does not include the end time. A room_init lock with
                // lock_till waits; only an untimed ban shuts the monitors off.
                if error.starts_with(BILI_START_TEMP_BAN_PREFIX)
                    && wait_out_bili_room_lock(cfg.bililive.room).await
                {
                    return AlignBiliRoom::RestartPass;
                }
                if error.starts_with(BILI_START_TEMP_BAN_PREFIX)
                    && disable_monitors_after_bili_start_temp_ban(cfg)
                {
                    tracing::warn!("检测到B站异常开播限制，已关闭 YouTube、Twitch 和优先频道监控");
                    crate::history::emit(crate::history::EventKind::BiliStartRestricted {
                        detail: safe_text(message, 160),
                    });
                    if let Err(save_err) = save_config(cfg).await {
                        tracing::error!("保存配置失败：{}", save_err);
                    }
                }
                tracing::warn!("{stream_log} 本次开播未完成，下轮监控重试");
                wait_config_update_or_timeout(Duration::from_secs(cfg.interval)).await;
                return AlignBiliRoom::RestartPass;
            }
        }

        if cfg.auto_cover
            && (align.title != align.cfg_title
                || align.area_id != align.area_v2
                || align.video_id_changed)
        {
            spawn_cover_update(
                cfg,
                align.platform,
                align.channel_id,
                align.channel_name,
                align.current_video_id.map(str::to_owned),
            );
        }
    } else {
        if align.title != align.cfg_title {
            if let Err(e) = bili_change_live_title(cfg, align.cfg_title).await {
                tracing::error!("{stream_log} B站直播标题变更失败：{}", e);
            } else {
                tracing::info!(
                    "{stream_log} B站直播标题已更新；{} → {}",
                    safe_text(align.title, 32),
                    safe_text(align.cfg_title, 32)
                );
                // title is 【转播】频道名
                let bili_channel_name = align.title.split("【转播】").last().unwrap();
                if bili_channel_name != align.channel_name {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Err(e) = send_danmaku(
                        cfg,
                        &format!("换台：{} → {}", bili_channel_name, align.channel_name),
                    )
                    .await
                    {
                        tracing::error!("{stream_log} 换台提示弹幕发送失败：{}", e);
                    }
                }
            }
        }
        if align.area_id != align.area_v2 {
            if let Err(e) = update_area(align.area_id, align.area_v2).await {
                tracing::error!("{stream_log} B站分区更新失败：{}", e);
            } else {
                history_area_v2 = Some(align.area_v2);
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(e) = bili_change_live_title(cfg, align.cfg_title).await {
                    tracing::error!("{stream_log} B站直播标题变更失败：{}", e);
                }
            }
        }
        if cfg.auto_cover
            && (align.title != align.cfg_title
                || align.area_id != align.area_v2
                || align.video_id_changed)
        {
            spawn_cover_update(
                cfg,
                align.platform,
                align.channel_id,
                align.channel_name,
                align.current_video_id.map(str::to_owned),
            );
        }
    }
    AlignBiliRoom::Ready { history_area_v2 }
}

/// Per-platform ffmpeg inputs for one push, keyed by the platform code the pass
/// carries. These three matches used to sit in the middle of the ffmpeg loop,
/// where they were 31 lines of repetitive arms.
pub(super) struct PlatformPushOptions {
    pub(super) proxy: Option<String>,
    pub(super) crop: Option<(u32, u32, u32, u32)>,
    pub(super) cache: bilistream::config::FfmpegCache,
}

pub(super) fn platform_push_options(
    cfg: &bilistream::config::Config,
    platform: &str,
    channel_id: &str,
    episode_id: Option<&str>,
) -> PlatformPushOptions {
    let crop = |c: &Option<bilistream::config::CropConfig>| {
        bilistream::crop::ffmpeg_rect_for(c, channel_id, episode_id)
    };
    // The fallbacks match the original three matches exactly: an unknown platform
    // gets no proxy and no crop, and reads the Twitch cache settings.
    match platform {
        "YT" => PlatformPushOptions {
            proxy: cfg.youtube.proxy.clone(),
            crop: crop(&cfg.youtube.crop),
            cache: cfg.youtube.ffmpeg_cache.clone(),
        },
        "TW" => PlatformPushOptions {
            proxy: cfg.twitch.proxy.clone(),
            crop: crop(&cfg.twitch.crop),
            cache: cfg.twitch.ffmpeg_cache.clone(),
        },
        "NC" => PlatformPushOptions {
            proxy: cfg.niconico.proxy.clone(),
            crop: crop(&cfg.niconico.crop),
            cache: cfg.niconico.ffmpeg_cache.clone(),
        },
        _ => PlatformPushOptions {
            proxy: None,
            crop: None,
            cache: cfg.twitch.ffmpeg_cache.clone(),
        },
    }
}

/// The LoL monitor refuses a stream whose title carries a banned word: stop the
/// Bilibili broadcast (the room is offline because of the keyword, not because
/// the source went away), then tell the caller to wait. Returns true when this
/// pass must not push the stream.
pub(super) async fn rejected_by_keyword(
    cfg: &bilistream::config::Config,
    monitor: &LolMonitor,
    bili_is_live: bool,
) -> bool {
    let Some(word) = monitor.invalid_word().await else {
        return false;
    };
    tracing::error!("检测到非法词汇：{}，不转播", word);
    if bili_is_live {
        match bili_stop_live(cfg).await {
            Ok(()) => bilistream::notify::live_ended(BroadcastEndCause::ContentRejected),
            Err(error) => tracing::error!("停止 B 站直播失败：{}", error),
        }
    }
    true
}

/// Wait for this FFmpeg session to exit while sampling whether data is actually
/// moving.
///
/// The sampling is the point: only time during which data moves may clear the
/// stream-end error window (N1), so a stalled session that exits cleanly still
/// counts as a failure.
#[cfg(not(target_os = "linux"))]
pub(super) async fn wait_for_push_exit(
    session: Option<ffmpeg::FfmpegSession>,
) -> (Option<std::process::ExitStatus>, PushMovingTime) {
    let mut push_moving = PushMovingTime::default();
    let exit_status = match session {
        Some(session) => {
            let wait = ffmpeg::wait_ffmpeg_session(session);
            tokio::pin!(wait);
            let mut tick = tokio::time::interval(PUSH_SAMPLE_INTERVAL);
            loop {
                tokio::select! {
                    status = &mut wait => break status,
                    _ = tick.tick() => {
                        push_moving.sample(std::time::Instant::now(), current_push_sample());
                    }
                }
            }
        }
        None => None,
    };
    (exit_status, push_moving)
}

/// Attach the monitors that watch one push: the LoL keyword monitor when this
/// stream has one, and the priority-channel monitor that keeps the priority
/// source's URL warm. Both take the session they observe.
pub(super) async fn attach_push_monitors(
    session: ffmpeg::FfmpegSession,
    stream_log: &FfmpegStreamIdentity,
    lol_monitor: Option<LolMonitor>,
    selected_stream: &StreamCandidate,
) {
    if let Some(monitor) = lol_monitor {
        ffmpeg::spawn_session_task(
            session,
            Box::pin(monitor.run(session, stream_log.session_label(Some(session)))),
        )
        .await;
    }
    ffmpeg::spawn_session_task(
        session,
        Box::pin(monitor_priority_channel_background(
            selected_stream.source_identity(),
            session,
            stream_log.session_label(Some(session)),
        )),
    )
    .await;
}

/// What the pass knew when the push ended. Distinct from [`EndSignals`], which is
/// the end-recheck input; field names match the locals the loop used before, so
/// the restart logic below reads unchanged.
pub(super) struct PushEndSignals {
    pub(super) bili_is_live: bool,
    pub(super) manual_restart_requested: bool,
    pub(super) manual_stop_requested: bool,
    pub(super) config_updated_now: bool,
    pub(super) warning_skip_now: bool,
}

/// Gather the signals that decide whether an FFmpeg exit counts as a failure, and
/// record that decision with the cluster. A failed Bilibili status read counts as
/// "still live" so a network blip cannot turn a real stream end into an error.
pub(super) async fn collect_end_signals(
    cfg: &bilistream::config::Config,
    channel_name: &str,
    current_is_live: bool,
    ffmpeg_exit: FfmpegExitResult,
) -> (PushEndSignals, bool) {
    let bili_is_live = fetch_bili_live_status_logged(cfg.bililive.room)
        .await
        .map(|status| status.is_live)
        .unwrap_or(true);
    let signals = PushEndSignals {
        bili_is_live,
        manual_restart_requested: was_manual_restart(),
        manual_stop_requested: was_manual_stop(),
        config_updated_now: is_config_updated(),
        warning_skip_now: should_skip_due_to_warning(channel_name),
    };
    let count_failure = ffmpeg_exit_should_count_as_failure(
        ffmpeg_exit,
        current_is_live,
        signals.bili_is_live,
        signals.manual_restart_requested,
        signals.manual_stop_requested,
        signals.config_updated_now,
        signals.warning_skip_now,
    );
    cluster::record_stream_exit(!count_failure);
    (signals, count_failure)
}

/// What one end-recheck outcome means for the pass that is pushing.
pub(super) struct RefetchOutcome {
    pub(super) current_is_live: bool,
    pub(super) new_m3u8_url: Option<String>,
    /// Whether the 直播结束 notice still needs to go out for this broadcast.
    pub(super) end_announce: bool,
    pub(super) source_ended: bool,
    pub(super) new_broadcast: bool,
    pub(super) end_check_cancel: Option<EndRecheckCancel>,
}

/// Interpret one end-recheck step: log what happened, and say whether the pass
/// keeps pushing, whether the source ended, and whether the whole broadcast is
/// over.
///
/// The source ending is not the room ending: the room stays live for the 换台
/// window, and the session's 下播 goes out when the room itself goes offline.
pub(super) fn interpret_refetch_step(
    step: RefetchStep,
    stream_log: &FfmpegStreamIdentity,
) -> RefetchOutcome {
    let mut outcome = RefetchOutcome {
        current_is_live: true,
        new_m3u8_url: None,
        end_announce: false,
        source_ended: false,
        new_broadcast: false,
        end_check_cancel: None,
    };
    match step {
        RefetchStep::Restart { m3u8_url } => outcome.new_m3u8_url = m3u8_url,
        RefetchStep::Retry => {
            tracing::warn!("{stream_log} 源状态请求失败，按网络错误重试推流");
        }
        RefetchStep::Ended {
            announce,
            timed_out,
        } => {
            if timed_out {
                tracing::warn!(
                    "{stream_log} 源状态请求连续失败 {} 秒且无在线回应，按直播结束处理",
                    STREAM_END_ERROR_WINDOW.as_secs()
                );
            } else {
                tracing::info!("{stream_log} 直播已结束：源播放列表刷新未找到直播");
            }
            outcome.current_is_live = false;
            outcome.end_announce = announce;
            outcome.source_ended = true;
        }
        RefetchStep::NewBroadcast => outcome.new_broadcast = true,
        RefetchStep::Cancelled(cancel) => {
            outcome.current_is_live = false;
            outcome.end_check_cancel = Some(cancel);
        }
    }
    outcome
}

/// A Niconico program that answered offline is over, and the channel listing
/// keeps reporting it 放送中 for minutes afterwards. Tell the ended-program
/// registry so that program reads offline wherever a status is taken; without
/// this the stale `OnAir` outranks a live YouTube (see [`select_stream`]) and
/// the ended program is relayed again as a new Bilibili broadcast.
///
/// Only a reading that positively said offline may call this: a request that
/// failed, or an end inferred from the error window, proves nothing.
pub(super) fn remember_ended_program(platform: StreamPlatform, stream_id: Option<&str>) {
    if platform != StreamPlatform::Niconico {
        return;
    }
    let Some(live_id) = stream_id.filter(|id| !id.is_empty()) else {
        return;
    };
    tracing::info!("Niconico 节目 {} 已结束，15 分钟内不再转播该 lv", live_id);
    bilistream::plugins::niconico_ended::note_ended(live_id);
}

/// Read the two live states the end decision needs: the source's and the room's.
///
/// `SourceEnded` is the refetch miss itself; reading the source once more could
/// flap 结束 back into 中断, so it is taken as ended without a second read. Every
/// other exit reads the source strictly — only a positive offline statement
/// counts, and a failed request reads as still live. The Bilibili read treats an
/// error the same way, so a network blip cannot produce a wrong status message.
pub(super) async fn read_end_live_states(
    cfg: &bilistream::config::Config,
    exit_reason: FfmpegLoopExitReason,
    source_client: &Option<SourceClient<'_>>,
    video_id: Option<&str>,
) -> EndLiveStates {
    let (current_is_live, source_answered_offline) = match exit_reason {
        FfmpegLoopExitReason::SourceEnded => (false, false),
        _ => match refetch_source(source_client, video_id).await {
            RefetchReading::Offline => (false, true),
            _ => (true, false),
        },
    };
    let bili = fetch_bili_live_status_logged(cfg.bililive.room).await;
    EndLiveStates {
        current_is_live,
        source_answered_offline,
        bili_is_live: bili.as_ref().map(|status| status.is_live).unwrap_or(true),
        bili_live_start_ts: bili.ok().and_then(|status| status.live_start_ts),
    }
}

/// The live states the end check read once. The auto-stop threshold reuses
/// Bilibili's `live_start_ts` instead of paying for a second status call.
pub(super) struct EndLiveStates {
    pub(super) current_is_live: bool,
    /// The source positively said it is not live, rather than being unreadable
    /// or taken as ended from the loop's own refetch miss.
    pub(super) source_answered_offline: bool,
    pub(super) bili_is_live: bool,
    pub(super) bili_live_start_ts: Option<i64>,
}

/// What the end announcement needs from the pass that ended.
pub(super) struct EndAnnouncement<'a> {
    pub(super) exit_reason: FfmpegLoopExitReason,
    pub(super) session_generation: u64,
    pub(super) channel_name: &'a str,
    pub(super) session_log: &'a str,
    pub(super) bili_live: bool,
    /// The room's live start from the same pass's status read; `None` when
    /// Bilibili did not report it, which counts as a short session.
    pub(super) bili_live_start_ts: Option<i64>,
    /// Whether the 直播结束 notice still needs to go out for this broadcast.
    pub(super) end_announce: bool,
}

/// Announce the end of a stream whose source is positively offline: mark the
/// session ended through the shared state, send the 结束弹幕 once, then auto-stop
/// the still-live room (see `auto_stop_delay`).
///
/// `end_announce` is consumed here: it decides whether the 结束弹幕 still has to
/// go out, and the value it takes afterwards is not read by anyone.
pub(super) async fn announce_stream_end(
    cfg: &bilistream::config::Config,
    state: &mut PassState,
    ctx: EndAnnouncement<'_>,
) {
    let EndAnnouncement {
        exit_reason,
        session_generation,
        channel_name,
        session_log,
        bili_live,
        bili_live_start_ts,
        mut end_announce,
    } = ctx;
    // B站 stopped first (or another exit) with the source
    // positively offline: mark it ended through the same
    // state, with the same active-node and generation checks.
    if exit_reason != FfmpegLoopExitReason::SourceEnded {
        let node_active = !cfg.cluster.enabled || cluster::local_monitoring_allowed(cfg);
        let signals = post_loop_end_signals(
            exit_reason,
            current_end_signals(session_generation, node_active),
        );
        let ended = state.stream_end.mark_ended(signals);
        end_announce = ended.unwrap_or(false);
    }
    if bili_live {
        tracing::debug!("{session_log} 已确认源直播结束，B站房间仍开播");
    } else {
        tracing::debug!("{session_log} 已确认源直播结束，B站房间已停播");
    }
    // One shared ended state drives the 换台 gate (and with
    // it the page's 切换 button) and the danmaku. A node that
    // lost the active role since the miss does neither.
    let node_active = !cfg.cluster.enabled || cluster::local_monitoring_allowed(cfg);
    let gate = state
        .stream_end
        .commands_gate(cfg.bililive.enable_danmaku_command, node_active);
    if gate {
        enable_danmaku_commands(true);
    }
    let send_result = if node_active && end_announce {
        let execution_epoch = crate::cluster::execution_epoch();
        let account = crate::config::load_config_snapshot()
            .ok()
            .and_then(|current| {
                crate::danmaku_bot::account::snapshot(&current)
                    .ok()
                    .flatten()
            });
        if gate {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let text = end_danmaku_text(channel_name, cfg.bililive.enable_danmaku_command);
        crate::danmaku_bot::transport::send_mechanical_guarded(
            cfg,
            &text,
            std::sync::Arc::new(move || {
                crate::cluster::execution_epoch() == execution_epoch
                    && end_recheck_cancel(current_end_signals(session_generation, true)).is_none()
                    && crate::config::load_config_snapshot().is_ok_and(|current| {
                        account
                            .as_ref()
                            .is_some_and(|account| account.is_current(&current))
                    })
            }),
        )
        .await
        .map(|_| ())
        .map_err(|error| -> Box<dyn std::error::Error> { error })
    } else {
        tracing::debug!("{session_log} 本节点非活动或本场已发送结束弹幕，不再发送");
        Ok(())
    };
    if let Err(e) = send_result {
        if crate::plugins::bilibili::danmaku_diagnostic(e.as_ref()).is_none() {
            if bili_live {
                tracing::error!("下播弹幕发送失败：{}", safe_diagnostic(&e.to_string()));
            } else {
                tracing::info!(
                    "{session_log} B站房间已停播，结束弹幕未发送：{}",
                    safe_diagnostic(&e.to_string())
                );
            }
        }
    }

    // The source is positively offline; see `stop_room_after_source_end`.
    if bili_live {
        stop_room_after_source_end(cfg, session_log, channel_name, bili_live_start_ts).await;
    }
}

/// Close a still-live B站 room after its source ended: a silent room gets
/// flagged as 挂机/录播 and cut later, so a long session stops at once and a
/// short one gets one monitor interval in case a new source takes over.
pub(super) async fn stop_room_after_source_end(
    cfg: &bilistream::config::Config,
    session_log: &str,
    channel_name: &str,
    bili_live_start_ts: Option<i64>,
) {
    if !cfg.auto_stop_after_source_end {
        tracing::debug!("{session_log} 源结束后自动停播已关闭；B站房间保持开播");
        return;
    }
    let live_secs = bili_live_start_ts
        .map(|start| (crate::storage::now() as i64 - start).max(0))
        .unwrap_or(0);
    let wait = auto_stop_delay(live_secs, cfg.auto_stop_threshold_hours, cfg.interval);
    if wait.is_zero() {
        tracing::info!(
            "{session_log} {channel_name} 直播已结束（已播 {} 小时，超过阈值 {} 小时）：立即自动停播B站直播间",
            live_secs / 3600,
            cfg.auto_stop_threshold_hours
        );
    } else {
        tracing::info!(
            "{session_log} {channel_name} 直播已结束：{} 秒后自动停播B站直播间（避免挂机判定）",
            wait.as_secs()
        );
        tokio::time::sleep(wait).await;
        if cfg.cluster.enabled && !cluster::local_monitoring_allowed(cfg) {
            tracing::info!("{session_log} 等待期间本节点失去执行权；跳过自动停播");
            return;
        }
    }
    match bili_stop_live(cfg).await {
        Ok(()) => {
            tracing::info!("{session_log} 已自动停播B站直播间");
            bilistream::notify::live_ended(BroadcastEndCause::AutoStop);
        }
        Err(e) => tracing::error!("{session_log} 自动停播失败：{}", e),
    }
}

/// Everything the push loop needs from the pass that selected a source.
///
/// Fourteen values, but they travel as one struct: the loop is the longest phase
/// of the pass, and threading them positionally would be unreadable.
pub(super) struct PushLoop<'a> {
    pub(super) cfg: &'a bilistream::config::Config,
    pub(super) platform: &'a str,
    pub(super) channel_id: &'a str,
    pub(super) channel_name: &'a str,
    pub(super) cfg_title: &'a str,
    /// The area the history row is opened with, aligned earlier in the pass.
    pub(super) history_area_v2: Option<u64>,
    pub(super) current_video_id: Option<&'a str>,
    pub(super) stream_log: &'a FfmpegStreamIdentity,
    pub(super) cluster_stream: &'a ClusterStreamIdentity,
    pub(super) selected_stream: &'a StreamCandidate,
    pub(super) source_client: &'a Option<SourceClient<'a>>,
    /// By value: the loop rewrites it when the source rotates its playlist URL.
    pub(super) ffmpeg_source: FfmpegSource,
    pub(super) ffmpeg_log_level: &'a str,
    pub(super) lol_monitor: Option<LolMonitor>,
}

/// What the push loop leaves for the pass that called it.
pub(super) struct PushLoopOutcome {
    pub(super) exit_reason: FfmpegLoopExitReason,
    pub(super) last_session: Option<ffmpeg::FfmpegSession>,
    /// The stop/restart generation the loop last captured: the end decision needs it.
    pub(super) session_generation: u64,
    /// Whether the 直播结束 notice still has to go out for this broadcast.
    pub(super) end_announce: bool,
}

/// Run one selected source to its end.
///
/// Starts ffmpeg, attaches the monitors, waits for the session, then decides why
/// the push stopped: cluster handoff, a new broadcast, the source ending, the room
/// stopping, a manual restart, or an ordinary retry. It returns the outcome rather
/// than acting on it, so the pass keeps the end handling in one place.
pub(super) async fn run_push_loop(
    ctx: PushLoop<'_>,
    state: &mut PassState,
    history_session: &mut Option<crate::history::SessionGuard>,
    mut resumed: Option<(ffmpeg::FfmpegSession, PushMovingTime)>,
) -> PushLoopOutcome {
    let PushLoop {
        cfg,
        platform,
        channel_id,
        channel_name,
        cfg_title,
        history_area_v2,
        current_video_id,
        stream_log,
        cluster_stream,
        selected_stream,
        source_client,
        mut ffmpeg_source,
        ffmpeg_log_level,
        lol_monitor,
    } = ctx;
    let mut session_generation = capture_session_generation();
    let mut last_session = None;
    let mut end_announce = false;
    let exit_reason = loop {
        if !cluster::local_may_push(cfg, Some(cluster_stream.clone())) {
            set_manual_restart();
            stop_ffmpeg().await;
            break FfmpegLoopExitReason::ClusterHandoff;
        }

        let (session, run_history, moving, resumed_run) =
            if let Some((run, moving)) = resumed.take() {
                #[cfg(target_os = "linux")]
                let history = ffmpeg::handoff::current_run_history(run)
                    .await
                    .unwrap_or_default();
                #[cfg(not(target_os = "linux"))]
                let history = ffmpeg::FfmpegRunHistory::default();
                (Some(run), history, moving, true)
            } else {
                let PlatformPushOptions { proxy, crop, cache } =
                    platform_push_options(cfg, platform, channel_id, current_video_id);
                session_generation = capture_session_generation();
                let run_history = ffmpeg::FfmpegRunHistory::default();
                let session = ffmpeg(ffmpeg::FfmpegRequest {
                    room_id: cfg.bililive.room.max(0) as u64,
                    rtmp_url: cfg.bililive.bili_rtmp_url.clone(),
                    rtmp_key: cfg.bililive.bili_rtmp_key.clone(),
                    source: ffmpeg_source.clone(),
                    proxy,
                    log_level: ffmpeg_log_level.to_string(),
                    crop,
                    cache: FfmpegCacheOptions {
                        enabled: cache.enabled,
                        latency_secs: cache.latency_secs,
                    },
                    identity: stream_log.clone().with_history(run_history.clone()),
                })
                .await;
                if let Some(run) = session {
                    let guard = history_session.get_or_insert_with(|| {
                        crate::history::SessionGuard::start_with_area(
                            cfg,
                            platform,
                            channel_id,
                            channel_name,
                            Some(cfg_title),
                            history_area_v2,
                            current_video_id,
                        )
                    });
                    guard.run_started(run.id());
                    run_history.attach(guard.seq(), run.id());
                }
                (session, run_history, PushMovingTime::default(), false)
            };
        last_session = session;
        if !resumed_run {
            if let Some(session) = session {
                attach_push_monitors(session, stream_log, lol_monitor.clone(), selected_stream)
                    .await;
            }
        }
        #[cfg(target_os = "linux")]
        let (exit_status, push_moving) = restart::wait_for_push_exit(
            session,
            &PushLoop {
                cfg,
                platform,
                channel_id,
                channel_name,
                cfg_title,
                history_area_v2,
                current_video_id,
                stream_log,
                cluster_stream,
                selected_stream,
                source_client,
                ffmpeg_source: ffmpeg_source.clone(),
                ffmpeg_log_level,
                lol_monitor: lol_monitor.clone(),
            },
            state,
            history_session.as_ref(),
            moving,
        )
        .await;
        #[cfg(not(target_os = "linux"))]
        let (exit_status, push_moving) = {
            let _ = moving;
            wait_for_push_exit(session).await
        };

        // The supervisor owns child exit diagnostics. None can also
        // mean declined startup or an intentional/obsolete session.
        let ffmpeg_exit_at = bilistream::storage::now();
        let run_exit = run_history.exit(exit_status);
        let ffmpeg_exit = FfmpegExitResult::from_exit(run_exit);

        // Check if stream is still live before restarting
        tokio::time::sleep(Duration::from_secs(2)).await;

        // The end of the stream is this refetch failing to find the
        // source live: no new m3u8. Same signal as the page's 切换.
        let node_active = !cfg.cluster.enabled || cluster::local_monitoring_allowed(cfg);
        state.stream_end.on_push_ended(push_moving.moving);
        let reading = refetch_source(source_client, current_video_id).await;
        // A positive offline reading is the program ending even when a stop or
        // restart arrives while the answer is in flight: the cancellation decides
        // how this loop exits, not whether the end is remembered.
        let offline = matches!(&reading, RefetchReading::Offline);
        let step = state.stream_end.on_refetch(
            reading,
            current_end_signals(session_generation, node_active),
            std::time::Instant::now(),
        );
        let outcome = interpret_refetch_step(step, stream_log);
        // Only a source that answered offline is an end; having no client at
        // all is not an answer.
        if offline && source_client.is_some() {
            remember_ended_program(selected_stream.platform, current_video_id);
        }
        end_announce = outcome.end_announce;
        let RefetchOutcome {
            current_is_live,
            new_m3u8_url,
            source_ended,
            new_broadcast,
            end_check_cancel,
            ..
        } = outcome;
        let (
            PushEndSignals {
                bili_is_live,
                manual_restart_requested,
                config_updated_now,
                ..
            },
            count_ffmpeg_exit_failure,
        ) = collect_end_signals(cfg, channel_name, current_is_live, ffmpeg_exit).await;
        if let (Some(guard), Some(run)) = (history_session.as_ref(), session) {
            guard.run_exited_with_diagnostic_at(
                ffmpeg_exit_at,
                run.id(),
                run_exit.status.and_then(|status| status.code()),
                run_exit.status.map(|status| status.success()),
                count_ffmpeg_exit_failure,
                run_history.diagnostic().as_deref(),
            );
        }

        match end_check_cancel {
            Some(EndRecheckCancel::ClusterHandoff) => {
                set_manual_restart();
                stop_ffmpeg().await;
                break FfmpegLoopExitReason::ClusterHandoff;
            }
            Some(EndRecheckCancel::ManualRestart) => {
                break FfmpegLoopExitReason::EndCheckCancelled { restart: true };
            }
            Some(EndRecheckCancel::ManualStop) => {
                break FfmpegLoopExitReason::EndCheckCancelled { restart: false };
            }
            None => {}
        }
        if new_broadcast {
            break FfmpegLoopExitReason::NewBroadcast;
        }

        if source_ended {
            break FfmpegLoopExitReason::SourceEnded;
        }

        if !bili_is_live {
            break FfmpegLoopExitReason::BiliStopped;
        }

        // Check if manual restart was requested (force immediate restart)
        if manual_restart_requested {
            let exit_reason = FfmpegLoopExitReason::IntentionalRestart {
                target_m3u8_available: new_m3u8_url.is_some(),
            };
            break exit_reason;
        }

        // Check if config was updated (channel switch)
        if config_updated_now || !bilistream::config::config_is_current(cfg) {
            tracing::debug!(
                "{stream_log} 已检测到配置更新，源直播仍在线，沿用本次目标直到源直播结束"
            );
            // Don't break, let the stream continue until it naturally ends
        }

        // YouTube/Twitch HLS playlist URLs can rotate mid-live.
        // Niconico's lv is the program id (like a YouTube video id) and
        // does not change for one stream, so piped ingest is left as-is.
        if let FfmpegSource::HlsUrl(url) = &mut ffmpeg_source {
            if let Some(new_url) = new_m3u8_url {
                if new_url != *url {
                    tracing::debug!("{stream_log} 源播放地址已更新，下次启动使用新地址");
                    *url = new_url;
                }
            }
        }

        // Stream is still live but ffmpeg exited, restart it
        tracing::info!(
            "{} 源直播仍在线，1 秒后重试推流",
            stream_log.session_label(session)
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    PushLoopOutcome {
        exit_reason,
        last_session,
        session_generation,
        end_announce,
    }
}

/// Shared continuation and completion of a selected source. A retained first
/// run enters the ordinary wait/end path without replaying source preparation.
pub(super) struct SelectedRelay<'a> {
    pub(super) cfg: &'a mut Config,
    pub(super) selected_stream: &'a StreamCandidate,
    pub(super) source_client: &'a Option<SourceClient<'a>>,
    pub(super) stream_log: &'a FfmpegStreamIdentity,
    pub(super) cluster_stream: &'a ClusterStreamIdentity,
    pub(super) title: &'a str,
    pub(super) area: Option<u64>,
    pub(super) source: FfmpegSource,
    pub(super) log_level: &'a str,
    pub(super) lol_monitor: Option<LolMonitor>,
}

pub(super) async fn run_selected_relay(
    relay: SelectedRelay<'_>,
    state: &mut PassState,
    resumed: Option<(
        ffmpeg::FfmpegSession,
        Option<crate::history::SessionGuard>,
        PushMovingTime,
    )>,
) {
    let SelectedRelay {
        cfg,
        selected_stream,
        source_client,
        stream_log,
        cluster_stream,
        title: cfg_title,
        area: history_area_v2,
        source: ffmpeg_source,
        log_level: ffmpeg_log_level,
        lol_monitor,
    } = relay;
    let platform = selected_stream.platform.code();
    let channel_id = selected_stream.channel_id.as_str();
    let channel_name = selected_stream.channel_name.as_str();
    let current_video_id = selected_stream.stream_id.clone();
    let (first, mut history_session) = match resumed {
        Some((session, guard, moving)) => (Some((session, moving)), guard),
        None => (None, None),
    };
    let PushLoopOutcome {
        exit_reason: ffmpeg_loop_exit_reason,
        last_session,
        session_generation,
        end_announce,
    } = run_push_loop(
        PushLoop {
            cfg,
            platform,
            channel_id,
            channel_name,
            cfg_title,
            history_area_v2,
            current_video_id: current_video_id.as_deref(),
            stream_log,
            cluster_stream,
            selected_stream,
            source_client,
            ffmpeg_source,
            ffmpeg_log_level,
            lol_monitor,
        },
        state,
        &mut history_session,
        first,
    )
    .await;
    let session_log = stream_log.session_label(last_session);
    // Demotion and the execution watchdog also signal MANUAL_RESTART.
    // Report the current gate without changing restart/cleanup decisions.
    let execution_block = cluster::local_monitoring_block_reason(cfg);
    log_ffmpeg_loop_exit(
        &session_log,
        ffmpeg_loop_exit_reason,
        execution_block.as_deref(),
    );

    // Check the actual reason for ffmpeg loop exit
    let manual_stop = was_manual_stop();
    if let Some(guard) = history_session.take() {
        guard.finish(history_end_reason(ffmpeg_loop_exit_reason, manual_stop));
    }
    if matches!(ffmpeg_loop_exit_reason, FfmpegLoopExitReason::BiliStopped) {
        crate::history::on_bili_stopped(cfg);
    }
    let manual_restart = was_manual_restart();
    let warning_skip = should_skip_due_to_warning(channel_name);
    let restart_exit_should_skip_danmaku =
        restart_exit_should_skip_end_danmaku(ffmpeg_loop_exit_reason);

    if manual_restart {
        clear_manual_restart();
    }
    if manual_stop
        && !restart_exit_should_skip_danmaku
        && !matches!(ffmpeg_loop_exit_reason, FfmpegLoopExitReason::BiliStopped)
    {
        clear_manual_stop();
    }

    if matches!(
        ffmpeg_loop_exit_reason,
        FfmpegLoopExitReason::SourceEnded | FfmpegLoopExitReason::NewBroadcast
    ) {
        if let Some(slot) = bilistream::crop::slot(cfg, platform) {
            if bilistream::crop::on_source_over(slot, channel_id, current_video_id.as_deref()) {
                tracing::info!("源直播结束，清除裁剪设置");
                persist_crop_config(cfg).await;
            }
        }
    }

    // Stop priority monitoring when ffmpeg loop ends
    cluster::clear_local_stream();

    // SourceEnded is the refetch miss itself; reading the source once
    // more could flap back and turn 结束 into 中断.
    // Other exits read the source strictly: only a positive offline
    // statement counts; a failed request reads as still live.
    let EndLiveStates {
        current_is_live,
        source_answered_offline,
        bili_is_live,
        bili_live_start_ts,
    } = read_end_live_states(
        cfg,
        ffmpeg_loop_exit_reason,
        source_client,
        current_video_id.as_deref(),
    )
    .await;
    // The loop may have ended without the refetch inside it reaching a
    // positive offline answer (it errored, or ffmpeg died first) and the
    // read above is where the end is finally seen. Record it here too:
    // this is the same first-hand evidence, and the next pass would
    // otherwise re-select the program off a listing that still lags.
    if source_answered_offline {
        remember_ended_program(selected_stream.platform, current_video_id.as_deref());
    }

    let action = end_action(
        ffmpeg_loop_exit_reason,
        manual_stop,
        warning_skip,
        current_is_live,
        bili_is_live,
    );
    // The source is confirmed ended with the room still live: this
    // session now has nothing to relay, so a room that closes before a
    // new source arrives closed because the source ended. Recorded for
    // the next pass's edge detector, cleared by the next relayed source.
    if matches!(action, EndAction::AnnounceEnd { bili_live: true }) {
        state.source_ended = true;
    }
    if matches!(
        action,
        EndAction::SkipHandoff
            | EndAction::SkipRestart
            | EndAction::SkipEndCheckCancelled
            | EndAction::SkipNewBroadcast
            | EndAction::SkipManualStop
    ) && manual_stop
    {
        clear_manual_stop();
    }
    // One 下播 for the session, from the action that left the room
    // offline. `LiveLedger::end` only closes an open session and the
    // first cause wins, so an earlier precise cause (a warning or a
    // manual stop) is never overwritten.
    if let Some(cause) = end_cause(action, bili_is_live) {
        bilistream::notify::live_ended(cause);
    }
    match action {
        EndAction::SkipHandoff => {
            tracing::debug!("{session_log} 集群交接，跳过结束弹幕");
        }
        EndAction::SkipRestart => {
            tracing::debug!("{session_log} 主动重启或切换，跳过结束弹幕");
        }
        EndAction::SkipNewBroadcast => {
            tracing::debug!("{session_log} 源频道新直播，跳过结束弹幕");
        }
        EndAction::SkipEndCheckCancelled => {
            tracing::debug!("{session_log} 确认结束期间收到停止或重启，跳过结束弹幕");
        }
        EndAction::SkipManualStop => {
            tracing::debug!("{session_log} 主动停止，跳过结束弹幕");
        }
        EndAction::SkipWarning => {
            tracing::info!("{session_log} 因B站警告或切断结束转播");
        }
        EndAction::AnnounceEnd { bili_live } => {
            announce_stream_end(
                cfg,
                state,
                EndAnnouncement {
                    exit_reason: ffmpeg_loop_exit_reason,
                    session_generation,
                    channel_name,
                    session_log: &session_log,
                    bili_live,
                    bili_live_start_ts,
                    end_announce,
                },
            )
            .await;
        }
        EndAction::BiliStoppedQuietly => {
            tracing::debug!("{session_log} 已确认B站房间停止直播");
            if cfg.bililive.enable_danmaku_command {
                enable_danmaku_commands(true);
            }
        }
        EndAction::AnnounceInterrupted => {
            // Both streams are still live - this was likely a technical issue
            tracing::info!("{session_log} 推流会话已结束，源直播与B站房间仍在线，返回监听");
            if cfg.bililive.enable_danmaku_command {
                enable_danmaku_commands(true);
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(e) = send_danmaku(
                    cfg,
                    &format!("{} 流传输中断，可使用弹幕指令进行换台", channel_name),
                )
                .await
                {
                    tracing::error!(
                        "流中断提示弹幕发送失败：{}",
                        safe_diagnostic(&e.to_string())
                    );
                }
            }
        }
    }
}
