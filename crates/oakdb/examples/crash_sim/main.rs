//! Power-cut experiment (docs/experiments/0008-power-cuts.md, issue #21).
//!
//! ```sh
//! cargo run --example crash_sim -- one 1234          # replay one seed
//! cargo run --example crash_sim -- sweep 0 10000     # seeds 0..10000
//! cargo run --example crash_sim -- every 7 8         # workload seed 7: every
//!                                                     # cut point, crash seeds 0..8
//! cargo run --example crash_sim -- twice 0 20000      # two power cuts (design 0039)
//! ```
//!
//! Trailing words add faults: `garbled` torn sectors (design 0014),
//! `stale` old blocks past the end of a grown file with another database
//! on the disk, in whole blocks, or `harsh` the same in sectors (design
//! 0039).

mod harness;

use std::collections::BTreeMap;
use std::path::Path;

use harness::{run_with, Case, Faults, Run, TwiceCase, Verdict, Workload, OTHER_DIR};
use oakdb::fs::sim::{Grain, Landing, StaleSource, TornSector};

const PAGE: u64 = 4096;

/// How many seeds ended one way, and the shortest of them.
#[derive(Default)]
struct Count {
    seeds: u64,
    shortest: Option<Shortest>,
}

/// The seed that broke the fewest operations into the run.
struct Shortest {
    seed: u64,
    cut_after: u64,
}

/// The verdict, and for a failed open, when the power went: while
/// creating the database, during a commit, or in the checkpoint after
/// one (only a checkpoint runs between commits).
fn label(run: &Run) -> &'static str {
    match run.verdict {
        Verdict::Intact { .. } => "intact",
        Verdict::OpenFailed(_) if run.cut_commit.is_some() => "open failed (cut in a commit)",
        Verdict::OpenFailed(_) if run.acked_commits == 0 => "open failed (cut while creating)",
        Verdict::OpenFailed(_) => "open failed (cut in a checkpoint)",
        Verdict::ReadFailed(_) => "read failed",
        Verdict::Panicked(_) => "panicked on reopening",
        Verdict::LostAcknowledged(_) => "lost an acknowledged commit",
        Verdict::WrongValue(_) => "wrong value",
        Verdict::HalfCommit(_) => "half a commit",
        Verdict::Foreign(_) => "foreign (another database's data)",
        Verdict::Resurrected(_) => "resurrected (a cut-off commit came back)",
    }
}

/// Whether the run lost an acknowledged commit, under any verdict.
fn lost_acknowledged(run: &Run) -> bool {
    !run.lost_acked.is_empty()
}

/// Where each piece of old bytes past the end of a grown file came from,
/// counted.
#[derive(Default)]
struct Sources {
    /// Seeds where some write landed old bytes.
    seeds: u64,
    pieces: BTreeMap<&'static str, u64>,
}

impl Sources {
    fn add(&mut self, run: &Run) {
        let mut any = false;
        for w in &run.report.writes {
            let Landing::Stale { pieces, .. } = &w.landing else {
                continue;
            };
            any = true;
            for piece in pieces {
                let kind = match &piece.from {
                    StaleSource::Zeros => "zeros",
                    StaleSource::Random => "random",
                    StaleSource::Block { path, .. } if *path == w.path => "same path",
                    StaleSource::Block { path, .. } if path.starts_with(OTHER_DIR) => {
                        "other database"
                    }
                    StaleSource::Block { .. } => "other file of this database",
                    _ => "unknown",
                };
                *self.pieces.entry(kind).or_default() += 1;
            }
        }
        self.seeds += u64::from(any);
    }

    fn print(&self) {
        println!(
            "seeds where a write landed old bytes past the end: {}",
            self.seeds
        );
        for (kind, n) in &self.pieces {
            println!("  pieces from {kind:<28} {n:>8}");
        }
    }
}

/// What became of one unsynced write: `#` a sector that landed, `.` one
/// that did not.
fn landing(landing: &Landing) -> String {
    match landing {
        Landing::Lost => "lost".into(),
        Landing::Kept => "kept".into(),
        Landing::Torn { sectors } => {
            let sectors: String = sectors.iter().map(|&s| if s { '#' } else { '.' }).collect();
            format!("torn, sectors {sectors}")
        }
        Landing::LengthOnly { zeros_from } => format!("length only, zeros from byte {zeros_from}"),
        Landing::Stale { zeros_from, pieces } => {
            let pieces: Vec<String> = pieces
                .iter()
                .map(|p| {
                    let from = match &p.from {
                        StaleSource::Block {
                            path,
                            inode,
                            offset,
                            op,
                        } => {
                            format!("{}#inode{inode} byte {offset} (op {op})", path.display())
                        }
                        other => format!("{other:?}"),
                    };
                    format!("{}+{} from {from}", p.at, p.len)
                })
                .collect();
            format!(
                "length only, old bytes from byte {zeros_from}: {}",
                pieces.join(", ")
            )
        }
        other => format!("{other:?}"),
    }
}

