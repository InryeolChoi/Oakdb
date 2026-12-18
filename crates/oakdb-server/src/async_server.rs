//! The async server: each connection a task on tokio's worker threads
//! (issue #66, design 0030), beside the thread per connection of
//! `server.rs` (ADR 0010). `oakdb serve --io async` picks it.
//!
//! It keeps every rule of the thread server (design 0030 Q7): the same
//! door (allowlist, seats, refusals that linger), the same handshake and
//! codes, the same session per connection rolled back however it ends, the
//! same idle limits counted only while waiting for a frame's first byte,
//! the same shutdown with its grace, and the same `0x7F` after a panic.
//! What differs is how a connection waits:
//!
//! - for its client: the task sleeps on the socket, holding no thread,
//!   and wakes on the shutdown signal (a `watch`) or a timer, not on a
//!   knock or a tick (Q6);
//! - for a commit's sync: the statement runs up to its commit
//!   ([`oakdb_sql::SessionOn::start_prepared`]), and the task awaits the
//!   engine's commit ticket, so no thread waits for the disk (Q3);
//! - for a statement that may read many rows: it runs, and its response
//!   is encoded, on a thread of the blocking pool, so the worker serves
//!   other connections meanwhile. One that touches one key at most runs on
//!   the worker (design 0034 Q1, Q2).
//!
//! `select!` drops the branches that lose, so it is used only where
//! dropping loses nothing (Q6): around `fill_buf`, which looks at bytes
//! without taking them, and around one `read`, which takes bytes only when
//! it finishes. A statement once read runs, commit included, outside any
//! `select!`, and is answered: as in the thread server, a statement that
//! started always finishes.

use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpListener as StdListener};
use std::os::fd::AsRawFd;
use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use oakdb::fs::Fs;
use oakdb::Db;
use oakdb_sql::OwnedSession;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Interest};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

use crate::progress::{send_now, Progress};
use crate::protocol::{
    closes, code, data_len, DecodeError, EncodedFrame, Frame, FrameError, Request, Response,
    RowsEncoder, Sending, FIRST_READ, VERSION,
};
use crate::server::{
    answer, deadline_after, earliest, encode, error_encoded, idle_error, no_hello_message,
    read_off, rolled_back_on_error, shut_session, timed_out, warn_if_old, Encoded, Lingering, Open,
    Shared, Slot, LINGER, SHUTTING_DOWN_MESSAGE, TICK,
};

/// A connection: the socket, read through a buffer. Writes go straight
/// to the socket.
type Conn = BufReader<TcpStream>;

/// The runtime the async server runs on: `workers` worker threads, or one
/// per CPU core, with `tuning`'s experiment knobs, if any.
pub(crate) fn runtime(workers: Option<usize>, tuning: Tuning) -> io::Result<Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .enable_io()
        .enable_time()
        .thread_name("oakdb worker");
    let workers = workers.unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    });
    // Statements that may read many rows run on the blocking pool (issue
    // #108): twice as many threads as workers, and the rest wait their
    // turn, so a crowd of them does not bring back a thread each (design
    // 0034 Q3).
    builder
        .worker_threads(workers)
        .max_blocking_threads(workers * 2);
    tuning.apply(&mut builder);
    let runtime = builder.build()?;
    if tuning.trace {
        trace(runtime.handle().clone());
    }
    Ok(runtime)
}

/// `OAKDB_TOKIO_TRACE=1` (design 0037 E5): a thread that looks at the
/// runtime every millisecond and, each second, logs how deep the shared
/// queue was, how busy the workers were and how often they parked. Only
/// tokio's stable metrics. It lives until the process ends: an experiment
/// tool, not for a server that keeps running.
fn trace(handle: tokio::runtime::Handle) {
    let spawned = std::thread::Builder::new()
        .name("oakdb tokio trace".into())
        .spawn(move || {
            let metrics = handle.metrics();
            let workers = metrics.num_workers();
            let busy = |m: &tokio::runtime::RuntimeMetrics| -> Duration {
                (0..workers).map(|w| m.worker_total_busy_duration(w)).sum()
            };
            let parks = |m: &tokio::runtime::RuntimeMetrics| -> u64 {
                (0..workers).map(|w| m.worker_park_count(w)).sum()
            };
            loop {
                let (start, busy_from, parks_from) =
                    (Instant::now(), busy(&metrics), parks(&metrics));
                let (mut samples, mut sum, mut max, mut nonzero) = (0u64, 0u64, 0usize, 0u64);
                while start.elapsed() < Duration::from_secs(1) {
                    let depth = metrics.global_queue_depth();
                    samples += 1;
                    sum += depth as u64;
                    max = max.max(depth);
                    nonzero += u64::from(depth > 0);
                    std::thread::sleep(Duration::from_millis(1));
                }
                let took = start.elapsed().as_secs_f64();
                eprintln!(
                    "oakdb: tokio trace: global_queue_mean={:.1} global_queue_max={max} \
                     global_queue_nonzero={:.3} busy_workers={:.2} parks_per_s={:.0}",
                    sum as f64 / samples.max(1) as f64,
                    nonzero as f64 / samples.max(1) as f64,
                    (busy(&metrics) - busy_from).as_secs_f64() / took,
                    (parks(&metrics) - parks_from) as f64 / took,
                );
            }
        });
    if let Err(e) = spawned {
        eprintln!("oakdb: could not start the tokio trace: {e}");
    }
}

