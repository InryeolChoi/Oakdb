//! The network benchmark (issue #39, design 0029): a load generator that
//! speaks Oakdb's protocol, through the same [`Client`] users have, to
//! whatever server is behind the port: Oakdb's (`net_server`) or SQLite
//! behind the same protocol (`sqlite_server`).
//!
//! [`run_load`] connects [`LoadConfig::clients`] clients, each on a thread
//! of its own (design 0029 Q6), waits until all have said HELLO, then
//! lets them work: a warm-up, then a window in which only answers that
//! arrive inside it count (Q7). In the closed loop each client sends its
//! next request as soon as the last is answered; in the open loop it sends
//! on a schedule and times each request from when it was due, so a server
//! that stalls is charged for every request that waited (coordinated
//! omission, Q4).
//!
//! With [`Driver::Async`] the clients are tasks on a tokio runtime
//! instead (issue #66, design 0030 Q9): macOS lets a process have about
//! 4 096 threads, and ticket 28 runs up to 10 000 clients. The protocol,
//! the workloads, the window and the counting are the same.

use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::Fs;
use oakdb::Db;
use oakdb_server::client::{Client, ClientError};
use oakdb_server::protocol::{
    closes, code, data_len, write_frame, Frame, Request, Response, VERSION,
};
use oakdb_sql::{transaction_command, Output, TransactionCommand, Value};

// ---- the histogram (design 0029 Q10) ----

/// Values below this have a bucket each.
const EXACT: u64 = 16;

/// Latencies in microseconds, counted in buckets: one a value below 16,
/// then sixteen to each power of two, so a bucket is at most 1/16 of its
/// lower bound wide and a quantile is off by at most about 6%. Hand-made
/// rather than a crate so the same buckets go to the CSV and back
/// (design 0029 Q10).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Histogram {
    counts: Vec<u64>,
    sum: u128,
}

impl Histogram {
    /// An empty histogram.
    pub fn new() -> Self {
        Self::default()
    }

    /// The bucket that `v` falls in.
    pub fn bucket_of(v: u64) -> usize {
        if v < EXACT {
            return v as usize;
        }
        let power = 63 - u64::from(v.leading_zeros()); // 4 or more
        let sub = (v >> (power - 4)) & 15;
        (EXACT + (power - 4) * 16 + sub) as usize
    }

    /// The smallest value bucket `b` holds; bucket `b + 1` starts where it
    /// ends.
    pub fn bucket_low(b: usize) -> u64 {
        let b = b as u64;
        if b < EXACT {
            return b;
        }
        let (group, sub) = ((b - EXACT) / 16, (b - EXACT) % 16);
        (16 + sub) << group
    }

    /// Counts `v`.
    pub fn record(&mut self, v: u64) {
        let b = Self::bucket_of(v);
        if self.counts.len() <= b {
            self.counts.resize(b + 1, 0);
        }
        self.counts[b] += 1;
        self.sum += u128::from(v);
    }

    /// How many values were counted.
    pub fn count(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// The mean of the values counted, exact; 0 if none.
    pub fn mean(&self) -> f64 {
        match self.count() {
            0 => 0.0,
            n => self.sum as f64 / n as f64,
        }
    }

    /// The `q` quantile (0 to 1): the middle of the bucket that holds it,
    /// or the value itself below 16. 0 if nothing was counted.
    pub fn quantile(&self, q: f64) -> f64 {
        let n = self.count();
        if n == 0 {
            return 0.0;
        }
        let rank = ((q * n as f64).ceil() as u64).clamp(1, n);
        let mut seen = 0;
        for (b, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                let (lo, hi) = (Self::bucket_low(b), Self::bucket_low(b + 1));
                return if hi - lo == 1 {
                    lo as f64
                } else {
                    (lo + hi) as f64 / 2.0
                };
            }
        }
        unreachable!("rank {rank} is at most the count {n}")
    }

    /// Adds `other`'s counts to these.
    pub fn merge(&mut self, other: &Histogram) {
        if self.counts.len() < other.counts.len() {
            self.counts.resize(other.counts.len(), 0);
        }
        for (mine, theirs) in self.counts.iter_mut().zip(&other.counts) {
            *mine += theirs;
        }
        self.sum += other.sum;
    }

    /// The form that goes in a CSV cell: `sum;bucket:count,...`, nonempty
    /// buckets only.
    pub fn encode(&self) -> String {
        let mut out = format!("{};", self.sum);
        let mut first = true;
        for (b, &c) in self.counts.iter().enumerate().filter(|(_, &c)| c > 0) {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "{b}:{c}");
        }
        out
    }

    /// Reads back what [`Histogram::encode`] wrote.
    pub fn decode(s: &str) -> Option<Histogram> {
        let (sum, buckets) = s.split_once(';')?;
        let mut h = Histogram {
            counts: Vec::new(),
            sum: sum.parse().ok()?,
        };
        for cell in buckets.split(',').filter(|c| !c.is_empty()) {
            let (b, c) = cell.split_once(':')?;
            let (b, c): (usize, u64) = (b.parse().ok()?, c.parse().ok()?);
            if h.counts.len() <= b {
                h.counts.resize(b + 1, 0);
            }
            h.counts[b] = c;
        }
        Some(h)
    }
}

// ---- the workloads (design 0029 Q3) ----

/// What each request does (design 0029 Q3). All SQL, on
/// `t(id INTEGER PRIMARY KEY, v TEXT)` with [`LoadConfig::preload`] rows,
/// and `h(id INTEGER PRIMARY KEY, n INTEGER)` with [`LoadConfig::hot`]
/// counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetWorkload {
    /// An autocommitted INSERT of a new row; clients never share an id.
    N1,
    /// An autocommitted SELECT of one preloaded row: no sync.
    N2,
    /// N2 nine times in ten, N1 the tenth.
    N3,
    /// `BEGIN`, SELECT and UPDATE of a row of the client's own, `COMMIT`.
    N4,
    /// N4 on one of the hot counters, +1; a conflict starts it over.
    N5,
}

impl NetWorkload {
    /// The name the binary takes and prints.
    pub fn name(self) -> &'static str {
        match self {
            NetWorkload::N1 => "n1",
            NetWorkload::N2 => "n2",
            NetWorkload::N3 => "n3",
            NetWorkload::N4 => "n4",
            NetWorkload::N5 => "n5",
        }
    }
}

impl FromStr for NetWorkload {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        [
            NetWorkload::N1,
            NetWorkload::N2,
            NetWorkload::N3,
            NetWorkload::N4,
            NetWorkload::N5,
        ]
        .into_iter()
        .find(|w| w.name() == s)
        .ok_or_else(|| format!("unknown workload {s}"))
    }
}