/// The last part of `path`, enough to tell the data file from the WAL.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Whether a crash landed some write's length without its bytes, past
/// which zeros or old bytes read.
fn has_length_only(run: &Run) -> bool {
    run.report.writes.iter().any(|w| {
        matches!(
            w.landing,
            Landing::LengthOnly { .. } | Landing::Stale { .. }
        )
    })
}

/// A panic the engine raises on reopening is counted, not printed every
/// time; one the harness raises still stops the run with its message.
fn quiet_engine_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info
            .location()
            .is_some_and(|at| at.file().contains("crash_sim"))
        {
            default(info);
        }
    }));
}

fn describe(run: &Run) {
    println!("acknowledged commits: {}", run.acked_commits);
    match run.cut_commit {
        Some(i) => println!("power cut during commit {i}"),
        None if run.acked_commits == 0 => println!("power cut while opening, or not at all"),
        // Only a checkpoint runs between commits.
        None => println!(
            "power cut in the checkpoint after commit {}, or not at all",
            run.acked_commits - 1
        ),
    }
    for path in &run.report.vanished {
        println!("vanished: {}", path.display());
    }
    println!("unsynced writes at the crash:");
    for w in &run.report.writes {
        let first = w.offset / PAGE;
        let pages = (w.len as u64).div_ceil(PAGE);
        let what = landing(&w.landing);
        let at = if pages == 1 {
            format!("page {first}")
        } else {
            format!("pages {first}..{}", first + pages)
        };
        println!("  {} {at}: {what}", file_name(&w.path));
    }
    for l in &run.report.lengths {
        let what = if l.landed { "landed" } else { "lost" };
        println!("  {} set to {} bytes: {what}", file_name(&l.path), l.len);
    }
    println!("verdict: {:?}", run.verdict);
    let keys = match &run.verdict {
        Verdict::LostAcknowledged(k)
        | Verdict::WrongValue(k)
        | Verdict::HalfCommit(k)
        | Verdict::Foreign(k)
        | Verdict::Resurrected(k) => k,
        _ => return,
    };
    let short = |v: Option<&Vec<u8>>| match v {
        None => "absent".to_string(),
        Some(v) => format!("{} bytes", v.len()),
    };
    let after = run.after.as_ref().unwrap();
    let cut = run.cut_state.as_ref().unwrap_or(&run.acked_state);
    println!("  key: acknowledged / cut commit / after the crash");
    for k in keys {
        let (old, new, now) = (run.acked_state.get(k), cut.get(k), after.get(k));
        let mark = if now == old {
            "old"
        } else if now == new {
            "NEW"
        } else {
            "???"
        };
        println!(
            "  {k:>4}: {} / {} / {} ({mark})",
            short(old),
            short(new),
            short(now)
        );
    }
}

