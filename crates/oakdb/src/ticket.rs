//! Where the commit thread answers a request, and how the requester waits
//! for the answer (issue #66, design 0030 Q3).
//!
//! The requester keeps a [`CommitTicket`]; the commit thread gets the
//! [`Answer`] that goes with it. The ticket can be waited on, which parks
//! the thread until the answer comes, or awaited, as a standard
//! [`Future`]: an async server's worker thread then goes on with other
//! connections while the commit syncs. The engine knows no async runtime;
//! any executor can poll the ticket.
//!
//! Both halves share one slot under a lock. The answer goes into the slot,
//! then wakes whichever way the requester waits: the condition variable,
//! and the waker the last poll left. A poll stores its waker and checks
//! the slot under the same lock the answer is put in under, so no answer
//! can come between the check and the store and be missed (the loom
//! models at the end).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use crate::error::Result;
use crate::sync::{Condvar, Mutex, MutexGuard};

/// What the requester and the commit thread share.
struct Slot {
    state: Mutex<State>,
    /// Signalled when the answer comes, or the answer is dropped unsent.
    ready: Condvar,
}

enum State {
    /// No answer yet. The waker of the last poll, if it was polled.
    Waiting(Option<Waker>),
    /// The answer, not yet taken.
    Answered(Result<()>),
    /// The answer was taken.
    Taken,
    /// The commit thread dropped the answer without sending it, a bug.
    Dropped,
}

impl Slot {
    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing panics while holding it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Puts `to` in the slot, if no answer is there yet, and wakes the
    /// requester.
    fn settle(&self, to: State) {
        let mut state = self.state();
        let waker = match &mut *state {
            State::Waiting(waker) => waker.take(),
            _ => return,
        };
        *state = to;
        drop(state);
        self.ready.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Where the commit thread answers one request. Dropping it unsent, a
/// bug, makes the requester panic rather than wait forever, as a dropped
/// channel sender did.
pub(crate) struct Answer {
    slot: Option<Arc<Slot>>,
}

impl Answer {
    /// Sends `result` to the requester. A requester that dropped its
    /// ticket needs no answer.
    pub(crate) fn send(mut self, result: Result<()>) {
        if let Some(slot) = self.slot.take() {
            slot.settle(State::Answered(result));
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            slot.settle(State::Dropped);
        }
    }
}

/// The answer to a commit sent with [`crate::TxnOn::submit`]: wait for it
/// with [`CommitTicket::wait`], or `.await` it.
///
/// The commit is in the commit thread's queue once the ticket exists.
/// Dropping the ticket does not take it out: it goes on and commits or
/// fails, and no one learns which. It is answered even if the database is
/// dropped meanwhile: dropping it waits for the commit thread, which
/// answers what is queued first.
#[must_use = "a dropped ticket's commit goes on, but its answer is lost"]
pub struct CommitTicket {
    slot: Option<Arc<Slot>>,
    /// An answer known when the ticket was made, without the commit
    /// thread: nothing to write, or the engine already stopped.
    ready: Option<Result<()>>,
}

impl std::fmt::Debug for CommitTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommitTicket").finish_non_exhaustive()
    }
}

impl CommitTicket {
    /// A ticket and the answer that goes with it.
    pub(crate) fn new() -> (Self, Answer) {
        let slot = Arc::new(Slot {
            state: Mutex::new(State::Waiting(None)),
            ready: Condvar::new(),
        });
        let ticket = CommitTicket {
            slot: Some(Arc::clone(&slot)),
            ready: None,
        };
        (ticket, Answer { slot: Some(slot) })
    }

    /// A ticket already answered with `result`.
    pub(crate) fn ready(result: Result<()>) -> Self {
        CommitTicket {
            slot: None,
            ready: Some(result),
        }
    }

    /// Whether the answer was known when the ticket was made, so nothing
    /// went to the commit thread: a commit with nothing to write, or one
    /// after the engine stopped. Waiting for it then returns at once.
    pub fn is_ready(&self) -> bool {
        self.ready.is_some()
    }

    /// Waits for the answer, parking this thread. What
    /// [`crate::TxnOn::commit`] returns.
    ///
    /// # Panics
    ///
    /// If the commit thread dropped the answer without sending it, a bug,
    /// or if the answer was already taken by a poll.
    pub fn wait(mut self) -> Result<()> {
        if let Some(result) = self.ready.take() {
            return result;
        }
        let slot = self.slot.take().expect("a ticket waits once");
        let mut state = slot.state();
        loop {
            match std::mem::replace(&mut *state, State::Taken) {
                State::Answered(result) => return result,
                State::Waiting(waker) => *state = State::Waiting(waker),
                State::Taken => panic!("the answer was already taken"),
                State::Dropped => panic!("the commit thread answers every request"),
            }
            state = slot.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Future for CommitTicket {
    type Output = Result<()>;

    /// # Panics
    ///
    /// As [`CommitTicket::wait`], and if polled again after it was ready.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        if let Some(result) = self.ready.take() {
            return Poll::Ready(result);
        }
        let slot = self
            .slot
            .as_ref()
            .expect("a ready ticket is not polled again");
        let mut state = slot.state();
        match std::mem::replace(&mut *state, State::Taken) {
            State::Answered(result) => {
                drop(state);
                self.slot = None;
                Poll::Ready(result)
            }
            State::Waiting(waker) => {
                let waker = match waker {
                    Some(waker) if waker.will_wake(cx.waker()) => waker,
                    _ => cx.waker().clone(),
                };
                *state = State::Waiting(Some(waker));
                Poll::Pending
            }
            State::Taken => panic!("the answer was already taken"),
            State::Dropped => panic!("the commit thread answers every request"),
        }
    }
}

/// loom runs every order the commit thread and the requester can take
/// through a ticket: the answer is never lost, whether the requester
/// parks or polls (design 0024 V8, design 0030 Q8).
#[cfg(all(test, loom))]
mod loom_models {
    use std::future::Future;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    use loom::sync::atomic::{AtomicBool, Ordering};
    use loom::thread;

    use super::CommitTicket;

    /// Records that it was woken.
    struct Flag(AtomicBool);

    impl Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn loom_a_waiting_requester_gets_the_answer() {
        loom::model(|| {
            let (ticket, answer) = CommitTicket::new();
            let commit = thread::spawn(move || answer.send(Ok(())));
            ticket.wait().unwrap();
            commit.join().unwrap();
        });
    }

    /// A poll that saw no answer has left a waker the answer wakes: the
    /// answer cannot slip between the poll's look and its waker.
    #[test]
    fn loom_a_pending_poll_is_woken_by_the_answer() {
        loom::model(|| {
            let (mut ticket, answer) = CommitTicket::new();
            let commit = thread::spawn(move || answer.send(Ok(())));
            let flag = Arc::new(Flag(AtomicBool::new(false)));
            let waker = Waker::from(Arc::clone(&flag));
            let polled = std::pin::Pin::new(&mut ticket).poll(&mut Context::from_waker(&waker));
            commit.join().unwrap();
            match polled {
                Poll::Ready(result) => result.unwrap(),
                Poll::Pending => {
                    assert!(flag.0.load(Ordering::SeqCst), "the answer woke no one");
                    let again =
                        std::pin::Pin::new(&mut ticket).poll(&mut Context::from_waker(&waker));
                    assert!(matches!(again, Poll::Ready(Ok(()))));
                }
            }
        });
    }
}
