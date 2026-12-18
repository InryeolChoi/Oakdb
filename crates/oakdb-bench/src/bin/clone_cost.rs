//! The tree copy a batch against its sync as the database grows (issue
//! #120, ADR 0011 condition 2), printed as one line of `name=value` fields
//! a round.
//!
//! ```text
//! cargo run --release -p oakdb-bench --bin clone_cost -- \
//!     <dir> <MiB> <threads,...> <rounds> [warmup s] [window s] [value bytes]
//! ```
//!
//! Fills a database of at least `MiB` under `<dir>` (random keys, 900-byte
//! values by default), then for each round opens it again, times copies of
//! its tree, and runs W1 from each count of `threads`, in an order
//! that flips every round, (0.5 s of warm-up, a 3 s
//! window by default). Removes the database at the end.

use std::path::PathBuf;
use std::time::Duration;

use oakdb_bench::clone_cost::{fill, round};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!(
            "usage: clone_cost <dir> <MiB> <threads,...> <rounds> [warmup s] [window s] [value bytes]"
        );
        std::process::exit(2);
    }
    let arg = |at: usize, default: &str| args.get(at).cloned().unwrap_or(default.into());
    let secs = |s: String| Duration::from_secs_f64(s.parse().expect("seconds"));
    let mib: u64 = args[1].parse().expect("MiB is a number");
    let mut threads: Vec<usize> = args[2]
        .split(',')
        .map(|t| t.parse().expect("threads is a list of numbers"))
        .collect();
    let rounds: u64 = args[3].parse().expect("rounds is a number");
    let warmup = secs(arg(4, "0.5"));
    let window = secs(arg(5, "3"));
    let value_len: usize = arg(6, "900").parse().expect("value bytes is a number");
    let filled = fill(&PathBuf::from(&args[0]), mib * 1024 * 1024, value_len, 1).expect("fill");
    println!(
        "filled rows={} pages={} fill_s={:.1}",
        filled.rows,
        filled.pages,
        filled.took.as_secs_f64()
    );
    for r in 0..rounds {
        for &t in &threads {
            let out = round(&filled.path, t, warmup, window, r + 1).expect("round");
            println!("round={r} threads={t} {}", out.line());
        }
        // Each thread count goes first in turn.
        threads.reverse();
    }
    std::fs::remove_dir_all(&filled.path).expect("remove the database");
}
