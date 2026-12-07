//! In-flight model downloads that clients can stop.
//!
//! Stopping is cooperative: the downloader polls the flag between chunks. The
//! reason is recorded alongside it so the queue can tell a pause (keep the
//! partial file, stay in the list) from a cancel (give up on the job).

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
};

/// Why a download was asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Pause,
    Cancel,
}

/// Shared stop signal polled or awaited by the downloader between chunks.
///
/// The reason travels with the flag because the two stops differ on disk: a
/// pause keeps the partial file so the transfer can pick up where it left off,
/// while a cancel discards it.
#[derive(Debug, Default)]
pub struct StopFlag {
    state: AtomicU8,
    notify: tokio::sync::Notify,
}

impl StopFlag {
    pub fn request(&self, reason: StopReason) {
        let requested = match reason {
            StopReason::Pause => 1,
            StopReason::Cancel => 2,
        };
        // Stop requests are monotonic. In particular, a pause arriving after
        // a cancel must not downgrade cancellation and cause the downloader to
        // retain a partial file the user asked it to discard.
        self.state.fetch_max(requested, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// The requested stop, if any.
    pub fn reason(&self) -> Option<StopReason> {
        match self.state.load(Ordering::Acquire) {
            1 => Some(StopReason::Pause),
            2 => Some(StopReason::Cancel),
            _ => None,
        }
    }

    pub fn should_stop(&self) -> bool {
        self.reason().is_some()
    }

    /// Resolve as soon as a stop is requested (returning immediately if already set).
    pub async fn wait_stopped(&self) -> StopReason {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(reason) = self.reason() {
                return reason;
            }
            notified.await;
        }
    }
}

struct Entry {
    flag: Arc<StopFlag>,
    /// Another queue entry for the job was turned away while this one held it.
    refused: bool,
}

#[derive(Default)]
pub struct ActiveDownloads {
    jobs: Mutex<HashMap<String, Entry>>,
}

impl ActiveDownloads {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, job_id: &str) -> Arc<StopFlag> {
        let flag = Arc::new(StopFlag::default());
        self.jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(
                job_id.to_owned(),
                Entry {
                    flag: flag.clone(),
                    refused: false,
                },
            );
        flag
    }

    /// Register a worker unless one is already registered for this job.
    pub fn register_if_idle(&self, job_id: &str) -> Option<Arc<StopFlag>> {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
            entry.refused = true;
            return None;
        }
        let flag = Arc::new(StopFlag::default());
        jobs.insert(
            job_id.to_owned(),
            Entry {
                flag: flag.clone(),
                refused: false,
            },
        );
        Some(flag)
    }

    /// Ask a running download to stop. Returns false when it is not running,
    /// in which case the caller updates the job row directly.
    pub fn stop(&self, job_id: &str, reason: StopReason) -> bool {
        let jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = jobs.get(job_id) {
            entry.flag.request(reason);
            true
        } else {
            false
        }
    }

    pub fn cancel(&self, job_id: &str) -> bool {
        self.stop(job_id, StopReason::Cancel)
    }

    pub fn stop_reason(&self, job_id: &str) -> Option<StopReason> {
        self.jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(job_id)
            .and_then(|entry| entry.flag.reason())
    }

    pub fn is_running(&self, job_id: &str) -> bool {
        self.jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains_key(job_id)
    }

    pub fn finish(&self, job_id: &str) {
        self.jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(job_id);
    }

    /// Remove `job_id` only if the registered entry is still this worker's flag,
    /// preventing a stopping worker from removing a newer resumed worker's flag.
    /// Returns whether another entry for the job was refused meanwhile.
    pub fn finish_if_matches(&self, job_id: &str, flag: &Arc<StopFlag>) -> bool {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if jobs
            .get(job_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.flag, flag))
        {
            return jobs.remove(job_id).is_some_and(|entry| entry.refused);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_is_distinguishable_from_a_cancel() {
        let active = ActiveDownloads::new();
        let flag = active.register("job-1");
        assert!(!flag.should_stop());
        assert_eq!(active.stop_reason("job-1"), None);

        assert!(active.stop("job-1", StopReason::Pause));
        assert!(flag.should_stop(), "downloader sees the stop");
        assert_eq!(flag.reason(), Some(StopReason::Pause));
        assert_eq!(active.stop_reason("job-1"), Some(StopReason::Pause));

        active.finish("job-1");
        assert!(!active.is_running("job-1"));
        assert!(
            !active.stop("job-1", StopReason::Cancel),
            "no longer running"
        );
    }

    #[test]
    fn cancellation_cannot_be_downgraded_to_a_pause() {
        let flag = StopFlag::default();
        flag.request(StopReason::Cancel);
        flag.request(StopReason::Pause);
        assert_eq!(flag.reason(), Some(StopReason::Cancel));
    }

    #[test]
    fn a_second_worker_for_a_running_job_is_refused() {
        let active = ActiveDownloads::new();
        let flag = active.register_if_idle("job-1").expect("first worker");
        assert!(active.register_if_idle("job-1").is_none());
        let unrefused = active.register_if_idle("job-2").expect("another job");
        assert!(!active.finish_if_matches("job-2", &unrefused));

        assert!(active.stop("job-1", StopReason::Pause));
        assert_eq!(flag.reason(), Some(StopReason::Pause));

        assert!(
            active.finish_if_matches("job-1", &flag),
            "the worker learns an entry was turned away"
        );
        assert!(active.register_if_idle("job-1").is_some());
    }

    #[test]
    fn finish_if_matches_preserves_a_replacement_worker() {
        let active = ActiveDownloads::new();
        let old_flag = active.register("job-1");
        let new_flag = active.register("job-1");

        active.finish_if_matches("job-1", &old_flag);
        assert!(
            active.is_running("job-1"),
            "old worker finishing must not remove replacement worker"
        );

        active.finish_if_matches("job-1", &new_flag);
        assert!(
            !active.is_running("job-1"),
            "current worker finishing removes its own registration"
        );
    }
}
