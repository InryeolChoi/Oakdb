//! The load generator of the network benchmark (issue #39, design 0029):
//! one run against a server already listening, printed as one line of
//! `name=value` fields.
//!
//! ```text
//! cargo run --release -p oakdb-bench --bin net_load -- --port <n> \
//!     [--workload n1..n5] [--clients 1] [--mode closed|open|connect|idle] \
//!     [--rate <req/s>] [--hold <s>] [--warmup 1] [--window 5] \
//!     [--preload 10000] [--hot 16] [--extra 0] [--seed 1] \
//!     [--driver threads|async] [--workers <n>] [--idle-in-transaction 0] \
//!     [--big 0]
//! ```
//!
//! `--preload` and `--hot` must be what the server put in. `--driver async`
//! runs the clients as tasks on `--workers` threads (one per core if left
//! out), for more clients than a process can have threads (issue #66): the
//! closed loop and idle clients only. `--big` adds that many clients that
//! read the whole table over and over, counted apart (W4, issue #96).

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use oakdb_bench::net::{run_load, Driver, LoadConfig, Mode, NetWorkload};

fn parse() -> Result<LoadConfig, String> {
    let mut port = None;
    let mut workload = NetWorkload::N1;
    let mut clients = 1;
    let (mut mode, mut rate, mut hold) = ("closed".to_owned(), None, 5.0);
    let (mut driver, mut workers) = ("threads".to_owned(), None);
    let mut rest: Vec<(String, String)> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--port" => port = Some(value.parse::<u16>().map_err(|e| e.to_string())?),
            "--workload" => workload = value.parse()?,
            "--clients" => clients = value.parse().map_err(|e| format!("{value}: {e}"))?,
            "--mode" => mode = value,
            "--rate" => rate = Some(value.parse::<f64>().map_err(|e| e.to_string())?),
            "--hold" => hold = value.parse::<f64>().map_err(|e| e.to_string())?,
            "--driver" => driver = value,
            "--workers" => match value.parse::<usize>() {
                Ok(n) if n >= 1 => workers = Some(n),
                _ => return Err(format!("--workers {value}: at least 1")),
            },
            _ => rest.push((flag, value)),
        }
    }
    let addr: SocketAddr = ([127, 0, 0, 1], port.ok_or("--port is needed")?).into();
    let mut config = LoadConfig::new(addr, workload, clients);
    config.mode = match (mode.as_str(), rate) {
        ("closed", None) => Mode::Closed,
        ("open", Some(rate)) if rate > 0.0 => Mode::Open { rate },
        ("connect", None) => Mode::Connect,
        ("idle", None) => Mode::Idle {
            hold: Duration::from_secs_f64(hold),
        },
        (m, r) => return Err(format!("--mode {m} with --rate {r:?}")),
    };
    config.driver = match (driver.as_str(), workers) {
        ("threads", None) => Driver::Threads,
        ("async", workers) => Driver::Async { workers },
        (d, w) => return Err(format!("--driver {d} with --workers {w:?}")),
    };
    let secs = |v: &str| {
        v.parse::<f64>()
            .map(Duration::from_secs_f64)
            .map_err(|e| format!("{v}: {e}"))
    };
    let count = |v: &str| v.parse::<usize>().map_err(|e| format!("{v}: {e}"));
    for (flag, value) in rest {
        match flag.as_str() {
            "--warmup" => config.warmup = secs(&value)?,
            "--window" => config.window = secs(&value)?,
            "--preload" => config.preload = count(&value)?,
            "--hot" => config.hot = count(&value)?,
            "--extra" => config.extra_clients = count(&value)?,
            "--idle-in-transaction" => config.idle_in_transaction = count(&value)?,
            "--big" => config.big_readers = count(&value)?,
            "--seed" => config.seed = value.parse().map_err(|e| format!("{value}: {e}"))?,
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    if let Driver::Async { .. } = config.driver {
        if !matches!(config.mode, Mode::Closed | Mode::Idle { .. }) || config.extra_clients > 0 {
            return Err(
                "--driver async runs the closed loop and idle clients, without --extra".into(),
            );
        }
    }
    Ok(config)
}

fn main() -> ExitCode {
    match parse() {
        Ok(config) => {
            println!("{}", run_load(&config).line());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("net_load: {e}");
            ExitCode::from(2)
        }
    }
}