/// Bits of an id that tell whose it is: a client's index, or
/// [`PRELOADED`]. Up to 16 383 clients (ticket 28 goes to 10 000).
const OWNER_BITS: u32 = 14;
/// The owner bits of a preloaded row.
const PRELOADED: u64 = (1 << OWNER_BITS) - 1;
/// The most clients ids can tell apart.
pub const MAX_CLIENTS: usize = PRELOADED as usize;

/// The id of the `i`th row of `owner`: `i` scattered over 40 bits by a
/// multiplication by an odd number, which no two `i` share, so rows land
/// all over the tree and never collide.
fn row_id(i: u64, owner: u64) -> i64 {
    let scattered = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) & ((1 << 40) - 1);
    ((scattered << OWNER_BITS) | owner) as i64
}

/// The 100-byte value of every row (design 0029 Q3).
fn value() -> String {
    format!("'{}'", "v".repeat(100))
}

/// The statements that make the benchmark's tables and put in `rows` rows
/// and `hot` counters: the same for Oakdb and SQLite.
pub fn preload_statements(rows: usize, hot: usize) -> Vec<String> {
    let mut out = vec![
        "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)".to_owned(),
        "CREATE TABLE h (id INTEGER PRIMARY KEY, n INTEGER)".to_owned(),
    ];
    let v = value();
    let ids: Vec<u64> = (0..rows as u64).collect();
    for chunk in ids.chunks(200) {
        let rows: Vec<String> = chunk
            .iter()
            .map(|&j| format!("({}, {v})", row_id(j, PRELOADED)))
            .collect();
        out.push(format!("INSERT INTO t VALUES {}", rows.join(", ")));
    }
    if hot > 0 {
        let counters: Vec<String> = (0..hot).map(|k| format!("({k}, 0)")).collect();
        out.push(format!("INSERT INTO h VALUES {}", counters.join(", ")));
    }
    out
}

/// Makes the tables and puts in the rows on `db`, then checkpoints so the
/// round starts with an empty WAL (design 0029 Q7).
pub fn preload_oak<F: Fs>(db: &Db<F>, rows: usize, hot: usize) {
    for sql in preload_statements(rows, hot) {
        oakdb_sql::execute(db, &sql).expect("preload");
    }
    db.checkpoint().expect("checkpoint after the preload");
}

/// A small deterministic random number generator, one a client.
struct Rng(u64);

impl Rng {
    fn new(seed: u64, client: usize) -> Rng {
        Rng(seed ^ (client as u64 + 1).wrapping_mul(0xA076_1D64_78BD_642F))
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n.max(1)
    }
}

/// One client's state for its workload.
struct Work {
    workload: NetWorkload,
    client: usize,
    clients: usize,
    preload: u64,
    hot: u64,
    rng: Rng,
    /// Rows this client has inserted, for its next new id.
    inserted: u64,
    /// A big reader: reads the whole table instead of `workload` (W4).
    big: bool,
}

/// How one request ended.
enum Ended {
    /// It succeeded, after `retries` conflicts, with `rows` rows found.
    Done { retries: u64, rows: u64 },
    /// The server answered with an error that leaves the connection open.
    Failed { retries: u64 },
    /// The connection is gone: this client stops.
    Lost { retries: u64 },
}

impl Work {
    fn preloaded(&mut self) -> i64 {
        row_id(self.rng.below(self.preload), PRELOADED)
    }

    fn insert(&mut self) -> String {
        let id = row_id(self.inserted, self.client as u64);
        self.inserted += 1;
        format!("INSERT INTO t VALUES ({id}, {})", value())
    }

    fn read(&mut self) -> String {
        format!("SELECT v FROM t WHERE id = {}", self.preloaded())
    }

    /// A preloaded row only this client writes, if there are enough rows.
    fn own_row(&mut self) -> i64 {
        let per = (self.preload / self.clients as u64).max(1);
        let j = (self.client as u64 + self.clients as u64 * self.rng.below(per)) % self.preload;
        row_id(j, PRELOADED)
    }

    /// The statements of one request.
    fn next(&mut self) -> Vec<String> {
        if self.big {
            return vec![BIG_READ.to_owned()];
        }
        match self.workload {
            NetWorkload::N1 => vec![self.insert()],
            NetWorkload::N2 => vec![self.read()],
            NetWorkload::N3 if self.rng.below(10) == 0 => vec![self.insert()],
            NetWorkload::N3 => vec![self.read()],
            NetWorkload::N4 => {
                let id = self.own_row();
                vec![
                    "BEGIN".to_owned(),
                    format!("SELECT v FROM t WHERE id = {id}"),
                    format!("UPDATE t SET v = {} WHERE id = {id}", value()),
                    "COMMIT".to_owned(),
                ]
            }
            NetWorkload::N5 => {
                let k = self.rng.below(self.hot);
                vec![
                    "BEGIN".to_owned(),
                    format!("SELECT n FROM h WHERE id = {k}"),
                    format!("UPDATE h SET n = n + 1 WHERE id = {k}"),
                    "COMMIT".to_owned(),
                ]
            }
        }
    }

    /// Sends one request's statements; a conflict (0x20) rolls back what is
    /// open and starts the request over (design 0029 Q17).
    fn run(&mut self, client: &mut Client) -> Ended {
        let statements = self.next();
        let mut retries = 0;
        'again: loop {
            let mut rows = 0;
            for sql in &statements {
                match client.query(sql) {
                    Ok(out) => rows += found(&out),
                    Err(ClientError::Server { code: c, .. }) if c == code::CONFLICT => {
                        retries += 1;
                        if client.in_transaction() && rollback(client).is_err() {
                            return Ended::Lost { retries };
                        }
                        continue 'again;
                    }
                    Err(ClientError::Server { code: c, .. }) if !closes(c) => {
                        if client.in_transaction() && rollback(client).is_err() {
                            return Ended::Lost { retries };
                        }
                        return Ended::Failed { retries };
                    }
                    Err(_) => return Ended::Lost { retries },
                }
            }
            return Ended::Done { retries, rows };
        }
    }
}

/// What a big reader sends (W4): every row of the preloaded table.
const BIG_READ: &str = "SELECT id, v FROM t";

/// How many rows an answer holds.
fn found(out: &Output) -> u64 {
    match out {
        Output::Rows { rows, .. } => rows.len() as u64,
        _ => 0,
    }
}

fn rollback(client: &mut Client) -> Result<(), ClientError> {
    client.query("ROLLBACK").map(|_| ())
}

// ---- the load generator (design 0029 Q4-Q7) ----

