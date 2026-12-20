//! The network benchmark measures what it says it does (issue #39, design
//! 0029): short windows against servers in this process, so these run in
//! CI in a few seconds. The numbers themselves are not checked; how they
//! are counted is.

use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use oakdb::Db;
use oakdb_bench::net::{self, Histogram, LoadConfig, Mode, NetWorkload};
use oakdb_bench::sqlite_server::{self, Setup, SqliteServer};
use oakdb_server::protocol::code;
use oakdb_server::server::{Config, Server};

const PRELOAD: usize = 200;
const HOT: usize = 16;

/// An Oakdb server on a fresh database in `dir`, with the benchmark's rows
/// put in, taking at most `max` connections.
fn oak_server(dir: &std::path::Path, max: usize) -> SocketAddr {
    let db = Db::open(dir).unwrap();
    net::preload_oak(&db, PRELOAD, HOT);
    let server = Server::bind(
        db,
        Config::default().with(|c| {
            c.port = 0;
            c.max_connections = max;
        }),
    )
    .unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn sqlite(dir: &std::path::Path, setup: Setup) -> SocketAddr {
    let server = SqliteServer::bind(&dir.join("db.sqlite"), setup, PRELOAD, HOT).unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn load(addr: SocketAddr, workload: NetWorkload, clients: usize) -> LoadConfig {
    LoadConfig {
        warmup: Duration::from_millis(30),
        window: Duration::from_millis(300),
        preload: PRELOAD,
        hot: HOT,
        ..LoadConfig::new(addr, workload, clients)
    }
}

// ---- the histogram (design 0029 Q10) ----

/// Values under 16 µs have a bucket each; above, a bucket is at most 1/16
/// of its lower bound wide, so a quantile is off by at most about 6%.
#[test]
fn every_value_lands_in_a_bucket_no_wider_than_a_sixteenth() {
    for v in (0..16).chain([16, 17, 31, 32, 100, 999, 4_096, 123_456, 9_999_999]) {
        let b = Histogram::bucket_of(v);
        let (lo, hi) = (Histogram::bucket_low(b), Histogram::bucket_low(b + 1));
        assert!(lo <= v && v < hi, "{v} in [{lo}, {hi})");
        if v < 16 {
            assert_eq!((lo, hi), (v, v + 1));
        } else {
            assert!((hi - lo) * 16 <= lo, "{v}: [{lo}, {hi}) too wide");
        }
    }
}

/// The count is what was recorded, quantiles fall within a bucket of the
/// truth, and the line form reads back the same.
#[test]
fn a_histogram_counts_reads_quantiles_and_round_trips() {
    let mut h = Histogram::new();
    for v in 1..=1000 {
        h.record(v);
    }
    assert_eq!(h.count(), 1000);
    let p50 = h.quantile(0.5);
    let p99 = h.quantile(0.99);
    assert!((470.0..=530.0).contains(&p50), "p50 {p50}");
    assert!((930.0..=1050.0).contains(&p99), "p99 {p99}");
    assert!((h.mean() - 500.5).abs() < 0.01);
    let back = Histogram::decode(&h.encode()).unwrap();
    assert_eq!(back, h);
    let mut both = h.clone();
    both.merge(&back);
    assert_eq!(both.count(), 2000);
    assert_eq!(Histogram::new().quantile(0.5), 0.0);
}

// ---- the load generator against Oakdb (Q3, Q4, Q7) ----

/// Closed loop: only answers inside the window count, each counted answer
/// is one latency sample, and Little's law holds roughly (Q4), though only
/// on a quiet machine.
#[test]
fn closed_loop_counts_the_window_and_records_one_latency_per_answer() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let out = net::run_load(&load(addr, NetWorkload::N1, 4));
    assert!(out.commits > 0, "{out:?}");
    assert_eq!(out.errors, 0, "{out:?}");
    assert_eq!(out.unanswered, 0, "{out:?}");
    assert!(out.total_commits >= out.commits, "{out:?}");
    assert_eq!(out.latency.count(), out.commits, "{out:?}");
    assert!(out.thread_min <= out.thread_max, "{out:?}");
    let little = out.little.expect("closed loop computes Little's law");
    assert!(little.is_finite() && little > 0.0, "N / (X R) = {little}");
    // How close it comes to 1 says how good the measurement is, not
    // whether the code is right: a busy CI runner stalls the clients
    // between answers and pushed it to 1.47 (PR #90). Checked only off CI.
    if std::env::var_os("CI").is_none() {
        assert!((0.7..1.3).contains(&little), "N / (X R) = {little}");
    }
    assert!(out.line().contains("commits="), "{}", out.line());
}

/// A window of no time gives no commits and no error (design 0029 Q15).
#[test]
fn a_window_of_no_time_gives_zero_throughput_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let config = LoadConfig {
        window: Duration::ZERO,
        ..load(addr, NetWorkload::N1, 2)
    };
    let out = net::run_load(&config);
    assert_eq!(out.commits, 0, "{out:?}");
    assert_eq!(out.per_second(), 0.0);
    assert_eq!(out.errors, 0, "{out:?}");
}

