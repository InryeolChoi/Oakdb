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
