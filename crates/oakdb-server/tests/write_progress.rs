//! The write limit counts progress itself, the same way on both servers
//! (issue #105, design 0035): a response that gets less than 64 KiB out
//! within `--write-timeout` closes the connection (Q1 B), measured by
//! the server's own writes that do not wait, every tick (Q2 M1, Q3 T1),
//! not by what the system calls "room to write".
//!
//! - a client that never reads is cut within a second of the limit;
//! - a client that drips its reads, under 64 KiB per limit, is cut too,
//!   within two limits: a byte now and then is no longer progress;
//! - a client that reads slowly but steadily, well over 64 KiB per limit,
//!   keeps going.

#[macro_use]
mod both;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_server::client::Client;
use oakdb_server::protocol::{read_frame, write_frame, Request, Response, VERSION};
use oakdb_server::server::{Monitor, Server};
use oakdb_sql::Output;

/// How long a test waits on the server before failing instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Rows in `big`, each a 512 KiB blob: a SELECT of them all is 12 MiB,
/// far more than a socket's buffers hold on either system.
const BIG_ROWS: usize = 24;

/// How much later than the limit a cut may come: the tick and the test's
/// own scheduling (design 0035 Q6, "± 몇 초").
const SLACK: Duration = Duration::from_secs(1);

const SELECT_BIG: &str = "SELECT id, b FROM big";

fn query_frame(sql: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Request::Query(sql.to_string()).encode()).unwrap();
    bytes
}

/// Waits until the server serves `n` connections, failing after `within`;
/// returns when it saw that.
fn connections_become<F: oakdb::fs::Fs>(
    monitor: &Monitor<F>,
    n: usize,
    within: Duration,
) -> Instant {
    let started = Instant::now();
    while monitor.connections() != n {
        assert!(
            started.elapsed() < within,
            "still {} connections after {:?}, want {n}",
            monitor.connections(),
            started.elapsed()
        );
        thread::sleep(Duration::from_millis(10));
    }
    Instant::now()
}

