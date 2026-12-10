//! What the group commit tests share (issue #28, design 0021): opening on
//! a `SimFs`, queueing commits behind a held sync, and judging what a
//! power cut left. Used by `group_commit.rs` and by `bench_knobs.rs`, the
//! tests that need the `bench-knobs` feature (issue #30, PR #83 review S2).

#![allow(dead_code)] // Each test file uses part of it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::sim::{HeldSyncs, SimFs};
use oakdb::fs::{Fs, FsFile};
use oakdb::{Db, Error, Stats, Txn, WAL_FILE};

/// How long a test waits for something that must happen before failing.
pub const WAIT: Duration = Duration::from_secs(10);

pub type Model = BTreeMap<Vec<u8>, Vec<u8>>;

pub fn open(fs: &SimFs) -> Db<SimFs> {
    Db::open_with(fs.clone(), "/oak").unwrap()
}

pub fn put<F: Fs>(db: &Db<F>, key: &[u8], value: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, value).unwrap();
    txn.commit().unwrap();
}

pub fn get<F: Fs>(db: &Db<F>, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

pub fn all<F: Fs>(db: &Db<F>) -> Model {
    db.begin().scan::<&[u8]>(..).map(Result::unwrap).collect()
}

/// What the WAL holds now, synced or not.
pub fn wal_bytes(fs: &SimFs) -> Vec<u8> {
    let file = fs.open(&Path::new("/oak").join(WAL_FILE)).unwrap();
    let mut bytes = vec![0; usize::try_from(file.size().unwrap()).unwrap()];
    file.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Waits until `n` requests in all have reached the commit thread's queue.
pub fn wait_received<F: Fs>(db: &Db<F>, n: u64) {
    let deadline = Instant::now() + WAIT;
    while db.stats().received < n {
        assert!(
            Instant::now() < deadline,
            "{n} requests never reached the commit thread: {:?}",
            db.stats()
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// Commits `txn` on its own thread of `s`, and returns once its request
/// waits at the commit thread.
pub fn send<'scope, 'db: 'scope>(
    s: &'scope thread::Scope<'scope, '_>,
    db: &'db Db<SimFs>,
    txn: Txn<'db, SimFs>,
) -> thread::ScopedJoinHandle<'scope, Result<(), Error>> {
    let before = db.stats().received;
    let handle = s.spawn(move || txn.commit());
    wait_received(db, before + 1);
    handle
}

/// A transaction that puts each of `keys` to `value`.
pub fn writing<'db>(db: &'db Db<SimFs>, keys: &[Vec<u8>], value: &[u8]) -> Txn<'db, SimFs> {
    let mut txn = db.begin();
    for key in keys {
        txn.put(key, value).unwrap();
    }
    txn
}

/// Starts a commit of `key` = `value` and waits until it is held in its
/// sync: the commit the next ones queue up behind.
pub fn hold_first<'scope, 'db: 'scope>(
    s: &'scope thread::Scope<'scope, '_>,
    db: &'db Db<SimFs>,
    held: &HeldSyncs,
    key: &[u8],
    value: &[u8],
) -> thread::ScopedJoinHandle<'scope, Result<(), Error>> {
    let txn = writing(db, &[key.to_vec()], value);
    let handle = s.spawn(move || txn.commit());
    held.wait_for_sync();
    handle
}

pub fn delta(after: Stats, before: Stats) -> (u64, u64, u64, u64) {
    (
        after.commits - before.commits,
        after.batches - before.batches,
        after.wal_syncs - before.wal_syncs,
        after.conflicts - before.conflicts,
    )
}

/// A commit a test tried: its keys, the value it put under each, and how
/// it went.
pub struct Tried {
    pub keys: Vec<Vec<u8>>,
    pub value: Vec<u8>,
    pub result: Result<(), Error>,
}

/// Judges what opening after a power cut found, `got`, against `base`,
/// what was there before, and the commits tried since: acknowledged
/// commits always survive; a commit in doubt is all there or not at all;
/// a refused one is not there; nothing else is.
pub fn judge(got: &Model, base: &Model, tried: &[Tried]) -> Result<(), String> {
    let mut known: BTreeSet<&[u8]> = base.keys().map(Vec::as_slice).collect();
    for t in tried {
        known.extend(t.keys.iter().map(Vec::as_slice));
        let there = t
            .keys
            .iter()
            .filter(|key| got.get(*key) == Some(&t.value))
            .count();
        let whole = there == t.keys.len();
        match &t.result {
            Ok(()) if !whole => return Err(format!("acknowledged {:?} lost", t.keys)),
            Err(Error::OutcomeUnknown(_)) if there != 0 && !whole => {
                return Err(format!("half of {:?} landed", t.keys))
            }
            Err(Error::OutcomeUnknown(_)) | Ok(()) => {}
            Err(_) if there != 0 => return Err(format!("refused {:?} landed", t.keys)),
            Err(_) => {}
        }
    }
    for (key, value) in base {
        let rewritten = tried
            .iter()
            .any(|t| t.keys.contains(key) && got.get(key) == Some(&t.value));
        if got.get(key) != Some(value) && !rewritten {
            return Err(format!("{key:?} from before was lost"));
        }
    }
    match got.keys().find(|key| !known.contains(key.as_slice())) {
        Some(key) => Err(format!("{key:?} was never written")),
        None => Ok(()),
    }
}

/// Keys `n` of a commit: three, so "all or nothing" means something.
pub fn keys_of(t: u8, i: u8) -> Vec<Vec<u8>> {
    (0..3u8).map(|j| vec![b'k', t, i, j]).collect()
}

/// A small deterministic random number generator for the power-cut runs.
pub struct Rng(pub u64);

impl Rng {
    pub fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Four threads commit while the power is cut at a random op, for 24 seeds;
/// opening again must find every acknowledged commit, each commit whole or
/// not at all. The databases come from `open`.
pub fn power_cuts_among_threads(open: impl Fn(&SimFs) -> Db<SimFs>) {
    // The threads' order is up to the scheduler, so which commits share a
    // batch is too; the judge does not depend on it.
    let mut rng = Rng(28);
    for seed in 0..24u64 {
        let fs = SimFs::new();
        let db = open(&fs);
        put(&db, b"before", b"0");
        let base = all(&db);
        fs.fail_after(4 + rng.below(80));
        let tried: Vec<Vec<Tried>> = thread::scope(|s| {
            let threads: Vec<_> = (0..4u8)
                .map(|t| {
                    let db = &db;
                    s.spawn(move || {
                        (0..12u8)
                            .map(|i| {
                                let keys = keys_of(t, i);
                                let value = vec![b'v', t, i];
                                let mut txn = db.begin();
                                let result = keys
                                    .iter()
                                    .try_for_each(|key| txn.put(key, &value))
                                    .and_then(|()| txn.commit());
                                Tried {
                                    keys,
                                    value,
                                    result,
                                }
                            })
                            .collect()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for thread in &tried {
            let first_error = thread.iter().position(|t| t.result.is_err());
            if let Some(at) = first_error {
                assert!(
                    thread[at..].iter().all(|t| t.result.is_err()),
                    "seed {seed}: Ok after the engine stopped"
                );
            }
        }
        drop(db);
        fs.crash(seed);
        let db = open(&fs);
        let tried: Vec<Tried> = tried.into_iter().flatten().collect();
        if let Err(e) = judge(&all(&db), &base, &tried) {
            panic!("seed {seed}: {e}");
        }
    }
}
