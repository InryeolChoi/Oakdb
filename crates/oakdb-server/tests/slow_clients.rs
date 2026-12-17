//! Slow clients do not hold a seat forever (issue #103, design 0032), on
//! both servers: a HELLO not finished within the handshake limit is
//! answered `0x42` and closed, the limit one deadline from the accept,
//! however the bytes drip in (Q1, Q2); a client that stops reading its
//! answers is cut off once a write makes no progress for the write limit,
//! inside a transaction or out, and its transaction rolled back (Q3, Q4);
//! a client that reads slowly but steadily is not.

#[macro_use]
mod both;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_server::client::Client;
use oakdb_server::protocol::{code, read_frame, write_frame, Request, Response, VERSION};
use oakdb_server::server::{Config, Monitor, Server};
use oakdb_sql::Output;

/// The limits the tests use: short so they run fast, long enough that a
/// slow CI runner does not trip them by accident.
const LIMIT: Duration = Duration::from_millis(600);

/// How long a test waits on the server before failing instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The write limit of the slow reader's test. The server counts what its
/// socket takes, and the system frees room in batches: with buffers it
/// has grown, up to about 1 MB, so this reader can show the server no
/// progress for over a second (experiment 0027, finding G; at 2 s macOS CI
/// cut it). So the limit is generous here: this test says a steady reader
/// is not cut, not how exactly progress is counted. `write_progress.rs`
/// tests a steady reader with a 2 s limit and a buffer that does not grow.
const SLOW_WRITE_LIMIT: Duration = Duration::from_secs(10);

/// Rows in `big`, each about 100 bytes: a SELECT of them all is far more
/// than a socket's buffers hold.
const BIG_ROWS: usize = 40_000;

fn hello() -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Request::Hello { version: VERSION }.encode()).unwrap();
    bytes
}

fn query_frame(sql: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Request::Query(sql.to_string()).encode()).unwrap();
    bytes
}

/// The next response on `s`, or `None` if the server closed.
fn response(s: &mut TcpStream) -> Option<Response> {
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    read_frame(s)
        .unwrap()
        .map(|frame| Response::decode(frame).unwrap())
}

/// Whether the server has closed `s`: reads off whatever is left, then
/// finds the end.
fn closed(s: &mut TcpStream) -> bool {
    // On a socket the server has already reset, macOS refuses the option.
    let _ = s.set_read_timeout(Some(TIMEOUT));
    let mut sink = vec![0u8; 1 << 16];
    loop {
        match s.read(&mut sink) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return true,
            Err(_) => return false,
        }
    }
}

fn wait_for_connections<F: oakdb::fs::Fs>(monitor: &Monitor<F>, n: usize) -> Duration {
    let started = Instant::now();
    while monitor.connections() != n {
        assert!(
            started.elapsed() < TIMEOUT,
            "{} connections, want {n}",
            monitor.connections()
        );
        thread::sleep(Duration::from_millis(10));
    }
    started.elapsed()
}