/// Hidden knobs for the tail-latency investigation (issue #95, design 0037
/// Q5): read from `OAKDB_TOKIO_*` variables by the async server only, in
/// no help text. None set, the runtime is built as it always was.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tuning {
    /// `OAKDB_TOKIO_EVENT_INTERVAL`: tasks a worker runs between looks at
    /// the sockets (tokio's default 61).
    pub(crate) event_interval: Option<u32>,
    /// `OAKDB_TOKIO_GLOBAL_QUEUE_INTERVAL`: tasks a worker runs between
    /// looks at the shared queue (tokio's default: chosen as it runs).
    pub(crate) global_queue_interval: Option<u32>,
    /// `OAKDB_TOKIO_QOS`: the macOS QoS class every worker thread asks
    /// for, which steers it to performance or efficiency cores. Ignored
    /// elsewhere.
    pub(crate) qos: Option<Qos>,
    /// `OAKDB_TOKIO_TRACE=1`: log the runtime's queue and workers each
    /// second (design 0037 E5).
    pub(crate) trace: bool,
}

/// A macOS QoS class, as `OAKDB_TOKIO_QOS` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Qos {
    UserInteractive,
    UserInitiated,
    Utility,
    Background,
}

impl Qos {
    const NAMES: [(&'static str, Qos); 4] = [
        ("user-interactive", Qos::UserInteractive),
        ("user-initiated", Qos::UserInitiated),
        ("utility", Qos::Utility),
        ("background", Qos::Background),
    ];

    fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, q)| *q == self)
            .map_or("", |(n, _)| n)
    }

    /// Asks for this class for the calling thread; a no-op off macOS.
    fn set_for_this_thread(self) {
        #[cfg(target_os = "macos")]
        {
            use libc::qos_class_t::{
                QOS_CLASS_BACKGROUND, QOS_CLASS_USER_INITIATED, QOS_CLASS_USER_INTERACTIVE,
                QOS_CLASS_UTILITY,
            };
            let class = match self {
                Qos::UserInteractive => QOS_CLASS_USER_INTERACTIVE,
                Qos::UserInitiated => QOS_CLASS_USER_INITIATED,
                Qos::Utility => QOS_CLASS_UTILITY,
                Qos::Background => QOS_CLASS_BACKGROUND,
            };
            // SAFETY: sets the calling thread's own class; no pointers.
            let failed = unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
            if failed != 0 {
                eprintln!("oakdb: could not set a worker's QoS class: error {failed}");
            }
        }
    }
}

impl Tuning {
    /// The variables that hold the knobs.
    const EVENT_INTERVAL: &'static str = "OAKDB_TOKIO_EVENT_INTERVAL";
    const GLOBAL_QUEUE_INTERVAL: &'static str = "OAKDB_TOKIO_GLOBAL_QUEUE_INTERVAL";
    const QOS: &'static str = "OAKDB_TOKIO_QOS";
    const TRACE: &'static str = "OAKDB_TOKIO_TRACE";

    /// The knobs in this process's environment.
    pub(crate) fn from_env() -> Result<Tuning, String> {
        tuning_from(|name| std::env::var(name).ok())
    }

    /// Whether no knob is set.
    pub(crate) fn is_default(&self) -> bool {
        *self == Tuning::default()
    }

    /// The line the server logs at start when a knob is set, or `None`.
    pub(crate) fn describe(&self) -> Option<String> {
        if self.is_default() {
            return None;
        }
        let or_default = |v: Option<u32>| v.map_or("default".to_string(), |v| v.to_string());
        Some(format!(
            "OAKDB_TOKIO knobs for an experiment: event_interval={} global_queue_interval={} qos={} \
             trace={}",
            or_default(self.event_interval),
            or_default(self.global_queue_interval),
            self.qos.map_or("default", Qos::name),
            u8::from(self.trace),
        ))
    }

    /// Sets the knobs that are set on `builder`, and only those.
    fn apply(self, builder: &mut tokio::runtime::Builder) {
        if let Some(n) = self.event_interval {
            builder.event_interval(n);
        }
        if let Some(n) = self.global_queue_interval {
            builder.global_queue_interval(n);
        }
        if let Some(qos) = self.qos {
            builder.on_thread_start(move || qos.set_for_this_thread());
        }
    }
}

/// [`Tuning`] from `get`, which reads a variable: a count must be a whole
/// number above 0 (tokio panics on 0), a QoS one of [`Qos::NAMES`].
pub(crate) fn tuning_from(get: impl Fn(&str) -> Option<String>) -> Result<Tuning, String> {
    let count = |name: &str| -> Result<Option<u32>, String> {
        match get(name) {
            None => Ok(None),
            Some(v) => match v.parse::<u32>() {
                Ok(n) if n > 0 => Ok(Some(n)),
                _ => Err(format!("{name}={v:?}: expected a whole number above 0")),
            },
        }
    };
    let qos = match get(Tuning::QOS) {
        None => None,
        Some(v) => Some(
            Qos::NAMES
                .iter()
                .find(|(n, _)| *n == v)
                .map(|(_, q)| *q)
                .ok_or_else(|| {
                    let names: Vec<&str> = Qos::NAMES.iter().map(|(n, _)| *n).collect();
                    format!(
                        "{}={v:?}: expected one of {}",
                        Tuning::QOS,
                        names.join(", ")
                    )
                })?,
        ),
    };
    let trace = match get(Tuning::TRACE).as_deref() {
        None | Some("0") => false,
        Some("1") => true,
        Some(v) => return Err(format!("{}={v:?}: expected 0 or 1", Tuning::TRACE)),
    };
    Ok(Tuning {
        event_interval: count(Tuning::EVENT_INTERVAL)?,
        global_queue_interval: count(Tuning::GLOBAL_QUEUE_INTERVAL)?,
        qos,
        trace,
    })
}