/// How the load is put on (design 0029 Q4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Each client sends its next request when the last is answered.
    Closed,
    /// The clients together send `rate` requests a second on a schedule,
    /// each timed from when it was due.
    Open {
        /// Requests a second, all clients together.
        rate: f64,
    },
    /// Each client connects, says HELLO and closes, over and over: what a
    /// connection costs (design 0029 Q1).
    Connect,
    /// The clients connect and then do nothing for `hold`: what an idle
    /// connection costs the server, read from outside.
    Idle {
        /// How long the clients stay connected after the warm-up.
        hold: Duration,
    },
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Closed => "closed",
            Mode::Open { .. } => "open",
            Mode::Connect => "connect",
            Mode::Idle { .. } => "idle",
        }
    }
}

/// One run of the load generator.
#[derive(Debug, Clone)]
pub struct LoadConfig {
    /// The server.
    pub addr: SocketAddr,
    /// What each request does.
    pub workload: NetWorkload,
    /// How many clients, each on a connection and a thread of its own.
    pub clients: usize,
    /// Closed or open loop, or connection or idle costs.
    pub mode: Mode,
    /// How long the clients work before counting starts (design 0029 Q7).
    pub warmup: Duration,
    /// How long answers are counted.
    pub window: Duration,
    /// How many rows the server preloaded, to pick ids to read.
    pub preload: usize,
    /// How many hot counters the server preloaded (N5).
    pub hot: usize,
    /// Where each client's choices come from.
    pub seed: u64,
    /// Clients that keep trying to connect during the window, past the
    /// server's limit (design 0029 Q2).
    pub extra_clients: usize,
    /// What runs the clients: a thread each, or tasks.
    pub driver: Driver,
    /// Idle clients: how many of them (the first ones) send `BEGIN` and
    /// wait inside the transaction, holding a snapshot (design 0030 Q10,
    /// W3).
    pub idle_in_transaction: usize,
    /// Big readers (W4, issue #96, design 0033): clients past `clients`
    /// that read the whole table over and over, counted apart from the
    /// rest in [`LoadOutcome`]'s `big_` fields.
    pub big_readers: usize,
}

/// What runs the load generator's clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// A thread each (design 0029 Q6): up to about 4 000 on macOS.
    Threads,
    /// Tasks on a tokio runtime of `workers` threads, or one per core
    /// (issue #66, design 0030 Q9). Closed loop and idle only.
    Async {
        /// Worker threads; `None`: one per core.
        workers: Option<usize>,
    },
}

impl Driver {
    fn name(self) -> &'static str {
        match self {
            Driver::Threads => "threads",
            Driver::Async { .. } => "async",
        }
    }
}

impl LoadConfig {
    /// The design's defaults: closed loop, 1 s warm-up, 5 s window, 10 000
    /// rows, 16 hot counters (design 0029 Q3, Q7).
    pub fn new(addr: SocketAddr, workload: NetWorkload, clients: usize) -> Self {
        LoadConfig {
            addr,
            workload,
            clients,
            mode: Mode::Closed,
            warmup: Duration::from_secs(1),
            window: Duration::from_secs(5),
            preload: 10_000,
            hot: 16,
            seed: 1,
            extra_clients: 0,
            driver: Driver::Threads,
            idle_in_transaction: 0,
            big_readers: 0,
        }
    }
}

/// What one run measured.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    /// What was run.
    pub config: LoadConfig,
    /// Requests that succeeded with their answer inside the window.
    pub commits: u64,
    /// Requests that succeeded at any time: warm-up and the moment after
    /// the window included.
    pub total_commits: u64,
    /// Requests the server refused with an error that keeps the connection.
    pub errors: u64,
    /// Requests started over after a conflict (0x20).
    pub retries: u64,
    /// Requests sent whose connection was lost before an answer.
    pub unanswered: u64,
    /// Latency of each request counted in `commits`, in µs: from when it
    /// was sent (closed loop) or due (open loop) to its answer.
    pub latency: Histogram,
    /// Open loop: how late each counted request was sent after it was due.
    pub late: Histogram,
    /// Big readers' reads that succeeded with their answer in the window
    /// (W4): not in `commits`, `latency` or the per-client counts.
    pub big_commits: u64,
    /// Big readers' reads that succeeded at any time.
    pub big_total: u64,
    /// Rows the big readers' reads returned, all of them together.
    pub big_rows: u64,
    /// Latency of each read counted in `big_commits`, in µs.
    pub big_latency: Histogram,
    /// The fewest requests one client had counted.
    pub thread_min: u64,
    /// The most requests one client had counted.
    pub thread_max: u64,
    /// Every connected client's count of requests, one value each: how
    /// evenly the server served them (design 0037 Q2).
    pub per_client: Histogram,
    /// From starting to connect until every client had said HELLO: a burst
    /// of `clients` connections at once (design 0029 Q1).
    pub connect_us: u64,
    /// Clients that could not connect, after trying again.
    pub connect_failures: u64,
    /// Connections tried again after a failure: macOS keeps 128 waiting
    /// connections, so a burst of more can lose some (design 0029 Q1).
    pub connect_retries: u64,
    /// Extra clients' attempts turned away with 0x45.
    pub rejected: u64,
    /// Time from connecting to the 0x45, all rejections together, in µs.
    pub reject_us: u64,
    /// This process's CPU time during the window, user and system, in µs.
    pub cpu_us: u64,
    /// This process's context switches during the window, all of them.
    pub load_csw: u64,
    /// This process's involuntary context switches during the window.
    pub load_nivcsw: u64,
    /// What the scheduler says of this process during the window.
    pub load_sched: Option<SchedUsage>,
    /// N5: what the hot counters add up to after the run.
    pub hot_sum: Option<u64>,
    /// Closed loop: clients ÷ (throughput × mean latency), which Little's
    /// law says is 1 when the generator times right (design 0029 Q4).
    pub little: Option<f64>,
}

impl LoadOutcome {
    /// Requests counted a second.
    pub fn per_second(&self) -> f64 {
        let secs = self.config.window.as_secs_f64();
        if secs == 0.0 {
            0.0
        } else {
            self.commits as f64 / secs
        }
    }

    /// Big readers' reads counted a second (W4).
    pub fn big_per_second(&self) -> f64 {
        let secs = self.config.window.as_secs_f64();
        if secs == 0.0 {
            0.0
        } else {
            self.big_commits as f64 / secs
        }
    }

