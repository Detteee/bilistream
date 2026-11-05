//! One planned application restart path. Stream restarts and ordinary shutdown
//! deliberately remain separate operations.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::{adopt_before_services, take_pending, wait_for_push_exit};
#[cfg(all(target_os = "linux", not(feature = "tauri-build")))]
pub(crate) use linux::{
    preflight_candidate, request, request_candidate_with, reserve_update_restart, PinnedCandidate,
};

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

static CLI_ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: LazyLock<Mutex<RestartStatus>> = LazyLock::new(|| {
    let mut random = [0u8; 16];
    let boot_id = if getrandom::fill(&mut random).is_ok() {
        random.iter().map(|byte| format!("{byte:02x}")).collect()
    } else {
        format!("{}-{}", std::process::id(), crate::storage::now())
    };
    Mutex::new(RestartStatus {
        boot_id,
        state: "idle".into(),
        stream_preserved: false,
        reason: None,
    })
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartStatus {
    pub(crate) boot_id: String,
    pub(crate) state: String,
    pub(crate) stream_preserved: bool,
    pub(crate) reason: Option<String>,
}

pub(crate) fn supported() -> bool {
    cfg!(all(target_os = "linux", not(feature = "tauri-build")))
        && CLI_ENABLED.load(Ordering::Acquire)
}

pub(crate) fn status() -> RestartStatus {
    STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[cfg(target_os = "linux")]
fn set_status(state: &str, preserved: bool, reason: Option<&str>) {
    let mut status = STATE.lock().unwrap_or_else(|error| error.into_inner());
    status.state = state.to_owned();
    status.stream_preserved = preserved;
    status.reason = reason.map(str::to_owned);
    drop(status);
    #[cfg(not(feature = "tauri-build"))]
    if state == "failed" {
        crate::updater::program_restart_failed();
    }
}

/// CLI calls this before creating its Tokio runtime. Hidden guardian/probe
/// modes never construct application services or open the installation Store.
#[doc(hidden)]
pub fn early_entry() -> std::io::Result<Option<i32>> {
    #[cfg(target_os = "linux")]
    {
        CLI_ENABLED.store(true, Ordering::Release);
        linux::early_entry()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(None)
    }
}
