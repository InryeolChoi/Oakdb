//! The power-cut experiment (issue #21), shared by the `crash_sim` example
//! and the regression tests in `tests/crash.rs`.
//!
//! One seed makes a [`Case`]: a random workload, the point where the power
//! goes, and the seed that decides what of the unsynced work survives.
//! [`run`] plays it on a simulated disk and [`judge`]s the reopened
//! database against the promise: every acknowledged commit is there, and
//! the commit the power cut short is there completely or not at all. It
//! uses only the engine's public API.
//!
//! [`run_with`] adds faults: old blocks past the end of a grown file, and
//! another database on the same disk whose blocks they can be. And
//! [`run_twice`] cuts the power twice, to see whether a commit the first
//! opening cut off comes back after the second (design 0039).

// Each user (the example, the tests) uses a different part.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use oakdb::fs::sim::{CrashReport, Grain, GrownBytes, SimFs, Stale, StaleFrom, TornSector};
use oakdb::Db;

/// Where the database lives on the simulated disk.
pub const DIR: &str = "/oak";

/// Where [`Faults::other_db`] puts another database on the same disk.
pub const OTHER_DIR: &str = "/other";

/// Keys are `0..KEYS`, stored as 4 big-endian bytes.
pub const KEYS: u32 = 200;

/// What the database holds: key number → value.
pub type Model = BTreeMap<u32, Vec<u8>>;

/// Every key and value the database was asked to hold, by a commit that
/// was acknowledged or cut short: anything else it holds came from
/// elsewhere.
pub type Written = BTreeSet<(u32, Vec<u8>)>;

/// The faults of the disk a run plays on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    pub torn_sector: TornSector,
    pub grown_bytes: GrownBytes,
    /// Before the database, another one at [`OTHER_DIR`] commits a
    /// workload of its own, checkpoints and reopens, so its blocks are
    /// on the disk as old blocks (design 0039 section 4-2).
    pub other_db: bool,
}

impl Faults {
    /// Old blocks from every source in units of `grain`, with another
    /// database on the disk (design 0039 Q4, Q5).
    pub fn stale(grain: Grain) -> Faults {
        Faults {
            grown_bytes: GrownBytes::Stale(Stale {
                grain,
                from: StaleFrom::Mixed,
            }),
            other_db: true,
            ..Faults::default()
        }
    }
}

/// One change inside a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Stores the value under the key, replacing any value it had.
    Put(u32, Vec<u8>),
    /// Removes the key, if it is there.
    Delete(u32),
}

/// Transactions to commit one after another, with a checkpoint after
/// some of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload {
    pub commits: Vec<Vec<Op>>,
    /// Indexes of the commits a checkpoint follows (#23).
    pub checkpoints: BTreeSet<usize>,
}

impl Workload {
    /// A random workload: up to 30 commits of up to 8 puts and deletes
    /// (1 in 5 a delete). Of the puts, 1 in 6 is a long value of 1500 to
    /// 13 499 bytes, more than a leaf can hold, so it goes to overflow
    /// pages; the rest are under 400 bytes. A checkpoint follows 1 commit
    /// in 4.
    pub fn generate(seed: u64) -> Workload {
        let mut rng = Rng(seed);
        let commits: Vec<Vec<Op>> = (0..1 + rng.below(30))
            .map(|_| {
                (0..1 + rng.below(8))
                    .map(|_| {
                        // Below KEYS, so it fits.
                        let key = rng.below(u64::from(KEYS)) as u32;
                        if rng.below(5) == 0 {
                            return Op::Delete(key);
                        }
                        let len = if rng.below(6) == 0 {
                            1500 + rng.below(12_000)
                        } else {
                            rng.below(400)
                        };
                        // Any byte will do as the start: keep the low one.
                        Op::Put(key, value(len as usize, rng.next() as u8))
                    })
                    .collect()
            })
            .collect();
        // Drawn after the commits, so the commits a seed makes are the
        // same as before checkpoints came.
        let checkpoints = (0..commits.len()).filter(|_| rng.below(4) == 0).collect();
        Workload {
            commits,
            checkpoints,
        }
    }