/// Every workload runs against Oakdb without an error; the hot counters of
/// N5 add up to the commits that succeeded, retries not counted (Q17).
#[test]
fn every_workload_runs_and_hot_counters_add_up_to_successful_commits() {
    for workload in [
        NetWorkload::N1,
        NetWorkload::N2,
        NetWorkload::N3,
        NetWorkload::N4,
        NetWorkload::N5,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let addr = oak_server(dir.path(), 64);
        let out = net::run_load(&load(addr, workload, 6));
        assert!(out.commits > 0, "{workload:?}: {out:?}");
        assert_eq!(out.errors, 0, "{workload:?}: {out:?}");
        if workload == NetWorkload::N5 {
            assert_eq!(out.hot_sum, Some(out.total_commits), "{out:?}");
        } else {
            assert_eq!(out.hot_sum, None);
        }
    }
}

/// Open loop: about the asked rate gets through, and latency is taken from
/// when each request was due (coordinated omission, Q4).
#[test]
fn open_loop_sends_at_the_rate_and_records_how_late_it_sent() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let config = LoadConfig {
        mode: Mode::Open { rate: 400.0 },
        window: Duration::from_millis(500),
        ..load(addr, NetWorkload::N2, 4)
    };
    let out = net::run_load(&config);
    let rate = out.per_second();
    assert!((280.0..=520.0).contains(&rate), "{rate}/s: {out:?}");
    assert_eq!(out.late.count(), out.commits, "{out:?}");
    assert!(out.little.is_none(), "Little's law is for the closed loop");
}

/// Past the limit: extra clients are turned away with 0x45 while the ones
/// inside keep working (Q2).
#[test]
fn clients_past_the_limit_are_turned_away_and_the_rest_keep_working() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 4);
    let config = LoadConfig {
        extra_clients: 2,
        ..load(addr, NetWorkload::N2, 4)
    };
    let out = net::run_load(&config);
    assert!(out.rejected > 0, "{out:?}");
    assert!(out.commits > 0, "{out:?}");
    assert_eq!(out.errors, 0, "{out:?}");
}

/// Connecting one after another: each connection is one sample (Q1).
#[test]
fn connect_mode_times_one_connection_after_another() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let config = LoadConfig {
        mode: Mode::Connect,
        ..load(addr, NetWorkload::N2, 1)
    };
    let out = net::run_load(&config);
    assert!(out.commits > 0, "{out:?}");
    assert_eq!(out.latency.count(), out.commits);
    assert_eq!(out.errors, 0, "{out:?}");
}

/// When the server goes away mid-window the load generator ends and counts
/// the requests left without an answer instead of hanging (Q15 (나)).
#[test]
fn a_server_that_goes_away_leaves_unanswered_requests_not_a_hang() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path()).unwrap();
    net::preload_oak(&db, PRELOAD, HOT);
    let server = Server::bind(db, Config::default().with(|c| c.port = 0)).unwrap();
    let addr = server.local_addr();
    let handle = server.shutdown_handle();
    thread::spawn(move || server.run());
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        handle.shutdown();
    });
    let out = net::run_load(&LoadConfig {
        window: Duration::from_secs(2),
        ..load(addr, NetWorkload::N1, 3)
    });
    assert!(out.unanswered > 0 || out.errors > 0, "{out:?}");
}