/// The QoS class of the calling thread, as a number (tests only).
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn qos_class_of_this_thread() -> u32 {
    let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
    let mut priority = 0;
    // SAFETY: both pointers are to live locals of the right types.
    unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority) };
    class as u32
}

/// Takes connections until the shutdown starts, each on a task of its
/// own, and returns the listener for the clients still waiting to be
/// turned away, or `None` if it could not be had back.
pub(crate) fn accept<F: Fs + 'static>(
    runtime: &Runtime,
    listener: StdListener,
    shared: &Arc<Shared<F>>,
    lingering: &Arc<AtomicUsize>,
) -> Option<StdListener>
where
    Db<F>: Send + Sync,
{
    runtime.block_on(async {
        let listener = match listener
            .set_nonblocking(true)
            .and_then(|()| TcpListener::from_std(listener))
        {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("oakdb: cannot listen: {e}");
                return None;
            }
        };
        let mut signal = shared.stop.signal.subscribe();
        while shared.stop.at.get().is_none() {
            let accepted = tokio::select! {
                biased;
                _ = signal.wait_for(|on| *on) => break,
                accepted = listener.accept() => accepted,
            };
            let (stream, peer) = match accepted {
                Ok(conn) => conn,
                Err(e) => {
                    // Out of descriptors and the like: wait instead of
                    // spinning.
                    eprintln!("oakdb: accepting a connection failed: {e}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                }
            };
            if shared.stop.at.get().is_some() {
                let message = SHUTTING_DOWN_MESSAGE.into();
                refuse(lingering, stream, code::SHUTTING_DOWN, message);
                break;
            }
            if !shared.allow.allows(peer.ip()) {
                eprintln!("oakdb: refused {peer}: not on the allowlist");
                let message = format!("address {} is not allowed", peer.ip());
                refuse(lingering, stream, code::NOT_ALLOWED, message);
                continue;
            }
            let Some(slot) = Slot::take(shared) else {
                let max = shared.max_connections;
                eprintln!("oakdb: refused {peer}: {max} connections already");
                let message = format!("too many connections (max {max})");
                refuse(lingering, stream, code::TOO_MANY_CONNECTIONS, message);
                continue;
            };
            tokio::spawn(connection(slot, stream, peer));
        }
        match listener.into_std() {
            Ok(listener) => Some(listener),
            Err(e) => {
                eprintln!("oakdb: cannot turn away the clients waiting: {e}");
                None
            }
        }
    })
}

/// Sends an error to a client turned away at the door, on a task of its
/// own, and closes once it has had a moment to read it. Past
/// [`crate::server::MAX_LINGERING`] such clients the socket closes at
/// once, after reading off what has already arrived, at most
/// `MAX_DRAIN` bytes as in the thread server: the reading does not wait,
/// so a client that keeps sending would otherwise hold the worker (issue
/// #117 N1).
fn refuse(lingering: &Arc<AtomicUsize>, stream: TcpStream, code: u8, message: String) {
    let turn = Lingering::take(lingering);
    tokio::spawn(async move {
        let mut conn = BufReader::new(stream);
        let _ = write(&mut conn, &error_encoded(code, message), Some(LINGER)).await;
        let _ = conn.get_mut().shutdown().await;
        match turn {
            Some(turn) => {
                linger(&mut conn).await;
                drop(turn);
            }
            None => read_off(|sink| conn.get_ref().try_read(sink)),
        }
    });
}

/// Serves one connection to its end, gives its seat back, and logs it.
async fn connection<F: Fs + 'static>(slot: Slot<F>, stream: TcpStream, peer: SocketAddr)
where
    Db<F>: Send + Sync,
{
    eprintln!("oakdb: {peer} connected");
    let mut conn = BufReader::new(stream);
    // The session lives inside `serve`, so it is dropped, and its
    // transaction rolled back, before the client hears of a panic.
    let served = CatchUnwind(Box::pin(serve(&slot.shared, &mut conn, peer))).await;
    match served {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("oakdb: connection from {peer}: {e}"),
        Err(()) => {
            // The panic hook has printed what happened.
            eprintln!("oakdb: connection from {peer} failed inside the server");
            let message = "the server failed on this connection".to_string();
            let _ = send_error(&mut conn, code::INTERNAL, message, Some(LINGER)).await;
        }
    }
    eprintln!("oakdb: {peer} disconnected");
    drop(slot);
}

/// A future that turns a panic while polling `0` into `Err(())`, so the
/// client can be told before its socket closes. The future that panicked
/// is not polled again; it is dropped with this.
struct CatchUnwind<T>(Pin<Box<T>>);

impl<T: Future> Future for CatchUnwind<T> {
    type Output = Result<T::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = self.0.as_mut();
        match panic::catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(out)) => Poll::Ready(Ok(out)),
            Err(_) => Poll::Ready(Err(())),
        }
    }
}

