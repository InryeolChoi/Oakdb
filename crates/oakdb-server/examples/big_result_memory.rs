//! Where a whole-table SELECT's memory goes, for
//! docs/experiments/0025-big-result-memory.md (issue #109, ticket 28-8).
//!
//!     cargo run --release -p oakdb-server --example big_result_memory -- stages
//!     cargo run --release -p oakdb-server --example big_result_memory -- direct
//!     cargo run --release -p oakdb-server --example big_result_memory -- repeat 50
//!     cargo run --release -p oakdb-server --example big_result_memory -- noisy 50
//!     cargo run --release -p oakdb-server --example big_result_memory -- server 50
//!
//! A table of 100 000 rows `(id INTEGER PRIMARY KEY, v TEXT)` with 100
//! byte texts, then `SELECT id, v FROM t`. A counting allocator gives the
//! live and peak heap bytes and the number of allocations; `ps` gives RSS.
//!
//! - `stages`: one SELECT, step by step as the server ran it before
//!   ticket 28-8: rows collected, encoded, then copied behind a header.
//! - `direct`: one SELECT as the server runs it since ticket 28-8 (design
//!   0036 Q1 D, Q2 C): rows encoded into 16 KiB chunks as they are read,
//!   then written with vectored writes.
//! - `repeat N`: N SELECTs one after another on one thread.
//! - `noisy N`: the same, while 8 threads run point lookups (as in W4).
//! - `execute-only N`: N SELECTs, the rows dropped without encoding
//!   (many small allocations only).
//! - `encode-only N`: one SELECT, its rows encoded and written N times
//!   (a few large allocations only).
//! - `server N`: a real thread-per-connection server on loopback; one
//!   client sends N SELECTs while 8 clients send point lookups.
//!
//! After each mode it asks the allocator to give free memory back to the
//! OS (`malloc_zone_pressure_relief` on macOS, `malloc_trim` on Linux) and
//! prints RSS again.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use oakdb::Db;
use oakdb_server::client::Client;
use oakdb_server::protocol::{write_encoded, write_frame, Response, RowsEncoder};
use oakdb_server::server::{Config, Server};
use oakdb_sql::{Output, Session, Value};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
/// Blocks of 32 KiB or more, which macOS's allocator serves from its
/// large-block regions on this machine (no medium zone in `vmmap`).
static BIG: AtomicUsize = AtomicUsize::new(0);
static BIG_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        System.dealloc(p, layout);
        LIVE.fetch_sub(layout.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let q = System.realloc(p, layout, new);
        if !q.is_null() {
            // A realloc that moves holds both blocks for a moment.
            grow(new);
            LIVE.fetch_sub(layout.size(), Relaxed);
        }
        q
    }
}

fn grow(n: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    if n >= 32 * 1024 {
        BIG.fetch_add(1, Relaxed);
        BIG_BYTES.fetch_add(n, Relaxed);
    }
    let live = LIVE.fetch_add(n, Relaxed) + n;
    PEAK.fetch_max(live, Relaxed);
}

#[global_allocator]
static A: Counting = Counting;

const ROWS: usize = 100_000;

fn mb(n: usize) -> String {
    format!("{:.1} MB", n as f64 / 1e6)
}

fn rss() -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    let kb: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    format!("{:.0} MB{}", kb / 1e3, footprint())
}

/// macOS's own count of the memory the process is charged for (what
/// Activity Monitor shows): RSS minus pages the allocator marked as
/// reusable, plus compressed pages.
#[cfg(target_os = "macos")]
fn footprint() -> String {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(
            std::process::id() as i32,
            libc::RUSAGE_INFO_V4,
            &mut info as *mut _ as *mut libc::rusage_info_t,
        )
    };
    assert_eq!(rc, 0);
    format!(" footprint {:.0} MB", info.ri_phys_footprint as f64 / 1e6)
}

#[cfg(not(target_os = "macos"))]
fn footprint() -> String {
    String::new()
}

#[cfg(target_os = "macos")]
fn give_back() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    }
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

#[cfg(target_os = "linux")]
fn give_back() {
    extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    unsafe { malloc_trim(0) };
}

/// Starts a stage: peak back to live, allocation count to zero.
fn mark() -> (usize, usize) {
    let live = LIVE.load(Relaxed);
    PEAK.store(live, Relaxed);
    ALLOCS.store(0, Relaxed);
    BIG.store(0, Relaxed);
    BIG_BYTES.store(0, Relaxed);
    (live, live)
}

fn report(stage: &str, before: (usize, usize)) {
    let live = LIVE.load(Relaxed);
    let peak = PEAK.load(Relaxed);
    println!(
        "{stage:<34} live {:>9} ({:>+9})  peak over start {:>9}  allocs {:>8} (>=32K: {} = {})  rss {}",
        mb(live),
        format!("{:+.1}", (live as f64 - before.0 as f64) / 1e6),
        mb(peak - before.1),
        ALLOCS.load(Relaxed),
        BIG.load(Relaxed),
        mb(BIG_BYTES.load(Relaxed)),
        rss()
    );
}

