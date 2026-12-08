use super::ledger::NotifyLedger;
use std::sync::{Arc, Mutex};

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(crate) struct ActiveMessages {
    ledger: Arc<Mutex<NotifyLedger>>,
    serial: Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>,
}

impl ActiveMessages {
    pub(crate) fn new(ledger: &NotifyLedger) -> Self {
        let mut held = NotifyLedger {
            local: ledger.local.clone(),
            ..Default::default()
        };
        held.join_active(ledger);
        Self {
            ledger: Arc::new(Mutex::new(held)),
            serial: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    pub(crate) fn reconcile(&self, ledger: &mut NotifyLedger) -> bool {
        let mut held = self
            .ledger
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        held.local.clone_from(&ledger.local);
        held.join_active(ledger);
        let changed = ledger.active_day != held.active_day
            || ledger.active_minute != held.active_minute
            || ledger.rate_limited_until != held.rate_limited_until;
        ledger.join_active(&held);
        changed
    }

    pub(crate) fn admit(&self, now: u64) -> Result<(), u64> {
        let mut held = self
            .ledger
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !held.active_budget_left(now) {
            return Err(held.active_retry_at(now));
        }
        held.record_active(now);
        Ok(())
    }

    pub(crate) fn record(&self, now: u64) {
        self.ledger
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_active(now);
    }

    pub(crate) fn observe(&self, now: u64, result: &super::qq::api::ApiResult) {
        if result.http_status == 429 || result.code == Some(40034100) {
            self.ledger
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .record_rate_limited(now);
        }
    }

    pub(crate) async fn enter(
        &self,
        current: impl Fn() -> bool,
    ) -> Option<tokio::sync::OwnedMutexGuard<Option<tokio::time::Instant>>> {
        let mut serial = self.serial.clone().lock_owned().await;
        if let Some(at) = *serial {
            #[cfg(not(test))]
            tokio::time::sleep_until(at).await;
            #[cfg(test)]
            let _ = at;
        }
        loop {
            if !current() {
                return None;
            }
            let now = crate::storage::now();
            match self.admit(now) {
                Ok(()) => {
                    *serial = Some(
                        tokio::time::Instant::now()
                            + std::time::Duration::from_secs(
                                super::group_send::GROUP_SEND_GAP_SECS,
                            ),
                    );
                    return Some(serial);
                }
                Err(at) => {
                    tokio::time::sleep(std::time::Duration::from_secs(
                        at.saturating_sub(now).clamp(1, 5),
                    ))
                    .await
                }
            }
        }
    }
}