// ---- SQLite behind the same protocol (Q9, G1) ----

/// SQLite's plain BEGIN is deferred; the server runs BEGIN IMMEDIATE
/// instead, whatever the spelling (design 0029 G1).
#[test]
fn begin_is_run_as_begin_immediate() {
    for sql in [
        "BEGIN",
        "begin;",
        " Begin Transaction ",
        "BEGIN TRANSACTION;",
    ] {
        assert_eq!(sqlite_server::rewrite(sql), "BEGIN IMMEDIATE", "{sql:?}");
    }
    assert_eq!(sqlite_server::rewrite("COMMIT"), "COMMIT");
    assert_eq!(
        sqlite_server::rewrite("SELECT v FROM t WHERE id = 1"),
        "SELECT v FROM t WHERE id = 1"
    );
}

/// A busy database is a conflict (0x20), so the clients retry it as they
/// do Oakdb's; a duplicate key is 0x08 (G1).
#[test]
fn sqlite_errors_map_to_the_protocol_codes() {
    let busy =
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), None);
    assert_eq!(sqlite_server::error_code(&busy), code::CONFLICT);
    let dup = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
        None,
    );
    assert_eq!(sqlite_server::error_code(&dup), code::DUPLICATE_KEY);
}

/// Both setups serve every workload without an error; with one shared
/// connection (S2) a transaction keeps the connection to itself.
#[test]
fn sqlite_serves_every_workload_in_both_setups() {
    for setup in [Setup::S1, Setup::S2] {
        for workload in [
            NetWorkload::N1,
            NetWorkload::N2,
            NetWorkload::N4,
            NetWorkload::N5,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let addr = sqlite(dir.path(), setup);
            let out = net::run_load(&load(addr, workload, 4));
            assert!(out.commits > 0, "{setup:?} {workload:?}: {out:?}");
            assert_eq!(out.errors, 0, "{setup:?} {workload:?}: {out:?}");
            if workload == NetWorkload::N5 {
                assert_eq!(out.hot_sum, Some(out.total_commits), "{out:?}");
            }
        }
    }
}

// ---- the server binary (Q5, F2, F3) ----

/// `net_server` prints its port, answers `stats` with the engine's counts,
/// and on `stop` prints a last line and ends cleanly.
#[test]
fn the_server_binary_reports_its_port_and_stats_and_stops_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_net_server"))
        .args([
            "--fs",
            "nosync",
            "--port",
            "0",
            "--preload",
            "100",
            "--data",
        ])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let port: u16 = line
        .trim()
        .strip_prefix("port=")
        .unwrap_or_else(|| panic!("{line:?}"))
        .parse()
        .unwrap();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let config = LoadConfig {
        preload: 100,
        ..load(addr, NetWorkload::N1, 2)
    };
    let done = net::run_load(&config);
    assert!(done.commits > 0, "{done:?}");
    writeln!(stdin, "stats").unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    assert!(
        line.starts_with("stats ") && line.contains("commits="),
        "{line:?}"
    );
    // The involuntary context switches apart (design 0037 Q2).
    assert!(line.contains(" server_nivcsw="), "{line:?}");
    for field in [
        " server_runnable_us=",
        " server_rcpu_us=",
        " server_pcore_us=",
    ] {
        assert!(line.contains(field), "{field} missing: {line:?}");
    }
    writeln!(stdin, "stop").unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    assert!(
        line.starts_with("stopped ") && line.contains("clean=true"),
        "{line:?}"
    );
    assert!(child.wait().unwrap().success());
}

/// A connection the server's backlog dropped is tried again, as a real
/// client would, and counted: macOS keeps 128 waiting connections, so 512
/// clients connecting at once can lose some (design 0029 Q1).
#[test]
fn a_connection_that_fails_is_tried_again_and_counted() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        let db = Db::open(&path).unwrap();
        let server = Server::bind(db, Config::default().with(|c| c.port = port)).unwrap();
        server.run();
    });
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (client, retries) = net::connect_retrying(addr);
    assert!(client.is_ok(), "{:?}", client.err());
    assert!(retries > 0);
}

// ---- the async driver (issue #66, design 0030 Q9) ----

