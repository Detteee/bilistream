use parking_lot::{ReentrantMutex, ReentrantMutexGuard};

pub(crate) struct WatchTest {
    lock: ReentrantMutex<()>,
    reset: fn(),
}

impl WatchTest {
    pub(super) const fn new(reset: fn()) -> Self {
        Self {
            lock: ReentrantMutex::new(()),
            reset,
        }
    }

    pub(super) fn lock(&self) -> ReentrantMutexGuard<'_, ()> {
        self.lock.lock()
    }

    pub(crate) fn isolate(&'static self) -> Guard {
        let guard = Guard {
            _lock: self.lock(),
            reset: self.reset,
        };
        (self.reset)();
        guard
    }
}

pub(crate) struct Guard {
    _lock: ReentrantMutexGuard<'static, ()>,
    reset: fn(),
}

impl Drop for Guard {
    fn drop(&mut self) {
        (self.reset)();
    }
}

pub(crate) fn isolate() -> (Guard, Guard) {
    (
        super::twitch_live::WATCH_TEST.isolate(),
        super::niconico_live::WATCH_TEST.isolate(),
    )
}