fn fill(db: &Db) {
    let mut s = Session::new(db);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
        .unwrap();
    let text = "x".repeat(100);
    for chunk in 0..ROWS / 1000 {
        let values: Vec<String> = (0..1000)
            .map(|i| format!("({}, '{text}')", chunk * 1000 + i))
            .collect();
        s.execute(&format!("INSERT INTO t VALUES {}", values.join(", ")))
            .unwrap();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map_or("stages", String::as_str);
    let n: usize = args.get(1).map_or(20, |a| a.parse().unwrap());
    let dir = tempfile::tempdir().unwrap();
    println!("start: rss {}", rss());
    let db = Db::open(dir.path()).unwrap();
    let m = mark();
    fill(&db);
    report("fill 100k rows", m);
    match mode {
        "stages" => stages(&db),
        "direct" => direct(&db),
        "repeat" => repeat(&db, n, false),
        "noisy" => repeat(&db, n, true),
        "server" => server(db, n),
        "execute-only" => execute_only(&db, n),
        "encode-only" => encode_only(&db, n),
        _ => panic!("unknown mode {mode}"),
    }
    vmmap();
    thread::sleep(Duration::from_secs(1));
    println!("after 1 s idle: rss {}", rss());
    give_back();
    println!("after give-back: rss {}", rss());
}

fn stages(db: &Db) {
    let mut s = Session::new(db);
    let m = mark();
    let out = s.execute("SELECT id, v FROM t").unwrap();
    report("1. execute -> Output::Rows", m);
    if let Output::Rows { rows, .. } = &out {
        let heap: usize = rows
            .iter()
            .map(|r| {
                r.capacity() * size_of::<Value>()
                    + r.iter()
                        .map(|v| match v {
                            Value::Text(t) => t.capacity(),
                            _ => 0,
                        })
                        .sum::<usize>()
            })
            .sum::<usize>()
            + rows.capacity() * size_of::<Vec<Value>>();
        println!(
            "   rows {} size_of::<Value>() {} requested bytes held {}",
            rows.len(),
            size_of::<Value>(),
            mb(heap)
        );
    }
    let response = Response::from(out);
    let m = mark();
    let frame = response.encode().unwrap();
    report("2. Response::encode -> Frame", m);
    println!(
        "   payload len {} capacity {}",
        mb(frame.payload.len()),
        mb(frame.payload.capacity())
    );
    let m = mark();
    write_frame(&mut io::sink(), &frame).unwrap();
    report("3. write_frame (copy + write)", m);
    let m = mark();
    drop(response);
    report("4. drop rows", m);
    drop(frame);
    report("5. drop frame", m);
}

fn direct(db: &Db) {
    let mut s = Session::new(db);
    let m = mark();
    let mut rows = RowsEncoder::new();
    let prepared = s.prepare("SELECT id, v FROM t").unwrap();
    s.start_prepared_into(prepared, &mut rows).wait().unwrap();
    let frame = rows.finish().unwrap();
    report("1. scan + encode into chunks", m);
    println!(
        "   frame {} in {} parts",
        mb(frame.len()),
        frame.parts().count()
    );
    let m2 = mark();
    write_encoded(&mut io::sink(), &frame).unwrap();
    report("2. write_encoded (vectored)", m2);
    drop(frame);
    report("3. drop chunks", m2);
}

fn repeat(db: &Db, n: usize, noisy: bool) {
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        for t in 0..if noisy { 8 } else { 0 } {
            let stop = &stop;
            scope.spawn(move || {
                let mut s = Session::new(db);
                let mut i = t;
                while !stop.load(Relaxed) {
                    let out = s
                        .execute(&format!("SELECT id, v FROM t WHERE id = {}", i % ROWS))
                        .unwrap();
                    let _ = Response::from(out).encode().unwrap();
                    i += 7919;
                }
            });
        }
        let mut s = Session::new(db);
        let m = mark();
        for i in 1..=n {
            let out = s.execute("SELECT id, v FROM t").unwrap();
            let frame = Response::from(out).encode().unwrap();
            write_frame(&mut io::sink(), &frame).unwrap();
            drop(frame);
            if i == 1 || i % 10 == 0 {
                report(&format!("after SELECT #{i}"), m);
            }
        }
        stop.store(true, Relaxed);
    });
}

fn server(db: Db, n: usize) {
    let server = Server::bind(db, Config::default().with(|c| c.port = 0)).unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    let stop = Arc::new(AtomicBool::new(false));
    let noise: Vec<_> = (0..8)
        .map(|t| {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut c = Client::connect(addr).unwrap();
                let mut i = t;
                while !stop.load(Relaxed) {
                    c.query(&format!("SELECT id, v FROM t WHERE id = {}", i % ROWS))
                        .unwrap();
                    i += 7919;
                }
            })
        })
        .collect();
    let mut c = Client::connect(addr).unwrap();
    let m = mark();
    for i in 1..=n {
        c.query("SELECT id, v FROM t").unwrap();
        if i == 1 || i % 10 == 0 {
            // The client's own copy of the answer counts too; it is
            // dropped by now.
            report(&format!("after SELECT #{i} (server+clients)"), m);
        }
    }
    stop.store(true, Relaxed);
    for t in noise {
        t.join().unwrap();
    }
}

fn execute_only(db: &Db, n: usize) {
    let mut s = Session::new(db);
    let m = mark();
    for i in 1..=n {
        drop(s.execute("SELECT id, v FROM t").unwrap());
        if i == 1 || i % 10 == 0 {
            report(&format!("after execute #{i}"), m);
        }
    }
}

fn encode_only(db: &Db, n: usize) {
    let response = Response::from(Session::new(db).execute("SELECT id, v FROM t").unwrap());
    let m = mark();
    for i in 1..=n {
        let frame = response.encode().unwrap();
        write_frame(&mut io::sink(), &frame).unwrap();
        drop(frame);
        if i == 1 || i % 10 == 0 {
            report(&format!("after encode #{i}"), m);
        }
    }
}

/// With `VMMAP=1`, the malloc regions' sizes from macOS's `vmmap`.
fn vmmap() {
    if std::env::var_os("VMMAP").is_none() {
        return;
    }
    let out = std::process::Command::new("vmmap")
        .args(["-summary", &std::process::id().to_string()])
        .output()
        .unwrap();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if !line.trim().is_empty() {
            println!("   {line}");
        }
    }
}
