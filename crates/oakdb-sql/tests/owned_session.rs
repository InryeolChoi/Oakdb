//! Owned sessions and statements that do not wait for their commit (issue
//! #66, design 0030 Q2 and Q3): what an async server needs from the SQL
//! layer. The future is driven by hand; no runtime is needed.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_sql::{execute, Output, OwnedSession, Pending, SqlError, Value};

fn open(fs: &SimFs) -> Arc<Db<SimFs>> {
    let db = Arc::new(Db::open_with(fs.clone(), "/db").unwrap());
    execute(&*db, "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)").unwrap();
    db
}

struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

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

fn poll_once(pending: &mut Pending) -> Poll<Result<Output, SqlError>> {
    Pin::new(pending).poll(&mut Context::from_waker(Waker::noop()))
}

fn rows(db: &Db<SimFs>) -> Vec<Vec<Value>> {
    match execute(db, "SELECT * FROM t").unwrap() {
        Output::Rows { rows, .. } => rows,
        other => panic!("not rows: {other:?}"),
    }
}

#[test]
fn an_owned_session_and_its_answer_can_be_sent_to_another_thread() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<OwnedSession<SimFs>>();
    assert_send::<Pending>();
}

#[test]
fn an_owned_session_keeps_its_transaction_across_threads() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut session = OwnedSession::new(Arc::clone(&db));
    session.execute("BEGIN").unwrap();
    session.execute("INSERT INTO t VALUES (1, 10)").unwrap();
    let mut session = thread::spawn(move || {
        session.execute("INSERT INTO t VALUES (2, 20)").unwrap();
        session
    })
    .join()
    .unwrap();
    assert!(rows(&db).is_empty(), "not committed yet");
    session.execute("COMMIT").unwrap();
    assert_eq!(rows(&db).len(), 2);
}

#[test]
fn dropping_an_owned_session_rolls_its_transaction_back() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut session = OwnedSession::new(Arc::clone(&db));
    session.execute("BEGIN").unwrap();
    session.execute("INSERT INTO t VALUES (1, 10)").unwrap();
    drop(session);
    assert!(rows(&db).is_empty());
    assert_eq!(db.stats().open_transactions, 0);
}

/// COMMIT and a statement on its own return before their sync; the
/// answer comes once it is done. Statements that send nothing to the
/// commit thread are answered at once.
#[test]
fn start_returns_before_the_sync_of_a_commit() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut session = OwnedSession::new(Arc::clone(&db));
    for (setup, sql, answer) in [
        (None, "INSERT INTO t VALUES (1, 10)", Output::Affected(1)),
        (Some("INSERT INTO t VALUES (2, 20)"), "COMMIT", Output::Done),
    ] {
        if let Some(setup) = setup {
            session.execute("BEGIN").unwrap();
            session.execute(setup).unwrap();
        }
        let held = fs.hold_syncs();
        let mut pending = session.start(sql);
        assert!(!pending.is_done());
        held.wait_for_sync();
        assert!(poll_once(&mut pending).is_pending(), "{sql}");
        assert!(!session.in_transaction(), "COMMIT ends it at once");
        held.release();
        assert_eq!(block_on(pending).unwrap(), answer);
    }
    assert_eq!(rows(&db).len(), 2);
    for sql in [
        "SELECT * FROM t",
        "BEGIN",
        "SELECT * FROM t",
        "ROLLBACK",
        "SELEC",
    ] {
        let held = fs.hold_syncs();
        let pending = session.start(sql);
        assert!(pending.is_done(), "{sql} waits for no commit");
        held.release();
        drop(pending);
    }
}

/// The answer of `start` is the one `execute` gives: a lost COMMIT is a
/// conflict of the whole transaction, a lost statement on its own an
/// engine conflict (design 0023, 5-2).
#[test]
fn start_reports_conflicts_as_execute_does() {
    let fs = SimFs::new();
    let db = open(&fs);
    execute(&*db, "INSERT INTO t VALUES (1, 10)").unwrap();
    let mut late = OwnedSession::new(Arc::clone(&db));
    late.execute("BEGIN").unwrap();
    late.execute("UPDATE t SET v = 11 WHERE id = 1").unwrap();
    execute(&*db, "UPDATE t SET v = 12 WHERE id = 1").unwrap();
    let lost = block_on(late.start("COMMIT")).unwrap_err();
    assert!(matches!(lost, SqlError::TransactionConflict(_)), "{lost:?}");
    assert!(lost.is_conflict());

    // A statement on its own conflicts when a commit ahead of it in the
    // same batch writes its row: hold the first in its sync, queue both.
    let held = fs.hold_syncs();
    let mut busy = OwnedSession::new(Arc::clone(&db));
    let busy = busy.start("INSERT INTO t VALUES (9, 9)");
    held.wait_for_sync();
    let mut first = OwnedSession::new(Arc::clone(&db));
    let mut second = OwnedSession::new(Arc::clone(&db));
    let first = first.start("UPDATE t SET v = 13 WHERE id = 1");
    let second = second.start("UPDATE t SET v = 14 WHERE id = 1");
    held.release();
    busy.wait().unwrap();
    first.wait().unwrap();
    let lost = block_on(second).unwrap_err();
    assert!(
        matches!(lost, SqlError::Engine(oakdb::Error::Conflict { .. })),
        "{lost:?}"
    );
}
