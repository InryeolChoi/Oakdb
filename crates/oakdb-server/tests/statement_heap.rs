//! What one large SELECT holds on the heap, on both servers (issue #109,
//! design 0036 Q7): H11, a 100 000-row SELECT peaks at no more than 1.5
//! times its answer; H12, it takes no block of 32 KiB or more, the blocks
//! macOS's allocator keeps after they are freed (experiment 0025, finding
//! E); and N3, a result past the frame limit stops being encoded once it
//! passes, instead of being built whole first.
//!
//! This file counts every allocation of its process, so its tests take a
//! lock and run one at a time. The client reads the answer into a buffer
//! on the stack and allocates nothing while it does.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use oakdb::Db;
use oakdb_server::protocol::{code, command, read_frame, write_frame, Request, Response, VERSION};
use oakdb_server::server::{Config, Io, Server};
use oakdb_sql::Session;

/// The system allocator, counting live bytes, their peak, and the blocks
/// of [`BIG`] bytes or more.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static BIG_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);

/// A block this large or larger counts as big (experiment 0025).
const BIG: usize = 32 * 1024;

fn grew(by: usize, block: usize) {
    if block >= BIG {
        BIG_BLOCKS.fetch_add(1, SeqCst);
    }
    LARGEST.fetch_max(block, SeqCst);
    let now = LIVE.fetch_add(by, SeqCst) + by;
    PEAK.fetch_max(now, SeqCst);
}

// SAFETY: every call goes to the system allocator unchanged; the counters
// only watch.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size(), layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size(), layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), SeqCst);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // A realloc that moves holds both blocks for a moment: count the
        // new one whole, then let the old one go.
        grew(new_size, new_size);
        LIVE.fetch_sub(layout.size(), SeqCst);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// One test at a time: the counters are the whole process's.
static SERIAL: Mutex<()> = Mutex::new(());

const TIMEOUT: Duration = Duration::from_secs(120);

/// What the heap did between [`Window::open`] and [`Window::close`].
struct Window {
    start: usize,
}

struct Seen {
    /// The peak over the live bytes at the start.
    peak: usize,
    big_blocks: usize,
    largest: usize,
}

impl Window {
    fn open() -> Window {
        let start = LIVE.load(SeqCst);
        PEAK.store(start, SeqCst);
        BIG_BLOCKS.store(0, SeqCst);
        LARGEST.store(0, SeqCst);
        Window { start }
    }

    fn close(self) -> Seen {
        Seen {
            peak: PEAK.load(SeqCst).saturating_sub(self.start),
            big_blocks: BIG_BLOCKS.load(SeqCst),
            largest: LARGEST.load(SeqCst),
        }
    }
}

/// A table `t (id INTEGER PRIMARY KEY, v TEXT)` of `rows` rows with
/// `width`-byte texts, in `dir`.
fn fill(dir: &Path, rows: usize, width: usize) {
    let db = Db::open(dir).unwrap();
    let mut s = Session::new(&db);
    s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
        .unwrap();
    let text = "x".repeat(width);
    let batch = (200_000 / width).max(1);
    for start in (0..rows).step_by(batch) {
        let values: Vec<String> = (start..(start + batch).min(rows))
            .map(|id| format!("({id}, '{text}')"))
            .collect();
        s.execute(&format!("INSERT INTO t VALUES {}", values.join(", ")))
            .unwrap();
    }
}