/// What waiting for the next frame came to.
enum Wait {
    /// Its first byte is here.
    Ready,
    /// The client closed the connection between frames.
    Closed,
    /// The idle limit passed first.
    Idle,
    /// The server is shutting down, and this connection is to close now.
    ShuttingDown,
}

/// What the connection does after an error.
enum Next {
    GoOn,
    Close,
}

/// Runs one connection to its end: the thread server's `serve`, awaiting
/// where it blocks.
async fn serve<F>(shared: &Shared<F>, conn: &mut Conn, peer: SocketAddr) -> io::Result<()>
where
    F: Fs + 'static,
{
    conn.get_ref().set_nodelay(true)?;
    let mut open: Option<Open> = None;

    // The handshake, waited for as any frame is, so a shutdown reaches a
    // client that has not said HELLO yet too. The whole HELLO has one
    // deadline, as in the thread server (design 0032 Q1).
    let hello_by = shared.handshake_timeout.and_then(deadline_after);
    // Only a deadline can run out, so the limit is there when it is used.
    let hello_limit = shared.handshake_timeout.unwrap_or_default();
    let left = hello_by.map(|by| by.saturating_duration_since(Instant::now()));
    match wait_for_frame(shared, conn, left, &mut open, peer, false).await? {
        Wait::Ready => {}
        Wait::Closed => return Ok(()),
        Wait::Idle => return no_hello(conn, hello_limit, peer).await,
        Wait::ShuttingDown => return shut(shared, conn, None::<OwnedSession<F>>).await,
    }
    let mut stopped = false;
    // Past the deadline the half-read frame is dropped with the
    // connection, so losing it to the timer loses nothing.
    let read = read_frame(shared, conn, None, false, &mut stopped);
    let read = match hello_by {
        Some(by) => tokio::time::timeout_at(tokio::time::Instant::from_std(by), read).await,
        None => Ok(read.await),
    };
    let frame = match read {
        Err(_elapsed) => return no_hello(conn, hello_limit, peer).await,
        Ok(Ok(Some(frame))) => frame,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(FrameError::Io(_))) if stopped => {
            return shut(shared, conn, None::<OwnedSession<F>>).await
        }
        Ok(Err(e)) => return frame_failed(conn, e, shared.write_timeout).await,
    };
    let refused = match Request::decode(frame) {
        Ok(Request::Hello { version: VERSION }) => None,
        Ok(Request::Hello { version }) => Some(format!(
            "the client speaks protocol {version}, this server speaks {VERSION}"
        )),
        Err(DecodeError::BadMagic) => Some("not an Oakdb client".to_string()),
        _ => Some("the first frame must be HELLO".to_string()),
    };
    // The handshake's writes, as every write, make progress within the
    // write limit, counted by the same clock as the thread server's
    // (design 0035 Q5 P2, S8).
    if let Some(message) = refused {
        return send_error(conn, code::HANDSHAKE, message, shared.write_timeout)
            .await
            .map(|_| ());
    }
    if shared.shutting_down(false) {
        return shut(shared, conn, None::<OwnedSession<F>>).await;
    }
    let ready = Response::Ready { version: VERSION };
    send(conn, &ready, shared.write_timeout).await?;

    // Dropped however this function ends, a panic included: that rolls an
    // open transaction back (design 0025 Q1). It holds the database, so it
    // can live in this task across `.await` (design 0030 Q2).
    let mut session = OwnedSession::new(Arc::clone(&shared.db));
    loop {
        let in_transaction = session.in_transaction();
        let idle = if in_transaction {
            shared.idle_in_transaction
        } else {
            shared.idle
        };
        let waited = wait_for_frame(shared, conn, idle, &mut open, peer, in_transaction).await?;
        match waited {
            Wait::Ready => {}
            Wait::Closed => return Ok(()),
            Wait::Idle => return idled(conn, session, idle, peer).await,
            Wait::ShuttingDown => return shut(shared, conn, Some(session)).await,
        }
        // Halfway through a frame, each read gets the same limit, and the
        // shutdown reaches it too (review S1).
        let mut stopped = false;
        let frame = match read_frame(shared, conn, idle, in_transaction, &mut stopped).await {
            Ok(Some(frame)) => frame,
            Ok(None) => return Ok(()),
            Err(FrameError::Io(_)) if stopped => return shut(shared, conn, Some(session)).await,
            Err(FrameError::Io(e)) if timed_out(&e) => {
                return idled(conn, session, idle, peer).await;
            }
            Err(e) => return frame_failed(conn, e, shared.write_timeout).await,
        };
        let failed = match Request::decode(frame) {
            Ok(Request::Query(sql)) => {
                let response = run(shared, &mut session, &sql).await;
                open = match (open, session.in_transaction()) {
                    (None, true) => Some(Open {
                        since: Instant::now(),
                        warned: false,
                    }),
                    (open, true) => open,
                    (_, false) => None,
                };
                warn_if_old(shared, &mut open, peer);
                if let Err(e) = send_encoded(conn, response, shared.write_timeout).await {
                    return Err(rolled_back_on_error(session, e));
                }
                continue;
            }
            Err(DecodeError::NotUtf8) => (code::NOT_UTF8, DecodeError::NotUtf8.to_string()),
            Ok(Request::Hello { .. }) => (code::MALFORMED, "HELLO was already sent".to_string()),
            Err(e) => (code::MALFORMED, e.to_string()),
        };
        if let Next::Close = send_error(conn, failed.0, failed.1, shared.write_timeout).await? {
            return Ok(());
        }
    }
}

