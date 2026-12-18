//! Chat turns the host is saving itself.
//!
//! A client that names the conversation a reply belongs to no longer has to
//! stay connected for the reply to be kept: the host finishes the turn and
//! stores it. This registry lets a client that lost its connection ask
//! whether the turn is still running, wait for it, or stop it.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use tokio::sync::{Notify, watch};

#[derive(Default, serde::Serialize)]
pub struct Preview {
    pub text: String,
    pub reasoning: String,
    pub calls: Vec<serde_json::Value>,
}

type SharedPreview = Arc<Mutex<Preview>>;

pub fn preview(id: &str) -> Option<serde_json::Value> {
    let preview = turns().get(id)?.preview.clone();
    let preview = preview.lock().unwrap_or_else(|e| e.into_inner());
    Some(serde_json::json!(*preview))
}

struct Turn {
    preview: SharedPreview,
    cancel: Arc<Notify>,
    done: watch::Receiver<bool>,
}

static TURNS: LazyLock<Mutex<HashMap<String, Turn>>> = LazyLock::new(Mutex::default);

fn turns() -> std::sync::MutexGuard<'static, HashMap<String, Turn>> {
    TURNS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Held by the task running a turn; the turn is over when it is dropped.
pub struct Running {
    preview: SharedPreview,
    conversation_id: String,
    cancel: Arc<Notify>,
    done: watch::Sender<bool>,
}

impl Running {
    pub fn update(&self, update: impl FnOnce(&mut Preview)) {
        update(&mut self.preview.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Resolves when a client asks for the turn to stop.
    pub async fn cancelled(&self) {
        self.cancel.notified().await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        turns().remove(&self.conversation_id);
        let _ = self.done.send(true);
    }
}

/// Registers a turn, or returns `None` when the conversation already has one.
pub fn begin(conversation_id: &str) -> Option<Running> {
    let mut turns = turns();
    if turns.contains_key(conversation_id) {
        return None;
    }
    let cancel = Arc::new(Notify::new());
    let (done, finished) = watch::channel(false);
    let preview = SharedPreview::default();
    turns.insert(
        conversation_id.to_owned(),
        Turn {
            preview: preview.clone(),
            cancel: Arc::clone(&cancel),
            done: finished,
        },
    );
    Some(Running {
        preview,
        conversation_id: conversation_id.to_owned(),
        cancel,
        done,
    })
}

pub fn active(conversation_id: &str) -> bool {
    turns().contains_key(conversation_id)
}

/// Asks the conversation's turn to stop. False when none is running.
pub fn cancel(conversation_id: &str) -> bool {
    match turns().get(conversation_id) {
        Some(turn) => {
            turn.cancel.notify_one();
            true
        }
        None => false,
    }
}

/// Waits up to `limit` for the conversation's turn to end. True when it is
/// still running afterwards.
pub async fn wait(conversation_id: &str, limit: Duration) -> bool {
    let Some(mut done) = turns().get(conversation_id).map(|turn| turn.done.clone()) else {
        return false;
    };
    let _ = tokio::time::timeout(limit, done.wait_for(|finished| *finished)).await;
    active(conversation_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_conversation_has_one_turn_which_can_be_waited_for_and_stopped() {
        let id = "turns-test-conversation";
        assert!(!active(id) && !cancel(id));
        assert!(!wait(id, Duration::from_millis(5)).await);

        let running = begin(id).expect("first turn");
        running.update(|p| p.reasoning.push_str("thinking"));
        assert_eq!(preview(id).unwrap()["reasoning"], "thinking");
        assert!(begin(id).is_none(), "a second turn is refused");
        assert!(active(id));
        assert!(wait(id, Duration::from_millis(5)).await, "still running");

        assert!(cancel(id));
        tokio::time::timeout(Duration::from_secs(1), running.cancelled())
            .await
            .expect("the turn hears the request to stop");

        let waiter = tokio::spawn(wait(id, Duration::from_secs(5)));
        tokio::task::yield_now().await;
        drop(running);
        assert!(preview(id).is_none());
        assert!(!waiter.await.unwrap(), "the wait ends with the turn");
        assert!(!active(id));
        assert!(begin(id).is_some(), "the conversation can start another");
    }
}
