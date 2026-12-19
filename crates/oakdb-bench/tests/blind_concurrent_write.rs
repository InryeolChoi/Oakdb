//! Blind tests of ticket 18 (issue #30, design 0026) on the benchmark
//! side: `oakdb_bench::run` and its `Outcome`. Written from the design
//! alone, without reading the implementation. Every round is kept to a
//! few milliseconds.

use std::time::Duration;

use oakdb::{BATCH_SIZE_BUCKETS, MAX_BATCH};
use oakdb_bench::{run, Config, Outcome, System, Workload};

const ALL: [System; 7] = [
    System::Oak,
    System::OakOff,
    System::OakNoSync,
    System::OakSql,
    System::SqliteS1,
    System::SqliteS2,
    System::SqliteS3,
];

fn config(system: System, workload: Workload, threads: usize, window_ms: u64) -> Config {
    Config {
        system,
        workload,
        threads,
        warmup: Duration::from_millis(5),
        window: Duration::from_millis(window_ms),
        preload: 200,
        seed: 7,
        max_batch: None,
    }
}

fn round(config: &Config) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    run(dir.path(), config)
}

fn is_oak(system: System) -> bool {
    matches!(
        system,
        System::Oak | System::OakOff | System::OakNoSync | System::OakSql
    )
}

fn is_sqlite(system: System) -> bool {
    matches!(
        system,
        System::SqliteS1 | System::SqliteS2 | System::SqliteS3
    )
}

/// Design 0026 Q15 blind example: "a time window of zero gives throughput 0, not an error".
#[test]
fn a_window_of_no_time_gives_zero_throughput_not_an_error() {
    for system in ALL {
        let mut c = config(system, Workload::Distinct, 2, 0);
        c.warmup = Duration::ZERO;
        let out = round(&c);
        assert_eq!(out.commits, 0, "{system:?}: {out}");
        assert_eq!(out.per_second(), 0.0, "{system:?}: {out}");
        assert!(out.per_second().is_finite(), "{system:?}");
        assert!(
            !out.p50_us.is_nan() && !out.p99_us.is_nan(),
            "{system:?}: {out}"
        );
    }
}

/// Design 0026 Q15 blind example: "with S1, `PRAGMA synchronous` reads back FULL" (and Q6: WAL, fullfsync ON).
#[test]
fn sqlite_s1_and_s2_read_back_the_durable_settings() {
    for system in [System::SqliteS1, System::SqliteS2] {
        let out = round(&config(system, Workload::Distinct, 2, 20));
        let sync = out.pragma("synchronous").expect("synchronous read back");
        assert!(
            sync == "2" || sync.eq_ignore_ascii_case("full"),
            "{system:?}: synchronous={sync}"
        );
        let journal = out.pragma("journal_mode").expect("journal_mode read back");
        assert!(
            journal.eq_ignore_ascii_case("wal"),
            "{system:?}: journal_mode={journal}"
        );
        let full = out.pragma("fullfsync").expect("fullfsync read back");
        assert!(
            full == "1" || full.eq_ignore_ascii_case("on"),
            "{system:?}: fullfsync={full}"
        );
        let ck = out
            .pragma("checkpoint_fullfsync")
            .expect("checkpoint_fullfsync read back");
        assert!(
            ck == "1" || ck.eq_ignore_ascii_case("on"),
            "{system:?}: {ck}"
        );
        assert_eq!(out.pragma("page_size"), Some("4096"), "{system:?}");
        assert_eq!(out.pragma("wal_autocheckpoint"), Some("1000"), "{system:?}");
        assert!(out.pragma("sqlite_version").is_some(), "{system:?}");
    }
}

/// Design 0026 Q6: S3 keeps SQLite's defaults, whose sync on macOS does not flush the drive (fullfsync off).
#[test]
fn sqlite_s3_reads_back_fullfsync_off() {
    let out = round(&config(System::SqliteS3, Workload::Distinct, 2, 20));
    let full = out.pragma("fullfsync").expect("fullfsync read back");
    assert!(
        full == "0" || full.eq_ignore_ascii_case("off"),
        "fullfsync={full}"
    );
}