both_io! {

fn config() -> Config {
    io_config().with(|c| {
        c.port = 0;
        c.handshake_timeout = Some(LIMIT);
        c.write_timeout = Some(LIMIT);
    })
}

/// A server on a fresh in-memory database with `big` filled.
fn start(config: Config) -> (SocketAddr, Monitor<SimFs>) {
    let db = Db::open_with(SimFs::new(), "/oak").unwrap();
    let server = Server::bind(db, config).unwrap();
    let addr = server.local_addr();
    let monitor = server.monitor();
    thread::spawn(move || server.run());
    let mut c = Client::connect(addr).unwrap();
    c.set_timeout(Some(TIMEOUT)).unwrap();
    c.query("CREATE TABLE big (id INTEGER PRIMARY KEY, v TEXT)").unwrap();
    let text = "x".repeat(90);
    for start in (0..BIG_ROWS).step_by(1000) {
        let rows: Vec<String> = (start..start + 1000).map(|id| format!("({id}, '{text}')")).collect();
        c.query(&format!("INSERT INTO big VALUES {}", rows.join(", "))).unwrap();
    }
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    drop(c);
    wait_for_connections(&monitor, 0);
    (addr, monitor)
}

/// Says HELLO on a raw socket and reads READY.
fn said_hello(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(&hello()).unwrap();
    assert_eq!(response(&mut s), Some(Response::Ready { version: VERSION }));
    s
}

/// Sends large SELECTs on `s` and never reads, until the socket fills.
fn stop_reading(s: &mut TcpStream) {
    s.set_write_timeout(Some(Duration::from_millis(300))).unwrap();
    let select = query_frame("SELECT id, v FROM big");
    for _ in 0..20 {
        if s.write_all(&select).is_err() {
            break;
        }
    }
}

#[test]
fn a_hello_half_said_is_answered_0x42_and_its_seat_comes_back() {
    let (addr, monitor) = start(config().with(|c| c.max_connections = 1));
    let mut s = TcpStream::connect(addr).unwrap();
    let started = Instant::now();
    s.write_all(&hello()[..3]).unwrap();
    match response(&mut s) {
        Some(Response::Error { code, message }) => {
            assert_eq!(code, code::HANDSHAKE, "{message}");
            assert!(message.contains("HELLO"), "{message}");
        }
        other => panic!("expected ERROR 0x42, got {other:?}"),
    }
    let took = started.elapsed();
    assert!(took >= LIMIT, "cut after {took:?}, before the limit");
    assert!(took < LIMIT * 4, "cut only after {took:?}");
    assert!(closed(&mut s));
    wait_for_connections(&monitor, 0);
    // The one seat is free again.
    let mut c = Client::connect(addr).unwrap();
    c.set_timeout(Some(TIMEOUT)).unwrap();
    c.query("SELECT id FROM t").unwrap();
}

#[test]
fn a_hello_dripped_a_byte_at_a_time_meets_one_deadline() {
    let (addr, monitor) = start(config());
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    let started = Instant::now();
    // A byte every LIMIT / 3, to the end, on a thread of its own: each read
    // finds a byte well within the limit, so a limit per read would never
    // cut it, and the whole HELLO would be in after about four limits. One
    // deadline cuts it after one (review P3).
    let mut dripper = s.try_clone().unwrap();
    let drip = thread::spawn(move || {
        for b in hello() {
            if dripper.write_all(&[b]).is_err() {
                break;
            }
            thread::sleep(LIMIT / 3);
        }
    });
    match read_frame(&mut s).map(|f| f.map(|f| Response::decode(f).unwrap())) {
        Ok(Some(Response::Error { code, .. })) => assert_eq!(code, code::HANDSHAKE),
        other => panic!("expected ERROR 0x42, got {other:?}"),
    }
    let cut = started.elapsed();
    assert!(cut >= LIMIT, "cut after {cut:?}, before the limit");
    assert!(cut < LIMIT * 2, "cut only after {cut:?}: a limit per read?");
    drip.join().unwrap();
    wait_for_connections(&monitor, 0);
}

#[test]
fn with_no_handshake_limit_a_half_said_hello_waits() {
    let (addr, monitor) = start(config().with(|c| c.handshake_timeout = Some(Duration::ZERO)));
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(&hello()[..3]).unwrap();
    wait_for_connections(&monitor, 1);
    thread::sleep(LIMIT * 2);
    assert_eq!(monitor.connections(), 1);
    // And it can still finish.
    s.write_all(&hello()[3..]).unwrap();
    assert_eq!(response(&mut s), Some(Response::Ready { version: VERSION }));
}

#[test]
fn a_client_that_stops_reading_outside_a_transaction_is_let_go() {
    // No idle limit outside a transaction, as by default.
    let (addr, monitor) = start(config().with(|c| c.idle_timeout = None));
    let mut s = said_hello(addr);
    stop_reading(&mut s);
    let took = wait_for_connections(&monitor, 0);
    assert!(took < LIMIT * 6, "let go only after {took:?}");
    assert!(closed(&mut s));
}

#[test]
fn a_client_that_stops_reading_inside_a_transaction_is_let_go_and_rolled_back() {
    // The idle limit inside a transaction far off: the write limit acts.
    let (addr, monitor) = start(config().with(|c| {
        c.idle_in_transaction_timeout = Some(Duration::from_secs(60));
    }));
    let mut s = said_hello(addr);
    for sql in ["BEGIN", "INSERT INTO t VALUES (1)"] {
        s.write_all(&query_frame(sql)).unwrap();
        assert!(!matches!(response(&mut s), Some(Response::Error { .. }) | None));
    }
    stop_reading(&mut s);
    let took = wait_for_connections(&monitor, 0);
    assert!(took < LIMIT * 6, "let go only after {took:?}");
    let mut c = Client::connect(addr).unwrap();
    c.set_timeout(Some(TIMEOUT)).unwrap();
    match c.query("SELECT id FROM t").unwrap() {
        Output::Rows { rows, .. } => assert!(rows.is_empty(), "the INSERT survived: {rows:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_client_that_reads_slowly_but_steadily_gets_the_whole_answer() {
    let (addr, _monitor) = start(config().with(|c| c.write_timeout = Some(SLOW_WRITE_LIMIT)));
    let mut s = said_hello(addr);
    s.write_all(&query_frame("SELECT id, v FROM big")).unwrap();
    // 64 KiB every 0.1 s, through a buffer as a real client reads:
    // slower than the server writes, never a whole limit without
    // progress. (Reading a few bytes at a time would not do: the
    // receiver tells the sender of room only once enough has been read,
    // so a trickle of small reads can look like no progress at all.) The
    // answer is about 4 MB, so this takes several limits.
    struct Slow<'a>(&'a mut TcpStream);
    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            thread::sleep(Duration::from_millis(100));
            // A large read skips the buffer and comes here directly.
            let n = buf.len().min(64 * 1024);
            self.0.read(&mut buf[..n])
        }
    }
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    let started = Instant::now();
    let frame = read_frame(&mut std::io::BufReader::with_capacity(64 * 1024, Slow(&mut s)))
        .unwrap()
        .unwrap();
    assert!(started.elapsed() > LIMIT * 2, "too fast to show anything");
    match Response::decode(frame).unwrap() {
        Response::Rows { rows, .. } => assert_eq!(rows.len(), BIG_ROWS),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_limit_too_far_off_to_reach_means_no_limit_and_no_panic() {
    // `--handshake-timeout 1e18` parses; a deadline that far off cannot be
    // added to now, and must not panic the connection (review S5).
    let far = Duration::from_secs(u64::MAX / 2);
    let (addr, monitor) = start(config().with(|c| {
        c.handshake_timeout = Some(far);
        c.write_timeout = Some(far);
        c.idle_timeout = Some(far);
        c.idle_in_transaction_timeout = Some(far);
    }));
    let mut c = Client::connect(addr).unwrap();
    c.set_timeout(Some(TIMEOUT)).unwrap();
    for sql in ["BEGIN", "INSERT INTO t VALUES (7)", "COMMIT", "SELECT id FROM t"] {
        c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    assert_eq!(monitor.connections(), 1);
}

#[test]
fn with_no_write_limit_a_client_that_stops_reading_is_kept() {
    let (addr, monitor) = start(config().with(|c| c.write_timeout = Some(Duration::ZERO)));
    let mut s = said_hello(addr);
    stop_reading(&mut s);
    thread::sleep(LIMIT * 3);
    assert_eq!(monitor.connections(), 1);
}

}

#[test]
fn the_limits_default_to_ten_seconds_for_hello_and_sixty_for_writes() {
    let config = Config::default();
    assert_eq!(config.handshake_timeout, Some(Duration::from_secs(10)));
    assert_eq!(config.write_timeout, Some(Duration::from_secs(60)));
}
