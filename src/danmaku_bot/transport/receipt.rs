use super::*;
use std::sync::atomic::AtomicU64;

static NEXT_SEND: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct Progress {
    report: SendReport,
    flight: Option<u64>,
    in_flight: bool,
    finalized: bool,
}

pub(super) struct SendReceipt {
    key: Key,
    origin: Origin,
    sequence: u64,
    status: SendStatus,
    progress: Mutex<Progress>,
}

impl SendReceipt {
    pub(super) fn new(snapshot: &AccountSnapshot, origin: Origin) -> Self {
        Self {
            key: Key::of(snapshot),
            origin,
            sequence: NEXT_SEND.fetch_add(1, Ordering::Relaxed),
            status: last_send(),
            progress: Mutex::new(Progress::default()),
        }
    }

    pub(super) fn begin(&self, text: &str) {
        let flight = events::begin(self.key.room, self.key.uid, text);
        self.progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .flight = flight;
    }

    pub(super) fn dispatch(&self, attempted: &AtomicBool) {
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.report.http_attempts = progress.report.http_attempts.saturating_add(1);
        progress.in_flight = true;
        attempted.store(true, Ordering::Release);
    }

    pub(super) fn settle(&self, result: &Result<Value, DanmakuError>) {
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.in_flight = false;
        if let Err(error) = result {
            Self::reject(&mut progress.report, error.as_ref());
        }
    }

    fn reject(report: &mut SendReport, error: &(dyn std::error::Error + 'static)) {
        let diagnostic = bilibili::danmaku_diagnostic(error).unwrap_or_else(|| {
            DeliveryDiagnostic::new(DeliveryCause::TransportError, DeliveryBasis::Transport)
        });
        let state = match diagnostic.cause {
            DeliveryCause::ContextChanged | DeliveryCause::DeadlineExpired => {
                DeliveryState::Retired
            }
            DeliveryCause::Busy => DeliveryState::Busy,
            DeliveryCause::LocalPayload => DeliveryState::Rejected,
            _ if bilibili::danmaku_rejection_code(error).is_some() => DeliveryState::Rejected,
            _ => DeliveryState::Unconfirmed,
        };
        report.failure = Some(state);
        report.cancelled = state == DeliveryState::Retired;
        if !report.cancelled || report.diagnostic.is_none() {
            report.diagnostic = Some(diagnostic);
        }
    }

    pub(super) fn reject_local(&self, cause: DeliveryCause) -> DanmakuError {
        let basis = match cause {
            DeliveryCause::LocalPayload => DeliveryBasis::LocalValidation,
            _ => DeliveryBasis::LocalGuard,
        };
        let error = DeliveryDiagnostic::new(cause, basis);
        Self::reject(
            &mut self
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .report,
            &error,
        );
        Box::new(error)
    }

    pub(super) fn accepted(&self, fragment: Fragment) {
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        progress.report.failure = None;
        progress.report.diagnostic = None;
        progress.report.cancelled = false;
        progress.report.accepted.push(fragment);
    }

    pub(super) fn finish_fragment(&self, accepted: Option<Accepted>) {
        let flight = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .flight
            .take();
        events::finish(flight, accepted);
    }

    pub(super) fn finish(&self) -> SendReport {
        self.finalize(false).unwrap_or_default()
    }

    fn finalize(&self, cancelled: bool) -> Option<SendReport> {
        let (mut report, flight) = {
            let mut progress = self
                .progress
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if progress.finalized {
                return None;
            }
            progress.finalized = true;
            if cancelled {
                progress.report.cancelled = true;
                if progress.in_flight {
                    progress.report.failure = Some(DeliveryState::Unconfirmed);
                    progress.report.diagnostic = Some(DeliveryDiagnostic::new(
                        DeliveryCause::CancelledInFlight,
                        DeliveryBasis::Transport,
                    ));
                } else if progress.report.failure.is_none() {
                    progress.report.failure = Some(DeliveryState::Retired);
                    progress.report.diagnostic = Some(DeliveryDiagnostic::new(
                        DeliveryCause::ContextChanged,
                        DeliveryBasis::LocalGuard,
                    ));
                }
            }
            (std::mem::take(&mut progress.report), progress.flight.take())
        };
        events::cancel(flight);
        note(
            &self.status,
            &self.key,
            self.origin,
            self.sequence,
            &mut report,
        );
        if let (Some(state), Some(diagnostic)) = (report.failure, report.diagnostic) {
            let origin = match self.origin {
                Origin::Mechanical => "mechanical",
                Origin::Ai => "ai",
            };
            let label = match self.origin {
                Origin::Mechanical => "通知与指令弹幕",
                Origin::Ai => "聊天弹幕",
            };
            let codes = format!(
                "{}{}",
                diagnostic
                    .api_code
                    .map(|code| format!("；接口码 {code}"))
                    .unwrap_or_default(),
                diagnostic
                    .http_status
                    .map(|status| format!("；HTTP {status}"))
                    .unwrap_or_default(),
            );
            tracing::warn!(
                "{label}发送结果：{}；依据 {}；请求 {} 次；已接受 {} 条；已观察 {} 条{codes}",
                diagnostic,
                diagnostic.basis.label(),
                report.http_attempts,
                report.accepted.len(),
                report.observed
            );
            if report.http_attempts > 0 {
                crate::events::emit(crate::events::EventKind::BiliDanmakuFailed {
                    origin,
                    state: state.as_str(),
                    diagnostic,
                    http_attempts: report.http_attempts,
                    accepted: report.accepted.len() as u8,
                    observed: report.observed,
                    cancelled: report.cancelled,
                });
            }
        }
        Some(report)
    }
}

impl Drop for SendReceipt {
    fn drop(&mut self) {
        self.finalize(true);
    }
}
