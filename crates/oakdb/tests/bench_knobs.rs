//! Group commit turned off, for the benchmark's "off" line (issue #30,
//! design 0026 Q5, C6): a database whose batches hold one commit each.
//! Built only with the `bench-knobs` feature (`required-features` in
//! Cargo.toml), so a build without it lists this test as skipped instead
//! of leaving these out unseen (PR #83 review S2).

mod batches;

use std::thread;

use batches::{delta, hold_first, power_cuts_among_threads, send, writing};
use oakdb::fs::sim::SimFs;
use oakdb::Db;

/// A database whose batches hold one commit each.
fn open_one_at_a_time(fs: &SimFs) -> Db<SimFs> {
    Db::open_with_max_batch(fs.clone(), "/oak", 1).unwrap()
}

#[test]
fn with_batches_of_one_every_commit_has_its_own_sync() {
    let fs = SimFs::new();
    let db = open_one_at_a_time(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let waiting: Vec<_> = (0..5u8)
            .map(|i| send(s, db, writing(db, &[vec![b'k', i]], b"v")))
            .collect();
        held.release();
        first.join().unwrap().unwrap();
        for commit in waiting {
            commit.join().unwrap().unwrap();
        }
    });
    let after = db.stats();
    // Five waited behind the first, yet each went on its own.
    assert_eq!(delta(after, before), (6, 6, 6, 0), "{after:?}");
    assert_eq!(after.largest_batch, 1);
    assert_eq!(after.batch_sizes[0] - before.batch_sizes[0], 6);
}

#[test]
fn with_batches_of_one_power_cuts_keep_every_acknowledged_commit() {
    power_cuts_among_threads(open_one_at_a_time);
}

#[test]
#[should_panic(expected = "at least one")]
fn a_batch_cannot_hold_no_commit() {
    let _ = Db::open_with_max_batch(SimFs::new(), "/oak", 0);
}
