//! A server for the network benchmark (issue #39, design 0029 Q5): Oakdb's
//! own server, or SQLite behind the same protocol, on a fresh database with
//! the benchmark's rows put in.
//!
//! ```text
//! cargo run --release -p oakdb-bench --bin net_server -- \
//!     [--server threads|async] [--async-workers <n>] [--system oak|sqlite-s1|sqlite-s2] [--fs disk|nosync] [--port 0] \
//!     [--max-connections 512] [--preload 10000] [--hot 16] [--data <dir>]
//! ```
//!
//! It prints `port=<n>` once it listens. On stdin, `stats` prints a line
//! of the engine's counts and this process's CPU time, read while the
//! server runs (design 0029 F3: the monitor reads zeros once it stopped);
//! `stop`, the end of stdin, SIGINT or SIGTERM shut it down gracefully and
//! print `stopped ...`. Without `--data` the database goes in a fresh
//! directory under the system's temporary one, removed afterwards.

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use oakdb::fs::{Fs, StdFs};
use oakdb::{Db, Stats};
use oakdb_bench::net::{
    context_switches, cpu_us, involuntary_context_switches, preload_oak, SchedUsage,
};
use oakdb_bench::sqlite_server::{Setup, SqliteServer};
use oakdb_bench::NoSyncFs;
use oakdb_server::server::{Config, Io, Monitor, Server, ShutdownHandle};

struct Args {
    io: Io,
    async_workers: Option<usize>,
    system: String,
    fs: String,
    port: u16,
    max_connections: usize,
    preload: usize,
    hot: usize,
    data: Option<PathBuf>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        io: Io::Thread,
        async_workers: None,
        system: "oak".into(),
        fs: "disk".into(),
        port: 0,
        max_connections: oakdb_server::server::DEFAULT_MAX_CONNECTIONS,
        preload: 10_000,
        hot: 16,
        data: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        let number = |v: String| v.parse::<usize>().map_err(|e| format!("{v}: {e}"));
        match flag.as_str() {
            // How the server runs connections: one thread each, or tasks
            // on a few worker threads (issue #66, design 0030 Q5).
            "--server" => match value()?.as_str() {
                "threads" => a.io = Io::Thread,
                "async" => a.io = Io::Async,
                other => return Err(format!("unknown --server {other}")),
            },
            "--async-workers" => a.async_workers = Some(number(value()?)?),
            "--system" => a.system = value()?,
            "--fs" => a.fs = value()?,
            "--port" => a.port = number(value()?)? as u16,
            "--max-connections" => a.max_connections = number(value()?)?,
            "--preload" => a.preload = number(value()?)?,
            "--hot" => a.hot = number(value()?)?,
            "--data" => a.data = Some(PathBuf::from(value()?)),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    Ok(a)
}

/// What ended the wait: a command on stdin or a signal.
enum Command {
    Stats,
    Stop,
}

/// Lines from stdin, as commands; the end of stdin is `stop`.
fn commands() -> mpsc::Receiver<Command> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let command = match line.as_deref().map(str::trim) {
                Ok("stats") => Command::Stats,
                Ok("stop") | Err(_) => break,
                Ok(other) => {
                    eprintln!("net_server: unknown command {other:?}");
                    continue;
                }
            };
            if tx.send(command).is_err() {
                return;
            }
        }
        let _ = tx.send(Command::Stop);
    });
    rx
}

/// Waits for the next command, or for `handle` to be pulled by a signal.
fn next(rx: &mpsc::Receiver<Command>, handle: &ShutdownHandle) -> Command {
    loop {
        if handle.requested() {
            return Command::Stop;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(command) => return command,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Command::Stop,
        }
    }
}

fn stats_line(stats: &Stats, connections: usize) -> String {
    let sizes: Vec<String> = stats.batch_sizes.iter().map(u64::to_string).collect();
    format!(
        "stats commits={} conflicts={} batches={} wal_syncs={} largest_batch={} \
         batch_sizes={} connections={connections} server_cpu_us={} server_csw={} server_nivcsw={} {}",
        stats.commits,
        stats.conflicts,
        stats.batches,
        stats.wal_syncs,
        stats.largest_batch,
        sizes.join(";"),
        cpu_us(),
        context_switches(),
        involuntary_context_switches(),
        SchedUsage::fields(SchedUsage::now().as_ref(), "server"),
    )
}

