//! Explicit model loads in progress, so the person who started one can stop it.
//!
//! A load outlives the request that asked for it: a phone that locks its
//! screen still finds the model ready. Closing the connection therefore cannot
//! mean "stop", and stopping needs its own request.

use std::sync::{Arc, Mutex};

use tokio::sync::watch;

struct Load {
    id: u64,
    user_id: String,
    model_id: String,
    cancel: watch::Sender<bool>,
    done: watch::Receiver<()>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    loads: Vec<Load>,
}

#[derive(Default)]
pub struct ModelLoads(Mutex<Inner>);

/// Held for as long as the load runs or waits for its turn.
pub struct Loading {
    id: u64,
    loads: Arc<ModelLoads>,
    cancelled: watch::Receiver<bool>,
    _done: watch::Sender<()>,
}

impl ModelLoads {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn begin(self: &Arc<Self>, user_id: &str, model_id: &str) -> Loading {
        let (cancel, cancelled) = watch::channel(false);
        let (done, finished) = watch::channel(());
        let mut inner = self.lock();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.loads.push(Load {
            id,
            user_id: user_id.to_owned(),
            model_id: model_id.to_owned(),
            cancel,
            done: finished,
        });
        Loading {
            id,
            loads: Arc::clone(self),
            cancelled,
            _done: done,
        }
    }

    pub fn active(&self) -> bool {
        !self.lock().loads.is_empty()
    }

    /// Stops this user's loads of `model_id`, or all of theirs, and waits for
    /// them to let go of the GPU. False when there was none.
    pub async fn cancel(&self, user_id: &str, model_id: Option<&str>) -> bool {
        let stopped: Vec<_> = self
            .lock()
            .loads
            .iter()
            .filter(|load| {
                load.user_id == user_id && model_id.is_none_or(|model| model == load.model_id)
            })
            .map(|load| {
                load.cancel.send_replace(true);
                load.done.clone()
            })
            .collect();
        let any = !stopped.is_empty();
        for mut done in stopped {
            // Closed when the load's guard drops.
            while done.changed().await.is_ok() {}
        }
        any
    }
}

impl Loading {
    pub async fn cancelled(&mut self) {
        // The sender lives in the registry until this guard drops.
        let _ = self.cancelled.wait_for(|cancelled| *cancelled).await;
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.loads.lock().loads.retain(|load| load.id != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_users_own_matching_load_is_stopped_and_waited_for() {
        let loads = Arc::new(ModelLoads::default());
        let mut mine = loads.begin("ana", "a");
        let theirs = loads.begin("ben", "a");
        assert!(!loads.cancel("ana", Some("b")).await);
        assert!(!loads.cancel("cy", None).await);

        let stopping = tokio::spawn({
            let loads = Arc::clone(&loads);
            async move { loads.cancel("ana", Some("a")).await }
        });
        mine.cancelled().await;
        assert!(!stopping.is_finished(), "waits for the load to let go");
        drop(mine);
        assert!(stopping.await.unwrap());
        assert!(loads.active(), "ben's load goes on");
        drop(theirs);
        assert!(!loads.active());
    }
}
