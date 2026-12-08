use super::*;

#[test]
fn parallel_targets_share_minute_admission_and_reconcile_once() {
    let mut ledger = NotifyLedger {
        local: "solo".into(),
        ..Default::default()
    };
    let sends = ActiveMessages::new(&ledger);
    let other = sends.clone();
    let now = 1000;
    for _ in 0..super::super::ledger::ACTIVE_PER_MINUTE / 2 {
        sends.admit(now).unwrap();
        other.admit(now).unwrap();
    }
    assert!(sends.admit(now).is_err());
    sends.reconcile(&mut ledger);
    other.reconcile(&mut ledger);
    assert_eq!(ledger.active_today(now), 10);
    assert_eq!(ledger.active_minute.len(), 10);
    for minute in 1..=30 {
        for _ in 0..10 {
            sends.admit(now + minute * 70).unwrap();
        }
    }
    sends.reconcile(&mut ledger);
    assert_eq!(ledger.active_today(now), 310);
}

#[tokio::test]
async fn revoked_before_request_does_not_spend_and_rate_response_defers_later_requests() {
    let mut ledger = NotifyLedger {
        local: "solo".into(),
        ..Default::default()
    };
    let sends = ActiveMessages::new(&ledger);
    assert!(sends.enter(|| false).await.is_none());
    sends.reconcile(&mut ledger);
    assert_eq!(ledger.active_today(crate::storage::now()), 0);
    let now = crate::storage::now();
    sends.observe(
        now,
        &super::super::qq::api::ApiResult {
            ok: false,
            http_status: 429,
            code: None,
            trace_id: None,
        },
    );
    assert!(sends.reconcile(&mut ledger));
    assert!(!sends.reconcile(&mut ledger));
    assert_eq!(ledger.active_today(now), 0);
    assert!(sends.admit(now + 1).is_err());
    sends.admit(now + 61).unwrap();
    sends.reconcile(&mut ledger);
    assert_eq!(ledger.active_today(now + 61), 1);
}
