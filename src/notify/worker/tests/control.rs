//! Current-holder evidence retires an old writer's local diagnostic only.

use super::*;
use crate::notify::{bot_control as control, bot_profile};

async fn checkpoint_worker() -> (Temp, Worker, control::Snapshot, u64) {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let (temp, store) = store();
    configure(&store, &mock, OPENID);
    let mut worker = ready_worker(&store, "a").await;
    let now = now_secs();
    let identity = control::Identity::of(&bot_profile::load(&store).unwrap().unwrap());
    let mut copy = control::Snapshot::new("b", now, 1, identity);
    copy.direct.push(now - 1);
    copy.unknown.direct = now + 20;
    copy.unknown.active = (now / control::DAY + 1) * control::DAY;
    store
        .write(control::RECORD, serde_json::to_value(&copy).unwrap())
        .unwrap();
    worker.gateway_owner = true;
    worker.control_initialized = true;
    worker.control_baseline = true;
    worker.control_sync_failed = true;
    worker.control_unknown = copy.unknown.clone();
    worker.refresh_control_snapshot(now).await;
    assert_eq!(worker.control_snapshot.as_deref(), Some(&copy));
    assert_eq!(worker.bot_profile.control_current, Some(false));
    assert_eq!(
        worker.bot_profile.reason.as_deref(),
        Some("control_checkpoint_failed")
    );
    (temp, worker, copy, now)
}

#[tokio::test]
async fn handoff_uses_cached_successor_evidence_without_resetting_waits_or_debits() {
    let (_temp, mut worker, copy, now) = checkpoint_worker().await;
    let mut peer = slot("b", true, "healthy");
    peer.bot_profile = Some(worker.bot_profile.clone());
    peer.credentials_generation = Some(worker.cred_meta.generation);
    peer.gateway_held = Some(true);
    let mut digest = cluster("a", "a", vec![slot("a", true, "healthy"), peer]);
    digest.notify_node = "b".into();
    digest.local_draining = true;
    let revision = worker.store.revision(control::RECORD).unwrap();

    worker.apply_digest(&digest, false, now);

    assert_eq!(worker.bot_resolution.selected.as_deref(), Some("b"));
    assert!(!worker.gateway_owner && !worker.control_initialized && !worker.control_baseline);
    assert!(!worker.control_sync_failed);
    assert_eq!(worker.bot_profile.reason, None);
    assert_eq!(worker.bot_profile.control_current, Some(false));
    assert_eq!(worker.bot_profile.control_waits, copy.unknown.waits(now));
    assert_eq!(worker.control_unknown, copy.unknown);
    assert_eq!(worker.control_snapshot.as_deref(), Some(&copy));
    assert_eq!(control::export(&worker.store).unwrap(), Some(copy.clone()));
    assert_eq!(worker.store.revision(control::RECORD).unwrap(), revision);

    // A retired task can finish after handoff without another record revision.
    for refused in [true, false] {
        worker.control_save = Some(tokio::spawn(async move {
            if refused {
                Ok(false)
            } else {
                Err(std::io::Error::other("retired save failed"))
            }
        }));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !worker.control_save.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        worker.refresh_control_snapshot(now).await;
        assert!(!worker.control_sync_failed && !worker.control_baseline);
        assert_eq!(worker.bot_profile.reason, None);
        assert_eq!(worker.bot_profile.control_waits, copy.unknown.waits(now));
        assert!(!worker.control_allows(control::Path::Direct, now));
    }
}

#[tokio::test]
async fn stale_unselected_or_invalidated_copies_cannot_clear_a_checkpoint_failure() {
    for scenario in [
        "holder",
        "initialized",
        "stale",
        "missing",
        "local",
        "unselected",
        "control_changed",
        "profile_changed",
        "pending_changed",
    ] {
        let (_temp, mut worker, copy, now) = checkpoint_worker().await;
        worker.gateway_owner = false;
        worker.control_initialized = false;
        worker.bot_resolution.selected = Some("b".into());
        let mut at = now;
        match scenario {
            "holder" => worker.gateway_owner = true,
            "initialized" => worker.control_initialized = true,
            "stale" => at += 2 * IDLE_TICK_SECS + 1,
            "missing" => worker.control_snapshot = None,
            "local" => worker.node_id = "b".into(),
            "unselected" => worker.bot_resolution.selected = Some("c".into()),
            changed => {
                let name = match changed {
                    "control_changed" => control::RECORD,
                    "profile_changed" => bot_profile::RECORD,
                    _ => bot_profile::PENDING_META_RECORD,
                };
                worker.store.write(name, json!({"invalid":"test"})).unwrap();
            }
        }
        worker.update_control_status(at);
        assert!(worker.control_sync_failed, "{scenario}");
        assert_eq!(
            worker.bot_profile.reason.as_deref(),
            Some("control_checkpoint_failed"),
            "{scenario}"
        );
        assert_eq!(worker.control_unknown, copy.unknown, "{scenario}");
    }
}

#[tokio::test]
async fn rejected_identity_and_pending_copies_stay_failed_while_current_copy_preserves_other_reasons(
) {
    for scenario in [
        "send_revision",
        "credentials",
        "binding",
        "pending",
        "corrupt",
    ] {
        let (_temp, mut worker, mut copy, now) = checkpoint_worker().await;
        worker.gateway_owner = false;
        worker.control_initialized = false;
        worker.bot_resolution.selected = Some("b".into());
        match scenario {
            "send_revision" => copy.identity.send_revision += 1,
            "credentials" => copy.identity.credentials_generation += 1,
            "binding" => copy.identity.binding.revision += 1,
            "pending" => {
                worker
                    .store
                    .write(
                        bot_profile::PENDING_META_RECORD,
                        serde_json::to_value(bot_profile::Stamp {
                            revision: 999,
                            writer: "b".into(),
                        })
                        .unwrap(),
                    )
                    .unwrap();
            }
            _ => copy.sequence = 0,
        }
        worker
            .store
            .write(control::RECORD, serde_json::to_value(&copy).unwrap())
            .unwrap();
        worker.refresh_control_snapshot(now).await;
        assert!(worker.control_snapshot.is_none(), "{scenario}");
        assert!(worker.control_sync_failed, "{scenario}");
        assert_eq!(
            worker.bot_profile.reason.as_deref(),
            Some("control_checkpoint_failed"),
            "{scenario}"
        );
    }

    let (_temp, mut worker, mut copy, now) = checkpoint_worker().await;
    worker.gateway_owner = false;
    worker.control_initialized = false;
    worker.bot_resolution.selected = Some("b".into());
    worker.bot_profile.reason = Some("text_data_pending".into());
    worker.update_control_status(now);
    assert!(!worker.control_sync_failed);
    assert_eq!(
        worker.bot_profile.reason.as_deref(),
        Some("text_data_pending")
    );

    // New current-holder evidence can retain expired integers without a reset.
    copy.unknown = control::Unknown {
        direct: now - 1,
        passive: now - 1,
        talk: now - 1,
        active: now - 1,
    };
    copy.sequence += 1;
    worker
        .store
        .write(control::RECORD, serde_json::to_value(&copy).unwrap())
        .unwrap();
    worker.bot_profile.reason = Some("control_checkpoint_failed".into());
    worker.control_sync_failed = true;
    worker.refresh_control_snapshot(now).await;
    assert_eq!(worker.bot_profile.control_current, Some(true));
    assert!(worker.bot_profile.control_waits.is_empty());
    assert_eq!(worker.bot_profile.reason, None);
    assert_eq!(control::export(&worker.store).unwrap(), Some(copy));
}
