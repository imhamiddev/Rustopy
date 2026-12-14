//! Cooperative pause / cancel switch shared by every thread of a job.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Returned by [`Control::checkpoint`] when the job was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

#[derive(Debug, Default)]
pub struct Control {
    paused: AtomicBool,
    cancelled: AtomicBool,
}

impl Control {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Blocks while the job is paused. Fails fast once it is cancelled.
    ///
    /// Workers call this between chunks, so pausing takes effect within one
    /// buffer's worth of I/O.
    pub fn checkpoint(&self) -> Result<(), Cancelled> {
        loop {
            if self.is_cancelled() {
                return Err(Cancelled);
            }
            if !self.is_paused() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn checkpoint_passes_when_idle() {
        assert!(Control::new().checkpoint().is_ok());
    }

    #[test]
    fn checkpoint_fails_after_cancel() {
        let c = Control::new();
        c.cancel();
        assert_eq!(c.checkpoint(), Err(Cancelled));
    }

    #[test]
    fn checkpoint_blocks_until_resumed() {
        let c = Arc::new(Control::new());
        c.pause();
        let c2 = c.clone();
        let t = std::thread::spawn(move || c2.checkpoint());
        std::thread::sleep(Duration::from_millis(80));
        assert!(!t.is_finished());
        c.resume();
        assert!(t.join().unwrap().is_ok());
    }

    #[test]
    fn cancel_wakes_a_paused_worker() {
        let c = Arc::new(Control::new());
        c.pause();
        let c2 = c.clone();
        let t = std::thread::spawn(move || c2.checkpoint());
        std::thread::sleep(Duration::from_millis(60));
        c.cancel();
        assert_eq!(t.join().unwrap(), Err(Cancelled));
    }
}
