//! Fault experiments for the async server, run on both servers (issue
//! #101, design 0030 Q14; docs/experiments/0023-async-server-faults.md).
//! Build in release mode with the `oakdb` binary:
//!
//!     cargo build --release -p oakdb-server --bin oakdb --example async_faults
//!     OAKDB_IO=async target/release/examples/async_faults idle [connections]
//!     OAKDB_IO=async target/release/examples/async_faults noread [idle-timeout-seconds]
//!     OAKDB_IO=async target/release/examples/async_faults bigselect [rounds]
//!
//! `OAKDB_IO` is `thread` (the default) or `async`. Every mode runs a real
//! `oakdb serve` on a real directory.
//!
//! - `idle`: half the connections say HELLO and then nothing; the other
//!   half send three bytes of HELLO and stop (slowloris). Meanwhile one
//!   client runs point SELECTs. Says how many got a seat, what the server
//!   holds, how the working client's latency changed, and whether the
//!   half-said HELLOs are still open after 15 s.
//! - `noread`: a client sends large SELECTs and never reads the answers.
//!   Says whether the others still get answers and when, if ever, the
//!   server lets the one that does not read go.
//! - `bigselect`: with one async worker (`--async-workers 1`), a client
//!   reads a 100,000-row table again and again while another runs point
//!   SELECTs. Says how much the small statements wait, against the same
//!   without the large client.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use oakdb_server::client::{Client, ClientError};
use oakdb_server::protocol::{code, write_frame, Request, VERSION};
use oakdb_server::rlimit::raise_fd_limit;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n = |i: usize, default: u64| args.get(i + 1).map_or(default, |a| a.parse().unwrap());
    match args.get(1).map(String::as_str) {
        Some("idle") => idle(n(1, 10_000) as usize),
        Some("noread") => noread(n(1, 0)),
        Some("bigselect") => bigselect(n(1, 5)),
        _ => {
            eprintln!("usage: async_faults idle [n] | noread [idle-timeout-s] | bigselect [rounds]")
        }
    }
}

fn io() -> String {
    std::env::var("OAKDB_IO").unwrap_or_else(|_| "thread".to_string())
}

fn oakdb_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().parent().unwrap().join("oakdb")
}

/// A real `oakdb serve`, its port, and the lines it writes to stderr.
struct Serving {
    child: Child,
    addr: SocketAddr,
    log: mpsc::Receiver<String>,
}

impl Serving {
    fn start(data: &Path, extra: &[&str]) -> Serving {
        let mut child = Command::new(oakdb_binary())
            .args(["serve", "--port", "0", "--io", &io(), "--data"])
            .arg(data)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        let port: u16 = line
            .split("listening on ")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .and_then(|addr| addr.rsplit(':').next())
            .and_then(|port| port.trim().parse().ok())
            .unwrap_or_else(|| panic!("no port in {line:?}"));
        let (tx, log) = mpsc::channel();
        let err = child.stderr.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Serving {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            log,
        }
    }

    fn client(&self) -> Client {
        let client = Client::connect_timeout(self.addr, Duration::from_secs(10)).unwrap();
        client.set_timeout(Some(Duration::from_secs(60))).unwrap();
        client
    }