/// Runs one statement on the connection's session and encodes its
/// response, a SELECT's rows as they are read (design 0036 Q1 D). The task
/// awaits the commit, and the worker serves other connections meanwhile
/// (design 0030 Q3).
///
/// A statement that touches one key at most runs on this worker, as it
/// takes less than handing it over would. Any other may read many rows,
/// and would hold the worker, and every connection waiting for it, as
/// long as it runs (benchmark 0014 §9). It runs on a thread of the
/// blocking pool instead, the session going with it and coming back, and
/// its rows are encoded there as they are read (issue #108, design 0034
/// Q1, Q2, Q4).
async fn run<F>(shared: &Shared<F>, session: &mut OwnedSession<F>, sql: &str) -> Encoded
where
    F: Fs + 'static,
{
    #[cfg(test)]
    if sql == crate::server::tests::PANIC {
        panic!("a bug in the server (planted by the test)");
    }
    let prepared = match session.prepare(sql) {
        Ok(prepared) => prepared,
        Err(e) => return answer(shared, Err(e), RowsEncoder::new()),
    };
    if session.touches_one_key(&prepared) {
        let mut rows = RowsEncoder::new();
        let pending = session.start_prepared_into(prepared, &mut rows);
        return answer(shared, pending.await, rows);
    }
    #[cfg(test)]
    let planted = sql == tests::PANIC_OFF_THE_WORKER;
    // `run` is never cancelled: it is awaited outside any `select!`, and
    // only the runtime's end drops it. That is what makes the swap below
    // safe; were this future dropped at an `.await`, the session would be
    // dropped on the pool's thread and its transaction rolled back, the
    // stand-in left in its place. Keep `run` out of `select!`.
    //
    // When all `workers * 2` threads of the pool are busy, the statement
    // waits in tokio's queue, which has no bound but the connections' seats
    // (design 0034 Q3), its task holding the stand-in meanwhile.
    //
    // A session with no transaction stands in meanwhile. If the statement
    // panics, the session is dropped on the pool's thread, which rolls its
    // transaction back, and the panic goes on in this task (design 0025
    // Q1).
    let stand_in = OwnedSession::new(Arc::clone(&shared.db));
    let mut taken = std::mem::replace(session, stand_in);
    let (taken, pending, rows) = off_the_worker(move || {
        #[cfg(test)]
        if planted {
            panic!("a bug in the server (planted by the test)");
        }
        let mut rows = RowsEncoder::new();
        let pending = taken.start_prepared_into(prepared, &mut rows);
        (taken, pending, rows)
    })
    .await;
    *session = taken;
    // The rows are encoded by now; what is left is a commit to await, if
    // the statement wrote, and the frame's header.
    answer(shared, pending.await, rows)
}

/// Runs `f` on a thread of the runtime's blocking pool and waits for it
/// without holding the worker. A panic in `f` goes on here.
async fn off_the_worker<T, W>(f: W) -> T
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(out) => out,
        Err(e) if e.is_panic() => panic::resume_unwind(e.into_panic()),
        Err(e) => panic!("the blocking pool stopped under a statement: {e}"),
    }
}

/// Waits for the first byte of the next frame, at most `idle`: as the
/// thread server's `wait_for_frame`. Only this wait counts as idle. It
/// wakes to log the open transaction's age once that passes the warning
/// limit. The shutdown is looked at before anything already sent: once a
/// connection is to close, a statement sent after its last answer is not
/// run.
async fn wait_for_frame<F: Fs>(
    shared: &Shared<F>,
    conn: &mut Conn,
    idle: Option<Duration>,
    open: &mut Option<Open>,
    peer: SocketAddr,
    in_transaction: bool,
) -> io::Result<Wait> {
    let deadline = idle.and_then(deadline_after);
    loop {
        if shared.shutting_down(in_transaction) {
            return Ok(Wait::ShuttingDown);
        }
        let warn_at = match (&*open, shared.long_transaction) {
            (Some(o), Some(after)) if !o.warned => Some(o.since + after),
            _ => None,
        };
        let wake = earliest(deadline, warn_at);
        tokio::select! {
            biased;
            () = closing(shared, in_transaction, Duration::ZERO) => {
                return Ok(Wait::ShuttingDown);
            }
            () = sleep_until(wake) => {
                warn_if_old(shared, open, peer);
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return Ok(Wait::Idle);
                }
            }
            // `fill_buf` takes no byte, so the branches above losing it
            // loses nothing.
            filled = conn.fill_buf() => {
                return match filled {
                    Ok([]) => Ok(Wait::Closed),
                    Ok(_) => Ok(Wait::Ready),
                    Err(e) => Err(e),
                };
            }
        }
    }
}

