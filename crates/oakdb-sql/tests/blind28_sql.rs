//! Blind tests for ticket 28 (issue #66, design 0030 Q2/Q3, I5): the SQL
//! layer's owned session and `start` -> `Pending`.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_sql::{
    execute, Output, OwnedSession, Pending, Session, SqlError, TransactionError, Value,
};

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

fn open() -> (SimFs, Arc<Db<SimFs>>) {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/db").unwrap();
    (fs, Arc::new(db))
}

fn ids(db: &Db<SimFs>) -> Vec<i64> {
    match execute(db, "SELECT id FROM t").unwrap() {
        Output::Rows { rows, .. } => rows
            .into_iter()
            .map(|r| match r[0] {
                Value::Integer(i) => i,
                ref v => panic!("{v:?}"),
            })
            .collect(),
        o => panic!("{o:?}"),
    }
}

fn assert_send<T: Send>() {}
fn assert_static<T: 'static>() {}

#[test]
fn owned_session_and_pending_are_send_and_static() {
    assert_send::<OwnedSession<SimFs>>();
    assert_static::<OwnedSession<SimFs>>();
    assert_send::<OwnedSession>();
    assert_send::<Pending>();
    assert_static::<Pending>();
}

/// Runs the same script on a borrowed `Session` and an `OwnedSession`, each
/// on a fresh database, and compares every answer.
#[test]
fn owned_session_answers_as_session_does() {
    let script = [
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)",
        "INSERT INTO t VALUES (1, 'a')",
        "INSERT INTO t VALUES (1, 'dup')",
        "COMMIT",
        "ROLLBACK",
        "BEGIN",
        "BEGIN",
        "INSERT INTO t VALUES (2, 'b')",
        "INSERT INTO nope VALUES (1)",
        "SELECT id, name FROM t",
        "ROLLBACK",
        "SELECT id, name FROM t",
        "BEGIN TRANSACTION;",
        "UPDATE t SET name = 'z' WHERE id = 1",
        "COMMIT;",
        "SELECT id, name FROM t",
        "SELEC 1",
        "DELETE FROM t WHERE id = 1",
        "SELECT * FROM t",
    ];
    let a_db = Db::open_with(SimFs::new(), "/db").unwrap();
    let mut a = Session::new(&a_db);
    let (_fs, b_db) = open();
    let mut b = OwnedSession::new(Arc::clone(&b_db));
    let (_cfs, c_db) = open();
    let mut c = OwnedSession::new(Arc::clone(&c_db));
    for sql in script {
        let ra = a.execute(sql);
        let rb = b.execute(sql);
        let rc = c.start(sql).wait();
        assert_eq!(format!("{ra:?}"), format!("{rb:?}"), "execute: {sql}");
        assert_eq!(format!("{ra:?}"), format!("{rc:?}"), "start/wait: {sql}");
        assert_eq!(a.in_transaction(), b.in_transaction(), "{sql}");
        assert_eq!(a.in_transaction(), c.in_transaction(), "{sql}");
    }
}

#[test]
fn owned_session_transaction_isolation_and_commit() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    assert_eq!(s.execute("BEGIN").unwrap(), Output::Done);
    assert!(s.in_transaction());
    s.execute("INSERT INTO t VALUES (1)").unwrap();
    assert_eq!(ids(&db), Vec::<i64>::new());
    assert_eq!(s.execute("COMMIT").unwrap(), Output::Done);
    assert!(!s.in_transaction());
    assert_eq!(ids(&db), vec![1]);
}

#[test]
fn owned_session_autocommit_is_visible_at_once() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    assert_eq!(
        s.execute("INSERT INTO t VALUES (7)").unwrap(),
        Output::Affected(1)
    );
    assert_eq!(ids(&db), vec![7]);
}

#[test]
fn owned_session_state_errors() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(db);
    assert!(matches!(
        s.execute("COMMIT"),
        Err(SqlError::Transaction(TransactionError::NotBegun))
    ));
    assert!(matches!(
        s.execute("ROLLBACK"),
        Err(SqlError::Transaction(TransactionError::NotBegun))
    ));
    s.execute("BEGIN").unwrap();
    assert!(matches!(
        s.execute("BEGIN"),
        Err(SqlError::Transaction(TransactionError::AlreadyBegun))
    ));
    assert!(s.in_transaction());
}

#[test]
fn owned_session_rollback_discards() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    s.execute("BEGIN").unwrap();
    s.execute("INSERT INTO t VALUES (1)").unwrap();
    s.execute("ROLLBACK").unwrap();
    assert_eq!(ids(&db), Vec::<i64>::new());
}

#[test]
fn a_failed_statement_inside_a_transaction_is_undone_alone() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    s.execute("BEGIN").unwrap();
    s.execute("INSERT INTO t VALUES (1)").unwrap();
    assert!(matches!(
        s.start("INSERT INTO t VALUES (2), (1)").wait(),
        Err(SqlError::DuplicateKey { .. })
    ));
    assert!(s.in_transaction());
    s.start("COMMIT").wait().unwrap();
    assert_eq!(ids(&db), vec![1]);
}

