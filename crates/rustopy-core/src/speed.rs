//! Smoothed transfer speed, ETA and a short history for the speed graph.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Number of samples kept for the graph (one per tick).
pub const HISTORY_LEN: usize = 120;

#[derive(Debug)]
pub struct SpeedMeter {
    last_at: Instant,
    last_bytes: u64,
    smoothed: f64,
    peak: f64,
    primed: bool,
    history: VecDeque<f32>,
}

impl SpeedMeter {
    pub fn new(now: Instant, bytes: u64) -> Self {
        Self {
            last_at: now,
            last_bytes: bytes,
            smoothed: 0.0,
            peak: 0.0,
            primed: false,
            history: VecDeque::with_capacity(HISTORY_LEN),
        }
    }

    /// Feeds the meter. `bytes` is the monotonic count of bytes actually
    /// transferred. While `paused` the speed drops to zero immediately.
    pub fn tick(&mut self, now: Instant, bytes: u64, paused: bool) {
        let dt = now.saturating_duration_since(self.last_at).as_secs_f64();
        if dt <= 0.0 {
            return;
        }
        let delta = bytes.saturating_sub(self.last_bytes) as f64;
        self.last_at = now;
        self.last_bytes = bytes;

        if paused {
            self.smoothed = 0.0;
            self.primed = false;
        } else {
            let instant = delta / dt;
            self.smoothed = if self.primed { 0.35 * instant + 0.65 * self.smoothed } else { instant };
            self.primed = true;
            self.peak = self.peak.max(self.smoothed);
        }

        if self.history.len() == HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(self.smoothed as f32);
    }

    /// Smoothed speed in bytes per second.
    pub fn speed(&self) -> f64 {
        self.smoothed
    }

    pub fn peak(&self) -> f64 {
        self.peak
    }

    pub fn history(&self) -> Vec<f32> {
        self.history.iter().copied().collect()
    }

    /// Estimated time to move `remaining` bytes at the current speed.
    pub fn eta(&self, remaining: u64) -> Option<Duration> {
        if remaining == 0 {
            return Some(Duration::ZERO);
        }
        if self.smoothed < 1024.0 {
            return None;
        }
        Some(Duration::from_secs_f64(remaining as f64 / self.smoothed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_rate_is_measured() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new(t0, 0);
        for i in 1..=20u64 {
            m.tick(t0 + Duration::from_millis(250 * i), 50_000_000 * i, false);
        }
        // 50 MB per 250 ms tick → 200 MB/s
        assert!((m.speed() - 200_000_000.0).abs() / 200_000_000.0 < 0.01, "{}", m.speed());
        let eta = m.eta(400_000_000).unwrap();
        assert!((eta.as_secs_f64() - 2.0).abs() < 0.1);
        assert_eq!(m.history().len(), 20);
    }

    #[test]
    fn pause_zeroes_the_speed_and_resume_recovers() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new(t0, 0);
        m.tick(t0 + Duration::from_millis(250), 25_000_000, false);
        assert!(m.speed() > 0.0);
        m.tick(t0 + Duration::from_millis(500), 25_000_000, true);
        assert_eq!(m.speed(), 0.0);
        assert!(m.eta(1_000_000).is_none());
        m.tick(t0 + Duration::from_millis(750), 50_000_000, false);
        assert!(m.speed() > 0.0);
        assert!(m.peak() >= m.speed());
    }

    #[test]
    fn history_is_bounded() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new(t0, 0);
        for i in 1..=(HISTORY_LEN as u64 + 50) {
            m.tick(t0 + Duration::from_millis(250 * i), i * 1000, false);
        }
        assert_eq!(m.history().len(), HISTORY_LEN);
    }

    #[test]
    fn nothing_remaining_means_zero_eta() {
        let m = SpeedMeter::new(Instant::now(), 0);
        assert_eq!(m.eta(0), Some(Duration::ZERO));
    }
}