fn serve_oak<F: Fs + 'static>(
    db: Db<F>,
    args: &Args,
    handle: ShutdownHandle,
    rx: &mpsc::Receiver<Command>,
) -> io::Result<bool> {
    preload_oak(&db, args.preload, args.hot);
    let config = Config::default().with(|c| {
        c.port = args.port;
        c.max_connections = args.max_connections;
        c.io = args.io;
        c.async_workers = args.async_workers;
    });
    let server = Server::bind_with(db, config, handle.clone())?;
    let monitor: Monitor<F> = server.monitor();
    println!("port={}", server.local_addr().port());
    let running = thread::spawn(move || server.run());
    while let Command::Stats = next(rx, &handle) {
        println!("{}", stats_line(&monitor.stats(), monitor.connections()));
    }
    handle.shutdown();
    let shutdown = running.join().expect("the server thread panicked");
    println!(
        "stopped clean={} connections={} rolled_back={} took_ms={}",
        shutdown.is_clean(),
        shutdown.connections,
        shutdown.rolled_back,
        shutdown.took.as_millis()
    );
    Ok(shutdown.is_clean())
}

fn serve_sqlite(
    args: &Args,
    setup: Setup,
    dir: &std::path::Path,
    handle: &ShutdownHandle,
    rx: &mpsc::Receiver<Command>,
) -> io::Result<bool> {
    let server = SqliteServer::bind_port(
        &dir.join("db.sqlite"),
        setup,
        args.preload,
        args.hot,
        args.port,
    )?;
    println!("port={}", server.local_addr().port());
    thread::spawn(move || server.run());
    while let Command::Stats = next(rx, handle) {
        println!("{}", stats_line(&Stats::default(), 0));
    }
    // SQLite commits each statement before it answers: nothing to wait for.
    println!("stopped clean=true connections=0 rolled_back=0 took_ms=0");
    Ok(true)
}

fn main() -> ExitCode {
    let args = match parse() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("net_server: {e}");
            return ExitCode::from(2);
        }
    };
    let handle = ShutdownHandle::new();
    // Before any other thread starts, so they all inherit the blocked mask.
    match oakdb_server::signal::Signals::block() {
        Ok(signals) => {
            signals
                .spawn(handle.clone())
                .expect("start the signal thread");
        }
        Err(e) => eprintln!("net_server: cannot block signals: {e}"),
    }
    let _ = oakdb_server::rlimit::raise_fd_limit(args.max_connections as u64 * 2 + 64);
    let (dir, made) = match &args.data {
        Some(dir) => (dir.clone(), false),
        None => (
            std::env::temp_dir().join(format!("oakdb-net-{}", std::process::id())),
            true,
        ),
    };
    std::fs::create_dir_all(&dir).expect("make the data directory");
    let rx = commands();
    let result = match (args.system.as_str(), args.fs.as_str()) {
        ("oak", "disk") => Db::open_with(StdFs, &dir)
            .map_err(io::Error::other)
            .and_then(|db| serve_oak(db, &args, handle, &rx)),
        ("oak", "nosync") => Db::open_with(NoSyncFs, &dir)
            .map_err(io::Error::other)
            .and_then(|db| serve_oak(db, &args, handle, &rx)),
        ("sqlite-s1", _) => serve_sqlite(&args, Setup::S1, &dir, &handle, &rx),
        ("sqlite-s2", _) => serve_sqlite(&args, Setup::S2, &dir, &handle, &rx),
        (system, fs) => Err(io::Error::other(format!(
            "unknown --system {system} --fs {fs}"
        ))),
    };
    if made {
        let _ = std::fs::remove_dir_all(&dir);
    }
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("net_server: {e}");
            ExitCode::from(1)
        }
    }
}
