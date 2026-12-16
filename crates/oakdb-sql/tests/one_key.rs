//! Which statements touch one key at most (issue #108, design 0034 Q2):
//! what the async server runs on its worker, the rest going to a thread of
//! their own. Told from the plan, so before the statement runs.

use std::sync::Arc;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_sql::{Output, OwnedSession};

fn session() -> OwnedSession<SimFs> {
    session_on(Arc::new(Db::open_with(SimFs::new(), "/oak").unwrap()))
}

fn session_on(db: Arc<Db<SimFs>>) -> OwnedSession<SimFs> {
    let mut s = OwnedSession::new(db);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
        .unwrap();
    s.execute("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')")
        .unwrap();
    s
}

fn one_key(s: &mut OwnedSession<SimFs>, sql: &str) -> bool {
    let prepared = s.prepare(sql).unwrap();
    s.touches_one_key(&prepared)
}

#[test]
fn a_statement_on_one_primary_key_touches_one_key() {
    let mut s = session();
    for sql in [
        "SELECT v FROM t WHERE id = 2",
        "SELECT * FROM t WHERE id = 2 AND v = 'b'",
        "UPDATE t SET v = 'x' WHERE id = 1",
        "DELETE FROM t WHERE id = 3",
        "INSERT INTO t VALUES (9, 'z')",
        "CREATE TABLE u (id INTEGER PRIMARY KEY)",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
    ] {
        assert!(one_key(&mut s, sql), "{sql}");
    }
}

#[test]
fn a_statement_that_may_read_many_rows_does_not() {
    let mut s = session();
    for sql in [
        "SELECT * FROM t",
        "SELECT v FROM t WHERE v = 'a'",
        "SELECT v FROM t WHERE id > 1",
        "SELECT v FROM t WHERE id >= 1 AND id <= 3",
        "UPDATE t SET v = 'x'",
        "UPDATE t SET v = 'x' WHERE v = 'a'",
        "DELETE FROM t",
        "DELETE FROM t WHERE id < 3",
    ] {
        assert!(!one_key(&mut s, sql), "{sql}");
    }
}

/// A statement that will fail (no such table or column) fails at once: it
/// counts as touching one key, so it is not sent anywhere to fail.
#[test]
fn a_statement_that_will_fail_counts_as_one_key() {
    let mut s = session();
    assert!(one_key(&mut s, "SELECT * FROM nope"));
    assert!(one_key(&mut s, "SELECT * FROM t WHERE nope = 1"));
}

/// Inside a transaction the plan reads the transaction's own catalog: a
/// table it created is seen.
#[test]
fn inside_a_transaction_the_plan_sees_the_transactions_own_tables() {
    let mut s = session();
    s.execute("BEGIN").unwrap();
    s.execute("CREATE TABLE u (id INTEGER PRIMARY KEY, n INTEGER)")
        .unwrap();
    assert!(one_key(&mut s, "SELECT n FROM u WHERE id = 1"));
    assert!(!one_key(&mut s, "SELECT n FROM u"));
    s.execute("ROLLBACK").unwrap();
}

/// Outside a transaction the session remembers the tables it planned on
/// (design 0034, #115): a table no one had made yet is looked up again, so
/// one created since is seen.
#[test]
fn outside_a_transaction_a_table_created_since_is_seen() {
    let db = Arc::new(Db::open_with(SimFs::new(), "/oak").unwrap());
    let mut s = session_on(Arc::clone(&db));
    assert!(one_key(&mut s, "SELECT n FROM u"));
    let mut other = OwnedSession::new(db);
    other
        .execute("CREATE TABLE u (id INTEGER PRIMARY KEY, n INTEGER)")
        .unwrap();
    assert!(!one_key(&mut s, "SELECT n FROM u"));
    assert!(one_key(&mut s, "SELECT n FROM u WHERE id = 1"));
}

/// A table a transaction made and then rolled back is not remembered.
#[test]
fn a_table_of_a_rolled_back_transaction_is_not_remembered() {
    let mut s = session();
    s.execute("BEGIN").unwrap();
    s.execute("CREATE TABLE u (id INTEGER PRIMARY KEY, n INTEGER)")
        .unwrap();
    assert!(!one_key(&mut s, "SELECT n FROM u"));
    s.execute("ROLLBACK").unwrap();
    assert!(one_key(&mut s, "SELECT n FROM u"));
}

/// A prepared statement runs as `start` would run its text.
#[test]
fn a_prepared_statement_runs_as_its_text_would() {
    let mut s = session();
    let prepared = s.prepare("SELECT v FROM t WHERE id = 2").unwrap();
    let out = s.start_prepared(prepared).wait().unwrap();
    assert_eq!(
        out,
        Output::Rows {
            columns: vec!["v".into()],
            rows: vec![vec![oakdb_sql::Value::Text("b".into())]],
        }
    );
    let prepared = s.prepare("BEGIN").unwrap();
    s.start_prepared(prepared).wait().unwrap();
    assert!(s.in_transaction());
    assert!(s.prepare("SELEC * FROM t").is_err());
}

/// A prepared statement and the session can go to another thread together
/// (the async server sends both to a thread of their own).
#[test]
fn a_prepared_statement_is_send() {
    fn send<T: Send + 'static>(_: &T) {}
    let s = session();
    let prepared = s.prepare("SELECT * FROM t").unwrap();
    send(&prepared);
    send(&s);
}
