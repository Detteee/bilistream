//! One holder-owned recent-frame window. Sampling is independent of paid replies.
use super::{account, llm, policy, Context, Guard, Room};
use crate::cluster::live_frame::Request;
use crate::plugins::ffmpeg::frame::{self, Capture, FrameCursor, FrameOrigin};
use crate::storage::Store;
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

const PERIOD: Duration = Duration::from_secs(15);
const TTL: Duration = llm::live::FRAME_TTL;
const CAPTURE_LIMIT: Duration = Duration::from_secs(8);
const MAX_FRAMES: usize = llm::live::MAX_FRAMES;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(super) struct State {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    enabled: bool,
    reason: &'static str,
    producer: Option<String>,
    policy_revision: Option<u64>,
    cursor: Option<FrameCursor>,
    observed: Option<Instant>,
    origin: Option<FrameOrigin>,
    frames: VecDeque<llm::live::Frame>,
    generation: u64,
    serial: u64,
    flight: Option<(u64, watch::Sender<bool>)>,
    next: Option<Instant>,
    failures: u32,
}

impl Inner {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cursor = None;
        self.observed = None;
        self.origin = None;
        self.frames.clear();
    }

    fn expire(&mut self, now: Instant) {
        self.frames
            .retain(|frame| now.saturating_duration_since(frame.observed_at) < TTL);
        if self
            .observed
            .is_some_and(|at| now.saturating_duration_since(at) >= TTL)
        {
            // Loss of observation continuity requires a new baseline, not a
            // new source. An already adopted historical frame keeps its guard.
            self.observed = None;
        }
    }

    fn apply(&mut self, result: io::Result<Capture>, requested: Instant, now: Instant) {
        self.expire(now);
        match result {
            Ok(Capture::Warming(cursor)) => {
                if self
                    .cursor
                    .as_ref()
                    .is_some_and(|known| !known.same_generation(&cursor))
                {
                    self.invalidate();
                }
                if self.cursor.as_ref().is_some_and(|known| {
                    known.same_generation(&cursor) && cursor.sequence < known.sequence
                }) {
                    // Keep the high watermark through a producer playlist
                    // rollback; replayed old segments cannot become fresh.
                    self.observed = Some(requested);
                    self.reason = "unchanged";
                    self.next = Some(now + PERIOD);
                    return;
                }
                self.cursor = Some(cursor);
                self.observed = Some(requested);
                self.reason = "warming";
                self.failures = 0;
            }
            Ok(Capture::Unchanged(cursor)) if self.cursor.as_ref() == Some(&cursor) => {
                self.observed = Some(requested);
                self.reason = "unchanged";
                self.failures = 0;
            }
            Ok(Capture::Ready(frame))
                if self.observed.is_some()
                    && self.cursor.as_ref().is_some_and(|known| {
                        known.same_generation(&frame.cursor)
                            && frame.cursor.sequence > known.sequence
                    }) =>
            {
                self.cursor = Some(frame.cursor);
                self.observed = Some(requested);
                self.origin = Some(frame.origin);
                self.frames.push_back(llm::live::Frame {
                    jpeg: frame.jpeg.into(),
                    sampled_at: frame.sampled_at_ms / 1000,
                    observed_at: requested,
                });
                while self.frames.len() > MAX_FRAMES
                    || self.frames.iter().map(|f| f.jpeg.len()).sum::<usize>() > MAX_BYTES
                {
                    self.frames.pop_front();
                }
                self.reason = "ready";
                self.failures = 0;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                self.reason = "busy";
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                self.reason = "capture_timeout";
                self.failures = self.failures.saturating_add(1);
            }
            _ => {
                // A missing/deleted segment or failed decode is not evidence
                // that the source changed. Re-baseline without cancelling a
                // frozen historical observation from the admitted turn.
                self.observed = None;
                self.reason = "cache_unavailable";
                self.failures = self.failures.saturating_add(1);
            }
        }
        self.next = Some(now + PERIOD * (1u32 << self.failures.min(2)));
    }
}