    /// How many operations that change the disk opening a new database,
    /// committing every transaction and running the checkpoints takes.
    pub fn total_ops(&self) -> u64 {
        let fs = SimFs::new();
        self.play_whole(&fs, DIR);
        fs.ops()
    }

    /// How many operations that change the disk come before each commit
    /// that writes to the WAL, when opening a new database and playing the
    /// workload. A commit that changes nothing writes nothing.
    pub fn commit_starts(&self) -> Vec<u64> {
        let fs = SimFs::new();
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        let mut starts = Vec::new();
        for (i, ops) in self.commits.iter().enumerate() {
            let start = fs.ops();
            commit(&db, ops).unwrap();
            if fs.ops() > start {
                starts.push(start);
            }
            if self.checkpoints.contains(&i) {
                db.checkpoint().unwrap();
            }
        }
        starts
    }

    /// Opens the database in `dir`, commits every transaction and runs
    /// the checkpoints, with the power on.
    fn play_whole(&self, fs: &SimFs, dir: &str) {
        let db = Db::open_with(fs.clone(), dir).unwrap();
        for (i, ops) in self.commits.iter().enumerate() {
            commit(&db, ops).unwrap();
            if self.checkpoints.contains(&i) {
                db.checkpoint().unwrap();
            }
        }
    }
}

/// Commits one transaction of `ops`.
fn commit(db: &Db<SimFs>, ops: &[Op]) -> oakdb::Result<()> {
    let mut txn = db.begin();
    for op in ops {
        op.apply_to(&mut txn);
    }
    txn.commit()
}

/// Another database at [`OTHER_DIR`], made from `seed`: it plays a
/// workload of its own, then is opened again, so its WAL was emptied by
/// checkpoints and replaced by opening, and its blocks are old blocks.
fn other_database(fs: &SimFs, seed: u64) {
    Workload::generate(seed ^ 0x07E4_DB00_0000_0039).play_whole(fs, OTHER_DIR);
    drop(Db::open_with(fs.clone(), OTHER_DIR).unwrap());
}

/// Everything one run needs, made from one seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub seed: u64,
    pub workload: Workload,
    /// The power goes after this many operations that change the disk.
    pub cut_after: u64,
    /// Decides what of the unsynced work survives the crash.
    pub crash_seed: u64,
}

impl Case {
    /// The case `seed` names: the same seed always gives the same case.
    pub fn from_seed(seed: u64) -> Case {
        let mut rng = Rng(seed);
        let workload = Workload::generate(rng.next());
        let cut_after = rng.below(workload.total_ops());
        Case {
            seed,
            workload,
            cut_after,
            crash_seed: rng.next(),
        }
    }

    /// Plays the case. The same case always runs the same way.
    pub fn run(&self) -> Run {
        run(&self.workload, self.cut_after, self.crash_seed)
    }
}

/// A case of two power cuts, made from one seed (design 0039 section
/// 4-3): the first in a commit's sync, so its bytes were written and may
/// be lost; the second in the sync of the first commit after reopening,
/// which goes where the first one's bytes went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TwiceCase {
    pub seed: u64,
    pub workload: Workload,
    pub cut_after: u64,
    pub crash_seed: u64,
    /// What is committed after reopening; only its first commit runs.
    pub more: Workload,
    pub crash_seed_2: u64,
}

impl TwiceCase {
    /// The power goes in the sync of the first commit after reopening:
    /// its write is the first operation, the sync the second.
    pub const CUT_AFTER_2: u64 = 1;

