//! Blind tests for ticket 28 (issue #66, design 0030 Q2/Q3), written from
//! the issue, the design and the public signatures only.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use oakdb::fs::sim::SimFs;
use oakdb::{CommitTicket, Db, Error, OwnedTxn};

/// A tiny executor: polls `fut` on this thread, parking between polls.
struct ThreadWaker(thread::Thread);
impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => thread::park_timeout(Duration::from_millis(500)),
        }
    }
}

/// Polls once with a waker that counts wakes.
struct CountWaker(std::sync::atomic::AtomicUsize);
impl Wake for CountWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn open() -> (SimFs, Arc<Db<SimFs>>) {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/db").unwrap();
    (fs, Arc::new(db))
}

fn read(db: &Arc<Db<SimFs>>, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

fn assert_send<T: Send>() {}
fn assert_static<T: 'static>() {}

#[test]
fn owned_types_are_send_and_static() {
    assert_send::<OwnedTxn<SimFs>>();
    assert_static::<OwnedTxn<SimFs>>();
    assert_send::<OwnedTxn>();
    assert_send::<CommitTicket>();
    assert_static::<CommitTicket>();
}

#[test]
fn an_owned_transaction_moves_to_another_thread_and_commits() {
    let (_fs, db) = open();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let handle = thread::spawn(move || {
        txn.put(b"k2", b"v2").unwrap();
        txn.commit()
    });
    handle.join().unwrap().unwrap();
    assert_eq!(read(&db, b"k"), Some(b"v".to_vec()));
    assert_eq!(read(&db, b"k2"), Some(b"v2".to_vec()));
}

#[test]
fn an_owned_transaction_begun_on_another_thread_reads_its_own_writes() {
    let (_fs, db) = open();
    let db2 = Arc::clone(&db);
    let got = thread::spawn(move || {
        let mut txn = db2.begin_owned();
        txn.put(b"a", b"1").unwrap();
        let got = txn.get(b"a").unwrap();
        txn.submit().wait().unwrap();
        got
    })
    .join()
    .unwrap();
    assert_eq!(got, Some(b"1".to_vec()));
    assert_eq!(read(&db, b"a"), Some(b"1".to_vec()));
}

#[test]
fn submit_then_wait_commits() {
    let (_fs, db) = open();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    ticket.wait().unwrap();
    assert_eq!(read(&db, b"k"), Some(b"v".to_vec()));
}

#[test]
fn submit_then_await_commits() {
    let (_fs, db) = open();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    block_on(ticket).unwrap();
    assert_eq!(read(&db, b"k"), Some(b"v".to_vec()));
}

#[test]
fn borrowed_txn_submit_works_too() {
    let (_fs, db) = open();
    let mut txn = db.begin();
    txn.put(b"k", b"v").unwrap();
    block_on(txn.submit()).unwrap();
    assert_eq!(read(&db, b"k"), Some(b"v".to_vec()));
}

#[test]
fn wait_and_await_give_the_same_conflict() {
    let (_fs, db) = open();
    for use_await in [false, true] {
        let mut a = db.begin_owned();
        let mut b = db.begin_owned();
        a.put(b"same", b"a").unwrap();
        b.put(b"same", b"b").unwrap();
        a.commit().unwrap();
        let t = b.submit();
        let r = if use_await { block_on(t) } else { t.wait() };
        assert!(
            matches!(r, Err(Error::Conflict { .. })),
            "await={use_await}: {r:?}"
        );
    }
}

#[test]
fn a_read_only_ticket_is_ready_at_once() {
    let (_fs, db) = open();
    let txn = db.begin_owned();
    let _ = txn.get(b"nothing").unwrap();
    let ticket = txn.submit();
    assert!(ticket.is_ready());
    assert!(ticket.wait().is_ok());

    // Ready without a commit thread: one poll answers.
    let txn = db.begin_owned();
    let mut ticket = pin!(txn.submit());
    let counter = Arc::new(CountWaker(Default::default()));
    let waker = Waker::from(counter);
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(ticket.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
}

#[test]
fn a_writing_ticket_held_in_its_sync_is_not_ready_and_wakes_when_answered() {
    let (fs, db) = open();
    let held = fs.hold_syncs();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    assert!(!ticket.is_ready());
    let mut ticket = pin!(ticket);
    held.wait_for_sync();
    let counter = Arc::new(CountWaker(Default::default()));
    let waker = Waker::from(Arc::clone(&counter));
    let mut cx = Context::from_waker(&waker);
    assert!(ticket.as_mut().poll(&mut cx).is_pending());
    // Not visible while its sync is held.
    assert_eq!(read(&db, b"k"), None);
    held.release();
    // The waker gets called once the answer comes.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while counter.0.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "never woken");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(ticket.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
    assert_eq!(read(&db, b"k"), Some(b"v".to_vec()));
}

#[test]
fn snapshot_isolation_holds_with_submitted_commits() {
    let (_fs, db) = open();
    let mut w = db.begin_owned();
    w.put(b"x", b"1").unwrap();
    w.commit().unwrap();

    let reader = db.begin_owned();
    let mut writer = db.begin_owned();
    writer.put(b"x", b"2").unwrap();
    let ticket = writer.submit();
    // Before or after the answer, the reader sees its snapshot.
    assert_eq!(reader.get(b"x").unwrap(), Some(b"1".to_vec()));
    block_on(ticket).unwrap();
    assert_eq!(reader.get(b"x").unwrap(), Some(b"1".to_vec()));
    assert_eq!(read(&db, b"x"), Some(b"2".to_vec()));
}

#[test]
fn first_submitted_wins_when_both_are_awaited_later() {
    let (fs, db) = open();
    let held = fs.hold_syncs();
    let mut a = db.begin_owned();
    let mut b = db.begin_owned();
    a.put(b"k", b"a").unwrap();
    b.put(b"k", b"b").unwrap();
    let ta = a.submit();
    let tb = b.submit();
    held.wait_for_sync();
    held.release();
    // Await in the opposite order.
    let rb = block_on(tb);
    let ra = ta.wait();
    assert!(ra.is_ok(), "{ra:?}");
    assert!(matches!(rb, Err(Error::Conflict { .. })), "{rb:?}");
    assert_eq!(read(&db, b"k"), Some(b"a".to_vec()));
}

#[test]
fn a_ticket_dropped_unawaited_still_commits() {
    let (_fs, db) = open();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    drop(txn.submit());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while read(&db, b"k").is_none() {
        assert!(std::time::Instant::now() < deadline, "never committed");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_dropped_ticket_still_conflicts_with_later_commits() {
    // Design 0030 I4: a commit queued, its transaction gone, still
    // conflicts with commits made after it began.
    let (fs, db) = open();
    let held = fs.hold_syncs();
    let mut first = db.begin_owned();
    first.put(b"other", b"1").unwrap();
    let t_first = first.submit();
    held.wait_for_sync(); // the commit thread is in its sync now

    let mut late = db.begin_owned(); // begins before `winner` commits
    late.put(b"k", b"late").unwrap();
    let t_late = late.submit(); // queued behind the held sync

    // Nothing more of `late` remains but its ticket.
    held.release();
    t_first.wait().unwrap();
    let r = t_late.wait();
    assert!(r.is_ok(), "{r:?}"); // no one else wrote k
                                 // Now a transaction begun before a queued commit, whose ticket is dropped.
    let held = fs.hold_syncs();
    let mut blocker = db.begin_owned();
    blocker.put(b"b", b"1").unwrap();
    let t_blocker = blocker.submit();
    held.wait_for_sync();
    let mut old = db.begin_owned();
    old.put(b"k", b"old").unwrap();
    let t_old = old.submit(); // queued, waiting
    let mut newer = db.begin_owned(); // begun after old began
    newer.put(b"k", b"newer").unwrap();
    let t_newer = newer.submit(); // queued after old
    drop(t_old);
    held.release();
    t_blocker.wait().unwrap();
    let r = t_newer.wait();
    assert!(matches!(r, Err(Error::Conflict { .. })), "{r:?}");
    assert_eq!(read(&db, b"k"), Some(b"old".to_vec()));
}

#[test]
fn a_queued_commit_conflicts_with_one_committed_after_it_began() {
    let (_fs, db) = open();
    let mut old = db.begin_owned();
    let mut winner = db.begin_owned();
    winner.put(b"k", b"w").unwrap();
    winner.commit().unwrap();
    old.put(b"k", b"o").unwrap();
    let t = old.submit();
    let r = block_on(t);
    assert!(matches!(r, Err(Error::Conflict { .. })), "{r:?}");
    assert_eq!(read(&db, b"k"), Some(b"w".to_vec()));
}

#[test]
fn write_skew_is_allowed_with_submitted_commits() {
    let (_fs, db) = open();
    let mut a = db.begin_owned();
    let mut b = db.begin_owned();
    let _ = a.get(b"y").unwrap();
    let _ = b.get(b"x").unwrap();
    a.put(b"x", b"1").unwrap();
    b.put(b"y", b"1").unwrap();
    let ta = a.submit();
    let tb = b.submit();
    assert!(block_on(ta).is_ok());
    assert!(tb.wait().is_ok());
}

#[test]
fn dropping_an_owned_transaction_leaves_no_trace() {
    let (_fs, db) = open();
    let before = db.stats();
    {
        let mut txn = db.begin_owned();
        txn.put(b"k", b"v").unwrap();
        assert_eq!(db.stats().open_transactions, before.open_transactions + 1);
    }
    let after = db.stats();
    assert_eq!(after.open_transactions, before.open_transactions);
    assert_eq!(after.commits, before.commits);
    assert_eq!(after.received, before.received);
    assert_eq!(read(&db, b"k"), None);

    // Dropped on another thread too.
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    thread::spawn(move || drop(txn)).join().unwrap();
    assert_eq!(db.stats().open_transactions, before.open_transactions);
    assert_eq!(read(&db, b"k"), None);

    // Explicit rollback.
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    txn.rollback();
    assert_eq!(db.stats().open_transactions, before.open_transactions);
    assert_eq!(read(&db, b"k"), None);
}

#[test]
fn the_transaction_ends_once_its_submitted_commit_is_answered() {
    let (fs, db) = open();
    let held = fs.hold_syncs();
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let t = txn.submit();
    held.wait_for_sync();
    held.release();
    t.wait().unwrap();
    assert_eq!(db.stats().open_transactions, 0);
    assert_eq!(db.stats().kept_commits, 0);
}

#[test]
fn an_owned_transaction_keeps_the_database_alive() {
    let (_fs, db) = open();
    let txn = db.begin_owned();
    let db = match Arc::try_unwrap(db) {
        Ok(_) => panic!("try_unwrap succeeded while an owned transaction lives"),
        Err(db) => db,
    };
    drop(txn);
    let db = Arc::try_unwrap(db).expect("try_unwrap after the transaction is gone");
    db.close().unwrap();
}

#[test]
fn a_ticket_outliving_the_database_is_answered_and_durable() {
    let fs = SimFs::new();
    let db = Arc::new(Db::open_with(fs.clone(), "/db").unwrap());
    let mut txn = db.begin_owned();
    txn.put(b"k", b"v").unwrap();
    let ticket = txn.submit();
    drop(db); // the last Arc, if the ticket does not hold one
    ticket.wait().unwrap();
    // Opening again shows the commit.
    let db = Db::open_with(fs.clone(), "/db").unwrap();
    assert_eq!(db.begin().get(b"k").unwrap(), Some(b"v".to_vec()));
}

#[test]
fn many_owned_transactions_from_many_threads_commit_together() {
    let (_fs, db) = open();
    let handles: Vec<_> = (0..32u32)
        .map(|i| {
            let mut txn = db.begin_owned();
            txn.put(format!("k{i}").as_bytes(), b"v").unwrap();
            thread::spawn(move || block_on(txn.submit()))
        })
        .collect();
    for h in handles {
        h.join().unwrap().unwrap();
    }
    for i in 0..32u32 {
        assert_eq!(read(&db, format!("k{i}").as_bytes()), Some(b"v".to_vec()));
    }
    assert_eq!(db.stats().open_transactions, 0);
}