/// Ids tell apart the thousands of clients ticket 28 runs: a process can
/// have only about 4 096 threads on macOS, so those clients are tasks.
#[test]
fn ids_tell_apart_ten_thousand_clients() {
    const { assert!(net::MAX_CLIENTS >= 10_000) };
}

/// The async driver counts as the thread driver does: the same window,
/// one latency per counted answer, Little's law, the same workloads.
#[test]
fn the_async_driver_counts_as_the_thread_driver_does() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    for workload in [NetWorkload::N1, NetWorkload::N2, NetWorkload::N5] {
        let out = net::run_load(&LoadConfig {
            driver: net::Driver::Async { workers: Some(2) },
            ..load(addr, workload, 8)
        });
        assert!(out.commits > 0, "{workload:?}: {out:?}");
        assert_eq!(out.errors, 0, "{out:?}");
        assert_eq!(out.unanswered, 0, "{out:?}");
        assert_eq!(out.connect_failures, 0, "{out:?}");
        assert_eq!(out.latency.count(), out.commits, "{out:?}");
        assert!(out.little.is_some_and(|l| l.is_finite() && l > 0.0));
        if workload == NetWorkload::N5 {
            assert!(out.hot_sum.is_some(), "{out:?}");
        }
        assert!(out.line().contains("driver=async"), "{}", out.line());
    }
}

/// Idle clients on the async driver stay connected for the hold and send
/// nothing.
#[test]
fn async_idle_clients_hold_their_connections_and_send_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let out = net::run_load(&LoadConfig {
        driver: net::Driver::Async { workers: None },
        mode: Mode::Idle {
            hold: Duration::from_millis(100),
        },
        ..load(addr, NetWorkload::N1, 16)
    });
    assert_eq!(out.connect_failures, 0, "{out:?}");
    assert_eq!(out.commits, 0, "{out:?}");
    assert_eq!(out.total_commits, 0, "{out:?}");
}

/// Some idle clients wait inside a transaction they began (design 0030
/// Q10, W3): what a held transaction adds to a connection's cost. Both
/// drivers.
#[test]
fn some_idle_clients_wait_inside_a_transaction() {
    for driver in [net::Driver::Threads, net::Driver::Async { workers: None }] {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path()).unwrap();
        net::preload_oak(&db, PRELOAD, HOT);
        let server = Server::bind(db, Config::default().with(|c| c.port = 0)).unwrap();
        let (addr, monitor) = (server.local_addr(), server.monitor());
        thread::spawn(move || server.run());
        let config = LoadConfig {
            driver,
            mode: Mode::Idle {
                hold: Duration::from_millis(800),
            },
            idle_in_transaction: 3,
            ..load(addr, NetWorkload::N1, 8)
        };
        let run = thread::spawn(move || net::run_load(&config));
        let mut open = 0;
        for _ in 0..40 {
            thread::sleep(Duration::from_millis(25));
            open = monitor.stats().open_transactions;
            if monitor.connections() == 8 && open == 3 {
                break;
            }
        }
        assert_eq!(open, 3, "{driver:?}");
        let out = run.join().unwrap();
        assert_eq!(out.connect_failures, 0, "{out:?}");
        assert_eq!(out.errors, 0, "{out:?}");
    }
}

/// This process's context switches only grow, and a sleep adds some
/// (design 0030 Q10, H5).
#[test]
fn context_switches_are_counted() {
    let before = net::context_switches();
    for _ in 0..5 {
        thread::sleep(Duration::from_millis(2));
    }
    let after = net::context_switches();
    assert!(after > before, "{before} -> {after}");
}

