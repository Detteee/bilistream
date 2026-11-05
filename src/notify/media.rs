//! Shared limits and admission for CPU-heavy image conversion.
//!
//! Callers admit before spawning and the blocking worker owns the permit.
//! Busy callers use their existing text/placeholder fallback instead of retaining
//! an unbounded queue of compressed images.

use std::future::Future;
use std::io::{self, Cursor};
use std::sync::{Arc, LazyLock};

use image::{ImageReader, Limits, RgbaImage};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

pub(crate) const MAX_PIXEL_SIDE: u32 = 16_384;
pub(crate) const MAX_PIXELS: u64 = 32_000_000;
const MAX_ALLOC: u64 = 256 * 1024 * 1024;

static WORK: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

pub(crate) fn try_acquire() -> Option<OwnedSemaphorePermit> {
    Arc::clone(&WORK).try_acquire_owned().ok()
}

pub(crate) async fn run<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    run_with(try_acquire()?, work).await
}

/// For callers already bounded by an outer admission (two LLM reply leases or
/// two rows of one admitted card). Keep their images while the current decode
/// completes without admitting another worker.
pub(crate) async fn run_admitted<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    run_with(Arc::clone(&WORK).acquire_owned().await.ok()?, work).await
}

pub(crate) async fn run_admitted_until<T: Send + 'static>(
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    run_until_with(Arc::clone(&WORK), deadline, cancelled, work).await
}

async fn run_until_with<T: Send + 'static>(
    slots: Arc<Semaphore>,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    tokio::pin!(cancelled);
    let interrupted = || io::Error::new(io::ErrorKind::Interrupted, "图片处理已取消");
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, "图片处理超时");
    let permit = tokio::select! {
        biased;
        _ = &mut cancelled => return Err(interrupted()),
        _ = tokio::time::sleep_until(deadline) => return Err(timed_out()),
        permit = slots.acquire_owned() => permit.map_err(|_| io::Error::other("图片处理已关闭"))?,
    };
    let result = run_with(permit, move || {
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        Ok(work())
    })
    .await
    .ok_or_else(|| io::Error::other("图片处理失败"))?;
    tokio::select! {
        biased;
        _ = &mut cancelled => return Err(interrupted()),
        _ = std::future::ready(()) => {}
    }
    if Instant::now() >= deadline {
        return Err(timed_out());
    }
    result
}

async fn run_with<T: Send + 'static>(
    permit: OwnedSemaphorePermit,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .ok()
}

pub(crate) fn dimensions_allowed(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_PIXEL_SIDE
        && height <= MAX_PIXEL_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

pub(crate) fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PIXEL_SIDE);
    limits.max_image_height = Some(MAX_PIXEL_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

pub(crate) fn decode_rgba(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    let (width, height) = reader.into_dimensions().ok()?;
    if !dimensions_allowed(width, height) {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    Some(reader.decode().ok()?.into_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_admission_expires_or_cancels_without_starting_cpu_work() {
        let slots = Arc::new(Semaphore::new(1));
        let held = Arc::clone(&slots).try_acquire_owned().unwrap();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let copy = Arc::clone(&started);
        let error = run_until_with(
            Arc::clone(&slots),
            Instant::now() + std::time::Duration::from_millis(10),
            std::future::pending(),
            move || copy.store(true, std::sync::atomic::Ordering::Relaxed),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let copy = Arc::clone(&started);
        let error = run_until_with(
            Arc::clone(&slots),
            Instant::now() + std::time::Duration::from_secs(1),
            std::future::ready(()),
            move || copy.store(true, std::sync::atomic::Ordering::Relaxed),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(!started.load(std::sync::atomic::Ordering::Relaxed));
        drop(held);
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn bounded_work_settles_cpu_after_cancellation_before_releasing_owner() {
        let slots = Arc::new(Semaphore::new(1));
        let (started, ready) = tokio::sync::oneshot::channel();
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let waiter = tokio::spawn(run_until_with(
            Arc::clone(&slots),
            Instant::now() + std::time::Duration::from_secs(2),
            async {
                let _ = cancelled.await;
            },
            move || {
                let _ = started.send(());
                held.recv().unwrap();
            },
        ));
        ready.await.unwrap();
        cancel.send(()).unwrap();
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        assert_eq!(slots.available_permits(), 0);
        release.send(()).unwrap();
        let error = waiter.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(slots.available_permits(), 1);
    }

    #[tokio::test]
    async fn cancelled_waiter_keeps_admission_until_the_worker_finishes() {
        // A local semaphore exercises the same owning boundary without changing
        // process-wide admission used by unrelated image tests.
        let slots = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&slots).try_acquire_owned().unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let waiter = tokio::spawn(run_with(permit, move || {
            let _ = started.send(());
            held.recv().unwrap();
        }));
        ready.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(Arc::clone(&slots).try_acquire_owned().is_err());
        release.send(()).unwrap();
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            Arc::clone(&slots).acquire_owned(),
        )
        .await
        .unwrap()
        .unwrap();
        drop(permit);
        assert_eq!(slots.available_permits(), 1);
    }

    #[test]
    fn source_budget_checks_sides_and_area_without_allocating_pixels() {
        assert!(dimensions_allowed(8000, 4000));
        assert!(!dimensions_allowed(8000, 4001));
        assert!(!dimensions_allowed(16_385, 1));
        assert!(!dimensions_allowed(u32::MAX, u32::MAX));
        assert!(!dimensions_allowed(0, 1));
    }
}
