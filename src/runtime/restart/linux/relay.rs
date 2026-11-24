use super::*;
use crate::runtime::{self as rt, Config, FfmpegSource, FfmpegStreamIdentity, PipedIngest};
use sha2::{Digest, Sha256};

#[derive(Debug)]
enum PrepareError {
    ConfigurationChanged,
    HistoryUnavailable,
    MonitoringDenied,
    SessionChanged,
}

impl PrepareError {
    fn message(&self) -> &'static str {
        match self {
            Self::ConfigurationChanged => "推流使用的配置已更新，不能接续原会话",
            Self::HistoryUnavailable => "当前推流的统计记录未能确认接续",
            Self::MonitoringDenied => "当前节点已失去推流执行许可",
            Self::SessionChanged => "准备期间推流会话已变化",
        }
    }

    fn into_io(self) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, self)
    }
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for PrepareError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selected {
    platform: rt::StreamPlatform,
    topic: Option<String>,
    title: Option<String>,
    stream_id: Option<String>,
    channel_name: String,
    channel_id: String,
    area: u64,
    priority: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Transport {
    Hls { url: String },
    Pipe { program: String, args: Vec<String> },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndState {
    key: Option<String>,
    id: Option<String>,
    ended: bool,
    announced: bool,
    errors_ns: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Moving {
    total_ns: u64,
    sampled_ns: Option<u64>,
    bitrate: Option<f32>,
    speed: Option<f32>,
    stream_time: Option<u32>,
}

/// Semantic relay state only. Raw provider config and asynchronous futures are
/// reconstructed by their owners, never serialized into a generic snapshot.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    selected: Selected,
    transport: Transport,
    config_fingerprint: [u8; 32],
    cluster: crate::cluster::ClusterStreamIdentity,
    title: String,
    area: Option<u64>,
    end: EndState,
    room_was_live: bool,
    source_ended: bool,
    moving: Moving,
    lol_player: Option<String>,
}

fn elapsed_ns(instant: Instant, now_ns: u64) -> u64 {
    now_ns.saturating_sub(instant.elapsed().as_nanos().min(u64::MAX as u128) as u64)
}
fn instant_at(timestamp: u64, now_ns: u64) -> io::Result<Instant> {
    if timestamp > now_ns {
        return Err(invalid());
    }
    Instant::now()
        .checked_sub(Duration::from_nanos(now_ns - timestamp))
        .ok_or_else(invalid)
}

fn fingerprint(cfg: &Config) -> io::Result<[u8; 32]> {
    // Equality guard only; serialized values never leave this local function.
    // Include the destination, selected-source controls and safety policies;
    // unrelated UI/notification settings do not make a live relay unadoptable.
    let value = serde_json::json!({
        "room":cfg.bililive.room,"rtmp":cfg.bililive.bili_rtmp_url,"key":cfg.bililive.bili_rtmp_key,
        "youtube":cfg.youtube,"twitch":cfg.twitch,"niconico":cfg.niconico,
        "priority":cfg.priority_channel,"lol":cfg.enable_lol_monitor,
        "lol_interval":cfg.lol_monitor_interval,"riot":cfg.riot_api_key,
        "auto_stop":cfg.auto_stop_after_source_end,"stop_hours":cfg.auto_stop_threshold_hours,
    });
    Ok(Sha256::digest(serde_json::to_vec(&value).map_err(|_| invalid())?).into())
}

impl Snapshot {
    pub(super) fn validate(&self, cfg: &Config) -> io::Result<()> {
        if self.config_fingerprint != fingerprint(cfg)?
            || self.cluster.channel_id != self.selected.channel_id
            || self.cluster.platform != self.selected.platform.code()
            || self.cluster.stream_id != self.selected.stream_id
        {
            return Err(error(
                io::ErrorKind::InvalidData,
                "推流配置已变更，不能接续原会话",
            ));
        }
        Ok(())
    }

    fn capture(
        ctx: &rt::PushLoop<'_>,
        state: &rt::PassState,
        moving: &rt::PushMovingTime,
    ) -> io::Result<Self> {
        let now_ns = os::monotonic_ns()?;
        let selected = ctx.selected_stream;
        let (sampled_ns, sample) = moving
            .last
            .map(|(at, sample)| (Some(elapsed_ns(at, now_ns)), Some(sample)))
            .unwrap_or((None, None));
        Ok(Self {
            selected: Selected {
                platform: selected.platform,
                topic: selected.topic.clone(),
                title: selected.title.clone(),
                stream_id: selected.stream_id.clone(),
                channel_name: selected.channel_name.clone(),
                channel_id: selected.channel_id.clone(),
                area: selected.area_v2,
                priority: selected.is_priority,
            },
            transport: match &ctx.ffmpeg_source {
                FfmpegSource::HlsUrl(url) => Transport::Hls { url: url.clone() },
                FfmpegSource::Piped(ingest) => Transport::Pipe {
                    program: ingest.program.clone(),
                    args: ingest.args.clone(),
                },
            },
            config_fingerprint: fingerprint(ctx.cfg)?,
            cluster: ctx.cluster_stream.clone(),
            title: ctx.cfg_title.to_owned(),
            area: ctx.history_area_v2,
            end: EndState {
                key: state.stream_end.stream_key.clone(),
                id: state.stream_end.stream_id.clone(),
                ended: state.stream_end.ended,
                announced: state.stream_end.announced,
                errors_ns: state
                    .stream_end
                    .errors_since
                    .map(|at| elapsed_ns(at, now_ns)),
            },
            room_was_live: state.bili_room_was_live,
            source_ended: state.source_ended,
            moving: Moving {
                total_ns: moving.moving.as_nanos().min(u64::MAX as u128) as u64,
                sampled_ns,
                bitrate: sample.and_then(|s| s.bitrate_kbps),
                speed: sample.and_then(|s| s.speed),
                stream_time: sample.and_then(|s| s.push_time_secs),
            },
            lol_player: ctx
                .lol_monitor
                .as_ref()
                .map(|monitor| monitor.puuid.clone()),
        })
    }

    fn restore_state(&self, state: &mut rt::PassState) -> io::Result<rt::PushMovingTime> {
        let now_ns = os::monotonic_ns()?;
        state.bili_room_was_live = self.room_was_live;
        state.source_ended = self.source_ended;
        state.stream_end = rt::StreamEndState {
            stream_key: self.end.key.clone(),
            stream_id: self.end.id.clone(),
            ended: self.end.ended,
            announced: self.end.announced,
            errors_since: self
                .end
                .errors_ns
                .map(|ns| instant_at(ns, now_ns))
                .transpose()?,
        };
        Ok(rt::PushMovingTime {
            moving: Duration::from_nanos(self.moving.total_ns),
            last: self
                .moving
                .sampled_ns
                .map(|ns| {
                    Ok::<_, io::Error>((
                        instant_at(ns, now_ns)?,
                        rt::PushSample {
                            bitrate_kbps: self.moving.bitrate,
                            speed: self.moving.speed,
                            push_time_secs: self.moving.stream_time,
                        },
                    ))
                })
                .transpose()?,
        })
    }
}

pub(in crate::runtime) struct ResumedRelay {
    pub(super) relay: Snapshot,
    pub(super) adopted: handoff::AdoptedMedia,
    pub(super) guard: Option<crate::history::SessionGuard>,
}

impl ResumedRelay {
    pub(in crate::runtime) async fn run(
        self,
        state: &mut rt::PassState,
        log_level: &str,
    ) -> io::Result<()> {
        let result = self.run_inner(state, log_level).await;
        if result.is_err() {
            ffmpeg::fence_ffmpeg().await;
            set_status("failed", false, Some("原推流接管失败"));
        }
        result
    }

    async fn run_inner(self, state: &mut rt::PassState, log_level: &str) -> io::Result<()> {
        let Self {
            relay,
            adopted,
            guard,
        } = self;
        let mut cfg = crate::config::load_config().await.map_err(|_| invalid())?;
        relay.validate(&cfg)?;
        let session = adopted.session();
        let moving = relay.restore_state(state)?;
        let transport = match relay.transport {
            Transport::Hls { url } => FfmpegSource::HlsUrl(url),
            Transport::Pipe { program, args } => FfmpegSource::Piped(PipedIngest { program, args }),
        };
        let selected = rt::StreamCandidate {
            platform: relay.selected.platform,
            requested_video_id: if relay.selected.platform == rt::StreamPlatform::Youtube
                && relay.selected.channel_id == cfg.youtube.channel_id
            {
                cfg.youtube.video_id.clone()
            } else {
                None
            },
            is_live: true,
            topic: relay.selected.topic,
            title: relay.selected.title,
            m3u8_url: None,
            piped_ingest: None,
            stream_id: relay.selected.stream_id,
            channel_name: relay.selected.channel_name,
            channel_id: relay.selected.channel_id,
            area_v2: relay.selected.area,
            is_priority: relay.selected.priority,
        };
        let youtube = if selected.platform == rt::StreamPlatform::Youtube {
            Some(crate::plugins::Youtube::new(
                crate::plugins::youtube::YoutubeTarget::new(
                    &selected.channel_id,
                    if selected.channel_id == cfg.youtube.channel_id {
                        cfg.youtube.video_id.as_deref()
                    } else {
                        None
                    },
                )
                .map_err(std::io::Error::other)?,
                std::sync::Arc::new(cfg.clone()),
            ))
        } else {
            None
        };
        let twitch = if selected.platform == rt::StreamPlatform::Twitch {
            Some(crate::plugins::Twitch::new(
                &selected.channel_id,
                cfg.twitch.proxy_region.clone(),
                cfg.twitch.proxy.clone(),
            ))
        } else {
            None
        };
        let niconico = (selected.platform == rt::StreamPlatform::Niconico)
            .then(|| crate::plugins::Niconico::new(&cfg.niconico));
        let source_client = match selected.platform {
            rt::StreamPlatform::Youtube => youtube.as_ref().map(rt::SourceClient::Youtube),
            rt::StreamPlatform::Twitch => twitch.as_ref().map(rt::SourceClient::Twitch),
            rt::StreamPlatform::Niconico => niconico.as_ref().map(rt::SourceClient::Niconico),
        };
        let log = FfmpegStreamIdentity::new(
            &cfg.cluster.node_id,
            selected.platform.code(),
            &selected.channel_name,
            &selected.channel_id,
        )
        .with_episode_id(selected.stream_id.as_deref());
        let lol = relay
            .lol_player
            .and_then(|player| rt::LolMonitor::new(&cfg, player));
        rt::enable_danmaku_commands(false);
        rt::attach_push_monitors(session, &log, lol.clone(), &selected).await;
        finish_adoption(adopted, &cfg).await?;
        crate::runtime::sync_danmaku_client(&cfg).await;
        *rt::recover_mutex_lock(&rt::LAST_VIDEO_ID, "last video id") = selected.stream_id.clone();
        rt::NO_LIVE.store(false, Ordering::Release);
        set_status("resumed", true, None);
        rt::run_selected_relay(
            rt::SelectedRelay {
                cfg: &mut cfg,
                selected_stream: &selected,
                source_client: &source_client,
                stream_log: &log,
                cluster_stream: &relay.cluster,
                title: &relay.title,
                area: relay.area,
                source: transport,
                log_level,
                lol_monitor: lol,
            },
            state,
            Some((session, guard, moving)),
        )
        .await;
        Ok(())
    }
}

/// No success is published until real media has advanced, normal permission has
/// been freshly restored and the guardian acknowledged disarm. The captured
/// deadline remains absolute through all readiness waits.
pub(super) async fn finish_adoption(
    adopted: handoff::AdoptedMedia,
    cfg: &Config,
) -> io::Result<()> {
    let session = adopted.session();
    adopted.await_progress().await?;
    loop {
        if os::monotonic_ns()? >= adopted.deadline_ns() {
            return Err(invalid());
        }
        if crate::cluster::restart::ready_for_completion(cfg, session.id()).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    adopted.complete().await?;
    crate::cluster::restart::complete(cfg, session.id())
}

pub(in crate::runtime) async fn wait_for_push_exit(
    session: Option<ffmpeg::FfmpegSession>,
    ctx: &rt::PushLoop<'_>,
    state: &rt::PassState,
    guard: Option<&crate::history::SessionGuard>,
    mut moving: rt::PushMovingTime,
) -> (Option<std::process::ExitStatus>, rt::PushMovingTime) {
    let Some(session) = session else {
        return (None, moving);
    };
    let wait = ffmpeg::wait_ffmpeg_session(session);
    tokio::pin!(wait);
    let mut tick = tokio::time::interval(rt::PUSH_SAMPLE_INTERVAL);
    loop {
        tokio::select! {
            biased;
            status=&mut wait=>return (status,moving),
            _=REQUESTED.notified()=>{
                if let Some(intent)=take_request(None){
                    restart_active(intent,session,ctx,state,guard,&moving).await;
                }
            },
            _=tick.tick()=>moving.sample(Instant::now(),rt::current_push_sample()),
        }
    }
}

async fn restart_active(
    intent: Intent,
    session: ffmpeg::FfmpegSession,
    ctx: &rt::PushLoop<'_>,
    state: &rt::PassState,
    guard: Option<&crate::history::SessionGuard>,
    moving: &rt::PushMovingTime,
) {
    let Intent {
        candidate,
        _admission,
        ..
    } = intent;
    if let Err(error) = restart_active_inner(candidate, session, ctx, state, guard, moving).await {
        tracing::warn!(
            "保流重启未完成：{}",
            crate::logging::safe_diagnostic(&error.to_string())
        );
        let reason = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<PrepareError>())
            .map_or("保流重启未完成", PrepareError::message);
        set_status("failed", false, Some(reason));
    }
}

async fn restart_active_inner(
    candidate: PinnedCandidate,
    session: ffmpeg::FfmpegSession,
    ctx: &rt::PushLoop<'_>,
    state: &rt::PassState,
    guard: Option<&crate::history::SessionGuard>,
    moving: &rt::PushMovingTime,
) -> io::Result<()> {
    candidate.installed()?;
    if !crate::config::config_is_current(ctx.cfg) {
        return Err(PrepareError::ConfigurationChanged.into_io());
    }
    let relay = Snapshot::capture(ctx, state, moving)?;
    let history = match guard {
        Some(guard) => {
            crate::history::prepare_continuation(guard.seq(), session.id(), STORE_BUDGET)
                .await
                .map_err(|_| PrepareError::HistoryUnavailable.into_io())?
        }
        None => None,
    };
    let grant =
        crate::cluster::restart::prepare(ctx.cfg, session.id(), ctx.cluster_stream.clone())?;
    let mut media = handoff::prepare(session, grant.deadline_monotonic_ns()).await?;
    let outcome = async {
        media.arm_guardian().await?;
        let store = crate::storage::global()?;
        let lock = store.export_restart_lock()?;
        let pause_store = store.clone();
        let _pause =
            tokio::task::spawn_blocking(move || pause_store.pause_for_restart(STORE_BUDGET))
                .await
                .map_err(|_| failed())??;
        if !crate::config::config_is_current(ctx.cfg) {
            return Err(PrepareError::ConfigurationChanged.into_io());
        }
        if !crate::cluster::local_monitoring_allowed(ctx.cfg) {
            return Err(PrepareError::MonitoringDenied.into_io());
        }
        if ffmpeg::current_ffmpeg_session().await != Some(session) {
            return Err(PrepareError::SessionChanged.into_io());
        }
        let capsule = Capsule {
            version: handoff::PROTOCOL_VERSION,
            main: os::process_identity(std::process::id())?,
            executable: candidate.installed()?,
            data_dir: store.data_dir().canonicalize()?,
            lock_fd: lock.as_raw_fd(),
            media: Some(media.snapshot()),
            grant: Some(grant.clone()),
            history,
            relay: Some(relay),
        };
        let image = ExecImage::prepare(candidate, capsule, &media.inherited_fds())?;
        crate::cluster::restart::revalidate(ctx.cfg, &grant, session.id())?;
        let final_guard = media.exec_guard().await?;
        final_guard.run(|| {
            crate::cluster::restart::at_exec(ctx.cfg, &grant, session.id(), || image.execute())
        })
    }
    .await;
    // exec success never reaches here. Reclaim exactly these original children
    // before the unchanged borrowed push-wait future is allowed to continue.
    if media.rollback().await.is_err() {
        ffmpeg::fence_ffmpeg().await;
    } else if ffmpeg::current_ffmpeg_session().await == Some(session) {
        rt::attach_push_monitors(
            session,
            ctx.stream_log,
            ctx.lol_monitor.clone(),
            ctx.selected_stream,
        )
        .await;
    }
    outcome
}