/// W4 (issue #96, design 0033 Q1): big readers read the whole table, over
/// and over, next to the point readers; they are counted apart, so the
/// point readers' numbers stay those of the point readers alone.
#[test]
fn big_readers_read_the_whole_table_and_are_counted_apart() {
    for driver in [
        net::Driver::Threads,
        net::Driver::Async { workers: Some(2) },
    ] {
        let dir = tempfile::tempdir().unwrap();
        let addr = oak_server(dir.path(), 64);
        let out = net::run_load(&LoadConfig {
            driver,
            big_readers: 2,
            ..load(addr, NetWorkload::N2, 4)
        });
        assert_eq!(out.connect_failures, 0, "{driver:?}: {out:?}");
        assert_eq!(out.errors, 0, "{driver:?}: {out:?}");
        assert!(out.commits > 0, "{driver:?}: {out:?}");
        assert_eq!(out.latency.count(), out.commits, "{driver:?}");
        assert!(out.big_commits > 0, "{driver:?}: {out:?}");
        assert_eq!(out.big_latency.count(), out.big_commits, "{driver:?}");
        assert_eq!(
            out.big_rows,
            out.big_total * PRELOAD as u64,
            "{driver:?}: every big read returns every row"
        );
        // A point read is far quicker than a read of the whole table: had
        // the big reads gone into the point readers' numbers, their median
        // would not be below the big reads'.
        assert!(
            out.latency.quantile(0.5) < out.big_latency.quantile(0.5),
            "{driver:?}: {out:?}"
        );
        // Four point readers, by Little's law: the big readers not among them.
        let little = out.little.unwrap();
        assert!((0.5..1.5).contains(&little), "{driver:?}: little={little}");
        let line = out.line();
        for field in [
            "big=2 ",
            "big_commits=",
            "big_total=",
            "big_p50_us=",
            "big_rows=",
        ] {
            assert!(line.contains(field), "{field} in {line}");
        }
    }
}

/// Without big readers the line says so and counts none.
#[test]
fn no_big_readers_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    let out = net::run_load(&load(addr, NetWorkload::N2, 2));
    assert_eq!(out.big_commits, 0);
    assert_eq!(out.big_rows, 0);
    assert!(out.line().contains("big=0 "), "{}", out.line());
}

// ---- the tail-latency instrumentation (issue #95, design 0037 Q2) ----

/// Involuntary context switches only grow, and are some of all of them.
#[test]
fn involuntary_context_switches_are_counted_apart() {
    let before = net::involuntary_context_switches();
    let all_before = net::context_switches();
    let spin = std::time::Instant::now();
    while spin.elapsed() < Duration::from_millis(20) {
        std::hint::spin_loop();
    }
    let after = net::involuntary_context_switches();
    let all_after = net::context_switches();
    assert!(after >= before, "{before} -> {after}");
    assert!(after <= all_after, "{after} of {all_after}");
    assert!(all_after > all_before || after == before);
}