    pub fn from_seed(seed: u64) -> TwiceCase {
        let mut rng = Rng(seed ^ 0x7_14CE);
        // A workload with a commit that writes to the WAL, to cut.
        let (workload, starts) = loop {
            let workload = Workload::generate(rng.next());
            let starts = workload.commit_starts();
            if !starts.is_empty() {
                break (workload, starts);
            }
        };
        let commit = rng.below(starts.len() as u64) as usize;
        TwiceCase {
            seed,
            // The commit's write is one operation; the sync after it fails.
            cut_after: starts[commit] + 1,
            crash_seed: rng.next(),
            // Its first commit puts a key, so it writes to the WAL.
            more: loop {
                let more = Workload::generate(rng.next());
                if more.commits[0].iter().any(|op| matches!(op, Op::Put(..))) {
                    break more;
                }
            },
            crash_seed_2: rng.next(),
            workload,
        }
    }

    pub fn run(&self, faults: &Faults) -> Twice {
        run_twice(
            &self.workload,
            self.cut_after,
            self.crash_seed,
            &self.more,
            Self::CUT_AFTER_2,
            self.crash_seed_2,
            faults,
        )
    }
}

impl Op {
    fn apply_to(&self, txn: &mut oakdb::Txn<'_, SimFs>) {
        match self {
            Op::Put(key, value) => txn.put(&key.to_be_bytes(), value).unwrap(),
            Op::Delete(key) => txn.delete(&key.to_be_bytes()).unwrap(),
        }
    }

    fn apply_to_model(&self, model: &mut Model) {
        match self {
            Op::Put(key, value) => model.insert(*key, value.clone()),
            Op::Delete(key) => model.remove(key),
        };
    }
}

/// A value of `len` bytes that changes along its length, so a sector of
/// it in the wrong place shows.
fn value(len: usize, fill: u8) -> Vec<u8> {
    // The step wraps around every 256 * 7 bytes, which is fine: it only
    // has to differ from one sector to the next.
    (0..len).map(|i| fill.wrapping_add((i / 7) as u8)).collect()
}

/// How a reopened database compares with what was committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every acknowledged commit is there, and the commit the power cut
    /// short is either all there (`true`) or not at all (`false`).
    Intact { cut_commit_landed: bool },
    /// Reopening failed.
    OpenFailed(String),
    /// Reopening or reading panicked: worse than an error, the program
    /// using the database would stop.
    Panicked(String),
    /// Reopening worked, but reading failed or scan and get disagree.
    ReadFailed(String),
    /// Keys an acknowledged commit wrote are missing or old.
    LostAcknowledged(Vec<u32>),
    /// Keys the commit the power cut short changed hold neither their old
    /// nor their new value. (A key it did not change holding anything but
    /// its acknowledged value is [`Verdict::LostAcknowledged`].)
    WrongValue(Vec<u32>),
    /// The commit the power cut short is there for some keys and not
    /// others. Holds every key it changed, old and new alike.
    HalfCommit(Vec<u32>),
    /// The database holds keys with values it was never asked to give
    /// them: another database's data (design 0039 G). Checked before the
    /// others, which it would show up as.
    Foreign(Vec<u32>),
    /// A commit the power cut short, which the opening after that cut did
    /// not find, is back after a second cut: the keys that differ from
    /// what is allowed hold what it wrote (design 0039 F, Q1).
    Resurrected(Vec<u32>),
}

impl Verdict {
    /// Whether the database kept its promise.
    pub fn is_intact(&self) -> bool {
        matches!(self, Verdict::Intact { .. })
    }
}

