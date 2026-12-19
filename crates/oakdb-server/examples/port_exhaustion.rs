//! Fault experiment for issue #132 (design 0038,
//! docs/experiments/0030-shutdown-wake-port-exhaustion.md): shut a server
//! down while every ephemeral port of this machine is taken, then free them.
//!
//!     cargo build --release -p oakdb-server --example port_exhaustion
//!     target/release/examples/port_exhaustion [thread|async] [hold seconds]
//!
//! It takes the ports itself, with connections to a listener of its own,
//! and holds them as open connections rather than in TIME_WAIT. Each of
//! its sockets closes with a reset (`SO_LINGER` 0), so the ports come back
//! the moment it lets go of them, or the moment the process ends however
//! it ends. It never holds them longer than the hold plus a few seconds,
//! and stops taking ports after `MAX_PORTS` or `TAKE_FOR` whatever
//! happens. While they are held no program on this machine can open a new
//! TCP connection from an ephemeral port, so keep the hold short.

#![cfg(unix)]

use std::io;
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oakdb::Db;
use oakdb_server::server::{Config, Io, Server, ShutdownHandle};

/// More than the 16,384 ports of macOS's and the 28,232 of Linux's default
/// range: a guard, not a target.
const MAX_PORTS: usize = 40_000;

/// The longest it spends taking ports.
const TAKE_FOR: Duration = Duration::from_secs(20);

/// How long `run` may take once the ports are back before the server is
/// called stuck.
const STUCK_AFTER: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let io = match args.first().map(String::as_str) {
        Some("async") => Io::Async,
        _ => Io::Thread,
    };
    let hold = Duration::from_secs(args.get(1).map_or(12, |a| a.parse().unwrap()));

    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("oak")).unwrap();
    let handle = ShutdownHandle::new();
    let config = Config::default().with(|c| {
        c.port = 0;
        c.io = io;
    });
    let server = Server::bind_with(db, config, handle.clone()).unwrap();
    let addr = server.local_addr();
    let running = thread::spawn(move || server.run());
    // Let `run` reach `accept` before the shutdown.
    thread::sleep(Duration::from_millis(200));

    let (clients, servers, taken_in) = take_ports();
    eprintln!(
        "took {} ports in {:.1}s",
        clients.len(),
        taken_in.as_secs_f64()
    );
    match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
        Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable => {
            eprintln!("a connection to the server now fails: {e}")
        }
        other => {
            eprintln!("the ports are not used up ({other:?}); giving them back");
            return;
        }
    }

    let start = Instant::now();
    handle.shutdown();
    while start.elapsed() < hold && !running.is_finished() {
        thread::sleep(Duration::from_millis(10));
    }
    let during = running.is_finished();
    eprintln!(
        "{:.1}s after shutdown, ports still taken: run {}",
        start.elapsed().as_secs_f64(),
        if during { "returned" } else { "still running" }
    );

    let freed = Instant::now();
    drop(clients);
    drop(servers.lock().unwrap().drain(..).collect::<Vec<_>>());
    while freed.elapsed() < STUCK_AFTER && !running.is_finished() {
        thread::sleep(Duration::from_millis(10));
    }
    if !running.is_finished() {
        eprintln!(
            "STUCK: run still running {:.0}s after the ports came back",
            freed.elapsed().as_secs_f64()
        );
        // Only this process: the server thread is ours.
        std::process::exit(2);
    }
    let report = running.join().unwrap();
    eprintln!(
        "run returned {:.3}s after the ports came back, {:.1}s after shutdown: {report:?}",
        freed.elapsed().as_secs_f64(),
        start.elapsed().as_secs_f64()
    );
}

/// Takes ephemeral ports until the system has none left: connections to a
/// listener of its own, each closing with a reset.
fn take_ports() -> (Vec<TcpStream>, Arc<Mutex<Vec<TcpStream>>>, Duration) {
    let hog = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = hog.local_addr().unwrap();
    let servers = Arc::new(Mutex::new(Vec::new()));
    {
        let servers = Arc::clone(&servers);
        thread::spawn(move || {
            for stream in hog.incoming().flatten() {
                reset_on_close(&stream);
                servers.lock().unwrap().push(stream);
            }
        });
    }
    let start = Instant::now();
    let mut clients = Vec::new();
    while clients.len() < MAX_PORTS && start.elapsed() < TAKE_FOR {
        match TcpStream::connect(to) {
            Ok(stream) => {
                reset_on_close(&stream);
                clients.push(stream);
            }
            Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable => break,
            Err(e) => panic!("taking a port failed: {e}"),
        }
    }
    (clients, servers, start.elapsed())
}

/// `SO_LINGER` 0: closing sends a reset and leaves nothing in TIME_WAIT.
fn reset_on_close(stream: &TcpStream) {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: a valid socket and a `linger` of the size given.
    let r = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&raw const linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(r, 0, "{}", io::Error::last_os_error());
}
