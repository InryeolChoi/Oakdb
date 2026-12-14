//! Blind tests for ticket 28 (issue #66, design 0030): the async server
//! speaks docs/protocol.md exactly as the thread server does. Every test
//! runs against both `Io::Thread` and `Io::Async`; a few are async only.

mod common;

use std::io::{Read, Write};
use std::net::{Shutdown as NetShutdown, SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oakdb::fs::sim::SimFs;
use oakdb::fs::Fs;
use oakdb::Db;
use oakdb_server::allow::Allowlist;
use oakdb_server::client::{Client, ClientError};
use oakdb_server::protocol::{code, command, read_frame, Frame, Response, MAX_FRAME_LEN};
use oakdb_server::server::{Config, Io, Monitor, Server, Shutdown, ShutdownHandle};
use oakdb_sql::{Output, Value};

const T: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- harness

struct Running<F: Fs + 'static> {
    addr: SocketAddr,
    handle: ShutdownHandle,
    monitor: Monitor<F>,
    join: Option<JoinHandle<Shutdown>>,
}

impl<F: Fs + 'static> Running<F> {
    fn stop(mut self) -> Shutdown {
        self.handle.shutdown();
        self.join.take().unwrap().join().unwrap()
    }
}

impl<F: Fs + 'static> Drop for Running<F> {
    fn drop(&mut self) {
        if let Some(j) = self.join.take() {
            self.handle.shutdown();
            let _ = j.join();
        }
    }
}

fn start_on<F>(db: Db<F>, io: Io, change: impl FnOnce(&mut Config)) -> Running<F>
where
    F: Fs + 'static,
    Db<F>: Send + Sync,
{
    let config = Config::default().with(|c| {
        c.port = 0;
        c.io = io;
        change(c);
    });
    let server = Server::bind(db, config).unwrap();
    let mut addr = server.local_addr();
    if addr.ip().is_unspecified() {
        addr.set_ip("127.0.0.1".parse().unwrap());
    }
    let handle = server.shutdown_handle();
    let monitor = server.monitor();
    let join = thread::spawn(move || server.run());
    Running {
        addr,
        handle,
        monitor,
        join: Some(join),
    }
}

fn start(io: Io, change: impl FnOnce(&mut Config)) -> (SimFs, Running<SimFs>) {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/db").unwrap();
    (fs, start_on(db, io, change))
}

/// A raw protocol client.
struct Raw(TcpStream);

impl Raw {
    fn connect(addr: SocketAddr) -> Raw {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(T)).unwrap();
        s.set_write_timeout(Some(T)).unwrap();
        Raw(s)
    }
    fn hello(addr: SocketAddr) -> Raw {
        let mut r = Raw::connect(addr);
        r.send_hello();
        assert_eq!(r.recv(), Some(Response::Ready { version: 1 }));
        r
    }
    fn send_raw(&mut self, bytes: &[u8]) {
        self.0.write_all(bytes).unwrap();
    }
    fn send_frame(&mut self, cmd: u8, payload: &[u8]) {
        let mut b = ((payload.len() + 1) as u32).to_be_bytes().to_vec();
        b.push(cmd);
        b.extend_from_slice(payload);
        self.send_raw(&b);
    }
    fn send_hello(&mut self) {
        self.send_frame(command::HELLO, b"OAKDB\x00\x01");
    }
    fn send_query(&mut self, sql: &str) {
        self.send_frame(command::QUERY, sql.as_bytes());
    }
    /// The next frame, raw; `None` once the server closed.
    fn recv_frame(&mut self) -> Option<Frame> {
        match read_frame(&mut self.0) {
            Ok(f) => f,
            Err(e) => {
                let s = format!("{e:?}");
                assert!(
                    !s.contains("WouldBlock") && !s.contains("TimedOut"),
                    "timed out waiting for a frame: {s}"
                );
                None
            }
        }
    }
    fn recv(&mut self) -> Option<Response> {
        self.recv_frame().map(|f| Response::decode(f).unwrap())
    }
    fn query(&mut self, sql: &str) -> Response {
        self.send_query(sql);
        self.recv()
            .unwrap_or_else(|| panic!("closed instead of answering {sql}"))
    }
    /// The server sent nothing more and closed.
    fn assert_closed(&mut self) {
        let mut buf = [0u8; 64];
        match self.0.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => panic!("expected close, got {n} more bytes: {:?}", &buf[..n]),
            Err(e) => assert!(
                e.kind() != std::io::ErrorKind::WouldBlock
                    && e.kind() != std::io::ErrorKind::TimedOut,
                "expected close, timed out"
            ),
        }
    }
}