impl State {
    pub(super) fn stop(&self, reason: &'static str) {
        let mut held = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, cancel)) = &held.flight {
            let _ = cancel.send(true);
        }
        held.enabled = false;
        held.reason = reason;
        held.producer = None;
        held.next = None;
        held.invalidate();
    }

    pub(super) fn status(&self) -> serde_json::Value {
        let mut held = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        held.expire(Instant::now());
        let age = held
            .frames
            .back()
            .map(|f| f.observed_at.elapsed().as_secs());
        serde_json::json!({
            "enabled":held.enabled,"ready":age.is_some(),
            "state":if !held.enabled {"disabled"} else if age.is_some() {"ready"}
                else if held.reason == "warming" {"warming"} else {"unavailable"},
            "reason":if held.reason.is_empty() {"disabled"} else {held.reason},
            "last_sample_age_secs":age,"frames":held.frames.len(),
        })
    }

    fn handle(&self, guard: Guard, cfg: Arc<crate::config::Config>) -> llm::live::Handle {
        let state = Arc::clone(&self.inner);
        llm::live::Handle::new(move || {
            if !guard() {
                return None;
            }
            let (frames, source, cursor, generation, producer) = {
                let mut held = state.lock().unwrap_or_else(|p| p.into_inner());
                held.expire(Instant::now());
                if !held.enabled || held.frames.is_empty() {
                    return None;
                }
                let origin = held.origin.as_ref()?;
                let source = format!(
                    "转播源近期缓存画面；{} · {}；来源频道 {}；画面与观众播放可能有偏移",
                    origin.source.platform, origin.source.channel_name, origin.source.channel_id,
                )
                .chars()
                .take(240)
                .collect();
                (
                    held.frames.iter().cloned().collect(),
                    source,
                    held.cursor.clone()?,
                    held.generation,
                    held.producer.clone()?,
                )
            };
            let original = Arc::clone(&guard);
            let observed = Arc::clone(&state);
            let check_local = producer == cfg.cluster.node_id;
            let config = Arc::clone(&cfg);
            let current: Guard = Arc::new(move || {
                original()
                    && target(&config).as_ref() == Some(&producer)
                    && observed
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .generation
                        == generation
                    && (!check_local || frame::is_current(&cursor))
            });
            if !current() {
                return None;
            }
            Some(llm::live::Snapshot {
                frames,
                source,
                current,
            })
        })
    }
}

pub(super) fn handle(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    guard: &Guard,
) -> Option<llm::live::Handle> {
    let held = room.lock().unwrap_or_else(|p| p.into_inner());
    let enabled = held
        .view
        .inner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .enabled;
    enabled.then(|| held.view.handle(Arc::clone(guard), Arc::clone(&ctx.cfg)))
}

fn target(cfg: &crate::config::Config) -> Option<String> {
    if cfg.cluster.enabled {
        crate::cluster::current_active_owner()
    } else {
        Some(cfg.cluster.node_id.clone())
    }
}

pub(super) fn maintain(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    account: &account::AccountSnapshot,
    policy: &policy::Policy,
    guard: &Guard,
) {
    let state = Arc::clone(&room.lock().unwrap_or_else(|p| p.into_inner()).view.inner);
    let reason = if !policy.live_view {
        Some("disabled")
    } else if !policy.enabled {
        Some("assistant_disabled")
    } else if !guard() || (ctx.cfg.cluster.enabled && !super::sync::reconciled()) {
        Some("holder_unavailable")
    } else {
        let usable = ctx.settings.load().ok().is_some_and(|s| {
            llm::live::available(&llm::plan_routes(&s.config.0.llm, &s.llm_providers))
        });
        (!usable).then_some("vision_unconfigured")
    };
    if let Some(reason) = reason {
        let held = room.lock().unwrap_or_else(|p| p.into_inner());
        held.view.stop(reason);
        held.view
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .enabled = policy.live_view;
        return;
    }
    let Some(producer) = target(&ctx.cfg) else {
        room.lock()
            .unwrap_or_else(|p| p.into_inner())
            .view
            .stop("source_unavailable");
        return;
    };
    let at = Instant::now();
    let (serial, request, mut cancellation) = {
        let mut held = state.lock().unwrap_or_else(|p| p.into_inner());
        held.enabled = true;
        held.expire(at);
        let revision = ctx.store.revision(policy::RECORD).ok().flatten();
        if held.producer.as_ref() != Some(&producer) || held.policy_revision != revision {
            if let Some((_, cancel)) = &held.flight {
                let _ = cancel.send(true);
            }
            held.invalidate();
            held.producer = Some(producer.clone());
            held.policy_revision = revision;
            held.next = None;
        }
        if held.flight.is_some() || held.next.is_some_and(|next| next > at) {
            return;
        }
        let (cancel, cancellation) = watch::channel(false);
        held.serial = held.serial.wrapping_add(1);
        let serial = held.serial;
        held.flight = Some((serial, cancel));
        let request = Request {
            room_id: account.room_id,
            known: held.observed.and(held.cursor.clone()),
        };
        (serial, request, cancellation)
    };
    let ctx = ctx.clone();
    let original = Arc::clone(guard);
    let active = producer.clone();
    let authority_cfg = Arc::clone(&ctx.cfg);
    let current: Guard =
        Arc::new(move || original() && target(&authority_cfg).as_ref() == Some(&active));
    let store = Arc::clone(&ctx.store);
    let local = ctx.cfg.cluster.node_id.clone();
    let cfg = Arc::clone(&ctx.cfg);
    tokio::spawn(async move {
        let _flight = SamplingFlight {
            state: Arc::clone(&state),
            serial,
        };
        let deadline = at + CAPTURE_LIMIT;
        let cancelled = async move {
            loop {
                if *cancellation.borrow_and_update() {
                    return;
                }
                if cancellation.changed().await.is_err() {
                    return;
                }
            }
        };
        let result = if producer == local {
            capture_entry(
                store,
                cfg,
                &local,
                request,
                Arc::clone(&current),
                deadline,
                cancelled,
            )
            .await
        } else {
            tokio::select! {
                biased;
                _=cancelled => Err(io::Error::from(io::ErrorKind::Interrupted)),
                result=crate::cluster::live_frame::fetch(store, &producer, request, CAPTURE_LIMIT) => result,
            }
        };
        let mut held = state.lock().unwrap_or_else(|p| p.into_inner());
        if held.flight.as_ref().is_some_and(|(id, _)| *id == serial) {
            held.flight = None;
            if current() && held.enabled && held.producer.as_ref() == Some(&producer) {
                held.apply(result, at, Instant::now());
            }
        }
    });
}