    /// One line of `name=value` fields: what `net_load` prints.
    pub fn line(&self) -> String {
        let c = &self.config;
        let rate = match c.mode {
            Mode::Open { rate } => rate,
            _ => 0.0,
        };
        let p999 = if self.latency.count() >= 10_000 {
            format!("{:.1}", self.latency.quantile(0.999))
        } else {
            String::new()
        };
        format!(
            "driver={} clients={} big={} workload={} mode={} rate={rate} extra={} window_s={:.3} commits={} \
             total_commits={} per_second={:.1} errors={} retries={} unanswered={} p50_us={:.1} \
             p99_us={:.1} p999_us={p999} mean_us={:.1} thread_min={} thread_max={} \
             connect_us={} connect_failures={} connect_retries={} rejected={} reject_us={} late_p99_us={:.1} \
             little={} load_cpu_us={} load_csw={} load_nivcsw={} client_p1={:.1} client_p50={:.1} {} hot_sum={} big_commits={} big_total={} big_per_second={:.2} big_p50_us={:.1} \
             big_p99_us={:.1} big_rows={} hist={} late_hist={} big_hist={} client_hist={}",
            c.driver.name(),
            c.clients,
            c.big_readers,
            c.workload.name(),
            c.mode.name(),
            c.extra_clients,
            c.window.as_secs_f64(),
            self.commits,
            self.total_commits,
            self.per_second(),
            self.errors,
            self.retries,
            self.unanswered,
            self.latency.quantile(0.5),
            self.latency.quantile(0.99),
            self.latency.mean(),
            self.thread_min,
            self.thread_max,
            self.connect_us,
            self.connect_failures,
            self.connect_retries,
            self.rejected,
            self.reject_us,
            self.late.quantile(0.99),
            self.little.map_or(String::new(), |l| format!("{l:.3}")),
            self.cpu_us,
            self.load_csw,
            self.load_nivcsw,
            self.per_client.quantile(0.01),
            self.per_client.quantile(0.5),
            SchedUsage::fields(self.load_sched.as_ref(), "load"),
            self.hot_sum.map_or(String::new(), |s| s.to_string()),
            self.big_commits,
            self.big_total,
            self.big_per_second(),
            self.big_latency.quantile(0.5),
            self.big_latency.quantile(0.99),
            self.big_rows,
            self.latency.encode(),
            self.late.encode(),
            self.big_latency.encode(),
            self.per_client.encode(),
        )
    }
}

/// Each client thread's stack: the server's (design 0029 Q16).
const STACK: usize = 256 * 1024;

/// What one client counted.
#[derive(Default)]
struct Counted {
    commits: u64,
    total: u64,
    errors: u64,
    retries: u64,
    unanswered: u64,
    latency: Histogram,
    late: Histogram,
    connected: bool,
    connect_retries: u64,
    /// A big reader's counts (W4).
    big: bool,
    /// Rows its successful requests returned.
    rows: u64,
}

/// When the window opens and closes, set once every client is connected.
#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    from: Instant,
    to: Instant,
}

impl Window {
    fn holds(&self, t: Instant) -> bool {
        self.from <= t && t < self.to
    }
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

fn sleep_until(at: Instant) {
    let now = Instant::now();
    if at > now {
        thread::sleep(at - now);
    }
}

/// This process's CPU time and context switches at one moment, to take
/// the window's share as a difference.
#[derive(Clone, Copy)]
struct Usage {
    cpu_us: u64,
    csw: u64,
    nivcsw: u64,
    sched: Option<SchedUsage>,
}

impl Usage {
    fn now() -> Usage {
        Usage {
            cpu_us: cpu_us(),
            csw: context_switches(),
            nivcsw: involuntary_context_switches(),
            sched: SchedUsage::now(),
        }
    }

    /// What grew since `from`.
    fn since(from: Usage) -> Usage {
        let now = Usage::now();
        Usage {
            cpu_us: now.cpu_us.saturating_sub(from.cpu_us),
            csw: now.csw.saturating_sub(from.csw),
            nivcsw: now.nivcsw.saturating_sub(from.nivcsw),
            sched: now.sched.zip(from.sched).map(|(n, f)| n.since(&f)),
        }
    }
}

/// This process's involuntary context switches so far, all threads, as
/// `getrusage` says (design 0037 Q2). On Linux, a thread taken off its
/// core while it could still run. macOS fills it as all switches less the
/// sleeps of its BSD layer (`calcru`), so a thread asleep in `kevent`
/// counts as involuntary there: read [`SchedUsage::runnable_ns`] instead.
pub fn involuntary_context_switches() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: as in `cpu_us`.
    let usage = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
        usage.assume_init()
    };
    usage.ru_nivcsw as u64
}

/// What the scheduler says of this process so far, all threads (design
/// 0037 Q2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedUsage {
    /// CPU time, user and system, in ns, from the same source as the rest.
    pub cpu_ns: u64,
    /// Time its threads were ready to run but waited for a core, in ns:
    /// macOS's `ri_runnable_time` less the CPU time (it counts running
    /// too), Linux's run delay in `schedstat`. Not a running count: a
    /// later reading can be smaller (issue #142), and [`SchedUsage::since`]
    /// gives 0 then. Linux's sum loses threads that ended; why macOS's
    /// difference shrinks is not known for sure (the CPU time may count
    /// the running slice before `ri_runnable_time` does). On macOS
    /// `runnable_ns + cpu_ns`, the larger of the two counts, only grows.
    pub runnable_ns: u64,
    /// CPU time on performance cores, in ns (macOS's `ri_user_ptime` and
    /// `ri_system_ptime`); `None` where cores are all alike.
    pub pcore_cpu_ns: Option<u64>,
}

impl SchedUsage {
    /// Now, or `None` if the system would not say.
    pub fn now() -> Option<SchedUsage> {
        sched_usage()
    }

    /// What grew since `from`.
    pub fn since(&self, from: &SchedUsage) -> SchedUsage {
        SchedUsage {
            cpu_ns: self.cpu_ns.saturating_sub(from.cpu_ns),
            runnable_ns: self.runnable_ns.saturating_sub(from.runnable_ns),
            pcore_cpu_ns: self
                .pcore_cpu_ns
                .zip(from.pcore_cpu_ns)
                .map(|(a, b)| a.saturating_sub(b)),
        }
    }

    /// `server_` or `load_` fields in µs: `runnable_us`, `rcpu_us` (the CPU
    /// time from this source) and `pcore_us` (empty off macOS).
    pub fn fields(usage: Option<&SchedUsage>, prefix: &str) -> String {
        let us = |ns: u64| (ns / 1000).to_string();
        format!(
            "{prefix}_runnable_us={} {prefix}_rcpu_us={} {prefix}_pcore_us={}",
            usage.map_or(String::new(), |u| us(u.runnable_ns)),
            usage.map_or(String::new(), |u| us(u.cpu_ns)),
            usage.and_then(|u| u.pcore_cpu_ns).map_or(String::new(), us),
        )
    }
}

/// `struct rusage_info_v6` of macOS's `<sys/resource.h>`, which the libc
/// crate stops short of (it has v4).
#[cfg(target_os = "macos")]
#[repr(C)]
struct RusageInfoV6 {
    ri_uuid: [u8; 16],
    /// `ri_user_time` up to `ri_interval_max_phys_footprint`: 34 counts.
    before_runnable: [u64; 34],
    ri_runnable_time: u64,
    ri_flags: u64,
    ri_user_ptime: u64,
    ri_system_ptime: u64,
    /// `ri_pinstructions` to the end, 9 reserved counts included.
    rest: [u64; 18],
}

