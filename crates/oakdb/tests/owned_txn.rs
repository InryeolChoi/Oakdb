//! Owned transactions and commit tickets (issue #66, design 0030 Q2 and
//! Q3): what an async server needs from the engine.
//!
//! A task on an async runtime can move between threads and outlive any
//! borrow, so it cannot hold a `Txn<'db>`. An [`OwnedTxn`] holds an
//! `Arc<Db>` instead, and the database cannot go while it lives. And a
//! task must not wait for a commit's sync on its worker thread, so a
//! commit can be sent without waiting: [`TxnOn::submit`] queues it and
//! returns a [`CommitTicket`], which is waited on (`wait`) or awaited
//! (`Future`). The engine knows no runtime: the tests drive the future by
//! hand.
//!
//! `SimFs::hold_syncs` holds a commit in its sync, so "returns before the
//! sync" is tested without sleeping.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;

use oakdb::fs::sim::SimFs;
use oakdb::{CommitTicket, Db, Error, OwnedTxn};

fn open(fs: &SimFs) -> Arc<Db<SimFs>> {
    Arc::new(Db::open_with(fs.clone(), "/oak").unwrap())
}

fn put(db: &Db<SimFs>, key: &[u8], value: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, value).unwrap();
    txn.commit().unwrap();
}

fn get(db: &Db<SimFs>, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

/// Wakes the thread that polled.
struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs `future` to its end on this thread, parking between polls.
fn block_on<T>(mut future: impl Future<Output = T> + Unpin) -> T {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(out) = Pin::new(&mut future).poll(&mut cx) {
            return out;
        }
        thread::park();
    }
}

/// Polls `ticket` once with a waker that does nothing.
fn poll_once(ticket: &mut CommitTicket) -> Poll<oakdb::Result<()>> {
    Pin::new(ticket).poll(&mut Context::from_waker(Waker::noop()))
}

#[test]
fn an_owned_transaction_and_a_ticket_can_be_sent_to_another_thread() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<OwnedTxn<SimFs>>();
    assert_send::<CommitTicket>();
}

#[test]
fn an_owned_transaction_moves_to_another_thread_and_commits_there() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    thread::spawn(move || txn.commit().unwrap()).join().unwrap();
    assert_eq!(get(&db, b"k"), Some(b"v".to_vec()));
}

#[test]
fn dropping_an_owned_transaction_rolls_it_back_and_ends_it() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    assert_eq!(db.stats().open_transactions, 1);
    drop(txn);
    assert_eq!(db.stats().open_transactions, 0);
    assert_eq!(get(&db, b"k"), None);
}

/// The server closes the database once every connection is gone (issue
/// #38): an open transaction keeps it, so its commit always has a commit
/// thread to answer it.
#[test]
fn the_database_cannot_be_taken_back_while_an_owned_transaction_lives() {
    let fs = SimFs::new();
    let db = open(&fs);
    let txn = db.begin_owned();
    let db = Arc::try_unwrap(db).expect_err("a transaction holds the database");
    drop(txn);
    let db = Arc::try_unwrap(db).expect("nothing holds the database");
    db.close().unwrap();
}

#[test]
fn a_ticket_waited_on_and_a_ticket_awaited_give_the_same_answers() {
    let fs = SimFs::new();
    let db = open(&fs);
    for awaited in [false, true] {
        let finish = |ticket: CommitTicket| match awaited {
            false => ticket.wait(),
            true => block_on(ticket),
        };
        let mut first = db.begin_owned();
        let mut second = db.begin_owned();
        first.put(b"k", b"first").unwrap();
        second.put(b"k", b"second").unwrap();
        finish(first.submit()).unwrap();
        assert!(
            matches!(finish(second.submit()), Err(Error::Conflict { .. })),
            "the later commit of the same key loses"
        );
        assert_eq!(get(&db, b"k"), Some(b"first".to_vec()));
    }
}

#[test]
fn a_commit_with_nothing_to_write_is_answered_at_once() {
    let fs = SimFs::new();
    let db = open(&fs);
    let held = fs.hold_syncs();
    let mut ticket = db.begin_owned().submit();
    assert!(matches!(poll_once(&mut ticket), Poll::Ready(Ok(()))));
    held.release();
}

/// The point of the ticket (design 0030 Q3): sending a commit does not
/// wait for its sync, and the ticket answers once the sync is done.
#[test]
fn submit_returns_before_the_sync_and_the_ticket_answers_after_it() {
    let fs = SimFs::new();
    let db = open(&fs);
    let held = fs.hold_syncs();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let mut ticket = txn.submit();
    held.wait_for_sync();
    assert!(poll_once(&mut ticket).is_pending());
    held.release();
    block_on(ticket).unwrap();
    assert_eq!(get(&db, b"k"), Some(b"v".to_vec()));
}

/// A connection that goes away during COMMIT drops its ticket: the commit
/// is already queued, so it goes on, and no one learns how it ended
/// (design 0030 Q3, as issue #37 promises for a connection cut then).
#[test]
fn a_dropped_ticket_does_not_stop_its_commit() {
    let fs = SimFs::new();
    let db = open(&fs);
    let held = fs.hold_syncs();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    drop(txn.submit());
    held.wait_for_sync();
    held.release();
    // Commits are answered in the order they came: once this one is, the
    // dropped one is done.
    put(&db, b"after", b"x");
    assert_eq!(get(&db, b"k"), Some(b"v".to_vec()));
    assert_eq!(db.stats().open_transactions, 0);
}

/// A submitted transaction stays open until its commit is judged, though
/// the caller no longer holds it: had it ended at `submit`, the commits it
/// began before could be forgotten while it waits in the queue, and its
/// conflict missed.
#[test]
fn a_queued_commit_still_conflicts_with_commits_made_after_it_began() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut late = db.begin_owned();
    put(&db, b"k", b"winner");
    late.put(b"k", b"loser").unwrap();
    // Keep the commit thread busy so the late commit waits in the queue.
    let held = fs.hold_syncs();
    let mut busy = db.begin_owned();
    busy.put(b"other", b"x").unwrap();
    let busy = busy.submit();
    held.wait_for_sync();
    let ticket = late.submit();
    assert_eq!(
        db.stats().open_transactions,
        2,
        "the commit in its sync and the queued one"
    );
    held.release();
    busy.wait().unwrap();
    assert!(matches!(ticket.wait(), Err(Error::Conflict { .. })));
    assert_eq!(get(&db, b"k"), Some(b"winner".to_vec()));
    assert_eq!(db.stats().open_transactions, 0);
}

/// The borrowing transaction gets the same ticket: the old `commit` is
/// `submit` and `wait`.
#[test]
fn a_borrowing_transaction_can_submit_too() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut txn = db.begin();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    block_on(ticket).unwrap();
    assert_eq!(get(&db, b"k"), Some(b"v".to_vec()));
}

/// Dropping the database waits for the commit thread, which answers the
/// commits still queued first: a ticket held past the database's end
/// still gets its answer.
#[test]
fn a_ticket_outliving_the_database_is_still_answered() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    drop(db);
    ticket.wait().unwrap();
    let db = open(&fs);
    assert_eq!(get(&db, b"k"), Some(b"v".to_vec()));
}