/// Reads a frame whose first byte is here, as the protocol's `read_frame`
/// does, each read waiting at most `idle`. Once the connection is to
/// close, a frame already on its way gets one more [`TICK`], and then the
/// read gives up with `stopped` set (review S1).
async fn read_frame<F: Fs>(
    shared: &Shared<F>,
    conn: &mut Conn,
    idle: Option<Duration>,
    in_transaction: bool,
    stopped: &mut bool,
) -> Result<Option<Frame>, FrameError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match read_some(
            shared,
            conn,
            &mut header[got..],
            idle,
            in_transaction,
            stopped,
        )
        .await
        {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let want = data_len(header)?;
    let mut command = [0u8; 1];
    match read_some(shared, conn, &mut command, idle, in_transaction, stopped).await {
        Ok(0) => return Err(FrameError::Truncated),
        Ok(_) => {}
        Err(e) => return Err(FrameError::Io(e)),
    }
    // The length is only a claim: memory grows with the bytes that really
    // arrive, at most FIRST_READ ahead of them (review S2).
    let mut payload = Vec::with_capacity(want.min(FIRST_READ));
    while payload.len() < want {
        let start = payload.len();
        payload.resize(start + (want - start).min(FIRST_READ), 0);
        match read_some(
            shared,
            conn,
            &mut payload[start..],
            idle,
            in_transaction,
            stopped,
        )
        .await
        {
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => payload.truncate(start + n),
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(Some(Frame {
        command: command[0],
        payload,
    }))
}

/// One read of at most `buf.len()` bytes, waiting at most `idle`, and
/// giving up a [`TICK`] after the connection is to close, with `stopped`
/// set. `read` takes bytes only when it finishes, so losing to a timer
/// loses none.
async fn read_some<F: Fs>(
    shared: &Shared<F>,
    conn: &mut Conn,
    buf: &mut [u8],
    idle: Option<Duration>,
    in_transaction: bool,
    stopped: &mut bool,
) -> io::Result<usize> {
    let idle_until = idle.and_then(deadline_after);
    tokio::select! {
        biased;
        () = closing(shared, in_transaction, TICK) => {
            *stopped = true;
            Err(io::Error::new(io::ErrorKind::TimedOut, SHUTTING_DOWN_MESSAGE))
        }
        () = sleep_until(idle_until) => Err(io::ErrorKind::TimedOut.into()),
        read = conn.read(buf) => read,
    }
}

/// Finishes `after` past the moment this connection is to close once the
/// shutdown has started: at once outside a transaction, at the end of the
/// grace inside one. Never, until the shutdown starts.
async fn closing<F: Fs>(shared: &Shared<F>, in_transaction: bool, after: Duration) {
    let mut signal = shared.stop.signal.subscribe();
    let started = signal.wait_for(|on| *on).await.is_ok();
    if !started {
        // The handle is gone with the server: nothing will start it.
        return std::future::pending().await;
    }
    sleep_until(shared.closes_at(in_transaction).map(|at| at + after)).await;
}

/// Sleeps until `at`, or forever.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending().await,
    }
}