/// Compares `after`, what the reopened database holds, with `acked`, the
/// state after the last acknowledged commit, and `cut`, the state if the
/// commit the power cut short had landed (`None` if no commit was cut).
///
/// A key the cut commit did not touch must hold its acknowledged value;
/// otherwise an acknowledged commit was lost. A key it touched must hold
/// the old or the new value; otherwise the value is wrong. If all that
/// holds but the keys are not all old or all new, the commit landed in
/// half. The worst finding wins.
pub fn judge(after: &Model, acked: &Model, cut: Option<&Model>) -> Verdict {
    if after == acked {
        return Verdict::Intact {
            cut_commit_landed: false,
        };
    }
    let cut = match cut {
        Some(cut) if after == cut => {
            return Verdict::Intact {
                cut_commit_landed: true,
            }
        }
        Some(cut) => cut,
        None => acked,
    };
    let keys: BTreeSet<u32> = [acked, cut, after]
        .iter()
        .flat_map(|m| m.keys().copied())
        .collect();
    let (mut lost, mut wrong, mut touched) = (Vec::new(), Vec::new(), Vec::new());
    for key in keys {
        let (old, new, now) = (acked.get(&key), cut.get(&key), after.get(&key));
        if old == new {
            if now != old {
                lost.push(key);
            }
        } else if now != old && now != new {
            wrong.push(key);
        } else {
            touched.push(key);
        }
    }
    if !lost.is_empty() {
        Verdict::LostAcknowledged(lost)
    } else if !wrong.is_empty() {
        Verdict::WrongValue(wrong)
    } else {
        Verdict::HalfCommit(touched)
    }
}

/// [`judge`], and then, if the promise is broken, whether by data this
/// database never wrote (`written` holds all it did) or by `zombie`, the
/// state a commit the first opening cut off would have left, coming back.
pub fn judge_with(
    after: &Model,
    acked: &Model,
    cut: Option<&Model>,
    written: &Written,
    zombie: Option<&Model>,
) -> Verdict {
    let verdict = judge(after, acked, cut);
    if verdict.is_intact() {
        return verdict;
    }
    let foreign: Vec<u32> = after
        .iter()
        .filter(|&(k, v)| !written.contains(&(*k, v.clone())))
        .map(|(k, _)| *k)
        .collect();
    if !foreign.is_empty() {
        return Verdict::Foreign(foreign);
    }
    if let Some(zombie) = zombie {
        let cut = cut.unwrap_or(acked);
        let keys: BTreeSet<u32> = [acked, cut, after]
            .iter()
            .flat_map(|m| m.keys().copied())
            .collect();
        let off: Vec<u32> = keys
            .into_iter()
            .filter(|k| after.get(k) != acked.get(k) && after.get(k) != cut.get(k))
            .collect();
        if !off.is_empty() && off.iter().all(|k| after.get(k) == zombie.get(k)) {
            return Verdict::Resurrected(off);
        }
    }
    verdict
}

/// Keys whose acknowledged value `after` does not hold, among those the
/// cut commit did not touch: what [`Verdict::LostAcknowledged`] names,
/// whatever the verdict.
pub fn lost_acknowledged(after: &Model, acked: &Model, cut: Option<&Model>) -> Vec<u32> {
    let cut = cut.unwrap_or(acked);
    let keys: BTreeSet<u32> = [acked, cut, after]
        .iter()
        .flat_map(|m| m.keys().copied())
        .collect();
    keys.into_iter()
        .filter(|k| acked.get(k) == cut.get(k) && after.get(k) != acked.get(k))
        .collect()
}

/// What happened in one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// How many commits were acknowledged before the power went.
    pub acked_commits: usize,
    /// The commit the power cut short, or `None` if it went while opening
    /// or not at all.
    pub cut_commit: Option<usize>,
    /// What the crash did to each write that was never synced.
    pub report: CrashReport,
    pub verdict: Verdict,
    /// What the acknowledged commits left, what the cut commit would have
    /// left, and what the reopened database holds (if it could be read).
    pub acked_state: Model,
    pub cut_state: Option<Model>,
    pub after: Option<Model>,
    /// [`lost_acknowledged`], if the database could be read: an
    /// acknowledged commit lost under another verdict counts too.
    pub lost_acked: Vec<u32>,
}

/// What happened in a run of two power cuts. `second` is `None` if the
/// first already broke the promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Twice {
    pub first: Run,
    pub second: Option<Run>,
}

