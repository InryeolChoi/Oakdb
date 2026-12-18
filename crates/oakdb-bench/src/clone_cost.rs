//! What copying the tree costs a batch as the database grows, against
//! what the batch's sync costs (issue #120, ADR 0011 condition 2: "a write
//! benchmark's tree copy a batch is more than half its sync").
//!
//! [`fill`] grows a database to a size with random keys; [`round`] opens it
//! again (timed: ADR 0011 condition 3) and runs W1 of benchmark 0010 on it
//! for a window, reading the commit thread's own timing of each copy it
//! made ([`Db::tree_copies`]) and of each WAL write and sync
//! ([`Stats::wal_write_nanos`]). It also times one copy of the tree on its
//! own ([`Db::time_tree_copy`]), with the time to let it go.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oakdb::{Db, Error, Result, Stats, TreeCopies};

use crate::{measure, outcome, Config, Ended, Rng, System, Workload};

/// A database [`fill`] made.
#[derive(Debug, Clone)]
pub struct Filled {
    /// Its directory.
    pub path: PathBuf,
    /// Rows put in.
    pub rows: u64,
    /// Pages of its file, the two meta pages included.
    pub pages: u64,
    /// How long filling took.
    pub took: Duration,
}

/// How many rows one commit of [`fill`] puts in.
const FILL_COMMIT: usize = 2000;

/// Makes a database in a new directory under `dir` and puts in rows of
/// random 16-byte keys and `value_len`-byte values, `FILL_COMMIT` a commit,
/// until its file holds at least `bytes`. Closes it, so it is checkpointed.
pub fn fill(dir: &Path, bytes: u64, value_len: usize, seed: u64) -> Result<Filled> {
    let path = dir.join(format!("clone-cost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let started = Instant::now();
    let db = Db::open(&path)?;
    let mut rng = Rng(seed);
    let value = vec![b'f'; value_len];
    let mut rows = 0;
    while db.page_count() * 4096 < bytes {
        let mut txn = db.begin();
        for _ in 0..FILL_COMMIT {
            txn.put(&rng.key(), &value)?;
        }
        txn.commit()?;
        rows += FILL_COMMIT as u64;
    }
    let pages = db.page_count();
    db.close()?;
    Ok(Filled {
        path,
        rows,
        pages,
        took: started.elapsed(),
    })
}

/// What one [`round`] measured.
#[derive(Debug, Clone)]
pub struct Probe {
    /// Pages of the file when the round began.
    pub pages: u64,
    /// How long opening the database took: reading every page.
    pub open: Duration,
    /// Batches the commit thread wrote in the window.
    pub batches: u64,
    /// Trees it copied in the window.
    pub clones: u64,
    /// Nanoseconds those copies took.
    pub clone_nanos: u64,
    /// Nanoseconds it spent writing and syncing the WAL in the window.
    pub wal_write_nanos: u64,
    /// Commits answered in the window.
    pub commits: u64,
    /// The window.
    pub window: Duration,
    /// The 99th percentile of a commit's time, in microseconds.
    pub p99_us: f64,
    /// Pages of the tree [`Db::time_tree_copy`] copied.
    pub probe_pages: u64,
    /// The fastest of five copies of the tree on their own.
    pub probe_clone: Duration,
    /// The fastest of five times to let such a copy go.
    pub probe_drop: Duration,
}

impl Probe {
    /// Microseconds a copy took, on the commit thread.
    pub fn clone_us_per_batch(&self) -> f64 {
        self.clone_nanos as f64 / 1e3 / self.clones.max(1) as f64
    }

    /// Microseconds a batch's WAL write and sync took.
    pub fn sync_us_per_batch(&self) -> f64 {
        self.wal_write_nanos as f64 / 1e3 / self.batches.max(1) as f64
    }

    /// The copy over the sync, per batch: ADR 0011 condition 2 is met
    /// above 0.5.
    pub fn ratio(&self) -> f64 {
        self.clone_us_per_batch() / self.sync_us_per_batch().max(f64::MIN_POSITIVE)
    }

    /// One line of `name=value` fields.
    pub fn line(&self) -> String {
        format!(
            "pages={} db_mib={:.1} open_ms={:.1} batches={} clones={} clone_us_per_batch={:.1} \
             sync_us_per_batch={:.1} ratio={:.3} commits={} per_second={:.1} p99_us={:.1} \
             probe_pages={} probe_clone_us={:.1} probe_drop_us={:.1}",
            self.pages,
            (self.pages * 4096) as f64 / (1024.0 * 1024.0),
            self.open.as_secs_f64() * 1e3,
            self.batches,
            self.clones,
            self.clone_us_per_batch(),
            self.sync_us_per_batch(),
            self.ratio(),
            self.commits,
            self.commits as f64 / self.window.as_secs_f64().max(f64::MIN_POSITIVE),
            self.p99_us,
            self.probe_pages,
            self.probe_clone.as_secs_f64() * 1e6,
            self.probe_drop.as_secs_f64() * 1e6,
        )
    }
}

/// Opens the database at `path`, times five copies of its tree, then runs
/// W1 from `threads` threads for `warmup` and `window` and reads what the
/// commit thread timed in the window. Closes it after.
pub fn round(
    path: &Path,
    threads: usize,
    warmup: Duration,
    window: Duration,
    seed: u64,
) -> Result<Probe> {
    let started = Instant::now();
    let db = Db::open(path)?;
    let open = started.elapsed();
    let pages = db.page_count();
    let copies: Vec<_> = (0..5).map(|_| db.time_tree_copy()).collect();
    let probe_clone = copies.iter().map(|c| c.clone).min().unwrap_or_default();
    let probe_drop = copies.iter().map(|c| c.drop).min().unwrap_or_default();
    let config = Config {
        system: System::Oak,
        workload: Workload::Distinct,
        threads,
        warmup,
        window,
        preload: 0,
        seed,
        // The engine's own cap (MAX_BATCH): benchmark 0020 was measured
        // when it was 128; it is 512 since #136.
        max_batch: None,
    };
    let value = vec![b'v'; Workload::Distinct.value_len()];
    let transaction = |_t: usize, rng: &mut Rng| {
        let key = rng.key();
        let mut retries = 0;
        loop {
            let mut txn = db.begin();
            txn.put(&key, &value).expect("put");
            match txn.commit() {
                Ok(()) => return Ended::Committed { retries },
                Err(Error::Conflict { .. }) => retries += 1,
                Err(e) => panic!("commit failed: {e}"),
            }
        }
    };
    // The copies are read with the stats, at both ends of the window.
    let ends: Mutex<Vec<(Stats, TreeCopies)>> = Mutex::new(Vec::with_capacity(2));
    let (counted, stats) = measure(&config, transaction, || {
        let both = (db.stats(), db.tree_copies());
        ends.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(both);
        Some(both.0)
    });
    let out = outcome(&config, counted, stats);
    let engine = out.engine.expect("Oakdb counts its batches");
    let ends = ends.into_inner().unwrap_or_else(PoisonError::into_inner);
    let (clones, clone_nanos) = match ends.as_slice() {
        [(_, before), (_, after)] => (
            after.clones - before.clones,
            after.clone_nanos - before.clone_nanos,
        ),
        _ => (0, 0),
    };
    db.close()?;
    Ok(Probe {
        pages,
        open,
        batches: engine.batches,
        clones,
        clone_nanos,
        wal_write_nanos: engine.wal_write_nanos,
        commits: out.commits,
        window,
        p99_us: out.p99_us,
        probe_pages: copies.first().map_or(0, |c| c.pages),
        probe_clone,
        probe_drop,
    })
}