#[cfg(target_os = "macos")]
fn sched_usage() -> Option<SchedUsage> {
    const RUSAGE_INFO_V6: libc::c_int = 6;
    let mut info = std::mem::MaybeUninit::<RusageInfoV6>::zeroed();
    // SAFETY: `proc_pid_rusage` writes a `rusage_info_v6` for flavor 6
    // into the buffer, which is one; this process's pid is valid.
    let failed = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            RUSAGE_INFO_V6,
            info.as_mut_ptr().cast::<libc::rusage_info_t>(),
        )
    };
    if failed != 0 {
        return None;
    }
    // SAFETY: filled by the call above, or zeroed.
    let info = unsafe { info.assume_init() };
    // The times are in Mach absolute time units, not ns, on Apple silicon.
    // libc's `mach_timebase_info` is deprecated for the mach2 crate; one
    // call does not need a crate.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }
    let mut base = Timebase { numer: 1, denom: 1 };
    // SAFETY: writes the struct it is given, laid out as C's.
    unsafe { mach_timebase_info(&mut base) };
    let ns =
        |t: u64| (u128::from(t) * u128::from(base.numer) / u128::from(base.denom.max(1))) as u64;
    let (user, system) = (info.before_runnable[0], info.before_runnable[1]);
    Some(SchedUsage {
        cpu_ns: ns(user + system),
        runnable_ns: waiting_ns(ns(info.ri_runnable_time), ns(user + system)),
        pcore_cpu_ns: Some(ns(info.ri_user_ptime + info.ri_system_ptime)),
    })
}

/// The time a process's threads waited for a core, from macOS's
/// `ri_runnable_time`, which counts the time they ran as well (checked
/// with spinning threads: see the test), and their CPU time.
#[cfg(target_os = "macos")]
fn waiting_ns(runnable_total_ns: u64, cpu_ns: u64) -> u64 {
    runnable_total_ns.saturating_sub(cpu_ns)
}

#[cfg(not(target_os = "macos"))]
fn sched_usage() -> Option<SchedUsage> {
    // `/proc/self/task/<tid>/schedstat`: time on the CPU, time waiting on
    // a run queue, both in ns, then slices. Threads that ended are gone.
    let mut usage = SchedUsage {
        cpu_ns: 0,
        runnable_ns: 0,
        pcore_cpu_ns: None,
    };
    for task in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
        let Ok(text) = std::fs::read_to_string(task.path().join("schedstat")) else {
            continue;
        };
        let mut it = text
            .split_whitespace()
            .map(|v| v.parse::<u64>().unwrap_or(0));
        usage.cpu_ns += it.next().unwrap_or(0);
        usage.runnable_ns += it.next().unwrap_or(0);
    }
    Some(usage)
}

/// This process's CPU time so far, user and system, in µs.
pub fn cpu_us() -> u64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `getrusage` fills the struct it is given; RUSAGE_SELF is
    // always a valid target.
    let usage = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
        usage.assume_init()
    };
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    us(usage.ru_utime) + us(usage.ru_stime)
}

/// This process's context switches so far, all threads (design 0030 Q10,
/// H5). macOS's `getrusage` leaves the voluntary ones at 0, so there it
/// is the task's count from `proc_pidinfo`; on Linux, `getrusage`'s
/// voluntary and involuntary ones together.
pub fn context_switches() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `proc_pidinfo` writes at most `size` bytes into `info`,
        // and says how many it wrote; this process's pid is valid.
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return 0;
        }
        // SAFETY: filled whole, as checked above.
        unsafe { info.assume_init() }.pti_csw as u64
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: as in `cpu_us`.
        let usage = unsafe {
            libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
            usage.assume_init()
        };
        (usage.ru_nvcsw + usage.ru_nivcsw) as u64
    }
}

/// Connects to `addr`, trying again on a failure for up to about 2 s, and
/// says how many times it tried again.
pub fn connect_retrying(addr: SocketAddr) -> (Result<Client, ClientError>, u64) {
    connect_retrying_within(addr, HANDSHAKE_TIMEOUT)
}

/// How long a client waits to connect and hear READY (issue #97).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// [`connect_retrying`], giving up on a handshake after `timeout`.
fn connect_retrying_within(
    addr: SocketAddr,
    timeout: Duration,
) -> (Result<Client, ClientError>, u64) {
    let mut retries = 0;
    loop {
        match Client::connect_timeout(addr, timeout) {
            // Let in, or turned away by the server: trying again changes
            // nothing.
            r @ (Ok(_) | Err(ClientError::Server { .. })) => return (r, retries),
            // The whole timeout spent, on connecting or on the handshake:
            // trying again would wait as long again, up to CONNECT_TRIES
            // times (issue #97, review P6).
            Err(e) if e.is_timeout() => return (Err(e), retries),
            Err(e) if retries >= CONNECT_TRIES => return (Err(e), retries),
            Err(_) => {
                retries += 1;
                thread::sleep(CONNECT_PAUSE);
            }
        }
    }
}

/// How many times a client tries a connection again, and how long it waits
/// between: about 2 s in all.
const CONNECT_TRIES: u64 = 100;
const CONNECT_PAUSE: Duration = Duration::from_millis(20);