fn err_code(r: &Response) -> u8 {
    match r {
        Response::Error { code, .. } => *code,
        other => panic!("expected an error, got {other:?}"),
    }
}

fn expect_err(r: Option<Response>, want: u8) {
    match r {
        Some(Response::Error { code, message }) => {
            assert_eq!(
                code, want,
                "got 0x{code:02x} {message}, wanted 0x{want:02x}"
            )
        }
        other => panic!("expected ERROR 0x{want:02x}, got {other:?}"),
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + T;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn count_rows(r: &Response) -> usize {
    match r {
        Response::Rows { rows, .. } => rows.len(),
        other => panic!("expected rows, got {other:?}"),
    }
}

/// Makes a `#[test]` for each server.
macro_rules! both {
    ($($name:ident),* $(,)?) => {
        mod io_thread { $( #[test] fn $name() { super::$name(super::Io::Thread) } )* }
        mod io_async { $( #[test] fn $name() { super::$name(super::Io::Async) } )* }
    };
}

both!(
    hello_then_ready,
    queries_and_statement_errors_keep_the_connection,
    first_frame_not_hello_is_refused,
    wrong_magic_or_version_is_refused,
    zero_length_frame_closes,
    oversize_frame_closes_without_reading_the_body,
    unknown_command_closes,
    second_hello_closes,
    malformed_hello_payload_closes,
    non_utf8_sql_keeps_the_connection,
    largest_frame_is_accepted,
    a_frame_trickled_byte_by_byte_is_read,
    connection_limit_refuses_with_0x45_before_hello,
    allowlist_refuses_with_0x46_before_hello,
    idle_in_transaction_rolls_back_with_0x47,
    half_a_frame_in_a_transaction_times_out_with_0x47,
    idle_outside_a_transaction_closes_with_0x48_when_on,
    idle_outside_a_transaction_is_not_limited_by_default,
    disconnect_rolls_back_an_open_transaction,
    disconnect_mid_frame_rolls_back,
    transactions_are_isolated_and_conflict_across_connections,
    shutdown_sends_0x49_to_idle_and_unhandshaken_connections,
    shutdown_lets_a_transaction_finish_within_the_grace,
    shutdown_with_zero_grace_rolls_back,
    shutdown_answers_a_commit_held_in_its_sync_first,
    after_shutdown_new_connections_are_refused,
    three_hundred_clients_at_once,
    rust_client_works,
    monitor_counts_connections,
);

// ---------------------------------------------------------------- tests

fn hello_then_ready(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::connect(srv.addr);
    c.send_hello();
    let f = c.recv_frame().unwrap();
    assert_eq!(f.command, 0x81);
    assert_eq!(f.payload, vec![0x00, 0x01]);
}

fn queries_and_statement_errors_keep_the_connection(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    assert_eq!(
        c.query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)"),
        Response::Done
    );
    assert_eq!(
        c.query("INSERT INTO users VALUES (1, 'kim')"),
        Response::Affected(1)
    );
    // The example of protocol.md section 5, byte for byte.
    c.send_query("SELECT name FROM users WHERE id = 1");
    let f = c.recv_frame().unwrap();
    assert_eq!(f.command, 0x82);
    assert_eq!(
        f.payload,
        vec![0, 1, 0, 4, b'n', b'a', b'm', b'e', 0, 0, 0, 1, 2, 0, 0, 0, 3, b'k', b'i', b'm']
    );
    expect_err(
        Some(c.query("SELECT * FROM nope WHERE id = 1")),
        code::NO_SUCH_TABLE,
    );
    expect_err(Some(c.query("SELEC 1")), code::UNSUPPORTED);
    expect_err(Some(c.query("SELECT FROM")), code::SYNTAX);
    expect_err(
        Some(c.query("INSERT INTO users VALUES (1, 'dup')")),
        code::DUPLICATE_KEY,
    );
    expect_err(Some(c.query("COMMIT")), code::TRANSACTION_STATE);
    expect_err(
        Some(c.query("SELECT nope FROM users")),
        code::NO_SUCH_COLUMN,
    );
    expect_err(
        Some(c.query("INSERT INTO users VALUES (NULL, 'x')")),
        code::NULL_KEY,
    );
    expect_err(
        Some(c.query("INSERT INTO users VALUES ('a', 'x')")),
        code::TYPE_MISMATCH,
    );
    // Still connected.
    assert_eq!(
        c.query("SELECT id FROM users;"),
        Response::Rows {
            columns: vec!["id".into()],
            rows: vec![vec![Value::Integer(1)]],
        }
    );
}

fn first_frame_not_hello_is_refused(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::connect(srv.addr);
    c.send_query("SELECT 1");
    expect_err(c.recv(), code::HANDSHAKE);
    c.assert_closed();
}

fn wrong_magic_or_version_is_refused(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::connect(srv.addr);
    c.send_frame(command::HELLO, b"OAKDX\x00\x01");
    expect_err(c.recv(), code::HANDSHAKE);
    c.assert_closed();
    let mut c = Raw::connect(srv.addr);
    c.send_frame(command::HELLO, b"OAKDB\x00\x02");
    expect_err(c.recv(), code::HANDSHAKE);
    c.assert_closed();
}

fn zero_length_frame_closes(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.send_raw(&[0, 0, 0, 0]);
    expect_err(c.recv(), code::MALFORMED);
    c.assert_closed();
}

fn oversize_frame_closes_without_reading_the_body(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    // Only the header: the server must answer without waiting for the body.
    c.send_raw(&(MAX_FRAME_LEN + 1).to_be_bytes());
    expect_err(c.recv(), code::FRAME_TOO_LARGE);
    c.assert_closed();
    // Before HELLO too.
    let mut c = Raw::connect(srv.addr);
    c.send_raw(&u32::MAX.to_be_bytes());
    expect_err(c.recv(), code::FRAME_TOO_LARGE);
    c.assert_closed();
}

fn unknown_command_closes(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.send_frame(0x7e, b"hi");
    expect_err(c.recv(), code::MALFORMED);
    c.assert_closed();
}

fn second_hello_closes(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.send_hello();
    expect_err(c.recv(), code::MALFORMED);
    c.assert_closed();
}

fn malformed_hello_payload_closes(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::connect(srv.addr);
    c.send_frame(command::HELLO, b"OAK");
    let r = c.recv();
    let code = err_code(r.as_ref().unwrap());
    assert!(
        code == code::MALFORMED || code == code::HANDSHAKE,
        "0x{code:02x}"
    );
    c.assert_closed();
}

fn non_utf8_sql_keeps_the_connection(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.send_frame(command::QUERY, &[0xff, 0xfe, 0x00]);
    expect_err(c.recv(), code::NOT_UTF8);
    assert_eq!(
        c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)"),
        Response::Done
    );
}

fn largest_frame_is_accepted(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    // Length exactly MAX_FRAME_LEN: command byte + MAX-1 bytes of SQL.
    let mut sql = b"SELECT id FROM t".to_vec();
    sql.resize(MAX_FRAME_LEN as usize - 1, b' ');
    c.send_frame(command::QUERY, &sql);
    assert_eq!(
        c.recv(),
        Some(Response::Rows {
            columns: vec!["id".into()],
            rows: vec![]
        })
    );
}

fn a_frame_trickled_byte_by_byte_is_read(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    let sql = b"CREATE TABLE t (id INTEGER PRIMARY KEY)";
    let mut b = ((sql.len() + 1) as u32).to_be_bytes().to_vec();
    b.push(command::QUERY);
    b.extend_from_slice(sql);
    for byte in b {
        c.send_raw(&[byte]);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(c.recv(), Some(Response::Done));
}

fn connection_limit_refuses_with_0x45_before_hello(io: Io) {
    let (_fs, srv) = start(io, |c| c.max_connections = 2);
    let a = Raw::hello(srv.addr);
    let mut b = Raw::hello(srv.addr);
    // The third gets 0x45 without sending anything.
    let mut c = Raw::connect(srv.addr);
    expect_err(c.recv(), code::TOO_MANY_CONNECTIONS);
    c.assert_closed();
    drop(a);
    // A seat comes back once the first is gone.
    wait_until("a seat to come back", || {
        let mut d = Raw::connect(srv.addr);
        d.send_hello();
        matches!(d.recv(), Some(Response::Ready { .. }))
    });
    assert_eq!(
        b.query("CREATE TABLE t (id INTEGER PRIMARY KEY)"),
        Response::Done
    );
}

fn allowlist_refuses_with_0x46_before_hello(io: Io) {
    let (_fs, srv) = start(io, |c| {
        c.allow = Allowlist::strict(vec!["10.1.2.0/24".parse().unwrap()]);
    });
    let mut c = Raw::connect(srv.addr);
    expect_err(c.recv(), code::NOT_ALLOWED);
    c.assert_closed();
}

fn idle_in_transaction_rolls_back_with_0x47(io: Io) {
    let (_fs, srv) = start(io, |c| {
        c.idle_in_transaction_timeout = Some(Duration::from_millis(300))
    });
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    assert_eq!(c.query("BEGIN"), Response::Done);
    assert_eq!(c.query("INSERT INTO t VALUES (1)"), Response::Affected(1));
    // The error comes without a request.
    let started = Instant::now();
    expect_err(c.recv(), code::IDLE_IN_TRANSACTION);
    assert!(started.elapsed() >= Duration::from_millis(200));
    c.assert_closed();
    let mut d = Raw::hello(srv.addr);
    assert_eq!(count_rows(&d.query("SELECT * FROM t")), 0);
    assert_eq!(srv.monitor.stats().open_transactions, 0);
}

fn half_a_frame_in_a_transaction_times_out_with_0x47(io: Io) {
    let (_fs, srv) = start(io, |c| {
        c.idle_in_transaction_timeout = Some(Duration::from_millis(300))
    });
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    c.query("BEGIN");
    c.query("INSERT INTO t VALUES (1)");
    c.send_raw(&[0, 0, 0, 20, command::QUERY, b'S']);
    expect_err(c.recv(), code::IDLE_IN_TRANSACTION);
    c.assert_closed();
    wait_until("rollback", || srv.monitor.stats().open_transactions == 0);
}

fn idle_outside_a_transaction_closes_with_0x48_when_on(io: Io) {
    let (_fs, srv) = start(io, |c| c.idle_timeout = Some(Duration::from_millis(300)));
    let mut c = Raw::hello(srv.addr);
    expect_err(c.recv(), code::IDLE);
    c.assert_closed();
}

fn idle_outside_a_transaction_is_not_limited_by_default(io: Io) {
    let (_fs, srv) = start(io, |c| {
        c.idle_in_transaction_timeout = Some(Duration::from_millis(200))
    });
    let mut c = Raw::hello(srv.addr);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(
        c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)"),
        Response::Done
    );
}

fn disconnect_rolls_back_an_open_transaction(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    c.query("BEGIN");
    c.query("INSERT INTO t VALUES (1)");
    assert_eq!(srv.monitor.stats().open_transactions, 1);
    drop(c);
    wait_until("rollback after close", || {
        srv.monitor.stats().open_transactions == 0
    });
    let mut d = Raw::hello(srv.addr);
    assert_eq!(count_rows(&d.query("SELECT * FROM t")), 0);
}

fn disconnect_mid_frame_rolls_back(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    c.query("BEGIN");
    c.query("INSERT INTO t VALUES (1)");
    c.send_raw(&[0, 0, 0, 30, command::QUERY, b'C', b'O']);
    c.0.shutdown(NetShutdown::Both).unwrap();
    drop(c);
    wait_until("rollback after close", || {
        srv.monitor.stats().open_transactions == 0
    });
    let mut d = Raw::hello(srv.addr);
    assert_eq!(count_rows(&d.query("SELECT * FROM t")), 0);
}

fn transactions_are_isolated_and_conflict_across_connections(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut a = Raw::hello(srv.addr);
    let mut b = Raw::hello(srv.addr);
    a.query("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)");
    a.query("INSERT INTO t VALUES (1, 0)");
    a.query("BEGIN");
    b.query("BEGIN");
    a.query("UPDATE t SET v = 1 WHERE id = 1");
    b.query("UPDATE t SET v = 2 WHERE id = 1");
    // b does not see a's uncommitted write; a third connection neither.
    let mut c = Raw::hello(srv.addr);
    assert_eq!(
        c.query("SELECT v FROM t"),
        Response::Rows {
            columns: vec!["v".into()],
            rows: vec![vec![Value::Integer(0)]],
        }
    );
    assert_eq!(a.query("COMMIT"), Response::Done);
    expect_err(Some(b.query("COMMIT")), code::CONFLICT);
    // b is out of its transaction: COMMIT again is a state error.
    expect_err(Some(b.query("COMMIT")), code::TRANSACTION_STATE);
    assert_eq!(
        c.query("SELECT v FROM t"),
        Response::Rows {
            columns: vec!["v".into()],
            rows: vec![vec![Value::Integer(1)]],
        }
    );
}

fn shutdown_sends_0x49_to_idle_and_unhandshaken_connections(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut idle = Raw::hello(srv.addr);
    let mut bare = Raw::connect(srv.addr);
    wait_until("both connections served", || srv.monitor.connections() >= 1);
    thread::sleep(Duration::from_millis(100));
    srv.handle.shutdown();
    expect_err(idle.recv(), code::SHUTTING_DOWN);
    idle.assert_closed();
    expect_err(bare.recv(), code::SHUTTING_DOWN);
    bare.assert_closed();
    let s = srv.stop();
    assert!(s.is_clean(), "{s:?}");
}

fn shutdown_lets_a_transaction_finish_within_the_grace(io: Io) {
    let (_fs, srv) = start(io, |c| c.shutdown_grace = Duration::from_secs(5));
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    c.query("BEGIN");
    srv.handle.shutdown();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(c.query("INSERT INTO t VALUES (1)"), Response::Affected(1));
    assert_eq!(c.query("COMMIT"), Response::Done);
    expect_err(c.recv(), code::SHUTTING_DOWN);
    c.assert_closed();
    let s = srv.stop();
    assert!(s.is_clean(), "{s:?}");
    assert_eq!(s.rolled_back, 0);
}

fn shutdown_with_zero_grace_rolls_back(io: Io) {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/db").unwrap();
    let srv = start_on(db, io, |c| c.shutdown_grace = Duration::ZERO);
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    c.query("BEGIN");
    c.query("INSERT INTO t VALUES (1)");
    srv.handle.shutdown();
    expect_err(c.recv(), code::SHUTTING_DOWN);
    c.assert_closed();
    let s = srv.stop();
    assert!(s.is_clean(), "{s:?}");
    assert_eq!(s.rolled_back, 1);
    // The row is not there on reopening.
    let db = Db::open_with(fs, "/db").unwrap();
    let out = oakdb_sql::execute(&db, "SELECT * FROM t").unwrap();
    assert_eq!(
        out,
        Output::Rows {
            columns: vec!["id".into()],
            rows: vec![]
        }
    );
}

fn shutdown_answers_a_commit_held_in_its_sync_first(io: Io) {
    let (fs, srv) = start(io, |_| {});
    let mut c = Raw::hello(srv.addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    let held = fs.hold_syncs();
    c.send_query("INSERT INTO t VALUES (1)");
    held.wait_for_sync();
    srv.handle.shutdown();
    thread::sleep(Duration::from_millis(300));
    held.release();
    assert_eq!(c.recv(), Some(Response::Affected(1)));
    expect_err(c.recv(), code::SHUTTING_DOWN);
    c.assert_closed();
    let s = srv.stop();
    assert!(s.is_clean(), "{s:?}");
}

fn after_shutdown_new_connections_are_refused(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let addr = srv.addr;
    let s = srv.stop();
    assert!(s.is_clean());
    assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err());
}

fn three_hundred_clients_at_once(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut setup = Raw::hello(srv.addr);
    setup.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    let barrier = Arc::new(std::sync::Barrier::new(300));
    let addr = srv.addr;
    let handles: Vec<_> = (0..300)
        .map(|i| {
            let barrier = Arc::clone(&barrier);
            thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || -> Result<Response, String> {
                    // Every thread reaches the barrier, even one whose
                    // connect failed, so a failure cannot hang the rest.
                    let c = std::panic::catch_unwind(|| Raw::hello(addr));
                    barrier.wait();
                    let mut c = c.map_err(|e| {
                        e.downcast_ref::<String>()
                            .cloned()
                            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_default()
                    })?;
                    match c.query(&format!("INSERT INTO t VALUES ({i})")) {
                        Response::Affected(1) => {}
                        other => return Err(format!("insert: {other:?}")),
                    }
                    Ok(c.query(&format!("SELECT id FROM t WHERE id = {i}")))
                })
                .unwrap()
        })
        .collect();
    let mut failures = Vec::new();
    for (i, h) in handles.into_iter().enumerate() {
        match h.join().unwrap() {
            Ok(r) => assert_eq!(
                r,
                Response::Rows {
                    columns: vec!["id".into()],
                    rows: vec![vec![Value::Integer(i as i64)]],
                }
            ),
            Err(e) => failures.push(format!("client {i}: {e}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of 300 failed: {:?}",
        failures.len(),
        &failures[..failures.len().min(3)]
    );
    assert_eq!(count_rows(&setup.query("SELECT id FROM t")), 300);
}

fn rust_client_works(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let mut c = Client::connect(srv.addr).unwrap();
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    c.query("BEGIN").unwrap();
    assert!(c.in_transaction());
    c.query("INSERT INTO t VALUES (1)").unwrap();
    c.query("COMMIT").unwrap();
    assert!(!c.in_transaction());
    match c.query("SELECT * FROM nope") {
        Err(ClientError::Server { code, .. }) => assert_eq!(code, code::NO_SUCH_TABLE),
        other => panic!("{other:?}"),
    }
}

fn monitor_counts_connections(io: Io) {
    let (_fs, srv) = start(io, |_| {});
    let a = Raw::hello(srv.addr);
    let b = Raw::hello(srv.addr);
    wait_until("two connections", || srv.monitor.connections() == 2);
    drop(a);
    drop(b);
    wait_until("no connections", || srv.monitor.connections() == 0);
}

// ---------------------------------------------------------------- async only

/// Design 0030 Q3 / Q8: one worker thread, a commit held in its sync, and
/// another connection's read is still answered.
#[test]
fn async_one_worker_a_held_sync_does_not_hold_up_a_read() {
    let (fs, srv) = start(Io::Async, |c| c.async_workers = Some(1));
    let mut setup = Raw::hello(srv.addr);
    setup.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    setup.query("INSERT INTO t VALUES (1)");
    let mut reader = Raw::hello(srv.addr);
    let mut writer = Raw::hello(srv.addr);
    let held = fs.hold_syncs();
    writer.send_query("INSERT INTO t VALUES (2)");
    held.wait_for_sync();
    // While the sync waits: a read on another connection.
    reader
        .0
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let r = reader.query("SELECT id FROM t");
    assert_eq!(count_rows(&r), 1);
    // And a new connection can even handshake.
    let mut newcomer = Raw::connect(srv.addr);
    newcomer
        .0
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    newcomer.send_hello();
    assert_eq!(newcomer.recv(), Some(Response::Ready { version: 1 }));
    held.release();
    assert_eq!(writer.recv(), Some(Response::Affected(1)));
    assert_eq!(count_rows(&reader.query("SELECT id FROM t")), 2);
}

/// The same with a transaction's COMMIT, and several writers held at once.
#[test]
fn async_one_worker_many_held_commits_do_not_hold_up_reads() {
    let (fs, srv) = start(Io::Async, |c| c.async_workers = Some(1));
    let mut setup = Raw::hello(srv.addr);
    setup.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    let mut writers: Vec<Raw> = (0..8).map(|_| Raw::hello(srv.addr)).collect();
    for (i, w) in writers.iter_mut().enumerate() {
        w.query("BEGIN");
        w.query(&format!("INSERT INTO t VALUES ({i})"));
    }
    let held = fs.hold_syncs();
    for w in writers.iter_mut() {
        w.send_query("COMMIT");
    }
    held.wait_for_sync();
    thread::sleep(Duration::from_millis(100));
    let mut reader = Raw::hello(srv.addr);
    reader
        .0
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    for _ in 0..5 {
        reader.query("SELECT id FROM t");
    }
    held.release();
    for w in writers.iter_mut() {
        assert_eq!(w.recv(), Some(Response::Done));
    }
    assert_eq!(count_rows(&reader.query("SELECT id FROM t")), 8);
}

/// The client closes while its commit waits in the sync: the commit goes
/// on (as with a dropped ticket) and the server stays well.
#[test]
fn async_client_gone_during_held_commit() {
    let (fs, srv) = start(Io::Async, |c| c.async_workers = Some(1));
    let mut setup = Raw::hello(srv.addr);
    setup.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    let mut w = Raw::hello(srv.addr);
    let held = fs.hold_syncs();
    w.send_query("INSERT INTO t VALUES (9)");
    held.wait_for_sync();
    drop(w);
    thread::sleep(Duration::from_millis(100));
    held.release();
    wait_until("the commit lands", || {
        count_rows(&setup.query("SELECT id FROM t")) == 1
    });
    wait_until("one connection left", || srv.monitor.connections() == 1);
    let s = srv.stop();
    assert!(s.is_clean(), "{s:?}");
}

// ---------------------------------------------------------------- differential

/// One script, two connections, against each server: every frame back must
/// be the same bytes.
fn script_frames(io: Io) -> Vec<(usize, Option<Frame>)> {
    let (_fs, srv) = start(io, |_| {});
    let mut conns = [Raw::hello(srv.addr), Raw::hello(srv.addr)];
    let script: &[(usize, &[u8])] = &[
        (0, b"CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, b BLOB, n INTEGER)"),
        (0, b"CREATE TABLE t (id INTEGER PRIMARY KEY)"),
        (0, b"INSERT INTO t VALUES (1, 'kim', NULL, -5), (2, '\xea\xb9\x80', NULL, 9223372036854775807)"),
        (1, b"SELECT * FROM t"),
        (1, b"SELECT name, id FROM t WHERE id = 2;"),
        (0, b"BEGIN"),
        (0, b"BEGIN"),
        (1, b"BEGIN TRANSACTION"),
        (0, b"UPDATE t SET n = n + 1 WHERE id = 1"),
        (1, b"UPDATE t SET n = 100 WHERE id = 1"),
        (0, b"UPDATE t SET n = n + 1 WHERE id = 2"),
        (0, b"SELECT n FROM t"),
        (1, b"SELECT n FROM t"),
        (0, b"COMMIT"),
        (1, b"COMMIT"),
        (1, b"ROLLBACK"),
        (1, b"COMMIT now"),
        (1, b"SELECT * FROM nope"),
        (1, b"SELEC 1"),
        (1, b"SELECT id FROM t WHERE"),
        (1, b"INSERT INTO t VALUES (NULL, 'x', NULL, 1)"),
        (1, b"INSERT INTO t (id, id) VALUES (3, 3)"),
        (1, b"INSERT INTO t VALUES (3)"),
        (1, b"INSERT INTO t VALUES ('a', 'x', NULL, 1)"),
        (1, b"SELECT 1 / 0 FROM t"),
        (1, b"SELECT id FROM t WHERE id = 99999999999999999999"),
        (1, b"DELETE FROM t WHERE id = 1"),
        (0, b"SELECT * FROM t"),
        (0, b"\xff\xfe"),
        (0, b"SELECT id -- comment\n FROM t"),
        (0, b"DROP TABLE t"),
        (1, b""),
        (1, b";"),
    ];
    let mut out = Vec::new();
    for (who, sql) in script {
        conns[*who].send_frame(command::QUERY, sql);
        out.push((*who, conns[*who].recv_frame()));
    }
    // Then the protocol errors that close, one each.
    conns[0].send_hello();
    out.push((0, conns[0].recv_frame()));
    conns[0].assert_closed();
    conns[1].send_raw(&[0, 0, 0, 0]);
    out.push((1, conns[1].recv_frame()));
    conns[1].assert_closed();
    out
}

#[test]
fn differential_thread_and_async_answer_alike() {
    let a = script_frames(Io::Thread);
    let b = script_frames(Io::Async);
    assert_eq!(a.len(), b.len());
    for (i, (fa, fb)) in a.iter().zip(&b).enumerate() {
        assert_eq!(fa, fb, "step {i} differs: thread {fa:?} vs async {fb:?}");
    }
}

/// Handshake failures, compared frame for frame.
#[test]
fn differential_handshake_failures() {
    let cases: &[&[u8]] = &[
        &[0, 0, 0, 3, 0x02, b'h', b'i'],
        &[0, 0, 0, 8, 0x01, b'O', b'A', b'K', b'D', b'X', 0, 1],
        &[0, 0, 0, 8, 0x01, b'O', b'A', b'K', b'D', b'B', 0, 9],
        &[0, 0, 0, 2, 0x01, 0],
        &[0, 0, 0, 0],
        &[0x01, 0, 0, 1],
        &[0, 0, 0, 1, 0x99],
    ];
    for case in cases {
        let mut got = Vec::new();
        for io in [Io::Thread, Io::Async] {
            let (_fs, srv) = start(io, |_| {});
            let mut c = Raw::connect(srv.addr);
            c.send_raw(case);
            let f = c.recv_frame();
            c.assert_closed();
            got.push(f);
        }
        assert_eq!(got[0], got[1], "case {case:?}");
    }
}

// ---------------------------------------------------------------- CLI

fn serve(io: &str, dir: &std::path::Path) -> (std::process::Child, SocketAddr) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oakdb"))
        .args(["serve", "--data"])
        .arg(dir)
        .args(["--port", "0", "--io", io])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let line = common::first_line(&mut child);
    let addr = line
        .split_whitespace()
        .find_map(|w| w.trim_end_matches(',').parse::<SocketAddr>().ok())
        .unwrap_or_else(|| panic!("no address in {line:?}"));
    (child, addr)
}

fn wait_exit(child: &mut std::process::Child) -> i32 {
    let deadline = Instant::now() + common::DEADLINE;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap_or(-1);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("server did not exit");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cli_serve_io_async_speaks_and_shuts_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, addr) = serve("async", dir.path());
    let mut c = Raw::hello(addr);
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)");
    assert_eq!(c.query("INSERT INTO t VALUES (1)"), Response::Affected(1));
    let mut tx = Raw::hello(addr);
    tx.query("BEGIN");
    tx.query("INSERT INTO t VALUES (2)");
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    expect_err(c.recv(), code::SHUTTING_DOWN);
    // Within the 10 s grace the transaction can commit.
    assert_eq!(tx.query("COMMIT"), Response::Done);
    expect_err(tx.recv(), code::SHUTTING_DOWN);
    assert_eq!(wait_exit(&mut child), 0);
    // Restarted with the thread server: both rows are there, and the WAL is empty.
    let wal = dir.path().join(oakdb::WAL_FILE);
    if wal.exists() {
        // "Empty" = no commit in it; a header (20 bytes, as the thread
        // server leaves too) is allowed. A commit holds at least one page.
        assert!(
            std::fs::metadata(&wal).unwrap().len() < 4096,
            "WAL holds commits after clean shutdown"
        );
    }
    let (mut child, addr) = serve("thread", dir.path());
    let mut c = Raw::hello(addr);
    assert_eq!(count_rows(&c.query("SELECT id FROM t")), 2);
    drop(c);
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    assert_eq!(wait_exit(&mut child), 0);
}

#[test]
fn cli_rejects_bad_io_values() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["--io", "fibers"],
        vec!["--io", "async", "--async-workers", "0"],
    ] {
        let out = common::output_within(
            Command::new(env!("CARGO_BIN_EXE_oakdb"))
                .args(["serve", "--data"])
                .arg(dir.path())
                .args(["--port", "0"])
                .args(&args),
            "",
        );
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
}

#[test]
fn cli_client_against_async_server() {
    let dir = tempfile::tempdir().unwrap();
    let (mut child, addr) = serve("async", dir.path());
    let out = common::output_within(
        Command::new(env!("CARGO_BIN_EXE_oakdb")).args(["cli", "--port", &addr.port().to_string()]),
        "CREATE TABLE t (id INTEGER PRIMARY KEY);\nINSERT INTO t VALUES (1);\nSELECT * FROM t;\n",
    );
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains('1'), "{stdout}");
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    assert_eq!(wait_exit(&mut child), 0);
}