    /// Resident memory (KB) and threads, asked of the kernel: with
    /// thousands of sockets open this process cannot start `ps`.
    #[cfg(target_os = "macos")]
    fn held(&self) -> (u64, u64) {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `info` is a `proc_taskinfo` of `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                self.child.id() as libc::c_int,
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        assert_eq!(got, size, "proc_pidinfo");
        (info.pti_resident_size / 1024, info.pti_threadnum as u64)
    }

    #[cfg(not(target_os = "macos"))]
    fn held(&self) -> (u64, u64) {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.child.id())).unwrap();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .and_then(|v| v.split_whitespace().next())
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        };
        (field("VmRSS:"), field("Threads:"))
    }

    /// Lines the server wrote that contain `what`, waiting at most `wait`
    /// for the first.
    fn log_lines(&self, what: &str, wait: Duration) -> Vec<String> {
        let deadline = Instant::now() + wait;
        let mut found = Vec::new();
        while let Ok(line) = self
            .log
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if line.contains(what) {
                found.push(line);
            }
            if !found.is_empty() && self.log.try_recv().is_err() {
                break;
            }
        }
        found
    }

    fn drain_log(&self) {
        while self.log.try_recv().is_ok() {}
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `t (id INTEGER PRIMARY KEY, v TEXT)` with `rows` rows of 50 bytes each.
fn fill(server: &Serving, rows: u64) {
    let mut c = server.client();
    c.query("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
        .unwrap();
    let text = "x".repeat(50);
    for start in (0..rows).step_by(1000) {
        let values: Vec<String> = (start..(start + 1000).min(rows))
            .map(|id| format!("({id}, '{text}')"))
            .collect();
        c.query(&format!("INSERT INTO t VALUES {}", values.join(", ")))
            .unwrap();
    }
}

/// Point SELECTs on one connection for `for_`: their latencies, sorted.
fn point_selects(client: &mut Client, rows: u64, for_: Duration) -> Vec<Duration> {
    let mut took = Vec::new();
    let mut id = 0;
    let end = Instant::now() + for_;
    while Instant::now() < end {
        id = (id * 7919 + 1) % rows;
        let started = Instant::now();
        client
            .query(&format!("SELECT v FROM t WHERE id = {id}"))
            .unwrap();
        took.push(started.elapsed());
    }
    took.sort();
    took
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 * p) as usize).min(sorted.len() - 1)]
}

fn summary(sorted: &[Duration]) -> String {
    format!(
        "{} queries, p50 {:.0?}, p99 {:.1?}, max {:.1?}",
        sorted.len(),
        pct(sorted, 0.50),
        pct(sorted, 0.99),
        sorted.last().unwrap()
    )
}

fn hello() -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Request::Hello { version: VERSION }.encode()).unwrap();
    bytes
}

/// Whether the server closed `s`: a read that finds the end, or a reset.
fn closed_by_server(mut s: &TcpStream) -> bool {
    s.set_nonblocking(true).unwrap();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return false,
            Err(_) => return true,
        }
    }
}

fn idle(n: usize) {
    raise_fd_limit(n as u64 + 256).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let max = (n + 16).to_string();
    let server = Serving::start(dir.path(), &["--max-connections", &max]);
    fill(&server, 10_000);
    let mut worker = server.client();
    let before = point_selects(&mut worker, 10_000, Duration::from_secs(3));
    let (rss0, threads0) = server.held();

    // Half say HELLO and then nothing; half say three bytes of it.
    let started = Instant::now();
    let hello = hello();
    let (mut seated, mut refused, mut failed) = (0, 0, 0);
    let mut idle_ones = Vec::new();
    let mut partial = Vec::new();
    for i in 0..n {
        if i % 2 == 0 {
            match Client::connect_timeout(server.addr, Duration::from_secs(10)) {
                Ok(c) => {
                    seated += 1;
                    idle_ones.push(c);
                }
                Err(ClientError::Server {
                    code: code::TOO_MANY_CONNECTIONS,
                    ..
                }) => refused += 1,
                Err(_) => failed += 1,
            }
        } else {
            match TcpStream::connect_timeout(&server.addr, Duration::from_secs(10)) {
                Ok(mut s) => {
                    let _ = s.write_all(&hello[..3]);
                    partial.push(s);
                }
                Err(_) => failed += 1,
            }
        }
    }
    let opened_in = started.elapsed();
    thread::sleep(Duration::from_secs(2));
    let (rss1, threads1) = server.held();
    let during = point_selects(&mut worker, 10_000, Duration::from_secs(3));
    // The thread server gives each connection a thread from the HELLO
    // on; is a HELLO half said ever given up on?
    thread::sleep(Duration::from_secs(15));
    let partial_closed = partial.iter_mut().filter(|s| closed_by_server(s)).count();
    let late = Client::connect_timeout(server.addr, Duration::from_secs(10));
    println!(
        "idle {} n={n}: opened in {opened_in:.1?}; HELLO said: {seated} seated, {refused} refused 0x45, \
         {failed} failed to connect; half-said HELLOs: {} open, {partial_closed} closed by the server after 17 s",
        io(),
        partial.len() - partial_closed
    );
    println!(
        "  server before: {rss0} KB, {threads0} threads; with them: {rss1} KB, {threads1} threads \
         ({:.1} KB a connection)",
        (rss1 as f64 - rss0 as f64) / n as f64
    );
    println!("  working client before: {}", summary(&before));
    println!("  working client with them: {}", summary(&during));
    println!(
        "  one more client after: {}",
        match late {
            Ok(_) => "seated".to_string(),
            Err(e) => format!("{e}"),
        }
    );
}

fn noread(idle_timeout: u64) {
    let dir = tempfile::tempdir().unwrap();
    let limit = idle_timeout.to_string();
    let extra: Vec<&str> = if idle_timeout > 0 {
        vec!["--idle-timeout", &limit]
    } else {
        vec![]
    };
    let server = Serving::start(dir.path(), &extra);
    fill(&server, 20_000);
    server.drain_log();

    // Sends 50 SELECTs of the whole table (about 1.4 MB each) and reads
    // nothing: the server's writes fill the socket and wait.
    let mut deaf = TcpStream::connect(server.addr).unwrap();
    let deaf_addr = deaf.local_addr().unwrap().to_string();
    deaf.write_all(&hello()).unwrap();
    let query = {
        let mut bytes = Vec::new();
        write_frame(
            &mut bytes,
            &Request::Query("SELECT id, v FROM t".to_string()).encode(),
        )
        .unwrap();
        bytes
    };
    deaf.set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut sent = 0;
    for _ in 0..50 {
        if deaf.write_all(&query).is_err() {
            break;
        }
        sent += 1;
    }
    let stuck_at = Instant::now();

    let mut worker = server.client();
    let during = point_selects(&mut worker, 20_000, Duration::from_secs(5));
    // Others keep connecting and leaving.
    let mut others = 0;
    for _ in 0..50 {
        if Client::connect_timeout(server.addr, Duration::from_secs(5))
            .and_then(|mut c| c.query("SELECT v FROM t WHERE id = 1"))
            .is_ok()
        {
            others += 1;
        }
    }
    // Long enough for any limit to act, then look at the socket itself:
    // closed by the server, or still open.
    thread::sleep(Duration::from_secs(idle_timeout * 3 + 10).saturating_sub(stuck_at.elapsed()));
    let looked_at = stuck_at.elapsed().as_secs_f64();
    let why = server
        .log_lines(&deaf_addr, Duration::from_millis(500))
        .into_iter()
        .find(|l| !l.ends_with(" connected"))
        .unwrap_or_default();
    let let_go = if closed_by_server(&deaf) {
        format!("closed by the server, looked at {looked_at:.1} s after it stopped reading ({why})")
    } else {
        format!("still open {looked_at:.1} s after it stopped reading")
    };
    let (rss, threads) = server.held();
    println!(
        "noread {} idle-timeout={idle_timeout}s: {sent} of 50 SELECTs sent before the socket filled",
        io()
    );
    println!("  working client meanwhile: {}", summary(&during));
    println!("  {others} of 50 new clients answered");
    println!("  the client that does not read: {let_go}");
    println!("  server: {rss} KB, {threads} threads");
}

fn bigselect(rounds: u64) {
    let dir = tempfile::tempdir().unwrap();
    let server = Serving::start(dir.path(), &["--async-workers", "1"]);
    fill(&server, 100_000);
    let mut worker = server.client();
    for round in 1..=rounds {
        let alone = point_selects(&mut worker, 100_000, Duration::from_secs(3));
        let stop = Arc::new(AtomicBool::new(false));
        let big = {
            let stop = stop.clone();
            let mut c = server.client();
            thread::spawn(move || {
                let mut reads = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    c.query("SELECT id, v FROM t").unwrap();
                    reads.push(started.elapsed());
                }
                reads
            })
        };
        thread::sleep(Duration::from_millis(200));
        let with_big = point_selects(&mut worker, 100_000, Duration::from_secs(3));
        stop.store(true, Ordering::Relaxed);
        let mut reads = big.join().unwrap();
        reads.sort();
        println!(
            "bigselect {} round {round}: alone: {}; with the large reader: {}; large SELECT: {} reads, p50 {:.0?}",
            io(),
            summary(&alone),
            summary(&with_big),
            reads.len(),
            pct(&reads, 0.5)
        );
    }
}