#[test]
fn commit_conflict_in_an_owned_session_ends_the_transaction() {
    let (_fs, db) = open();
    let mut setup = OwnedSession::new(Arc::clone(&db));
    setup
        .execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    setup.execute("INSERT INTO t VALUES (1, 0)").unwrap();
    let mut a = OwnedSession::new(Arc::clone(&db));
    let mut b = OwnedSession::new(Arc::clone(&db));
    a.execute("BEGIN").unwrap();
    b.execute("BEGIN").unwrap();
    a.execute("UPDATE t SET v = 1 WHERE id = 1").unwrap();
    b.execute("UPDATE t SET v = 2 WHERE id = 1").unwrap();
    a.execute("COMMIT").unwrap();
    let r = b.execute("COMMIT");
    match r {
        Err(e @ SqlError::TransactionConflict(_)) => assert!(e.is_conflict()),
        other => panic!("{other:?}"),
    }
    assert!(!b.in_transaction());
}

#[test]
fn commit_conflict_through_start_and_await() {
    let (_fs, db) = open();
    let mut setup = OwnedSession::new(Arc::clone(&db));
    setup
        .execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    setup.execute("INSERT INTO t VALUES (1, 0)").unwrap();
    let mut a = OwnedSession::new(Arc::clone(&db));
    let mut b = OwnedSession::new(Arc::clone(&db));
    a.execute("BEGIN").unwrap();
    b.execute("BEGIN").unwrap();
    a.execute("UPDATE t SET v = 1 WHERE id = 1").unwrap();
    b.execute("UPDATE t SET v = 2 WHERE id = 1").unwrap();
    let pa = a.start("COMMIT");
    let pb = b.start("COMMIT");
    // State changes before the answer.
    assert!(!a.in_transaction());
    assert!(!b.in_transaction());
    let rb = block_on(pb);
    let ra = block_on(pa);
    assert_eq!(ra.unwrap(), Output::Done);
    assert!(
        matches!(rb, Err(SqlError::TransactionConflict(_))),
        "{rb:?}"
    );
}

#[test]
fn autocommit_conflict_is_an_engine_conflict() {
    let (fs, db) = open();
    let mut setup = OwnedSession::new(Arc::clone(&db));
    setup
        .execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    setup.execute("INSERT INTO t VALUES (1, 0)").unwrap();
    let held = fs.hold_syncs();
    let mut a = OwnedSession::new(Arc::clone(&db));
    let mut b = OwnedSession::new(Arc::clone(&db));
    let pa = a.start("UPDATE t SET v = 1 WHERE id = 1");
    held.wait_for_sync();
    let pb = b.start("UPDATE t SET v = 2 WHERE id = 1");
    held.release();
    assert_eq!(pa.wait().unwrap(), Output::Affected(1));
    let rb = block_on(pb);
    match rb {
        Err(e @ SqlError::Engine(_)) => assert!(e.is_conflict()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn start_on_reads_and_commands_is_done_at_once() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(db);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    for sql in [
        "SELECT * FROM t",
        "BEGIN",
        "INSERT INTO t VALUES (1)",
        "SELECT * FROM nope",
        "ROLLBACK",
        "COMMIT",
        "garbage",
    ] {
        let p = s.start(sql);
        assert!(p.is_done(), "{sql} should not wait for a commit");
        let _ = p.wait();
    }
}

#[test]
fn start_returns_before_the_sync_and_wait_gets_the_answer() {
    let (fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    let held = fs.hold_syncs();
    let p = s.start("INSERT INTO t VALUES (1)");
    assert!(!p.is_done());
    held.wait_for_sync();
    // Not visible yet; a read from the same session runs meanwhile.
    assert_eq!(
        s.start("SELECT * FROM t").wait().unwrap(),
        Output::Rows {
            columns: vec!["id".into()],
            rows: vec![]
        }
    );
    held.release();
    assert_eq!(p.wait().unwrap(), Output::Affected(1));
    assert_eq!(ids(&db), vec![1]);
}

#[test]
fn pending_as_a_future_on_another_thread() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    s.execute("BEGIN").unwrap();
    s.execute("INSERT INTO t VALUES (1)").unwrap();
    let p = s.start("COMMIT");
    let r = thread::spawn(move || block_on(p)).join().unwrap();
    assert_eq!(r.unwrap(), Output::Done);
    assert_eq!(ids(&db), vec![1]);
}

#[test]
fn a_dropped_pending_still_commits() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    drop(s.start("INSERT INTO t VALUES (5)"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while ids(&db).is_empty() {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn an_owned_session_moves_across_threads_in_a_transaction() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    s.execute("BEGIN").unwrap();
    let mut s = thread::spawn(move || {
        s.execute("INSERT INTO t VALUES (1)").unwrap();
        s
    })
    .join()
    .unwrap();
    let s2 = thread::spawn(move || {
        s.execute("INSERT INTO t VALUES (2)").unwrap();
        block_on(s.start("COMMIT")).unwrap();
        s
    })
    .join()
    .unwrap();
    assert!(!s2.in_transaction());
    assert_eq!(ids(&db), vec![1, 2]);
}

#[test]
fn dropping_an_owned_session_in_a_transaction_rolls_back_and_releases_the_db() {
    let (_fs, db) = open();
    let mut s = OwnedSession::new(Arc::clone(&db));
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    s.execute("BEGIN").unwrap();
    s.execute("INSERT INTO t VALUES (1)").unwrap();
    assert_eq!(db.stats().open_transactions, 1);
    let db = match Arc::try_unwrap(db) {
        Ok(_) => panic!("db freed while a session holds it"),
        Err(db) => db,
    };
    thread::spawn(move || drop(s)).join().unwrap();
    assert_eq!(db.stats().open_transactions, 0);
    assert_eq!(ids(&db), Vec::<i64>::new());
    let db = Arc::try_unwrap(db).expect("the session let go of the db");
    db.close().unwrap();
}