/// The scheduler's view of this process (design 0037 Q2): CPU time that
/// grows with work, time spent ready but not running, and, on macOS, how
/// much of the CPU time was on performance cores.
#[test]
fn the_schedulers_view_of_this_process_is_read() {
    // Other tests run in this process too, so the counts are checked
    // against getrusage's over the same stretch, not against the spin.
    //
    // Spin until 20 ms of CPU time have been counted, not for 20 ms of wall
    // clock: on a busy runner the thread waits for a core for part of any
    // stretch (issue #138: 12.4 ms of CPU and 24.7 ms waiting in 30 ms).
    // The cap only stops a count that never grows from hanging the test.
    const WANT_NS: u64 = 20_000_000;
    const CAP: Duration = Duration::from_secs(5);
    let cpu_before = net::cpu_us();
    let before = net::SchedUsage::now().expect("read on macOS and Linux");
    // This thread's own CPU time, read inside the stretch above: on macOS
    // the process's can't have grown by less (see below for Linux). The loop below stops at 20 ms, so
    // that bound alone can't catch a count in the wrong units (Mach ticks
    // left unconverted are about 1/24 of the ns on Apple silicon).
    let thread_before = thread_cpu_ns();
    let started = std::time::Instant::now();
    let (thread_after, after) = loop {
        let slice = std::time::Instant::now();
        while slice.elapsed() < Duration::from_millis(1) {
            std::hint::spin_loop();
        }
        let thread_now = thread_cpu_ns();
        let now = net::SchedUsage::now().unwrap();
        if now.since(&before).cpu_ns >= WANT_NS {
            break (thread_now, now);
        }
        assert!(
            started.elapsed() < CAP,
            "CPU time grew by less than {WANT_NS} ns in {CAP:?} of spinning: {:?}",
            now.since(&before)
        );
    };
    let cpu_after = net::cpu_us();
    let grew = after.since(&before);
    assert!(grew.cpu_ns >= WANT_NS, "{grew:?}");
    // Checked on macOS only. There proc_pid_rusage is the task's total and
    // keeps the time of threads that have ended, and the Mach-tick units bug
    // this guards against is macOS-only. On Linux SchedUsage sums
    // /proc/self/task/*/schedstat, so another test's thread that ends inside
    // the stretch drops all its CPU from the sum and `grew` can come out
    // below this thread's own time (PR #141 re-review).
    let spun = thread_after - thread_before;
    if cfg!(target_os = "macos") {
        assert!(
            grew.cpu_ns >= spun,
            "the process's CPU time grew by less than this thread's {spun} ns: {grew:?}"
        );
    }
    // Not more than getrusage says around it: the same clock, in ns.
    assert!(
        grew.cpu_ns / 1000 <= (cpu_after - cpu_before) + 1000,
        "{grew:?} {}",
        cpu_after - cpu_before
    );
    // `runnable_ns` alone need not go up (issue #142; see its doc). On
    // macOS, though, it is `ri_runnable_time` less the CPU time with the
    // difference cut at 0, so adding the CPU time back gives the larger of
    // the two counts, and both only grow. That holds however the two were
    // read. Linux's sum loses a thread that ends, so nothing of the kind
    // is checked there. Neither this nor net.rs's unit test of the
    // subtraction checks the units `ri_runnable_time` is turned into.
    if cfg!(target_os = "macos") {
        assert!(
            after.runnable_ns + after.cpu_ns >= before.runnable_ns + before.cpu_ns,
            "{before:?} {after:?}"
        );
    }
    if cfg!(target_os = "macos") {
        let p = grew.pcore_cpu_ns.expect("macOS says it");
        assert!(p <= grew.cpu_ns + grew.cpu_ns / 20, "{grew:?}");
    } else {
        assert_eq!(after.pcore_cpu_ns, None);
    }
}

/// The calling thread's CPU time so far, in ns, from
/// `CLOCK_THREAD_CPUTIME_ID` (macOS and Linux both have it).
fn thread_cpu_ns() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes the timespec it is given; the clock
    // id is valid on both OSes.
    let failed = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    assert_eq!(failed, 0, "{}", std::io::Error::last_os_error());
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// The load generator says how its requests split over the clients (the
/// fewest and most it had already; now a histogram of every client's
/// count), and its own context switches during the window.
#[test]
fn the_load_says_each_clients_share_and_its_own_context_switches() {
    let dir = tempfile::tempdir().unwrap();
    let addr = oak_server(dir.path(), 64);
    for driver in [
        net::Driver::Threads,
        net::Driver::Async { workers: Some(2) },
    ] {
        let out = net::run_load(&LoadConfig {
            driver,
            ..load(addr, NetWorkload::N2, 8)
        });
        assert!(out.commits > 0, "{out:?}");
        assert_eq!(out.per_client.count(), 8, "{out:?}");
        let low = out.per_client.quantile(0.0);
        let high = out.per_client.quantile(1.0);
        // Within a bucket's width (1/16) of the exact fewest and most.
        assert!(low <= out.thread_min as f64 * 1.07 + 1.0, "{low} {out:?}");
        assert!(high + 1.0 >= out.thread_max as f64 * 0.93, "{high} {out:?}");
        assert!(out.load_csw > 0, "{out:?}");
        assert!(out.load_nivcsw <= out.load_csw, "{out:?}");
        assert!(out.load_sched.is_some_and(|u| u.cpu_ns > 0), "{out:?}");
        let line = out.line();
        for field in [
            " client_hist=",
            " load_csw=",
            " load_nivcsw=",
            " client_p1=",
            " client_p50=",
            " load_runnable_us=",
            " load_rcpu_us=",
            " load_pcore_us=",
        ] {
            assert!(line.contains(field), "{field} missing: {line}");
        }
        let hist = line
            .split_whitespace()
            .find_map(|f| f.strip_prefix("client_hist="))
            .unwrap();
        assert_eq!(Histogram::decode(hist).unwrap().count(), 8, "{hist}");
    }
}
