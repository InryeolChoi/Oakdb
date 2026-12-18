//! The benchmark measures what it says it does (issue #30, design 0026):
//! short windows on a real disk, so these run in CI in a second or two.
//! The numbers themselves are not checked; how they are counted is.

use std::time::Duration;

use oakdb::{BATCH_SIZE_BUCKETS, MAX_BATCH};
use oakdb_bench::{run, Config, System, Workload};

fn config(system: System, workload: Workload, threads: usize) -> Config {
    Config {
        system,
        workload,
        threads,
        warmup: Duration::from_millis(20),
        window: Duration::from_millis(150),
        preload: 200,
        seed: 7,
        max_batch: None,
    }
}

const ALL: [System; 7] = [
    System::Oak,
    System::OakOff,
    System::OakNoSync,
    System::OakSql,
    System::SqliteS1,
    System::SqliteS2,
    System::SqliteS3,
];

#[test]
fn every_system_commits_from_several_threads() {
    for system in ALL {
        let dir = tempfile::tempdir().unwrap();
        let out = run(dir.path(), &config(system, Workload::Distinct, 3));
        // Commits at all, not inside the window: on a slow runner one sync
        // or checkpoint can outlast a 150 ms window, and SQLite S2 once
        // answered 65 commits with none inside it (PR #88, ticket 27).
        assert!(out.total_commits > 0, "{system:?}: {out:?}");
        assert!(out.total_commits >= out.commits, "{system:?}: {out:?}");
        assert_eq!(out.timeouts, 0, "{system:?}: {out:?}");
        assert!(out.p50_us <= out.p99_us, "{system:?}: {out:?}");
        assert!(
            out.thread_commits_min <= out.thread_commits_max
                && out.thread_commits_max <= out.commits,
            "{system:?}: {out:?}"
        );
    }
}

#[test]
fn a_window_of_no_time_counts_no_commit_and_is_no_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(System::Oak, Workload::Distinct, 2);
    c.window = Duration::ZERO;
    let out = run(dir.path(), &c);
    assert_eq!(out.commits, 0, "{out:?}");
    assert_eq!(out.per_second(), 0.0);
}

#[test]
fn sqlite_runs_with_the_durability_oakdb_has() {
    // Read back from the database, not taken from what was asked.
    for system in [System::SqliteS1, System::SqliteS2] {
        let dir = tempfile::tempdir().unwrap();
        let out = run(dir.path(), &config(system, Workload::Distinct, 1));
        let pragma = |name: &str| {
            out.pragma(name)
                .unwrap_or_else(|| panic!("{name}: {out:?}"))
        };
        assert_eq!(pragma("journal_mode"), "wal", "{system:?}");
        // 2 is FULL: a sync at every commit.
        assert_eq!(pragma("synchronous"), "2", "{system:?}");
        assert_eq!(pragma("fullfsync"), "1", "{system:?}");
        assert_eq!(pragma("checkpoint_fullfsync"), "1", "{system:?}");
        assert_eq!(pragma("page_size"), "4096", "{system:?}");
        assert!(pragma("sqlite_version").starts_with('3'), "{system:?}");
    }
}

#[test]
fn sqlite_s3_keeps_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::SqliteS3, Workload::Distinct, 1));
    assert_eq!(out.pragma("journal_mode"), Some("delete"), "{out:?}");
    assert_eq!(out.pragma("fullfsync"), Some("0"), "{out:?}");
}

#[test]
fn group_commit_off_puts_each_commit_in_a_batch_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::OakOff, Workload::Distinct, 4));
    let engine = out.engine.expect("Oakdb counts batches");
    assert_eq!(engine.largest_batch, 1, "{out:?}");
    assert_eq!(
        engine.batch_sizes[1..],
        [0; BATCH_SIZE_BUCKETS - 1],
        "{out:?}"
    );
    // The counters are read one by one while the commit thread works, so
    // a batch may be counted and its sync not yet (`Stats`).
    assert!(engine.batches.abs_diff(engine.wal_syncs) <= 1, "{out:?}");
}

#[test]
fn group_commit_on_shares_syncs_among_threads() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::Oak, Workload::Distinct, 8));
    let engine = out.engine.expect("Oakdb counts batches");
    assert!(engine.largest_batch > 1, "{out:?}");
}

#[test]
fn a_hot_counter_loses_no_increment() {
    // Every commit adds one to one of the hot counters, so they add up to
    // the commits: none was lost to a conflict that went unnoticed.
    for system in [System::Oak, System::SqliteS1, System::SqliteS2] {
        let dir = tempfile::tempdir().unwrap();
        let out = run(dir.path(), &config(system, Workload::Hot, 4));
        assert_eq!(out.hot_sum, Some(out.total_commits), "{system:?}: {out:?}");
    }
}

#[test]
fn the_output_line_names_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::Oak, Workload::Large, 2));
    let line = out.line();
    for field in [
        "system=oak",
        "workload=w2",
        "threads=2",
        "commits=",
        "per_second=",
        "p50_us=",
        "p99_us=",
        "retries=",
        "thread_min=",
        "thread_max=",
        "batches=",
        "wal_syncs=",
        "batch_sizes=",
        "wal_write_ms=",
    ] {
        assert!(line.contains(field), "{field} missing from {line}");
    }
    assert!(!line.contains('\n'));
}

#[test]
fn names_parse_back() {
    for system in ALL {
        assert_eq!(system.name().parse::<System>(), Ok(system));
    }
    for workload in [Workload::Distinct, Workload::Large, Workload::Hot] {
        assert_eq!(workload.name().parse::<Workload>(), Ok(workload));
    }
    assert!("sqlite".parse::<System>().is_err());
}

/// Issue #122: the A/B of the batch cap opens Oakdb with caps of its own.
#[test]
fn oak_takes_the_batch_cap_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(System::Oak, Workload::Distinct, 16);
    c.max_batch = Some(2);
    let out = run(dir.path(), &c);
    let engine = out.engine.expect("Oakdb counts its batches");
    assert!(engine.largest_batch <= 2, "{out:?}");
    assert!(out.line().contains(" max_batch=2"), "{}", out.line());
}

#[test]
fn oak_without_a_cap_of_its_own_has_the_engines() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::Oak, Workload::Distinct, 2));
    assert!(
        out.line().contains(&format!(" max_batch={MAX_BATCH}")),
        "{}",
        out.line()
    );
}

/// Issue #122: a bigger cap lets the WAL grow further past
/// `CHECKPOINT_AFTER`, so Oakdb's rounds say how far it grew.
#[test]
fn oak_reports_how_the_wal_grew() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::Oak, Workload::Distinct, 4));
    let wal = out.wal.expect("Oakdb's rounds watch the WAL");
    assert!(wal.peak_bytes > 0, "{out:?}");
    assert!(wal.appended_bytes > 0, "{out:?}");
    assert!(wal.batches > 0, "{out:?}");
    let line = out.line();
    for field in [
        " wal_peak=",
        " wal_appended=",
        " wal_shrinks=",
        " wal_batches=",
    ] {
        assert!(line.contains(field), "{field} in {line}");
    }
}

#[test]
fn sqlite_has_no_oakdb_wal_to_report() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(dir.path(), &config(System::SqliteS1, Workload::Distinct, 2));
    assert!(out.wal.is_none(), "{out:?}");
    assert!(!out.line().contains("wal_peak="), "{}", out.line());
}