/// One client: connects, waits for the others, then works until `stop`.
fn client(
    config: &LoadConfig,
    index: usize,
    ready: &Barrier,
    go: &Barrier,
    window: &OnceLock<Window>,
    stop: &AtomicBool,
) -> Counted {
    let mut counted = Counted {
        big: index >= config.clients,
        ..Counted::default()
    };
    let (connected, retries) = connect_retrying(config.addr);
    counted.connect_retries = retries;
    ready.wait();
    go.wait();
    let w = *window
        .get()
        .expect("the window is set before the clients go");
    let mut client = match connected {
        Ok(client) => client,
        Err(_) => return counted,
    };
    counted.connected = true;
    let mut work = Work {
        workload: config.workload,
        client: index,
        clients: config.clients,
        preload: config.preload as u64,
        hot: config.hot as u64,
        rng: Rng::new(config.seed, index),
        inserted: 0,
        big: index >= config.clients,
    };
    match config.mode {
        Mode::Idle { hold } => {
            if index < config.idle_in_transaction && client.query("BEGIN").is_err() {
                counted.errors += 1;
            }
            sleep_until(w.from + hold);
            drop(client);
        }
        Mode::Connect => {
            drop(client);
            while !stop.load(Ordering::Acquire) {
                let sent = Instant::now();
                let ok = Client::connect_timeout(config.addr, HANDSHAKE_TIMEOUT).is_ok();
                let answered = Instant::now();
                if !ok {
                    counted.errors += 1;
                    continue;
                }
                counted.total += 1;
                if w.holds(answered) {
                    counted.commits += 1;
                    counted.latency.record(micros(answered - sent));
                }
            }
        }
        Mode::Closed | Mode::Open { .. } => {
            let interval = match config.mode {
                Mode::Open { rate } => Some(Duration::from_secs_f64(config.clients as f64 / rate)),
                _ => None,
            };
            let mut due = w.start
                + interval.map_or(Duration::ZERO, |i| i * index as u32 / config.clients as u32);
            while !stop.load(Ordering::Acquire) {
                if interval.is_some() {
                    sleep_until(due);
                }
                let sent = Instant::now();
                let ended = work.run(&mut client);
                let answered = Instant::now();
                let (retries, lost, ok) = match ended {
                    Ended::Done { retries, rows } => {
                        counted.rows += rows;
                        (retries, false, true)
                    }
                    Ended::Failed { retries } => (retries, false, false),
                    Ended::Lost { retries } => (retries, true, false),
                };
                counted.retries += retries;
                if lost {
                    counted.unanswered += 1;
                    return counted;
                }
                if !ok {
                    counted.errors += 1;
                } else {
                    counted.total += 1;
                    if w.holds(answered) {
                        counted.commits += 1;
                        let from = if interval.is_some() { due } else { sent };
                        counted.latency.record(micros(answered - from));
                        if interval.is_some() {
                            counted
                                .late
                                .record(micros(sent.saturating_duration_since(due)));
                        }
                    }
                }
                if let Some(i) = interval {
                    due += i;
                }
            }
        }
    }
    counted
}

/// An extra client past the limit: tries to connect over and over during
/// the window and counts the times it is turned away (design 0029 Q2).
fn extra(config: &LoadConfig, window: Window, stop: &AtomicBool) -> (u64, u64) {
    let (mut rejected, mut reject_us) = (0, 0);
    sleep_until(window.from);
    while !stop.load(Ordering::Acquire) {
        let tried = Instant::now();
        match Client::connect_timeout(config.addr, HANDSHAKE_TIMEOUT) {
            Err(ClientError::Server { code: c, .. }) if c == code::TOO_MANY_CONNECTIONS => {
                rejected += 1;
                reject_us += micros(tried.elapsed());
            }
            // Let in, because someone left; or the network failed. Either
            // way, try again.
            _ => thread::sleep(Duration::from_millis(1)),
        }
    }
    (rejected, reject_us)
}

/// What the hot counters add up to, read by a client of its own.
fn hot_sum(addr: SocketAddr) -> Option<u64> {
    let mut client = Client::connect_timeout(addr, HANDSHAKE_TIMEOUT).ok()?;
    match client.query("SELECT n FROM h").ok()? {
        Output::Rows { rows, .. } => Some(
            rows.iter()
                .map(|row| match row.first() {
                    Some(Value::Integer(n)) => *n as u64,
                    _ => 0,
                })
                .sum(),
        ),
        _ => None,
    }
}

/// Runs the load once and reports what it measured.
pub fn run_load(config: &LoadConfig) -> LoadOutcome {
    assert!(
        config.clients + config.big_readers <= MAX_CLIENTS,
        "at most {MAX_CLIENTS} clients"
    );
    if let Driver::Async { workers } = config.driver {
        return run_async(config, workers);
    }
    let _ = oakdb_server::rlimit::raise_fd_limit(
        (config.clients + config.big_readers + config.extra_clients) as u64 * 2 + 64,
    );
    let all = config.clients + config.big_readers;
    let ready = Barrier::new(all + 1);
    let go = Barrier::new(all + 1);
    let window = OnceLock::new();
    let stop = AtomicBool::new(false);
    let extras = Mutex::new((0u64, 0u64));
    let (counted, connect_us, cpu) = thread::scope(|s| {
        let began = Instant::now();
        let clients: Vec<_> = (0..all)
            .map(|i| {
                let (ready, go, window, stop) = (&ready, &go, &window, &stop);
                thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, move || client(config, i, ready, go, window, stop))
                    .expect("start a client thread")
            })
            .collect();
        ready.wait();
        let connect_us = micros(began.elapsed());
        let start = Instant::now();
        let w = Window {
            start,
            from: start + config.warmup,
            to: start + config.warmup + config.window,
        };
        window.set(w).unwrap_or_else(|_| unreachable!("set once"));
        go.wait();
        for _ in 0..config.extra_clients {
            let (stop, extras) = (&stop, &extras);
            thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(s, move || {
                    let (r, us) = extra(config, w, stop);
                    let mut e = extras.lock().unwrap_or_else(PoisonError::into_inner);
                    e.0 += r;
                    e.1 += us;
                })
                .expect("start an extra client thread");
        }
        sleep_until(w.from);
        let cpu_from = Usage::now();
        let end = match config.mode {
            Mode::Idle { hold } => w.from + hold,
            _ => w.to,
        };
        sleep_until(end);
        let cpu = Usage::since(cpu_from);
        stop.store(true, Ordering::Release);
        let counted: Vec<Counted> = clients
            .into_iter()
            .map(|c| c.join().expect("a client thread panicked"))
            .collect();
        (counted, connect_us, cpu)
    });
    let (rejected, reject_us) = *extras.lock().unwrap_or_else(PoisonError::into_inner);
    outcome(config, counted, connect_us, cpu, rejected, reject_us)
}