/// Design 0026 Q6: "re-read the PRAGMAs" is a SQLite thing; Oakdb rounds carry none, SQLite rounds carry no engine counts.
#[test]
fn engine_counts_belong_to_oakdb_and_pragmas_to_sqlite() {
    for system in ALL {
        let out = round(&config(system, Workload::Distinct, 2, 20));
        if is_oak(system) {
            assert!(out.engine.is_some(), "{system:?}: {out}");
            assert!(out.pragmas.is_empty(), "{system:?}: {out}");
        }
        if is_sqlite(system) {
            assert!(out.engine.is_none(), "{system:?}: {out}");
            assert!(!out.pragmas.is_empty(), "{system:?}: {out}");
        }
    }
}

/// Design 0026 Q5/Q15: group commit off (`OakOff`) means batches of one, so one sync a batch.
#[test]
fn oak_off_has_only_batches_of_one() {
    let out = round(&config(System::OakOff, Workload::Distinct, 8, 300));
    let e = out.engine.expect("engine counts");
    assert!(out.commits > 0, "{out}");
    assert!(e.largest_batch <= 1, "{out}");
    assert_eq!(e.batch_sizes[0], e.batches, "{out}");
    assert_eq!(e.batch_sizes[1..].iter().sum::<u64>(), 0, "{out}");
    // `EngineCounts` is the difference of two `Db::stats`, whose fields are
    // read one by one (doc of `Stats`): at each edge of the window a sync
    // may be counted before its batch, so allow one either side.
    assert!(e.wal_syncs.abs_diff(e.batches) <= 1, "{out}");
}

/// Design 0026 Q1/M3: in a round, the buckets add up to `batches` and the largest batch is at most `MAX_BATCH`.
#[test]
fn oak_round_buckets_add_up_and_stay_under_max_batch() {
    for system in [System::Oak, System::OakNoSync] {
        let out = round(&config(system, Workload::Distinct, 16, 40));
        let e = out.engine.expect("engine counts");
        assert_eq!(e.batch_sizes.len(), BATCH_SIZE_BUCKETS);
        // The counts are the difference of two `Db::stats`, read field by
        // field: at each edge of the window a batch may be counted in its
        // bucket before `batches`, or after, so allow one either side (as
        // `oak_off_has_only_batches_of_one`). CI saw 92 against 91.
        assert!(
            e.batch_sizes.iter().sum::<u64>().abs_diff(e.batches) <= 1,
            "{system:?}: {out}"
        );
        assert!(e.largest_batch <= MAX_BATCH as u64, "{system:?}: {out}");
        assert!(e.wal_syncs <= e.batches + 1, "{system:?}: {out}");
    }
}

/// Design 0026 Q1/M2: sync time is accumulated, so a round with batches has `wal_write_nanos > 0`.
#[test]
fn a_round_with_batches_spent_time_in_the_wal() {
    let out = round(&config(System::Oak, Workload::Distinct, 4, 300));
    let e = out.engine.expect("engine counts");
    assert!(e.batches > 0, "{out}");
    assert!(e.wal_write_nanos > 0, "{out}");
}

/// Design 0026 Q17/Q15: "commits lost to a conflict are not counted"; W3's counters add up to the successful commits only.
#[test]
fn hot_counters_add_up_to_successful_commits_only() {
    for system in [
        System::Oak,
        System::OakOff,
        System::SqliteS1,
        System::SqliteS2,
    ] {
        let out = round(&config(system, Workload::Hot, 8, 40));
        assert_eq!(out.hot_sum, Some(out.total_commits), "{system:?}: {out}");
        assert!(out.commits <= out.total_commits, "{system:?}: {out}");
        assert_eq!(out.timeouts, 0, "{system:?}: {out}");
    }
}

/// Design 0026 Q17: on Oakdb, the conflicts W3 meets are retried, not counted as throughput.
#[test]
fn oak_hot_conflicts_show_as_retries_not_commits() {
    let out = round(&config(System::Oak, Workload::Hot, 16, 60));
    let e = out.engine.expect("engine counts");
    // Every conflict the engine saw in the window was a try done again.
    assert!(out.retries >= e.conflicts, "{out}");
    // Throughput is commits; a conflict never is one.
    assert_eq!(out.hot_sum, Some(out.total_commits), "{out}");
}