/// The faults the trailing words name.
fn faults(args: &[String]) -> Faults {
    let has = |word: &str| args.iter().any(|a| a == word);
    let mut faults = if has("harsh") {
        Faults::stale(Grain::Sector)
    } else if has("stale") {
        Faults::stale(Grain::Block)
    } else {
        Faults::default()
    };
    if has("garbled") {
        faults.torn_sector = TornSector::Garbled;
    }
    faults
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize| -> u64 { args[i].parse().expect("a number") };
    let faults = faults(&args);
    let named = format!("{:?}, {:?}", faults.torn_sector, faults.grown_bytes);
    match args.first().map(String::as_str) {
        Some("one") => {
            let case = Case::from_seed(num(1));
            let total = case.workload.total_ops();
            println!(
                "seed {}: {} commits, {total} disk operations, power cut after {}, crash seed {}",
                case.seed,
                case.workload.commits.len(),
                case.cut_after,
                case.crash_seed
            );
            describe(&run_with(&case.workload, case.cut_after, case.crash_seed, &faults));
        }
        Some("sweep") => {
            let (from, count) = (num(1), num(2));
            let mut tally: BTreeMap<&str, Count> = BTreeMap::new();
            let mut errors: BTreeMap<String, u64> = BTreeMap::new();
            let mut length_only = 0;
            let mut lost = 0;
            let mut sources = Sources::default();
            quiet_engine_panics();
            for seed in from..from + count {
                let case = Case::from_seed(seed);
                let run = run_with(&case.workload, case.cut_after, case.crash_seed, &faults);
                length_only += u64::from(has_length_only(&run));
                lost += u64::from(lost_acknowledged(&run));
                sources.add(&run);
                if let Verdict::OpenFailed(e) | Verdict::ReadFailed(e) | Verdict::Panicked(e) = &run.verdict {
                    // "page 9 has ..." and "page 30 has ..." count together.
                    let general: String = e.chars().filter(|c| !c.is_ascii_digit()).collect();
                    *errors.entry(general).or_default() += 1;
                }
                let count = tally.entry(label(&run)).or_default();
                count.seeds += 1;
                if count.shortest.as_ref().is_none_or(|s| case.cut_after < s.cut_after) {
                    count.shortest = Some(Shortest {
                        seed,
                        cut_after: case.cut_after,
                    });
                }
            }
            println!("seeds {from}..{}, {named}", from + count);
            for (kind, Count { seeds, shortest }) in tally {
                let Shortest { seed, cut_after } = shortest.expect("a kind is only counted with a seed");
                println!("  {kind:<42} {seeds:>6}   shortest: seed {seed} (cut after {cut_after})");
            }
            println!("errors on reopening:");
            for (error, n) in errors {
                println!("  {n:>6}  {error}");
            }
            println!("seeds where a write landed its length alone: {length_only}");
            println!("seeds that lost an acknowledged commit, under any verdict: {lost}");
            sources.print();
        }
        Some("every") => {
            let workload = Workload::generate(num(1));
            let crash_seeds = num(2);
            quiet_engine_panics();
            let total = workload.total_ops();
            let mut tally: BTreeMap<&str, u64> = BTreeMap::new();
            let mut broken_points = 0;
            let mut lost = 0;
            let mut sources = Sources::default();
            for cut in 0..total {
                let mut broken = false;
                for crash_seed in 0..crash_seeds {
                    let run = run_with(&workload, cut, crash_seed, &faults);
                    broken |= !run.verdict.is_intact();
                    lost += u64::from(lost_acknowledged(&run));
                    sources.add(&run);
                    *tally.entry(label(&run)).or_default() += 1;
                }
                broken_points += u64::from(broken);
            }
            println!(
                "workload {}: {} commits, {total} cut points x {crash_seeds} crash seeds, {named}",
                num(1),
                workload.commits.len()
            );
            println!("cut points where at least one crash seed breaks the promise: {broken_points} of {total}");
            for (kind, n) in tally {
                println!("  {kind:<42} {n:>6}");
            }
            println!("runs that lost an acknowledged commit, under any verdict: {lost}");
            sources.print();
        }
        Some("twice-one") => {
            let case = TwiceCase::from_seed(num(1));
            println!(
                "twice seed {}: {} commits, first cut after {}, crash seeds {} and {}",
                case.seed,
                case.workload.commits.len(),
                case.cut_after,
                case.crash_seed,
                case.crash_seed_2
            );
            let twice = case.run(&faults);
            println!("-- first power cut");
            describe(&twice.first);
            if let Some(second) = &twice.second {
                println!("-- second power cut, in the first commit after reopening");
                describe(second);
            }
        }
        Some("twice") => {
            let (from, count) = (num(1), num(2));
            let mut first: BTreeMap<&str, u64> = BTreeMap::new();
            let mut second: BTreeMap<&str, Count> = BTreeMap::new();
            let mut lost = 0;
            let mut cut_commit_lost = 0;
            let (mut sources_1, mut sources_2) = (Sources::default(), Sources::default());
            quiet_engine_panics();
            for seed in from..from + count {
                let case = TwiceCase::from_seed(seed);
                let twice = case.run(&faults);
                *first.entry(label(&twice.first)).or_default() += 1;
                lost += u64::from(lost_acknowledged(&twice.first));
                sources_1.add(&twice.first);
                let Some(run) = twice.second else { continue };
                cut_commit_lost += u64::from(matches!(
                    twice.first.verdict,
                    Verdict::Intact { cut_commit_landed: false }
                ));
                lost += u64::from(lost_acknowledged(&run));
                sources_2.add(&run);
                let count = second.entry(label(&run)).or_default();
                count.seeds += 1;
                if count.shortest.is_none() {
                    count.shortest = Some(Shortest { seed, cut_after: case.cut_after });
                }
            }
            println!("twice seeds {from}..{}, {named}", from + count);
            println!("after the first power cut:");
            for (kind, n) in first {
                println!("  {kind:<42} {n:>6}");
            }
            println!("  of which the cut commit was not there: {cut_commit_lost}");
            sources_1.print();
            println!("after the second power cut:");
            for (kind, Count { seeds, shortest }) in second {
                let Shortest { seed, .. } = shortest.expect("a kind is only counted with a seed");
                println!("  {kind:<42} {seeds:>6}   first: seed {seed}");
            }
            sources_2.print();
            println!("seeds that lost an acknowledged commit, under any verdict: {lost}");
        }
        _ => eprintln!("usage: crash_sim one <seed> | sweep <from> <count> | every <workload seed> <crash seeds> | twice <from> <count> | twice-one <seed>, each with [garbled] [stale | harsh]"),
    }
}