/// A socket connected to `addr` whose receive buffer is fixed at `bytes`
/// before it connects, so the window it offers is never larger and the
/// system does not grow it, on macOS and Linux alike.
fn connect_with_receive_buffer(addr: SocketAddr, bytes: libc::c_int) -> TcpStream {
    use std::os::fd::FromRawFd;
    let SocketAddr::V4(v4) = addr else {
        panic!("the server listens on IPv4: {addr}")
    };
    // SAFETY: a new socket, closed by the `TcpStream` that takes it; each
    // option and address is a value of the size given.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        let s = TcpStream::from_raw_fd(fd);
        let rc = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&bytes as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        let mut sin: libc::sockaddr_in = std::mem::zeroed();
        #[cfg(target_os = "macos")]
        {
            sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        }
        sin.sin_family = libc::AF_INET as libc::sa_family_t;
        sin.sin_port = v4.port().to_be();
        sin.sin_addr.s_addr = u32::from(*v4.ip()).to_be();
        let rc = libc::connect(
            fd,
            (&sin as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        s
    }
}

both_io! {

/// A server on a fresh in-memory database with `big` filled, and how long
/// a SELECT of it all takes with a client that reads at once: an upper
/// bound on the time before the server starts to write.
fn start(write_timeout: Duration) -> (SocketAddr, Monitor<SimFs>, Duration) {
    let db = Db::open_with(SimFs::new(), "/oak").unwrap();
    let config = io_config().with(|c| {
        c.port = 0;
        c.write_timeout = Some(write_timeout);
        c.idle_timeout = None;
    });
    let server = Server::bind(db, config).unwrap();
    let addr = server.local_addr();
    let monitor = server.monitor();
    thread::spawn(move || server.run());
    let mut c = Client::connect(addr).unwrap();
    c.set_timeout(Some(TIMEOUT)).unwrap();
    c.query("CREATE TABLE big (id INTEGER PRIMARY KEY, b BLOB)").unwrap();
    let blob = "ab".repeat(512 * 1024);
    for id in 0..BIG_ROWS {
        c.query(&format!("INSERT INTO big VALUES ({id}, X'{blob}')")).unwrap();
    }
    let started = Instant::now();
    match c.query(SELECT_BIG).unwrap() {
        Output::Rows { rows, .. } => assert_eq!(rows.len(), BIG_ROWS),
        other => panic!("{other:?}"),
    }
    let answer = started.elapsed();
    drop(c);
    connections_become(&monitor, 0, TIMEOUT);
    (addr, monitor, answer)
}

/// Says HELLO on a raw socket, reads READY, and asks for all of `big`.
fn asked_for_big(addr: SocketAddr) -> (TcpStream, Instant) {
    ask_for_big(TcpStream::connect(addr).unwrap())
}

/// Says HELLO on `s`, reads READY, and asks for all of `big`.
fn ask_for_big(mut s: TcpStream) -> (TcpStream, Instant) {
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write_frame(&mut s, &Request::Hello { version: VERSION }.encode()).unwrap();
    let ready = Response::decode(read_frame(&mut s).unwrap().unwrap()).unwrap();
    assert_eq!(ready, Response::Ready { version: VERSION });
    s.write_all(&query_frame(SELECT_BIG)).unwrap();
    (s, Instant::now())
}

#[test]
fn a_client_that_never_reads_is_cut_within_a_second_of_the_limit() {
    let limit = Duration::from_secs(3);
    let (addr, monitor, answer) = start(limit);
    let (s, asked) = asked_for_big(addr);
    connections_become(&monitor, 1, TIMEOUT);
    // The server stops making progress once the buffers fill, which is
    // after the statement ran: within `answer` of asking.
    let cut = connections_become(&monitor, 0, limit + SLACK + answer + TIMEOUT) - asked;
    eprintln!("cut after {cut:?} (limit {limit:?}, answer {answer:?})");
    assert!(cut >= limit, "cut after {cut:?}, before the limit {limit:?}");
    assert!(
        cut <= limit + SLACK + answer,
        "cut after {cut:?}: more than {SLACK:?} past the limit {limit:?} \
         (the answer itself takes {answer:?})"
    );
    drop(s);
}

#[test]
fn a_client_that_drips_under_64_kib_per_limit_is_cut() {
    // 1 KiB every 0.1 s: 20 KiB per limit, a third of the floor. Each
    // read frees room in the end, so the system takes a little more now
    // and then; before #105 that was progress and the connection stayed.
    let limit = Duration::from_secs(2);
    let (addr, monitor, answer) = start(limit);
    let (mut s, asked) = asked_for_big(addr);
    let ours = s.try_clone().unwrap();
    connections_become(&monitor, 1, TIMEOUT);
    let drip = thread::spawn(move || {
        let mut buf = [0u8; 1024];
        let mut got = 0;
        while let Ok(n) = s.read(&mut buf) {
            if n == 0 {
                break;
            }
            got += n;
            thread::sleep(Duration::from_millis(100));
        }
        got
    });
    let cut = connections_become(&monitor, 0, limit * 3 + answer + SLACK) - asked;
    eprintln!("cut after {cut:?} (limit {limit:?}, answer {answer:?})");
    assert!(cut >= limit, "cut after {cut:?}, before the limit {limit:?}");
    // A dripping client is cut by two limits, not one (design 0035's
    // correction, issue #127; protocol.md 2-2): the system may take
    // 64 KiB or more at once while the client's buffer fills, and that is
    // progress, so the clock starts once more. #127 saw it with the
    // client's buffer fixed at 64 KiB; under load (issue #147) it came
    // with the system's default buffer too: 220 KiB taken at 1.66 s, and
    // the cut 2.0 s after that last progress, at 3.77 s. Why the system
    // takes that much then (a window it grows?) is a guess, not measured.
    // The tick did not wake late: every cut came within 40 ms of a limit
    // after the last progress.
    //
    // This bound catches only a late restart: last progress after about
    // limit + SLACK + answer. Early restarts pass however many there are
    // (at 0.5 s and 1.0 s, the cut at 3.0 s). Before #105 the connection
    // stayed, so it still tells a trickle from progress.
    assert!(
        cut <= limit * 2 + SLACK + answer,
        "cut after {cut:?}: more than {SLACK:?} past two limits of {limit:?} \
         (the answer itself takes {answer:?})"
    );
    // What the buffers still hold would take minutes to drip.
    let _ = ours.shutdown(std::net::Shutdown::Both);
    let got = drip.join().unwrap();
    assert!(got < 12_000_000, "the dripping client got the whole answer: {got} bytes");
}

#[test]
fn a_client_that_reads_steadily_well_over_64_kib_per_limit_keeps_going() {
    // 64 KiB every 0.2 s with a 2 s limit: 640 KiB per limit, ten times
    // the floor, for four limits. It must not be cut, however the system
    // tells of room (on Linux an async write used to wait for half the
    // buffer: experiment 0024 finding D).
    //
    // The system frees room in its own batches, not at each read: with
    // this client macOS let the server write 255 KiB about once a second
    // (four reads), and with buffers the system has grown, a batch can
    // be a quarter of the client's buffer, up to 1 MB. So the reader is
    // well above the floor, and its receive buffer is fixed at 64 KiB
    // before it connects, which keeps the system from growing it
    // (experiment 0027).
    let limit = Duration::from_secs(2);
    let (addr, monitor, _answer) = start(limit);
    let (mut s, _asked) = ask_for_big(connect_with_receive_buffer(addr, 64 * 1024));
    connections_become(&monitor, 1, TIMEOUT);
    let mut buf = vec![0u8; 64 * 1024];
    let mut got = 0;
    let started = Instant::now();
    while started.elapsed() < limit * 4 {
        thread::sleep(Duration::from_millis(200));
        let mut want = buf.len();
        while want > 0 {
            let n = s.read(&mut buf[..want]).unwrap();
            assert!(n > 0, "closed after {:?}, {got} bytes in", started.elapsed());
            want -= n;
            got += n;
        }
        assert_eq!(monitor.connections(), 1, "cut after {:?}, {got} bytes in", started.elapsed());
    }
}

}
