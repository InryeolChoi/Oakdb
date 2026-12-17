//! A SELECT's rows handed to a sink one by one instead of collected
//! (issue #109, design 0036 Q1 D): the same columns and rows `execute`
//! returns, in the same order; a sink can stop the scan; an error mid-scan
//! still fails the statement.

use std::ops::ControlFlow;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_sql::{execute, Output, Row, RowSink, Session, SqlError, Value};

/// Keeps what it is given, and stops after `stop_after` rows if set.
#[derive(Default)]
struct Keep {
    columns: Option<Vec<String>>,
    rows: Vec<Vec<Value>>,
    stop_after: Option<usize>,
}

impl RowSink for Keep {
    fn columns(&mut self, names: &[String]) {
        assert!(self.columns.is_none(), "columns came twice");
        self.columns = Some(names.to_vec());
    }

    fn row(&mut self, row: Row<'_>) -> ControlFlow<()> {
        assert!(self.columns.is_some(), "a row came before the columns");
        self.rows.push(row.values().cloned().collect());
        match self.stop_after {
            Some(n) if self.rows.len() >= n => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        }
    }
}

fn db() -> Db<SimFs> {
    let db = Db::open_with(SimFs::new(), "/db").unwrap();
    execute(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, b BLOB)",
    )
    .unwrap();
    for i in 0..50 {
        let name = if i % 7 == 0 {
            "NULL".to_string()
        } else {
            format!("'n{i}'")
        };
        execute(
            &db,
            &format!("INSERT INTO t VALUES ({i}, {name}, X'0{}')", i % 10),
        )
        .unwrap();
    }
    db
}

fn sunk(session: &mut Session<'_, SimFs>, sql: &str, sink: &mut Keep) -> Result<Output, SqlError> {
    let prepared = session.prepare(sql).unwrap();
    session.start_prepared_into(prepared, sink).wait()
}

#[test]
fn the_sink_gets_what_execute_returns() {
    let db = db();
    let mut session = Session::new(&db);
    for sql in [
        "SELECT * FROM t",
        "SELECT b, id FROM t WHERE id > 10 AND id < 30",
        "SELECT name FROM t WHERE id = 3",
        "SELECT id FROM t WHERE id = 1000",
    ] {
        let mut keep = Keep::default();
        let answer = sunk(&mut session, sql, &mut keep).unwrap();
        assert_eq!(
            answer,
            Output::Rows {
                columns: vec![],
                rows: vec![]
            },
            "{sql}: the rows went to the sink, not into the answer"
        );
        let Output::Rows { columns, rows } = execute(&db, sql).unwrap() else {
            panic!("{sql}");
        };
        assert_eq!(keep.columns, Some(columns), "{sql}");
        assert_eq!(keep.rows, rows, "{sql}");
    }
}

#[test]
fn statements_other_than_select_leave_the_sink_alone() {
    let db = db();
    let mut session = Session::new(&db);
    let mut keep = Keep::default();
    let answer = sunk(
        &mut session,
        "UPDATE t SET name = 'z' WHERE id < 5",
        &mut keep,
    )
    .unwrap();
    assert_eq!(answer, Output::Affected(5));
    assert!(keep.columns.is_none());
    // Inside a transaction too.
    session.execute("BEGIN").unwrap();
    let mut keep = Keep::default();
    sunk(&mut session, "SELECT id FROM t WHERE id < 3", &mut keep).unwrap();
    assert_eq!(keep.rows.len(), 3);
    session.execute("COMMIT").unwrap();
}

#[test]
fn a_sink_that_stops_ends_the_scan() {
    let db = db();
    let mut session = Session::new(&db);
    let mut keep = Keep {
        stop_after: Some(4),
        ..Keep::default()
    };
    sunk(&mut session, "SELECT id FROM t", &mut keep).unwrap();
    assert_eq!(
        keep.rows.len(),
        4,
        "rows kept coming after the sink stopped"
    );
}

#[test]
fn a_damaged_row_mid_scan_fails_the_statement() {
    let db = db();
    // A row of table 1 with id 1000, after every good row, that no row
    // decoding reads: the key is `[01][table 1][id ^ sign bit]`.
    let mut key = vec![0x01, 0, 0, 0, 1];
    key.extend_from_slice(&(1000u64 ^ (1 << 63)).to_be_bytes());
    let mut txn = db.begin();
    txn.put(&key, &[0xEE]).unwrap();
    txn.commit().unwrap();

    let mut session = Session::new(&db);
    let mut keep = Keep::default();
    let e = sunk(&mut session, "SELECT * FROM t", &mut keep).unwrap_err();
    assert!(matches!(e, SqlError::Corrupt(_)), "{e:?}");
    assert_eq!(keep.rows.len(), 50, "the good rows came first");
}