fn start(dir: &Path, io: Io) -> SocketAddr {
    let db = Db::open(dir).unwrap();
    let server = Server::bind(
        db,
        Config::default().with(|c| {
            c.port = 0;
            c.io = io;
        }),
    )
    .unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn said_hello(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write_frame(&mut s, &Request::Hello { version: VERSION }.encode()).unwrap();
    assert_eq!(
        Response::decode(read_frame(&mut s).unwrap().unwrap()).unwrap(),
        Response::Ready { version: VERSION }
    );
    s
}

/// Sends `sql` and reads its whole answer without allocating: the
/// frame's length and command, and its first data byte (an error's code).
fn ask_without_allocating(s: &mut TcpStream, sql: &str) -> (usize, u8, u8) {
    let mut query = Vec::new();
    write_frame(&mut query, &Request::Query(sql.into()).encode()).unwrap();
    s.write_all(&query).unwrap();
    drop(query);
    let mut head = [0u8; 6];
    s.read_exact(&mut head).unwrap();
    let len = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
    let mut left = len - 2;
    let mut buf = [0u8; 16 * 1024];
    while left > 0 {
        let want = left.min(buf.len());
        let n = s.read(&mut buf[..want]).unwrap();
        assert!(n > 0, "the server closed mid-answer");
        left -= n;
    }
    (4 + len, head[4], head[5])
}

/// H11 and H12 on one server.
fn one_big_select(dir: &Path, io: Io) {
    let addr = start(dir, io);
    let mut s = said_hello(addr);
    // Warm up: the connection's buffers, the server's tables.
    ask_without_allocating(&mut s, "SELECT id FROM t WHERE id = 1");
    thread::sleep(Duration::from_millis(100));

    let window = Window::open();
    let (answer, command, _) = ask_without_allocating(&mut s, "SELECT id, v FROM t");
    // Let the server drop what it held.
    thread::sleep(Duration::from_millis(100));
    let seen = window.close();

    assert_eq!(command, command::ROWS);
    println!(
        "{io:?}: answer {answer} bytes, heap peak {} bytes ({:.2}x), blocks >= 32 KiB: {}, largest block {} bytes",
        seen.peak,
        seen.peak as f64 / answer as f64,
        seen.big_blocks,
        seen.largest
    );
    // H11.
    assert!(
        seen.peak as f64 <= 1.5 * answer as f64,
        "{io:?}: the heap peaked at {} bytes for an answer of {answer} ({:.2}x)",
        seen.peak,
        seen.peak as f64 / answer as f64
    );
    // H12.
    assert_eq!(
        seen.big_blocks, 0,
        "{io:?}: {} blocks of 32 KiB or more, the largest {} bytes",
        seen.big_blocks, seen.largest
    );
}

#[test]
fn a_100k_row_select_holds_at_most_one_and_a_half_answers_and_no_big_block() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    // Experiment 0025's table: 100 000 rows of 100-byte texts, an answer
    // of about 11.4 MB.
    fill(dir.path(), 100_000, 100);
    // One server at a time on the same files.
    let thread_dir = tempfile::tempdir().unwrap();
    let async_dir = tempfile::tempdir().unwrap();
    for (to, io) in [(&thread_dir, Io::Thread), (&async_dir, Io::Async)] {
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), to.path().join(entry.file_name())).unwrap();
        }
        one_big_select(to.path(), io);
    }
}

#[test]
fn a_result_past_the_limit_stops_being_encoded_when_it_passes() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    // 32 000 rows of 1000-byte texts: about 32 MiB, twice the limit.
    fill(dir.path(), 32_000, 1000);
    let full = 32_000 * 1013;
    let thread_dir = tempfile::tempdir().unwrap();
    let async_dir = tempfile::tempdir().unwrap();
    for (to, io) in [(&thread_dir, Io::Thread), (&async_dir, Io::Async)] {
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), to.path().join(entry.file_name())).unwrap();
        }
        let addr = start(to.path(), io);
        let mut s = said_hello(addr);
        ask_without_allocating(&mut s, "SELECT id FROM t WHERE id = 1");
        thread::sleep(Duration::from_millis(100));

        let window = Window::open();
        let (_, command, error) = ask_without_allocating(&mut s, "SELECT * FROM t");
        thread::sleep(Duration::from_millis(100));
        let seen = window.close();

        assert_eq!((command, error), (command::ERROR, code::RESULT_TOO_LARGE));
        println!(
            "{io:?}: result of about {full} bytes refused, heap peak {} bytes",
            seen.peak
        );
        // Encoding stops at 16 MiB and lets go: well under the whole.
        assert!(
            seen.peak < full * 6 / 10,
            "{io:?}: the heap peaked at {} bytes for a result of about {full}",
            seen.peak
        );
        // The connection goes on.
        let (_, command, _) = ask_without_allocating(&mut s, "SELECT id FROM t WHERE id = 2");
        assert_eq!(command, command::ROWS);
    }
}

/// An answer just under the frame limit takes about 1 024 chunks: the
/// lists that hold them must not grow into a block of 32 KiB or more
/// either (review S2 of PR #113), so H12 holds up to the limit.
#[test]
fn an_answer_just_under_the_limit_takes_no_big_block() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    // 16 540 rows of 1000-byte texts: 1 024 chunks, just under 16 MiB.
    fill(dir.path(), 16_540, 1000);
    let thread_dir = tempfile::tempdir().unwrap();
    let async_dir = tempfile::tempdir().unwrap();
    for (to, io) in [(&thread_dir, Io::Thread), (&async_dir, Io::Async)] {
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), to.path().join(entry.file_name())).unwrap();
        }
        let addr = start(to.path(), io);
        let mut s = said_hello(addr);
        ask_without_allocating(&mut s, "SELECT id FROM t WHERE id = 1");
        thread::sleep(Duration::from_millis(100));

        let window = Window::open();
        let (answer, command, _) = ask_without_allocating(&mut s, "SELECT * FROM t");
        thread::sleep(Duration::from_millis(100));
        let seen = window.close();

        assert_eq!(command, command::ROWS, "{io:?}: the answer fits");
        assert!(answer > 16_760_000, "{io:?}: an answer of {answer} bytes");
        assert_eq!(
            seen.big_blocks, 0,
            "{io:?}: {} blocks of 32 KiB or more, the largest {} bytes",
            seen.big_blocks, seen.largest
        );
    }
}
