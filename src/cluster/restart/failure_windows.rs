//! Failure timestamps are safety budgets, not fresh execution permission.
//! Keep their original wall times and the existing retention/pruning rules.
use super::{invalid, ClusterState};
use crate::cluster::fencing::{
    prune_failed_restart_times, prune_recent_times, EXTERNAL_API_FAILURE_RETENTION_SECS,
    FFMPEG_FAILURE_WINDOW_SECS,
};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FailureWindows {
    captured_at: u64,
    external_window_secs: u64,
    restarts: Vec<u64>,
    external_api: Vec<u64>,
}

fn ordered_past(times: &[u64], at: u64) -> bool {
    times.last().is_none_or(|last| *last <= at) && times.windows(2).all(|pair| pair[0] <= pair[1])
}

fn recent(times: &[u64], now: u64, retention: u64) -> &[u64] {
    &times[times.partition_point(|time| now.saturating_sub(*time) > retention)..]
}

impl FailureWindows {
    pub(super) fn capture(
        state: &ClusterState,
        now: u64,
        external_window: u64,
    ) -> io::Result<Self> {
        if !ordered_past(&state.local_failed_restart_times, now)
            || !ordered_past(&state.local_external_api_failure_times, now)
        {
            return Err(invalid());
        }
        // Do not truncate near-threshold evidence to fit. The complete sealed
        // capsule's existing byte limit rejects an oversized handoff safely.
        let mut result = Self {
            captured_at: now,
            external_window_secs: external_window.clamp(1, EXTERNAL_API_FAILURE_RETENTION_SECS),
            restarts: state.local_failed_restart_times.clone(),
            external_api: state.local_external_api_failure_times.clone(),
        };
        prune_failed_restart_times(&mut result.restarts, now);
        prune_recent_times(&mut result.external_api, now, result.external_window_secs);
        Ok(result)
    }

    pub(super) fn valid(&self, now: u64) -> bool {
        (1..=EXTERNAL_API_FAILURE_RETENTION_SECS).contains(&self.external_window_secs)
            && self.captured_at <= now
            && ordered_past(&self.restarts, self.captured_at)
            && ordered_past(&self.external_api, self.captured_at)
    }

    pub(super) fn unchanged(&self, state: &ClusterState, now: u64) -> bool {
        self.valid(now)
            && ordered_past(&state.local_failed_restart_times, now)
            && ordered_past(&state.local_external_api_failure_times, now)
            && recent(&self.restarts, now, FFMPEG_FAILURE_WINDOW_SECS)
                == recent(
                    &state.local_failed_restart_times,
                    now,
                    FFMPEG_FAILURE_WINDOW_SECS,
                )
            && recent(&self.external_api, now, self.external_window_secs)
                == recent(
                    &state.local_external_api_failure_times,
                    now,
                    self.external_window_secs,
                )
    }

    pub(super) fn restore(&self, state: &mut ClusterState, now: u64) {
        state.local_failed_restart_times = self.restarts.clone();
        state.local_external_api_failure_times = self.external_api.clone();
        prune_failed_restart_times(&mut state.local_failed_restart_times, now);
        prune_recent_times(
            &mut state.local_external_api_failure_times,
            now,
            self.external_window_secs,
        );
        state.local_failed_restarts = state.local_failed_restart_times.len() as u32;
        state.local_external_api_failures = state.local_external_api_failure_times.len() as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_prunes_original_timestamps_and_new_failures_refuse_final_exec() {
        let mut old = ClusterState {
            local_failed_restart_times: vec![100, 3_700],
            local_external_api_failure_times: vec![100, 3_699, 3_700],
            ..Default::default()
        };
        let saved = FailureWindows::capture(&old, 3_700, 3_600).unwrap();
        assert!(saved.unchanged(&old, 3_700));
        let mut new = ClusterState::default();
        saved.restore(&mut new, 3_701);
        assert_eq!(new.local_failed_restart_times, [3_700]);
        assert_eq!(new.local_external_api_failure_times, [3_699, 3_700]);
        assert_eq!(
            (new.local_failed_restarts, new.local_external_api_failures),
            (1, 2)
        );
        assert!(
            saved.unchanged(&new, 3_701),
            "ordinary expiry is not changed evidence"
        );
        old.local_external_api_failure_times.push(3_701);
        assert!(!saved.unchanged(&old, 3_701));
        assert!(
            !saved.valid(3_699),
            "backwards wall clock must not refresh a budget"
        );
        old.local_failed_restart_times = vec![200, 100];
        assert!(FailureWindows::capture(&old, 3_701, 3_600).is_err());
    }
}