/// Opens a new database on a simulated disk, cuts the power after
/// `cut_after` operations that change the disk, commits `workload` until
/// then, crashes with `crash_seed`, reopens and judges.
///
/// Panics if opening or a commit fails before the power is cut: the
/// verdict only means something for failures the power cut caused.
pub fn run(workload: &Workload, cut_after: u64, crash_seed: u64) -> Run {
    run_on(workload, cut_after, crash_seed, TornSector::KeepsOld)
}

/// [`run`] on a disk whose torn sectors come out as `torn_sector` says
/// (design 0014).
pub fn run_on(
    workload: &Workload,
    cut_after: u64,
    crash_seed: u64,
    torn_sector: TornSector,
) -> Run {
    let faults = Faults {
        torn_sector,
        ..Faults::default()
    };
    run_with(workload, cut_after, crash_seed, &faults)
}

/// [`run`] on a disk with `faults`. `cut_after` counts from the start of
/// this database's work, after the other database's, if any.
pub fn run_with(workload: &Workload, cut_after: u64, crash_seed: u64, faults: &Faults) -> Run {
    first_run(workload, cut_after, crash_seed, faults).0
}

/// The commits played so far, and what they asked the database to hold.
struct Played {
    acked: Model,
    acked_commits: usize,
    cut: Option<(usize, Model)>,
    written: Written,
}

impl Played {
    fn from(acked: Model, written: Written) -> Played {
        Played {
            acked,
            acked_commits: 0,
            cut: None,
            written,
        }
    }
}

/// Fails the run if `e` came with the power still on: the verdict only
/// means something for failures the power cut caused.
fn caused_by_the_cut(fs: &SimFs, base: u64, cut_after: u64, what: &str, e: oakdb::Error) {
    assert_eq!(
        fs.ops() - base,
        cut_after,
        "{what} failed with the power still on: {e}"
    );
}

/// Commits `workload` on `db` until the power goes, `cut_after` operations
/// after `base`.
fn play(
    fs: &SimFs,
    db: &Db<SimFs>,
    workload: &Workload,
    base: u64,
    cut_after: u64,
    played: &mut Played,
) {
    for (i, ops) in workload.commits.iter().enumerate() {
        let mut next = played.acked.clone();
        for op in ops {
            op.apply_to_model(&mut next);
            if let Op::Put(key, value) = op {
                played.written.insert((*key, value.clone()));
            }
        }
        match commit(db, ops) {
            Ok(()) => {
                played.acked = next;
                played.acked_commits += 1;
            }
            Err(e) => {
                caused_by_the_cut(fs, base, cut_after, &format!("commit {i}"), e);
                played.cut = Some((i, next));
                break;
            }
        }
        // A checkpoint changes nothing the database holds, so a cut in
        // one leaves no commit cut short.
        if workload.checkpoints.contains(&i) {
            if let Err(e) = db.checkpoint() {
                caused_by_the_cut(
                    fs,
                    base,
                    cut_after,
                    &format!("checkpoint after commit {i}"),
                    e,
                );
                break;
            }
        }
    }
}

/// Crashes with `crash_seed`, reopens and judges against `played`. Returns
/// the run and the reopened database, if it could be read.
fn crash_and_judge(
    fs: &SimFs,
    crash_seed: u64,
    played: Played,
    zombie: Option<&Model>,
) -> (Run, Option<Db<SimFs>>, Written) {
    let report = fs.crash(crash_seed);
    let Played {
        acked,
        acked_commits,
        cut,
        written,
    } = played;
    let cut_model = cut.as_ref().map(|(_, m)| m);
    let reopen = || match Db::open_with(fs.clone(), DIR) {
        Err(e) => (Verdict::OpenFailed(e.to_string()), None, None),
        Ok(db) => match read_all(&db) {
            Err(message) => (Verdict::ReadFailed(message), None, None),
            Ok(after) => (
                judge_with(&after, &acked, cut_model, &written, zombie),
                Some(after),
                Some(db),
            ),
        },
    };
    // Nothing is shared with the code that panics but the simulated disk,
    // which a panic leaves whole.
    let (verdict, after, db) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(reopen))
        .unwrap_or_else(|panic| {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            (Verdict::Panicked(message), None, None)
        });
    let lost_acked = after
        .as_ref()
        .map(|after| lost_acknowledged(after, &acked, cut_model))
        .unwrap_or_default();
    let (cut_commit, cut_state) = cut.unzip();
    let run = Run {
        acked_commits,
        cut_commit,
        report,
        verdict,
        acked_state: acked,
        cut_state,
        after,
        lost_acked,
    };
    (run, db, written)
}

