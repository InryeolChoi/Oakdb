//! The clone-cost probe measures what it says it does (issue #120, ADR
//! 0011 condition 2): a small database and short windows, so these run in
//! CI in a second or two. The numbers themselves are not checked; how they
//! are counted is.

use std::time::Duration;

use oakdb_bench::clone_cost::{fill, round, Filled};

fn small(dir: &std::path::Path) -> Filled {
    fill(dir, 2 * 1024 * 1024, 900, 7).expect("fill")
}

#[test]
fn fill_grows_the_database_to_at_least_the_size_asked() {
    let dir = tempfile::tempdir().unwrap();
    let filled = small(dir.path());
    assert!(filled.pages * 4096 >= 2 * 1024 * 1024, "{filled:?}");
    assert!(filled.rows > 0, "{filled:?}");
}

#[test]
fn a_round_counts_one_tree_copy_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let filled = small(dir.path());
    let out = round(
        &filled.path,
        4,
        Duration::from_millis(20),
        Duration::from_millis(150),
        1,
    )
    .expect("round");
    // W1 writes in every commit, so every batch copies the tree once; the
    // two are read a moment apart, so they may differ by one at each end.
    assert!(out.batches > 0, "{out:?}");
    assert!(out.clones.abs_diff(out.batches) <= 2, "{out:?}");
    assert!(out.clone_nanos > 0 && out.wal_write_nanos > 0, "{out:?}");
    assert!(out.probe_pages >= filled.pages - 2, "{out:?}");
    let line = format!(" {}", out.line());
    for field in [
        " pages=",
        " clone_us_per_batch=",
        " sync_us_per_batch=",
        " ratio=",
        " probe_clone_us=",
    ] {
        assert!(line.contains(field), "{field} in {line}");
    }
}

#[test]
fn reopening_is_timed() {
    let dir = tempfile::tempdir().unwrap();
    let filled = small(dir.path());
    let out = round(
        &filled.path,
        1,
        Duration::ZERO,
        Duration::from_millis(50),
        1,
    )
    .expect("round");
    assert!(out.open > Duration::ZERO, "{out:?}");
}