/// Writes `frame`, making progress within `limit` as [`Progress`] counts
/// it: the thread server's `write_within`, awaiting where it waits
/// (design 0035 Q2 M1). It writes without waiting, with the same system
/// call, and when the system takes nothing it waits for room or a
/// [`TICK`], whichever comes first, and tries again: what the system calls
/// room (half the buffer free on Linux) only wakes it early. The slices
/// are the ones the thread server writes.
///
/// It writes on the socket itself, not through tokio's `try_write`, which
/// does not try at all until the system has said there is room: the tick
/// would then try nothing.
async fn write(conn: &mut Conn, frame: &EncodedFrame, limit: Option<Duration>) -> io::Result<()> {
    let socket = conn.get_ref();
    let mut sent = Sending::new(frame);
    let mut clock = Progress::new(limit, frame.len(), Instant::now());
    while let Some(slices) = sent.next_slices() {
        match send_now(socket.as_raw_fd(), &slices) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                sent.advance(n);
                clock.wrote(n, Instant::now());
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let now = Instant::now();
                if clock.expired(now) {
                    return Err(clock.error());
                }
                // Tell tokio the system took nothing, so `writable` waits
                // for it to say there is room again.
                let _ = socket.try_io(Interest::WRITABLE, || {
                    Err::<(), _>(io::ErrorKind::WouldBlock.into())
                });
                if let Ok(Err(e)) = tokio::time::timeout(clock.wait(now), socket.writable()).await {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Sends an `ERROR`. After a code that [`closes`] the connection, it waits
/// for the client to read it and says to close.
async fn send_error(
    conn: &mut Conn,
    code: u8,
    message: String,
    limit: Option<Duration>,
) -> io::Result<Next> {
    write(conn, &error_encoded(code, message), limit).await?;
    if closes(code) {
        linger(conn).await;
        Ok(Next::Close)
    } else {
        Ok(Next::GoOn)
    }
}

/// Sends a response, or [`code::RESULT_TOO_LARGE`] if it cannot be sent as
/// a frame.
async fn send(conn: &mut Conn, response: &Response, limit: Option<Duration>) -> io::Result<()> {
    send_encoded(conn, encode(response), limit).await
}

/// Writes an encoded response, or, if it could not be encoded, 0x44.
async fn send_encoded(
    conn: &mut Conn,
    encoded: Encoded,
    limit: Option<Duration>,
) -> io::Result<()> {
    match encoded {
        Ok(frame) => write(conn, &frame, limit).await,
        Err(e) => send_error(conn, code::RESULT_TOO_LARGE, e.message, limit)
            .await
            .map(|_| ()),
    }
}

/// Stops writing and reads what the client still sends, for up to
/// [`LINGER`], so the close does not reset the connection and throw away
/// the error it was just sent.
async fn linger(conn: &mut Conn) {
    let _ = conn.get_mut().shutdown().await;
    let deadline = tokio::time::Instant::now() + LINGER;
    let mut sink = [0u8; 4096];
    while let Ok(Ok(n)) = tokio::time::timeout_at(deadline, conn.read(&mut sink)).await {
        if n == 0 {
            break;
        }
    }
}

/// What to do after a frame could not be read.
async fn frame_failed(conn: &mut Conn, e: FrameError, limit: Option<Duration>) -> io::Result<()> {
    match e {
        FrameError::Empty => send_error(conn, code::MALFORMED, e.to_string(), limit)
            .await
            .map(|_| ()),
        FrameError::TooLarge(_) => send_error(conn, code::FRAME_TOO_LARGE, e.to_string(), limit)
            .await
            .map(|_| ()),
        // The client left, mid-frame or with an error: nobody to tell.
        FrameError::Truncated => Ok(()),
        FrameError::Io(e) => Err(e),
    }
}

/// Tells a client that did not finish its HELLO within `limit` so, with
/// `0x42`, and closes (design 0032 Q2).
async fn no_hello(conn: &mut Conn, limit: Duration, peer: SocketAddr) -> io::Result<()> {
    send_error(
        conn,
        code::HANDSHAKE,
        no_hello_message(limit, peer),
        Some(LINGER),
    )
    .await
    .map(|_| ())
}

/// The connection idled past its limit: rolls back what it held, tells it
/// so, and closes.
async fn idled<F: Fs>(
    conn: &mut Conn,
    session: OwnedSession<F>,
    idle: Option<Duration>,
    peer: SocketAddr,
) -> io::Result<()> {
    let (code, message) = idle_error(session, idle, peer);
    // Whatever half-frame was read is dropped with the connection.
    send_error(conn, code, message, Some(LINGER))
        .await
        .map(|_| ())
}

/// The server is shutting down: rolls back what the connection held, tells
/// it so with `0x49`, and closes (design 0028 Q3, Q6).
async fn shut<F: Fs>(
    shared: &Shared<F>,
    conn: &mut Conn,
    session: Option<OwnedSession<F>>,
) -> io::Result<()> {
    shut_session(shared, session);
    let message = SHUTTING_DOWN_MESSAGE.into();
    send_error(conn, code::SHUTTING_DOWN, message, Some(LINGER))
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream as StdStream;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::protocol::{code, read_frame, write_frame, Request, Response, VERSION};
    use crate::server::tests::{shared_for, PANIC};
    use crate::server::Slot;

    use super::{tuning_from, Qos, Tuning};

    /// A refused client that the server cannot linger on, and that keeps
    /// sending, does not hold the worker: the server reads off at most
    /// `MAX_DRAIN` bytes, as the thread server does (issue #117 N1).
    #[test]
    fn reading_off_a_refused_client_stops_after_max_drain() {
        // A client that always has more to send, cut at 1 MiB so the test
        // ends even when the reading does not.
        let endless = 1024 * 1024;
        let mut taken = 0;
        super::read_off(|sink| {
            if taken >= endless {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            taken += sink.len();
            Ok(sink.len())
        });
        let bound = crate::server::MAX_DRAIN + 4096;
        assert!(taken <= bound, "read {taken} bytes, over {bound}");
    }

    /// A statement that reads many rows, so runs off the worker, and that
    /// panics there in a test build.
    pub(super) const PANIC_OFF_THE_WORKER: &str = "SELECT id FROM t WHERE id >= 0";

    /// The async twin of the thread server's test (review P1 of PR #91):
    /// a panic while a task serves a statement reaches the client as 0x7F,
    /// and the session dropped with the task rolls its transaction back.
    #[test]
    fn a_panic_inside_a_transaction_sends_0x7f_and_rolls_the_transaction_back() {
        a_panic_sends_0x7f_and_rolls_back(PANIC);
    }

    /// The same when the statement panics off the worker, on a thread of
    /// the blocking pool (issue #108): the session went there with it, and
    /// is dropped there, which rolls its transaction back.
    #[test]
    fn a_panic_off_the_worker_sends_0x7f_and_rolls_the_transaction_back() {
        a_panic_sends_0x7f_and_rolls_back(PANIC_OFF_THE_WORKER);
    }

    /// Sends `statement`, which panics, inside a transaction, and checks
    /// that the client gets 0x7F and the transaction is rolled back.
    fn a_panic_sends_0x7f_and_rolls_back(statement: &str) {
        let shared = shared_for(1);
        oakdb_sql::execute(&shared.db, "CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
        let runtime = super::runtime(Some(1), Tuning::default()).unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let mut client = StdStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let serving = {
            let shared = Arc::clone(&shared);
            runtime.spawn(async move {
                let (stream, peer) = listener.accept().await.unwrap();
                let slot = Slot::take(&shared).expect("a seat is free");
                super::connection(slot, stream, peer).await;
            })
        };

        let mut ask = |request: Request| {
            write_frame(&mut client, &request.encode()).unwrap();
            Response::decode(read_frame(&mut client).unwrap().unwrap()).unwrap()
        };
        ask(Request::Hello { version: VERSION });
        assert_eq!(ask(Request::Query("BEGIN".into())), Response::Done);
        assert_eq!(
            ask(Request::Query("INSERT INTO t VALUES (1)".into())),
            Response::Affected(1)
        );
        assert_eq!(shared.db.stats().open_transactions, 1);
        match ask(Request::Query(statement.into())) {
            Response::Error { code, .. } => assert_eq!(code, code::INTERNAL),
            other => panic!("expected ERROR, got {other:?}"),
        }
        drop(client);
        runtime.block_on(serving).unwrap();

        // The session was dropped: with the task, or on the pool's thread.
        assert_eq!(shared.db.stats().open_transactions, 0);
        assert_eq!(shared.active.load(std::sync::atomic::Ordering::Acquire), 0);
        let out = oakdb_sql::execute(&shared.db, "SELECT id FROM t").unwrap();
        assert_eq!(
            out,
            oakdb_sql::Output::Rows {
                columns: vec!["id".into()],
                rows: vec![]
            }
        );
    }

    // ---- hidden tokio knobs for an experiment (issue #95, design 0037 Q5) ----

    /// Reads the knobs from `pairs` as if they were the environment.
    fn knobs(pairs: &[(&str, &str)]) -> Result<Tuning, String> {
        tuning_from(|name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_string())
        })
    }

    /// No knob set: tokio is built as it always was.
    #[test]
    fn no_knob_set_leaves_the_runtime_as_it_was() {
        assert_eq!(knobs(&[]), Ok(Tuning::default()));
        assert!(Tuning::default().is_default());
        assert_eq!(Tuning::default().describe(), None);
    }

    /// Each knob is read from its own variable, and said in the log line.
    #[test]
    fn each_knob_is_read_from_its_variable() {
        let tuning = knobs(&[
            ("OAKDB_TOKIO_EVENT_INTERVAL", "7"),
            ("OAKDB_TOKIO_GLOBAL_QUEUE_INTERVAL", "61"),
            ("OAKDB_TOKIO_QOS", "user-interactive"),
            ("OAKDB_TOKIO_TRACE", "1"),
        ])
        .unwrap();
        assert_eq!(
            tuning,
            Tuning {
                event_interval: Some(7),
                global_queue_interval: Some(61),
                qos: Some(Qos::UserInteractive),
                trace: true,
            }
        );
        let line = tuning.describe().unwrap();
        assert!(
            line.contains("event_interval=7")
                && line.contains("global_queue_interval=61")
                && line.contains("qos=user-interactive")
                && line.contains("trace=1"),
            "{line}"
        );
        for (name, qos) in [
            ("user-initiated", Qos::UserInitiated),
            ("utility", Qos::Utility),
            ("background", Qos::Background),
        ] {
            assert_eq!(knobs(&[("OAKDB_TOKIO_QOS", name)]).unwrap().qos, Some(qos));
        }
    }

    /// A value tokio would panic on, or that is not a number, is an error
    /// that names the variable and the value.
    #[test]
    fn a_bad_value_is_an_error_naming_the_variable() {
        for (var, bad) in [
            ("OAKDB_TOKIO_EVENT_INTERVAL", "0"),
            ("OAKDB_TOKIO_EVENT_INTERVAL", "-1"),
            ("OAKDB_TOKIO_EVENT_INTERVAL", ""),
            ("OAKDB_TOKIO_GLOBAL_QUEUE_INTERVAL", "0"),
            ("OAKDB_TOKIO_GLOBAL_QUEUE_INTERVAL", "seven"),
            ("OAKDB_TOKIO_QOS", "fast"),
            ("OAKDB_TOKIO_TRACE", "yes"),
        ] {
            let err = knobs(&[(var, bad)]).unwrap_err();
            assert!(
                err.contains(var) && err.contains(&format!("{bad:?}")),
                "{err}"
            );
        }
    }

    /// The runtime takes the interval knobs: tokio panics on 0, so a
    /// runtime built with small values that still serves shows they got
    /// through without breaking it.
    #[test]
    fn a_runtime_with_the_interval_knobs_runs_tasks() {
        let runtime = super::runtime(
            Some(2),
            Tuning {
                event_interval: Some(1),
                global_queue_interval: Some(1),
                qos: None,
                trace: false,
            },
        )
        .unwrap();
        let sum = runtime.block_on(async {
            let tasks: Vec<_> = (0..64u64).map(|i| tokio::spawn(async move { i })).collect();
            let mut sum = 0;
            for task in tasks {
                sum += task.await.unwrap();
            }
            sum
        });
        assert_eq!(sum, 64 * 63 / 2);
    }

    /// On macOS the QoS knob reaches every worker thread; without it the
    /// workers keep the class they would have had.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_qos_knob_reaches_the_worker_threads() {
        fn worker_classes(tuning: Tuning) -> Vec<u32> {
            let runtime = super::runtime(Some(2), tuning).unwrap();
            runtime.block_on(async {
                let tasks: Vec<_> = (0..16)
                    .map(|_| tokio::spawn(async { super::qos_class_of_this_thread() }))
                    .collect();
                let mut classes = Vec::new();
                for task in tasks {
                    classes.push(task.await.unwrap());
                }
                classes
            })
        }
        let interactive = libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32;
        let with = worker_classes(Tuning {
            qos: Some(Qos::UserInteractive),
            ..Tuning::default()
        });
        assert!(with.iter().all(|&c| c == interactive), "{with:?}");
        let without = worker_classes(Tuning::default());
        assert!(without.iter().all(|&c| c != interactive), "{without:?}");
    }
}
