//! What only the async server promises (issue #66, design 0030 Q8): a
//! commit waiting for its sync holds no worker thread, so with one worker
//! another connection is still answered meanwhile. Every other server test
//! runs against both servers (`both_io!`).
//!
//! `SimFs::hold_syncs` holds the commit in its sync for as long as the
//! test needs, so "is answered meanwhile" is tested without sleeping. Were
//! the commit to wait on the worker (blocking, or `spawn_blocking` per
//! statement on a pool the worker waits for), the one worker would be
//! held and the SELECT would time out.

use std::net::SocketAddr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_server::client::Client;
use oakdb_server::server::{Config, Io, Server};
use oakdb_sql::{Output, Value};

/// How long a statement that must not wait for the held sync may take.
const WAIT: Duration = Duration::from_secs(5);

fn start(fs: &SimFs, config: Config) -> SocketAddr {
    let db = Db::open_with(fs.clone(), "/oak").unwrap();
    let server = Server::bind(db, config.with(|c| c.port = 0)).unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn connect(addr: SocketAddr) -> Client {
    let client = Client::connect(addr).unwrap();
    client.set_timeout(Some(Duration::from_secs(30))).unwrap();
    client
}

#[test]
fn with_one_worker_a_commit_in_its_sync_does_not_hold_up_other_connections() {
    let fs = SimFs::new();
    let addr = start(
        &fs,
        Config::default().with(|c| {
            c.io = Io::Async;
            c.async_workers = Some(1);
        }),
    );
    let mut setup = connect(addr);
    setup
        .query("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    setup.query("INSERT INTO t VALUES (1, 10)").unwrap();

    let held = fs.hold_syncs();
    let mut writer = connect(addr);
    let (wrote, written) = mpsc::channel();
    let writing = thread::spawn(move || {
        let out = writer.query("INSERT INTO t VALUES (2, 20)");
        let _ = wrote.send(());
        out
    });
    held.wait_for_sync();

    let mut reader = connect(addr);
    reader.set_timeout(Some(WAIT)).unwrap();
    let out = reader
        .query("SELECT v FROM t WHERE id = 1")
        .expect("answered while the other connection's commit syncs");
    assert_eq!(
        out,
        Output::Rows {
            columns: vec!["v".into()],
            rows: vec![vec![Value::Integer(10)]],
        }
    );
    assert!(
        written.try_recv().is_err(),
        "the INSERT is still waiting for its sync"
    );

    held.release();
    assert_eq!(writing.join().unwrap().unwrap(), Output::Affected(1));
}

/// Hundreds of connections were the thread server's target (design 0020);
/// the async server takes thousands, each a task, not a thread. The
/// thread server is tried with the same limit, and its result kept
/// (design 0030 Q8, review P2 of PR #91). By hand:
/// `cargo test -p oakdb-server --test async_io -- --ignored`.
#[test]
#[ignore = "2,000 sockets on each side; run by hand and in verification"]
fn two_thousand_connections_are_served_at_once() {
    two_thousand(Io::Async);
}

/// The thread server with the same 2,000: a thread each, under macOS's
/// 4,096 a process.
#[test]
#[ignore = "2,000 sockets and threads; run by hand and in verification"]
fn the_thread_server_too_serves_two_thousand_connections_at_once() {
    two_thousand(Io::Thread);
}

fn two_thousand(io: Io) {
    const CLIENTS: usize = 2_000;
    oakdb_server::rlimit::raise_fd_limit(2 * CLIENTS as u64 + 256).unwrap();
    let fs = SimFs::new();
    let addr = start(
        &fs,
        Config::default().with(|c| {
            c.io = io;
            c.max_connections = CLIENTS;
        }),
    );
    connect(addr)
        .query("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .unwrap();
    let mut clients: Vec<Client> = (0..CLIENTS).map(|_| connect(addr)).collect();
    for (id, client) in clients.iter_mut().enumerate() {
        client
            .query(&format!("INSERT INTO t VALUES ({id})"))
            .unwrap();
    }
    let count = clients[0].query("SELECT * FROM t").unwrap();
    match count {
        Output::Rows { rows, .. } => assert_eq!(rows.len(), CLIENTS, "{io:?}"),
        other => panic!("not rows: {other:?}"),
    }
}

// ---- big statements off the worker (issue #108, design 0034) ----

/// Rows of the big table: enough that reading all of them takes many
/// times what a point read does, even in a debug build.
const BIG_ROWS: usize = 20_000;

fn big_table(fs: &SimFs) -> Db<SimFs> {
    let db = Db::open_with(fs.clone(), "/oak").unwrap();
    oakdb_sql::execute(&db, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").unwrap();
    let value = "v".repeat(100);
    for chunk in (0..BIG_ROWS).collect::<Vec<_>>().chunks(1_000) {
        let rows: Vec<String> = chunk.iter().map(|i| format!("({i}, '{value}')")).collect();
        oakdb_sql::execute(&db, &format!("INSERT INTO t VALUES {}", rows.join(", "))).unwrap();
    }
    db
}

fn one_worker(db: Db<SimFs>) -> SocketAddr {
    let server = Server::bind(
        db,
        Config::default().with(|c| {
            c.port = 0;
            c.io = Io::Async;
            c.async_workers = Some(1);
        }),
    )
    .unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    xs[xs.len() / 2]
}

/// With one worker, a client reading the whole table over and over does
/// not hold up another's point reads: the big reads run off the worker.
/// Were they on it, a point read would wait for the read in progress,
/// about half of one on the median (benchmark 0014 §9: 17 times the
/// thread server's p99 with eight such clients).
#[test]
fn with_one_worker_a_big_select_does_not_hold_up_point_reads() {
    let fs = SimFs::new();
    let addr = one_worker(big_table(&fs));
    let mut big = connect(addr);
    let mut big_times = Vec::new();
    for _ in 0..3 {
        let began = std::time::Instant::now();
        big.query("SELECT id, v FROM t").unwrap();
        big_times.push(began.elapsed());
    }
    let big_read = median(big_times);

    let (stop, stopped) = mpsc::channel::<()>();
    let reading = thread::spawn(move || {
        let mut n = 0;
        while stopped.try_recv().is_err() {
            let out = big.query("SELECT id, v FROM t").unwrap();
            assert!(matches!(out, Output::Rows { ref rows, .. } if rows.len() == BIG_ROWS));
            n += 1;
        }
        n
    });
    thread::sleep(big_read / 2);
    let mut point = connect(addr);
    let mut point_times = Vec::new();
    for i in 0..40 {
        let began = std::time::Instant::now();
        let out = point
            .query(&format!("SELECT id FROM t WHERE id = {}", i * 7))
            .unwrap();
        point_times.push(began.elapsed());
        assert!(matches!(out, Output::Rows { ref rows, .. } if rows.len() == 1));
        thread::sleep(Duration::from_millis(5));
    }
    stop.send(()).unwrap();
    let big_reads = reading.join().unwrap();
    let point_read = median(point_times);
    assert!(big_reads >= 1, "the big reads went on meanwhile");
    assert!(
        point_read * 10 < big_read,
        "a point read took {point_read:?}, a big one {big_read:?}: the big ones hold the worker"
    );
}

/// A statement run off the worker runs in the connection's session: inside
/// a transaction it sees the transaction's writes, and what it writes is
/// the transaction's, kept or rolled back with it.
#[test]
fn a_big_statement_off_the_worker_stays_in_its_transaction() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/oak").unwrap();
    oakdb_sql::execute(&db, "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)").unwrap();
    oakdb_sql::execute(&db, "INSERT INTO t VALUES (1, 10), (2, 20)").unwrap();
    let addr = one_worker(db);
    let mut c = connect(addr);
    let mut other = connect(addr);
    c.query("BEGIN").unwrap();
    c.query("INSERT INTO t VALUES (3, 30)").unwrap();
    // Whole-table statements: off the worker.
    let seen = c.query("SELECT id FROM t").unwrap();
    assert_eq!(
        seen,
        Output::Rows {
            columns: vec!["id".into()],
            rows: (1..=3).map(|i| vec![Value::Integer(i)]).collect(),
        }
    );
    assert_eq!(c.query("UPDATE t SET v = 0").unwrap(), Output::Affected(3));
    // Not committed: another connection sees neither.
    assert_eq!(
        other.query("SELECT v FROM t WHERE v = 0").unwrap(),
        Output::Rows {
            columns: vec!["v".into()],
            rows: vec![],
        }
    );
    c.query("ROLLBACK").unwrap();
    assert_eq!(
        c.query("SELECT id, v FROM t").unwrap(),
        Output::Rows {
            columns: vec!["id".into(), "v".into()],
            rows: vec![
                vec![Value::Integer(1), Value::Integer(10)],
                vec![Value::Integer(2), Value::Integer(20)],
            ],
        }
    );
    // Outside a transaction a big UPDATE commits on its own.
    assert_eq!(
        c.query("UPDATE t SET v = v + 1").unwrap(),
        Output::Affected(2)
    );
    assert_eq!(
        other.query("SELECT v FROM t WHERE v > 10").unwrap(),
        Output::Rows {
            columns: vec!["v".into()],
            rows: vec![vec![Value::Integer(11)], vec![Value::Integer(21)]],
        }
    );
}