/// The first power cut of [`run_with`] and [`run_twice`].
fn first_run(
    workload: &Workload,
    cut_after: u64,
    crash_seed: u64,
    faults: &Faults,
) -> (Run, Option<Db<SimFs>>, Written, SimFs) {
    let fs = SimFs::new();
    fs.set_torn_sector(faults.torn_sector);
    fs.set_grown_bytes(faults.grown_bytes.clone());
    if faults.other_db {
        other_database(&fs, crash_seed);
    }
    let base = fs.ops();
    fs.fail_after(cut_after);
    let mut played = Played::from(Model::new(), Written::new());
    match Db::open_with(fs.clone(), DIR) {
        Err(e) => caused_by_the_cut(&fs, base, cut_after, "creating the database", e),
        Ok(db) => play(&fs, &db, workload, base, cut_after, &mut played),
    }
    let (run, db, written) = crash_and_judge(&fs, crash_seed, played, None);
    (run, db, written, fs)
}

/// Opens a new database on a simulated disk with `faults`, cuts the power
/// after `cut_after` operations, crashes with `crash_seed` and reopens, as
/// [`run_with`] does. If that kept the promise, commits `more` on the
/// reopened database, cuts the power `cut_after_2` operations later,
/// crashes with `crash_seed_2`, reopens and judges again: against what was
/// acknowledged, and for [`Verdict::Resurrected`] if the first cut commit
/// was not there after the first crash.
pub fn run_twice(
    workload: &Workload,
    cut_after: u64,
    crash_seed: u64,
    more: &Workload,
    cut_after_2: u64,
    crash_seed_2: u64,
    faults: &Faults,
) -> Twice {
    let (first, db, written, fs) = first_run(workload, cut_after, crash_seed, faults);
    let (Some(db), true) = (db, first.verdict.is_intact()) else {
        return Twice {
            first,
            second: None,
        };
    };
    // The first opening judged the cut commit absent: if it comes back,
    // it is a zombie.
    let zombie = match first.verdict {
        Verdict::Intact {
            cut_commit_landed: false,
        } => first.cut_state.clone(),
        _ => None,
    };
    let after = first
        .after
        .clone()
        .expect("a run that kept the promise was read");
    let base = fs.ops();
    fs.fail_after(cut_after_2);
    let mut played = Played::from(after, written);
    play(&fs, &db, more, base, cut_after_2, &mut played);
    drop(db);
    let (second, _, _) = crash_and_judge(&fs, crash_seed_2, played, zombie.as_ref());
    Twice {
        first,
        second: Some(second),
    }
}

/// Everything the database holds, read both by scanning and key by key.
fn read_all(db: &Db<SimFs>) -> Result<Model, String> {
    let txn = db.begin();
    let mut scanned = Model::new();
    for entry in txn.scan::<&[u8]>(..) {
        let (key, value) = entry.map_err(|e| e.to_string())?;
        let key: [u8; 4] = key
            .as_slice()
            .try_into()
            .map_err(|_| format!("a key of {} bytes", key.len()))?;
        scanned.insert(u32::from_be_bytes(key), value);
    }
    let mut got = Model::new();
    for key in 0..KEYS {
        if let Some(value) = txn.get(&key.to_be_bytes()).map_err(|e| e.to_string())? {
            got.insert(key, value);
        }
    }
    if scanned != got {
        return Err("scan and get disagree".into());
    }
    Ok(got)
}

/// SplitMix64, as in the simulated disk, so a seed means the same case
/// whatever crate versions are in use.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