/// What the clients counted, put together.
fn outcome(
    config: &LoadConfig,
    counted: Vec<Counted>,
    connect_us: u64,
    cpu: Usage,
    rejected: u64,
    reject_us: u64,
) -> LoadOutcome {
    let mut latency = Histogram::new();
    let mut late = Histogram::new();
    let mut big_latency = Histogram::new();
    let (big, counted): (Vec<Counted>, Vec<Counted>) = counted.into_iter().partition(|c| c.big);
    let connected: Vec<&Counted> = counted.iter().filter(|c| c.connected).collect();
    for c in &counted {
        latency.merge(&c.latency);
        late.merge(&c.late);
    }
    for c in &big {
        big_latency.merge(&c.latency);
    }
    let sum = |f: fn(&Counted) -> u64| counted.iter().map(f).sum::<u64>();
    let big_sum = |f: fn(&Counted) -> u64| big.iter().map(f).sum::<u64>();
    let big_connected = big.iter().filter(|c| c.connected).count();
    let commits = sum(|c| c.commits);
    let little = match config.mode {
        Mode::Closed if commits > 0 && !config.window.is_zero() => {
            let x = commits as f64 / config.window.as_secs_f64();
            let r = latency.mean() / 1e6;
            Some(connected.len() as f64 / (x * r))
        }
        _ => None,
    };
    LoadOutcome {
        config: config.clone(),
        commits,
        total_commits: sum(|c| c.total),
        errors: sum(|c| c.errors) + big_sum(|c| c.errors),
        retries: sum(|c| c.retries),
        unanswered: sum(|c| c.unanswered) + big_sum(|c| c.unanswered),
        latency,
        late,
        thread_min: connected.iter().map(|c| c.commits).min().unwrap_or(0),
        thread_max: connected.iter().map(|c| c.commits).max().unwrap_or(0),
        connect_us,
        connect_failures: (config.clients + config.big_readers - connected.len() - big_connected)
            as u64,
        connect_retries: sum(|c| c.connect_retries) + big_sum(|c| c.connect_retries),
        rejected,
        reject_us,
        cpu_us: cpu.cpu_us,
        load_csw: cpu.csw,
        load_nivcsw: cpu.nivcsw,
        load_sched: cpu.sched,
        per_client: {
            let mut h = Histogram::new();
            for c in &connected {
                h.record(c.commits);
            }
            h
        },
        hot_sum: (config.workload == NetWorkload::N5)
            .then(|| hot_sum(config.addr))
            .flatten(),
        little,
        big_commits: big_sum(|c| c.commits),
        big_total: big_sum(|c| c.total),
        big_rows: big_sum(|c| c.rows),
        big_latency,
    }
}

// ---- the async driver (issue #66, design 0030 Q9) ----

/// The protocol's client as a task: [`Client`]'s handshake, requests and
/// transaction tracking, over a tokio socket.
struct AsyncClient {
    stream: tokio::io::BufReader<tokio::net::TcpStream>,
    in_transaction: bool,
}

impl AsyncClient {
    async fn connect(addr: SocketAddr) -> Result<AsyncClient, ClientError> {
        let stream = tokio::net::TcpStream::connect(addr).await?;
        stream.set_nodelay(true)?;
        let mut client = AsyncClient {
            stream: tokio::io::BufReader::new(stream),
            in_transaction: false,
        };
        match client.call(&Request::Hello { version: VERSION }).await? {
            Response::Ready { version: VERSION } => Ok(client),
            other => Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
    }

    async fn query(&mut self, sql: &str) -> Result<Output, ClientError> {
        let result = self.call(&Request::Query(sql.to_owned())).await;
        self.in_transaction = match (&result, transaction_command(sql)) {
            (Err(ClientError::Server { code, .. }), _) if closes(*code) => false,
            (Err(ClientError::Io(_) | ClientError::Closed | ClientError::Protocol(_)), _) => false,
            (Ok(Response::Done), Some(TransactionCommand::Begin)) => true,
            (_, Some(TransactionCommand::Commit | TransactionCommand::Rollback)) => false,
            _ => self.in_transaction,
        };
        match result? {
            Response::Rows { columns, rows } => Ok(Output::Rows { columns, rows }),
            Response::Affected(n) => Ok(Output::Affected(n)),
            Response::Done => Ok(Output::Done),
            other => Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
    }

    async fn call(&mut self, request: &Request) -> Result<Response, ClientError> {
        use tokio::io::AsyncWriteExt;
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request.encode())?;
        if let Err(e) = self.stream.get_mut().write_all(&bytes).await {
            return match self.read().await {
                Ok(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
                _ => Err(ClientError::Io(e)),
            };
        }
        match self.read().await? {
            Response::Error { code, message } => Err(ClientError::Server { code, message }),
            response => Ok(response),
        }
    }

    async fn read(&mut self) -> Result<Response, ClientError> {
        use tokio::io::AsyncReadExt;
        let mut header = [0u8; 4];
        match self.stream.read_exact(&mut header).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(ClientError::Closed)
            }
            Err(e) => return Err(ClientError::Io(e)),
        }
        let len = data_len(header).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let mut command = [0u8; 1];
        let mut payload = vec![0u8; len];
        for buf in [&mut command[..], &mut payload[..]] {
            match self.stream.read_exact(buf).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Err(ClientError::Closed)
                }
                Err(e) => return Err(ClientError::Io(e)),
            }
        }
        let frame = Frame {
            command: command[0],
            payload,
        };
        Response::decode(frame).map_err(|e| ClientError::Protocol(e.to_string()))
    }
}

impl Work {
    /// [`Work::run`] on an [`AsyncClient`].
    async fn run_async(&mut self, client: &mut AsyncClient) -> Ended {
        let statements = self.next();
        let mut retries = 0;
        'again: loop {
            let mut rows = 0;
            for sql in &statements {
                match client.query(sql).await {
                    Ok(out) => rows += found(&out),
                    Err(ClientError::Server { code: c, .. }) if c == code::CONFLICT => {
                        retries += 1;
                        if client.in_transaction && client.query("ROLLBACK").await.is_err() {
                            return Ended::Lost { retries };
                        }
                        continue 'again;
                    }
                    Err(ClientError::Server { code: c, .. }) if !closes(c) => {
                        if client.in_transaction && client.query("ROLLBACK").await.is_err() {
                            return Ended::Lost { retries };
                        }
                        return Ended::Failed { retries };
                    }
                    Err(_) => return Ended::Lost { retries },
                }
            }
            return Ended::Done { retries, rows };
        }
    }
}

/// [`run_load`] with every client a task on a runtime of `workers` threads.
fn run_async(config: &LoadConfig, workers: Option<usize>) -> LoadOutcome {
    assert!(
        matches!(config.mode, Mode::Closed | Mode::Idle { .. }),
        "the async driver runs the closed loop and idle clients"
    );
    assert_eq!(
        config.extra_clients, 0,
        "the async driver has no extra clients"
    );
    let all = config.clients + config.big_readers;
    let _ = oakdb_server::rlimit::raise_fd_limit(all as u64 * 2 + 64);
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all().thread_name("load worker");
    if let Some(workers) = workers {
        builder.worker_threads(workers);
    }
    let runtime = builder
        .build()
        .expect("the load generator's runtime starts");
    let (counted, connect_us, cpu) = runtime.block_on(async {
        let ready = Arc::new(tokio::sync::Barrier::new(all + 1));
        let go = Arc::new(tokio::sync::Barrier::new(all + 1));
        let window = Arc::new(OnceLock::new());
        let stop = Arc::new(AtomicBool::new(false));
        let began = Instant::now();
        let tasks: Vec<_> = (0..all)
            .map(|i| {
                let config = config.clone();
                let (ready, go, window, stop) = (
                    Arc::clone(&ready),
                    Arc::clone(&go),
                    Arc::clone(&window),
                    Arc::clone(&stop),
                );
                tokio::spawn(
                    async move { async_client(&config, i, &ready, &go, &window, &stop).await },
                )
            })
            .collect();
        ready.wait().await;
        let connect_us = micros(began.elapsed());
        let start = Instant::now();
        let w = Window {
            start,
            from: start + config.warmup,
            to: start + config.warmup + config.window,
        };
        window.set(w).unwrap_or_else(|_| unreachable!("set once"));
        go.wait().await;
        tokio::time::sleep_until(w.from.into()).await;
        let cpu_from = Usage::now();
        let end = match config.mode {
            Mode::Idle { hold } => w.from + hold,
            _ => w.to,
        };
        tokio::time::sleep_until(end.into()).await;
        let cpu = Usage::since(cpu_from);
        stop.store(true, Ordering::Release);
        let mut counted = Vec::with_capacity(tasks.len());
        for task in tasks {
            counted.push(task.await.expect("a client task panicked"));
        }
        (counted, connect_us, cpu)
    });
    // The clients' sockets close with the runtime.
    drop(runtime);
    outcome(config, counted, connect_us, cpu, 0, 0)
}

