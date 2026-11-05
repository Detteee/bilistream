//! One verified, still-open relay crosses a planned process replacement.
//! This is private handoff state, never a public/history response or an import.

#[cfg(any(target_os = "linux", test))]
use super::Control;
#[cfg(target_os = "linux")]
use super::HANDLE;
use super::{SessionGuard, OPEN_ROOM, OPEN_SEQ, SEQ};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
#[cfg(any(target_os = "linux", test))]
use std::time::Duration;
#[cfg(any(target_os = "linux", test))]
use tokio::sync::oneshot;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Continuation {
    pub(super) version: u8,
    pub(super) database: PathBuf,
    pub(super) node: String,
    pub(super) boot: i64,
    pub(super) seq: u64,
    pub(super) session: SessionIdentity,
    pub(super) run: RunIdentity,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionIdentity {
    pub id: i64,
    pub eid: String,
    pub started_at: i64,
    pub room: Option<i64>,
    pub platform: String,
    pub channel_id: String,
    pub source_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunIdentity {
    pub id: i64,
    pub eid: String,
    pub number: u64,
    pub started_at: i64,
}

impl Continuation {
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn seq(&self) -> u64 {
        self.seq
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn run(&self) -> u64 {
        self.run.number
    }

    pub(crate) fn room(&self) -> u64 {
        self.session.room.unwrap_or(0).max(0) as u64
    }

    pub(super) fn guard(&self) -> SessionGuard {
        restore_guard(self.seq, self.room())
    }
}

fn restore_guard(seq: u64, room: u64) -> SessionGuard {
    SEQ.fetch_max(seq, Ordering::Relaxed);
    OPEN_SEQ.store(0, Ordering::Release);
    OPEN_ROOM.store(room, Ordering::Release);
    OPEN_SEQ.store(seq, Ordering::Release);
    SessionGuard { seq, done: false }
}

/// Flush the already-emitted prefix and prove this exact active run is durable.
/// Historical unrelated telemetry loss is not a permanent restart prohibition.
#[cfg(target_os = "linux")]
pub(crate) async fn prepare_continuation(
    seq: u64,
    run: u64,
    timeout: Duration,
) -> Result<Option<Continuation>, String> {
    let handle = HANDLE.get().ok_or("统计写入线程尚未启动")?;
    if !handle.shared.enabled {
        return Ok(None);
    }
    tokio::time::timeout(timeout, async {
        let (ack, received) = oneshot::channel();
        handle
            .control
            .send(Control::PrepareContinuation { seq, run, ack })
            .await
            .map_err(|_| "统计写入线程已停止")?;
        received
            .await
            .map_err(|_| "统计接续准备未完成".to_string())?
            .map(Some)
    })
    .await
    .map_err(|_| "统计接续准备超时".to_string())?
}

#[cfg(test)]
mod tests;
