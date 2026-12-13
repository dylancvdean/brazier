//! Turns on the host's GPU, shared fairly between users.
//!
//! One user's requests run together exactly as they did before users existed.
//! When a second user asks while the first is busy, they wait; once someone
//! is waiting, the busy user's further requests line up behind them, so two
//! people alternate instead of one starving the other. A waiting caller can
//! ask what it is waiting for without learning who the other user is.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use tokio::sync::oneshot;

#[derive(Default)]
struct Inner {
    /// The user whose requests are running, and how many of them.
    active_user: Option<String>,
    active: usize,
    waiting: VecDeque<Waiter>,
    next_id: u64,
}

struct Waiter {
    id: u64,
    user: String,
    /// The user can take this request out of the line (a queued generation).
    stoppable: bool,
    ready: oneshot::Sender<()>,
}

#[derive(Default)]
pub struct FairQueue {
    inner: Mutex<Inner>,
}

/// What a user's requests are doing on this host right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueStatus {
    /// How many of this user's requests are running.
    pub running: usize,
    /// How many of this user's requests are waiting for a turn.
    pub queued: usize,
    /// The host is busy with someone else's request.
    pub busy_with_other_user: bool,
    /// This user has a request that is waiting behind another user's.
    pub waiting_for_other_user: bool,
    /// How many other users go before this user's next waiting request.
    pub users_ahead: usize,
}

impl FairQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start now when it is this user's turn, or get a place in line.
    pub fn try_enter(self: &Arc<Self>, user: &str) -> Result<Permit, Ticket> {
        self.try_enter_as(user, false)
    }

    fn try_enter_as(self: &Arc<Self>, user: &str, stoppable: bool) -> Result<Permit, Ticket> {
        let mut inner = self.lock();
        let free = match inner.active_user.as_deref() {
            None => true,
            Some(active) => active == user && inner.waiting.iter().all(|w| w.user == user),
        };
        if free {
            inner.active_user = Some(user.to_owned());
            inner.active += 1;
            return Ok(Permit {
                queue: Arc::clone(self),
            });
        }
        let (ready, granted) = oneshot::channel();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.waiting.push_back(Waiter {
            id,
            user: user.to_owned(),
            stoppable,
            ready,
        });
        Err(Ticket {
            queue: Arc::clone(self),
            id,
            granted,
            taken: false,
        })
    }

    /// Wait for this user's turn.
    pub async fn enter(self: &Arc<Self>, user: &str) -> Permit {
        match self.try_enter(user) {
            Ok(permit) => permit,
            Err(ticket) => ticket.wait().await,
        }
    }

    /// Wait for this user's turn, unless they stop the request while it
    /// waits: then `None`, and the request must not run.
    pub async fn enter_stoppable(self: &Arc<Self>, user: &str) -> Option<Permit> {
        match self.try_enter_as(user, true) {
            Ok(permit) => Some(permit),
            Err(mut ticket) => {
                let granted = (&mut ticket.granted).await.is_ok();
                // Either way there is no place in line left to give up.
                ticket.taken = true;
                granted.then(|| Permit {
                    queue: Arc::clone(self),
                })
            }
        }
    }

    /// Take this user's stoppable requests out of the line. True when there
    /// was one.
    pub fn stop_waiting(&self, user: &str) -> bool {
        let mut inner = self.lock();
        let before = inner.waiting.len();
        inner
            .waiting
            .retain(|waiter| !(waiter.stoppable && waiter.user == user));
        inner.waiting.len() != before
    }

    /// The user whose requests are running, if any.
    pub fn active_user(&self) -> Option<String> {
        self.lock().active_user.clone()
    }

    pub fn status(&self, user: &str) -> QueueStatus {
        let inner = self.lock();
        let mine = inner.active_user.as_deref() == Some(user);
        let queued = inner.waiting.iter().filter(|w| w.user == user).count();
        let mut ahead: Vec<&str> = Vec::new();
        if queued > 0 {
            if let Some(active) = inner.active_user.as_deref()
                && active != user
            {
                ahead.push(active);
            }
            for waiter in inner.waiting.iter().take_while(|w| w.user != user) {
                if !ahead.contains(&waiter.user.as_str()) {
                    ahead.push(&waiter.user);
                }
            }
        }
        QueueStatus {
            running: if mine { inner.active } else { 0 },
            queued,
            busy_with_other_user: inner.active_user.is_some() && !mine,
            waiting_for_other_user: queued > 0,
            users_ahead: ahead.len(),
        }
    }

    fn release(inner: &mut Inner) {
        inner.active = inner.active.saturating_sub(1);
        if inner.active > 0 {
            return;
        }
        inner.active_user = None;
        let Some(next) = inner.waiting.front().map(|waiter| waiter.user.clone()) else {
            return;
        };
        // Everything the next user has waiting starts together, as it would
        // have had the host been free.
        let (theirs, rest): (VecDeque<Waiter>, VecDeque<Waiter>) =
            std::mem::take(&mut inner.waiting)
                .into_iter()
                .partition(|waiter| waiter.user == next);
        inner.waiting = rest;
        inner.active_user = Some(next);
        inner.active = theirs.len();
        for waiter in theirs {
            // A waiter that has gone away gives its turn back when it drops.
            let _ = waiter.ready.send(());
        }
    }
}