/// One client task: connects, waits for the others, then works until
/// `stop`, as [`client`] does in the closed loop or idle.
/// [`connect_retrying_within`] for a client that is a tokio task.
async fn async_connect_retrying_within(
    addr: SocketAddr,
    timeout: Duration,
) -> (Result<AsyncClient, ClientError>, u64) {
    // One deadline for connecting and the whole handshake, as
    // `Client::connect_timeout` (issue #97).
    let connect = || async {
        match tokio::time::timeout(timeout, AsyncClient::connect(addr)).await {
            Ok(connected) => connected,
            Err(_) => Err(ClientError::Io(io::ErrorKind::TimedOut.into())),
        }
    };
    let mut retries = 0;
    loop {
        match connect().await {
            r @ (Ok(_) | Err(ClientError::Server { .. })) => return (r, retries),
            // The whole timeout spent: trying again would wait as long again.
            Err(e) if e.is_timeout() => return (Err(e), retries),
            Err(e) if retries >= CONNECT_TRIES => return (Err(e), retries),
            Err(_) => {
                retries += 1;
                tokio::time::sleep(CONNECT_PAUSE).await;
            }
        }
    }
}

async fn async_client(
    config: &LoadConfig,
    index: usize,
    ready: &tokio::sync::Barrier,
    go: &tokio::sync::Barrier,
    window: &OnceLock<Window>,
    stop: &AtomicBool,
) -> Counted {
    let mut counted = Counted {
        big: index >= config.clients,
        ..Counted::default()
    };
    let (connected, retries) = async_connect_retrying_within(config.addr, HANDSHAKE_TIMEOUT).await;
    counted.connect_retries = retries;
    ready.wait().await;
    go.wait().await;
    let w = *window
        .get()
        .expect("the window is set before the clients go");
    let Ok(mut client) = connected else {
        return counted;
    };
    counted.connected = true;
    let mut work = Work {
        workload: config.workload,
        client: index,
        clients: config.clients,
        preload: config.preload as u64,
        hot: config.hot as u64,
        rng: Rng::new(config.seed, index),
        inserted: 0,
        big: index >= config.clients,
    };
    if let Mode::Idle { hold } = config.mode {
        if index < config.idle_in_transaction && client.query("BEGIN").await.is_err() {
            counted.errors += 1;
        }
        tokio::time::sleep_until((w.from + hold).into()).await;
        return counted;
    }
    while !stop.load(Ordering::Acquire) {
        let sent = Instant::now();
        let ended = work.run_async(&mut client).await;
        let answered = Instant::now();
        let (retries, lost, ok) = match ended {
            Ended::Done { retries, rows } => {
                counted.rows += rows;
                (retries, false, true)
            }
            Ended::Failed { retries } => (retries, false, false),
            Ended::Lost { retries } => (retries, true, false),
        };
        counted.retries += retries;
        if lost {
            counted.unanswered += 1;
            return counted;
        }
        if !ok {
            counted.errors += 1;
        } else {
            counted.total += 1;
            if w.holds(answered) {
                counted.commits += 1;
                counted.latency.record(micros(answered - sent));
            }
        }
    }
    counted
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// PR #112 review B1: the struct was 8 bytes short, so the kernel wrote
    /// past it and `runnable` read `ri_interval_max_phys_footprint`. The
    /// numbers are the SDK's `sizeof` and `offsetof`.
    #[cfg(target_os = "macos")]
    #[test]
    fn rusage_info_v6_is_laid_out_as_the_sdk_says() {
        assert_eq!(std::mem::size_of::<RusageInfoV6>(), 464);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_runnable_time), 288);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_flags), 296);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_user_ptime), 304);
        assert_eq!(std::mem::offset_of!(RusageInfoV6, ri_system_ptime), 312);
    }

    /// `ri_runnable_time` counts running and waiting alike: one spinning
    /// thread on an idle M3 for 2 s gave 2.01 s of it and 1.99 s of CPU;
    /// 16 threads on 8 cores, 32.2 s and 15.5 s. The wait is the rest.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_wait_for_a_core_is_runnable_time_less_cpu_time() {
        assert_eq!(waiting_ns(2_010, 1_990), 20);
        assert_eq!(waiting_ns(32_160, 15_480), 16_680);
        // Counted at slightly different moments: never below zero.
        assert_eq!(waiting_ns(1_990, 2_010), 0);
    }

    /// Issue #97: a server that let a client in and never answered kept
    /// the load generator waiting forever. A handshake that times out is
    /// not tried again: that would wait up to `CONNECT_TRIES` times as long.
    #[test]
    fn a_handshake_that_times_out_is_not_tried_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // Accepts everyone and answers no one.
        thread::spawn(move || {
            let mut held = Vec::new();
            while let Ok((s, _)) = listener.accept() {
                held.push(s);
            }
        });

        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let (result, retries) = connect_retrying_within(addr, Duration::from_millis(200));
            let _ = done.send((result.is_err(), retries));
        });
        let (failed, retries) = outcome
            .recv_timeout(Duration::from_secs(10))
            .expect("came back within 10 s");
        assert!(failed);
        assert_eq!(retries, 0);
    }

    /// The same for a client that is a tokio task (`--driver async`).
    #[test]
    fn an_async_handshake_that_times_out_is_not_tried_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let mut held = Vec::new();
            while let Ok((s, _)) = listener.accept() {
                held.push(s);
            }
        });

        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let (result, retries) = runtime.block_on(async_connect_retrying_within(
                addr,
                Duration::from_millis(200),
            ));
            let _ = done.send((result.err().map(|e| e.is_timeout()), retries));
        });
        let (timed_out, retries) = outcome
            .recv_timeout(Duration::from_secs(10))
            .expect("came back within 10 s");
        assert_eq!(timed_out, Some(true));
        assert_eq!(retries, 0);
    }
}