/// Design 0026 Q1: throughput is the commits answered Ok in the window divided by the window.
#[test]
fn per_second_is_window_commits_over_the_window() {
    let out = round(&config(System::Oak, Workload::Distinct, 4, 300));
    let want = out.commits as f64 / 0.300;
    assert!(out.commits > 0, "{out}");
    let got = out.per_second();
    assert!(
        (got - want).abs() / want < 0.2,
        "per_second {got} vs {want}: {out}"
    );
}

/// Design 0026 Q4/M5: only commits inside the window count, and per-thread min/max bound them.
#[test]
fn window_commits_are_a_part_of_all_commits_and_split_by_threads() {
    for system in [System::Oak, System::SqliteS1, System::SqliteS2] {
        let threads = 4;
        let out = round(&config(system, Workload::Distinct, threads, 40));
        assert!(out.commits <= out.total_commits, "{system:?}: {out}");
        assert!(
            out.thread_commits_min <= out.thread_commits_max,
            "{system:?}: {out}"
        );
        let t = threads as u64;
        assert!(
            out.thread_commits_min * t <= out.commits,
            "{system:?}: {out}"
        );
        assert!(
            out.commits <= out.thread_commits_max * t,
            "{system:?}: {out}"
        );
    }
}

/// Design 0026 Q1: latency p50 <= p99, both positive once something committed.
#[test]
fn latency_percentiles_are_ordered() {
    for system in [System::Oak, System::SqliteS1] {
        let out = round(&config(system, Workload::Distinct, 4, 300));
        assert!(out.commits > 0, "{system:?}: {out}");
        assert!(out.p50_us > 0.0, "{system:?}: {out}");
        assert!(out.p50_us <= out.p99_us, "{system:?}: {out}");
    }
}

/// Design 0026 C1: every system runs every workload of the design (W1, W2, W3) without failing, W3 through SQL excepted.
#[test]
fn every_system_runs_every_workload() {
    for system in ALL {
        for workload in [Workload::Distinct, Workload::Large, Workload::Hot] {
            if system == System::OakSql && workload == Workload::Hot {
                continue; // `run` documents this as unsupported.
            }
            let out = round(&config(system, workload, 2, 10));
            assert!(out.total_commits > 0, "{system:?} {workload:?}: {out}");
            assert_eq!(out.timeouts, 0, "{system:?} {workload:?}: {out}");
        }
    }
}

/// Design 0026 Q2/Q18: rounds start from a fresh database with 10 000 preloaded rows, and the directory is left as found.
#[test]
fn a_round_with_ten_thousand_preloaded_rows_leaves_the_directory_empty() {
    for system in [System::Oak, System::SqliteS1] {
        let dir = tempfile::tempdir().unwrap();
        let mut c = config(system, Workload::Distinct, 2, 5);
        c.preload = 10_000;
        let out = run(dir.path(), &c);
        assert!(out.total_commits > 0, "{system:?}: {out}");
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert!(left.is_empty(), "{system:?} left {left:?}");
    }
}

/// Design 0026 Q5/C6: `bench-knobs` is off by default in the engine's Cargo.toml.
#[test]
fn bench_knobs_is_not_a_default_feature() {
    let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/../oakdb/Cargo.toml");
    let text = std::fs::read_to_string(manifest).unwrap();
    assert!(text.contains("bench-knobs = []"), "feature missing");
    let default_line = text.lines().find(|l| l.trim_start().starts_with("default"));
    if let Some(line) = default_line {
        assert!(
            !line.contains("bench-knobs"),
            "bench-knobs on by default: {line}"
        );
    }
}

/// Design 0026 Q1: one `Outcome::line` is `name=value` fields, naming system, workload and threads.
#[test]
fn a_round_prints_one_line_of_fields() {
    let out = round(&config(System::SqliteS1, Workload::Distinct, 3, 5));
    let line = out.line();
    assert!(!line.contains('\n'), "{line}");
    assert!(
        line.contains(&format!("system={}", System::SqliteS1.name())),
        "{line}"
    );
    assert!(
        line.contains(&format!("workload={}", Workload::Distinct.name())),
        "{line}"
    );
    assert!(line.contains("threads=3"), "{line}");
    assert!(line.contains("synchronous="), "{line}");
}
