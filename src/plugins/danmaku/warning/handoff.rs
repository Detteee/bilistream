use super::*;

/// Confirmed domain state only. Callback epochs and pending HTTP observations
/// never cross an application image replacement.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WarningHandoff {
    hold: Option<WarningHold>,
    #[serde(skip)]
    checkpoint: Option<(u64, u64, u64)>,
}

impl WarningTracker {
    pub(crate) fn prepare_handoff(&self) -> std::io::Result<WarningHandoff> {
        let state = self.lock();
        if state.pending_event.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "违规状态仍在确认",
            ));
        }
        Ok(WarningHandoff {
            hold: state.hold.clone(),
            checkpoint: Some((state.generation, state.event, state.owner_epoch)),
        })
    }

    /// The old controller holds this lock only through the final synchronous
    /// exec boundary. A warning arriving during preparation must be handled by
    /// the old controller rather than lost behind an earlier sealed snapshot.
    pub(crate) fn at_handoff<T>(
        &self,
        saved: &WarningHandoff,
        execute: impl FnOnce() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let state = self.lock();
        if saved.checkpoint != Some((state.generation, state.event, state.owner_epoch))
            || state.pending_event.is_some()
            || saved.hold != state.hold
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "违规状态已改变，请重试",
            ));
        }
        execute()
    }

    pub(crate) fn restore_handoff(&self, saved: &WarningHandoff) -> std::io::Result<()> {
        if let Some(hold) = &saved.hold {
            let valid_source = hold.source.as_ref().is_none_or(|owned| {
                let source = &owned.source;
                matches!(source.platform.as_str(), "YT" | "TW" | "NC")
                    && source.channel_name.len() <= 1024
                    && source.channel_id.len() <= 1024
                    && source.episode_id.as_ref().is_none_or(|id| id.len() <= 1024)
            });
            if hold.channel_name.len() > 1024 || !valid_source {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "违规交接状态无效",
                ));
            }
        }
        let mut state = self.lock();
        if state.active.is_some() || state.pending_event.is_some() || state.hold.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "违规状态已初始化",
            ));
        }
        state.generation = state.generation.wrapping_add(1);
        state.event = state.event.wrapping_add(1);
        state.owner_epoch = state.owner_epoch.wrapping_add(1);
        state.hold = saved.hold.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_hold_preserves_source_reason_and_skip_log_across_handoff() {
        let old = Arc::new(WarningTracker::default());
        let source = BroadcastSource::new("TW", "示例频道", " Example ", Some("episode-7"));
        let _owner = old.own_source(71, source.clone());
        let mut warning = old.capture_event();
        warning.set_reason_ids([ReasonId::IdleRecording].into_iter().collect());
        assert_eq!(
            old.mark_event(&mut warning, None).as_deref(),
            Some("示例频道")
        );
        assert!(old.take_skip_log(&source));
        let saved = old.prepare_handoff().unwrap();

        let resumed = Arc::new(WarningTracker::default());
        let before_restore = resumed.snapshot_event();
        resumed.restore_handoff(&saved).unwrap();
        let _owner = resumed.own_source(71, source.clone());
        let state = resumed.snapshot();
        assert!(state.holds_identity(&source));
        assert_eq!(state.episode_id_for(&source), Some("episode-7"));
        assert_eq!(
            state.hold_reasons(),
            [ReasonId::IdleRecording].into_iter().collect()
        );
        assert!(!resumed.take_skip_log(&source));
        assert!(!resumed.event_is_current(&before_restore));
        assert!(!resumed.event_is_current(&warning));
        assert!(resumed.restore_handoff(&saved).is_err());
    }

    #[test]
    fn pending_warning_lookup_refuses_handoff_until_it_finishes() {
        let tracker = WarningTracker::default();
        let pending = tracker.capture_event();
        assert_eq!(
            tracker.prepare_handoff().err().unwrap().kind(),
            std::io::ErrorKind::WouldBlock
        );
        tracker.finish_unmarked_event(&pending);
        let saved = tracker.prepare_handoff().unwrap();
        let resumed = WarningTracker::default();
        resumed.restore_handoff(&saved).unwrap();
        assert!(!resumed.snapshot().has_hold());
    }

    #[test]
    fn malformed_source_is_refused_without_mutating_warning_state() {
        let tracker = WarningTracker::default();
        let invalid = WarningHandoff {
            checkpoint: None,
            hold: Some(WarningHold {
                channel_name: "示例频道".into(),
                source: Some(OwnedSource {
                    session: 71,
                    source: BroadcastSource::new("invalid", "示例频道", "example", None),
                }),
                skip_logged: false,
                reason_ids: BTreeSet::new(),
            }),
        };
        assert!(tracker.restore_handoff(&invalid).is_err());
        assert!(!tracker.snapshot().has_hold());
        assert_eq!(tracker.lock().generation, 0);
    }

    #[test]
    fn warning_changed_after_snapshot_cannot_cross_the_exec_boundary() {
        let tracker = Arc::new(WarningTracker::default());
        let source = BroadcastSource::new("YT", "示例频道", "example", Some("episode-7"));
        let _owner = tracker.own_source(71, source);
        let initial = tracker.prepare_handoff().unwrap();
        tracker.at_handoff(&initial, || Ok(())).unwrap();
        let mut pending = tracker.capture_event();
        assert!(tracker
            .at_handoff::<()>(&initial, || panic!("stale exec"))
            .is_err());
        tracker.mark_event(&mut pending, None).unwrap();
        assert!(tracker
            .at_handoff::<()>(&initial, || panic!("stale exec"))
            .is_err());

        let confirmed = tracker.prepare_handoff().unwrap();
        tracker.at_handoff(&confirmed, || Ok(())).unwrap();
        tracker.refine_hold_reasons([ReasonId::IdleRecording].into_iter().collect());
        assert!(tracker
            .at_handoff::<()>(&confirmed, || panic!("stale exec"))
            .is_err());
    }
}