struct SamplingFlight {
    state: Arc<Mutex<Inner>>,
    serial: u64,
}

impl Drop for SamplingFlight {
    fn drop(&mut self) {
        let mut held = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if held
            .flight
            .as_ref()
            .is_some_and(|(id, _)| *id == self.serial)
        {
            held.flight = None;
        }
    }
}

/// Both local sampling and the signed handler enter through this exact admission.
async fn capture_entry(
    store: Arc<Store>,
    cfg: Arc<crate::config::Config>,
    requester: &str,
    request: Request,
    current: Guard,
    deadline: Instant,
    cancelled: impl std::future::Future<Output = ()> + Send,
) -> io::Result<Capture> {
    request.validate()?;
    let producer = producer_guard(store, cfg, requester, request.room_id, current)?;
    let permit = crate::notify::media::try_acquire()
        .ok_or_else(|| io::Error::from(io::ErrorKind::WouldBlock))?;
    frame::capture(
        frame::CaptureRequest {
            room_id: request.room_id,
            known: request.known,
            max_pixels: crate::notify::media::MAX_PIXELS,
        },
        deadline,
        producer,
        cancelled,
        permit,
    )
    .await
}

fn producer_guard(
    store: Arc<Store>,
    cfg: Arc<crate::config::Config>,
    requester: &str,
    room: u64,
    current: Guard,
) -> io::Result<Guard> {
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let (policy, policy_revision) = policy::load(&store)?;
    if !policy.enabled || !policy.live_view || u64::try_from(cfg.bililive.room).ok() != Some(room) {
        return Err(denied());
    }
    let config_revision = store.revision("config.json")?;
    let account_revision = store.revision(account::RECORD)?;
    let membership = store.revision(crate::cluster::membership::MANIFEST_RECORD)?;
    let local_membership = store.revision(crate::cluster::membership::LOCAL_RECORD)?;
    crate::notify::openid_sync::MemberGuard::capture(&store, requester, None)?;
    let requester = requester.to_owned();
    let guard: Guard = Arc::new(move || {
        current()
            && store.revision("config.json").ok() == Some(config_revision)
            && store.revision(policy::RECORD).ok().flatten().unwrap_or(0) == policy_revision
            && store.revision(account::RECORD).ok() == Some(account_revision)
            && store
                .revision(crate::cluster::membership::MANIFEST_RECORD)
                .ok()
                == Some(membership)
            && store
                .revision(crate::cluster::membership::LOCAL_RECORD)
                .ok()
                == Some(local_membership)
            && matches!(crate::cluster::membership::execution_hold(&store), Ok(None))
            && crate::cluster::local_monitoring_allowed(&cfg)
            && if cfg.cluster.enabled {
                holder_current(&cfg, &requester)
            } else {
                requester == cfg.cluster.node_id
            }
    });
    if !guard() {
        return Err(denied());
    }
    Ok(guard)
}

fn holder_current(cfg: &crate::config::Config, requester: &str) -> bool {
    if crate::notify::local_bot_owner()
        .and_then(|v| v.selected)
        .as_deref()
        != Some(requester)
    {
        return false;
    }
    if requester == cfg.cluster.node_id {
        return super::holder_ready();
    }
    // OwnerView identifies the role; fresh existing heartbeat evidence supplies
    // its liveness. This does not run another election or refresh a stale hint.
    crate::notify::authority::read_digest(cfg, super::now())
        .node(requester)
        .is_some_and(|node| {
            node.fresh
                && !node.stale
                && !node.draining
                && node.notify_capable
                && (node.notify_authority || node.gateway_held == Some(true))
        })
}

/// An accepted peer request owns its work even if its HTTP caller disconnects.
pub(crate) async fn serve(
    store: Arc<Store>,
    requester: &str,
    request: Request,
) -> io::Result<Capture> {
    let doc = store
        .read("config.json")?
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let cfg: crate::config::Config = serde_json::from_value(doc.value)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let cfg = Arc::new(cfg);
    capture_entry(
        store,
        cfg,
        requester,
        request,
        Arc::new(|| true),
        Instant::now() + CAPTURE_LIMIT,
        std::future::pending(),
    )
    .await
}

#[cfg(test)]
mod tests;