/// A running request's turn. The turn ends when this is dropped.
pub struct Permit {
    queue: Arc<FairQueue>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        FairQueue::release(&mut self.queue.lock());
    }
}

/// A place in line. Dropping it gives the place up.
pub struct Ticket {
    queue: Arc<FairQueue>,
    id: u64,
    granted: oneshot::Receiver<()>,
    taken: bool,
}

impl Ticket {
    pub async fn wait(mut self) -> Permit {
        // The sender is only dropped with the queue, which this holds.
        let _ = (&mut self.granted).await;
        self.taken = true;
        Permit {
            queue: Arc::clone(&self.queue),
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        let mut inner = self.queue.lock();
        let before = inner.waiting.len();
        inner.waiting.retain(|waiter| waiter.id != self.id);
        if inner.waiting.len() == before && self.granted.try_recv().is_ok() {
            // The turn was already handed over; pass it on.
            FairQueue::release(&mut inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn settled<T>(future: impl std::future::Future<Output = T>) -> Option<T> {
        tokio::time::timeout(Duration::from_millis(50), future)
            .await
            .ok()
    }

    #[tokio::test]
    async fn a_stopped_waiter_never_runs_and_does_not_disturb_the_line() {
        let queue = Arc::new(FairQueue::default());
        let running = queue.try_enter("ana").ok().expect("free host");
        let waiting = tokio::spawn({
            let queue = Arc::clone(&queue);
            async move { queue.enter_stoppable("ben").await.is_some() }
        });
        while queue.status("ben").queued == 0 {
            tokio::task::yield_now().await;
        }
        assert!(!queue.stop_waiting("ana"), "only one's own requests");
        assert!(queue.stop_waiting("ben"));
        assert!(!waiting.await.unwrap(), "the stopped request must not run");
        assert_eq!(queue.status("ana").running, 1, "ana's turn is untouched");
        drop(running);
        assert_eq!(queue.active_user(), None);
    }

    #[tokio::test]
    async fn dropping_a_stopped_ticket_does_not_release_another_users_turn() {
        let queue = Arc::new(FairQueue::default());
        let ana = queue.try_enter("ana").ok().unwrap();
        let ben = queue.try_enter_as("ben", true).err().unwrap();
        assert!(queue.stop_waiting("ben"));
        drop(ben);
        assert_eq!(queue.status("ana").running, 1);
        drop(ana);
    }

    #[tokio::test]
    async fn one_user_is_never_made_to_wait_for_themselves() {
        let queue = Arc::new(FairQueue::default());
        let first = queue.try_enter("ana").ok().expect("free host");
        let second = queue
            .try_enter("ana")
            .ok()
            .expect("same user runs alongside");
        assert_eq!(queue.status("ana").running, 2);
        assert!(!queue.status("ana").waiting_for_other_user);
        drop((first, second));
        assert_eq!(queue.active_user(), None);
    }

    #[tokio::test]
    async fn users_take_turns_and_a_waiter_knows_it_waits_for_someone_else() {
        let queue = Arc::new(FairQueue::default());
        let ana = queue.try_enter("ana").ok().expect("free host");
        let ben = queue.try_enter("ben").err().expect("ben waits");
        let status = queue.status("ben");
        assert!(status.waiting_for_other_user && status.busy_with_other_user);
        assert_eq!((status.queued, status.users_ahead), (1, 1));
        assert!(!queue.status("ana").busy_with_other_user);

        // Ana's next request goes behind Ben rather than keeping him out.
        let ana_again = queue.try_enter("ana").err().expect("ana lines up");
        assert_eq!(queue.status("ana").users_ahead, 1);

        drop(ana);
        let ben = settled(ben.wait()).await.expect("ben's turn");
        assert_eq!(queue.active_user().as_deref(), Some("ben"));
        let mut ana_again = Box::pin(ana_again.wait());
        assert!(settled(&mut ana_again).await.is_none(), "ana waits for ben");
        drop(ben);
        assert!(settled(ana_again).await.is_some());
    }

    #[tokio::test]
    async fn a_waiter_that_leaves_does_not_hold_the_line() {
        let queue = Arc::new(FairQueue::default());
        let ana = queue.try_enter("ana").ok().unwrap();
        let ben = queue.try_enter("ben").err().unwrap();
        let cy = queue.try_enter("cy").err().unwrap();
        drop(ben);
        drop(ana);
        let cy = settled(cy.wait()).await.expect("cy's turn");
        drop(cy);

        // A turn handed to a waiter that went away is passed on.
        let ana = queue.try_enter("ana").ok().unwrap();
        let ben = queue.try_enter("ben").err().unwrap();
        let cy = queue.try_enter("cy").err().unwrap();
        drop(ana);
        drop(ben);
        assert!(settled(cy.wait()).await.is_some());
        assert_eq!(queue.active_user(), None);
    }
}
