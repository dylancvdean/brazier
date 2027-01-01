//! How long an inference server may take to become ready.
//!
//! A single fixed deadline kills a large model that is still loading from a
//! slow disk, and vLLM while it downloads weights on its first launch. A server
//! that keeps showing signs of life is given until an absolute cap instead; one
//! that goes quiet is given up on well before that.

use std::time::{Duration, Instant};

/// How long a starting server may show no progress before it is called hung.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// vLLM may download the whole model on its first launch.
pub(crate) const VLLM_STARTUP_CAP: Duration = Duration::from_secs(30 * 60);

/// Whether to give up on a server that started at `started` and last showed
/// progress at `last_progress`.
pub(crate) fn startup_expired(
    started: Instant,
    last_progress: Instant,
    now: Instant,
    hard_cap: Duration,
) -> bool {
    now.saturating_duration_since(started) >= hard_cap
        || now.saturating_duration_since(last_progress) >= STALL_TIMEOUT
}

/// llama-server's cap: ten minutes, or longer for a file too big to read in
/// that time from a slow disk.
pub(crate) fn llama_startup_cap(model_bytes: u64) -> Duration {
    const FLOOR: Duration = Duration::from_secs(10 * 60);
    const SLOW_DISK_BYTES_PER_SEC: u64 = 25 * 1024 * 1024;
    FLOOR.max(Duration::from_secs(model_bytes / SLOW_DISK_BYTES_PER_SEC))
}

/// Signs of life from a server that is still starting.
pub(crate) struct StartupWatch {
    started: Instant,
    last_progress: Instant,
    output_seen: u64,
    hard_cap: Duration,
}

impl StartupWatch {
    pub(crate) fn new(now: Instant, hard_cap: Duration) -> Self {
        Self {
            started: now,
            last_progress: now,
            output_seen: 0,
            hard_cap,
        }
    }

    /// Record one health poll. A 503 is the server saying it is still loading,
    /// and new stderr output (load logs, download progress bars) means it is
    /// still working.
    pub(crate) fn observe(&mut self, now: Instant, health_status: Option<u16>, output_bytes: u64) {
        let loading = health_status == Some(503);
        if loading || output_bytes > self.output_seen {
            self.last_progress = now;
        }
        self.output_seen = self.output_seen.max(output_bytes);
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        startup_expired(self.started, self.last_progress, now, self.hard_cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn a_quiet_server_times_out_and_a_busy_one_gets_until_the_cap() {
        let start = Instant::now();
        let cap = 30 * MINUTE;
        assert!(!startup_expired(start, start, start + MINUTE, cap));
        assert!(startup_expired(start, start, start + STALL_TIMEOUT, cap));
        // Progress a minute ago keeps a server that started long ago alive.
        let recent = start + 20 * MINUTE;
        assert!(!startup_expired(start, recent, recent + MINUTE, cap));
        // But not past the cap.
        assert!(startup_expired(start, start + cap, start + cap, cap));
    }

    #[test]
    fn loading_answers_and_new_output_count_as_progress() {
        let start = Instant::now();
        let mut watch = StartupWatch::new(start, 30 * MINUTE);
        let mut now = start;
        // Ten minutes of "loading model" 503s, well past the old 60 s deadline.
        for _ in 0..10 {
            now += MINUTE;
            watch.observe(now, Some(503), 0);
            assert!(!watch.expired(now));
        }
        // Connection refused, but the log is still growing.
        for bytes in [100, 200, 300] {
            now += MINUTE;
            watch.observe(now, None, bytes);
            assert!(!watch.expired(now));
        }
        // Silence: refused connections and no new output.
        now += MINUTE;
        watch.observe(now, None, 300);
        assert!(!watch.expired(now));
        now += MINUTE;
        watch.observe(now, Some(500), 300);
        assert!(watch.expired(now));
    }

    #[test]
    fn llama_cap_is_ten_minutes_and_grows_with_the_model() {
        assert_eq!(llama_startup_cap(0), 10 * MINUTE);
        assert_eq!(llama_startup_cap(4 << 30), 10 * MINUTE);
        assert!(llama_startup_cap(120 << 30) > 60 * MINUTE);
    }
}
