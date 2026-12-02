//! Blind tests of ticket 18 (issue #30, design 0026) on the engine side:
//! the `bench-knobs` seat count (Q5, C6) and the new `Stats` counters
//! (Q1, M2, M3, C5). Written from the design alone, without reading the
//! implementation.
#![cfg(feature = "bench-knobs")]

use std::collections::BTreeSet;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::sim::{HeldSyncs, SimFs};
use oakdb::fs::Fs;
use oakdb::{Db, Stats, BATCH_SIZE_BUCKETS, MAX_BATCH};

const WAIT: Duration = Duration::from_secs(10);

fn open_seats(fs: &SimFs, seats: usize) -> Db<SimFs> {
    Db::open_with_max_batch(fs.clone(), "/oak", seats).unwrap()
}

fn put<F: Fs>(db: &Db<F>, key: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, b"v").unwrap();
    txn.commit().unwrap();
}

fn wait_received<F: Fs>(db: &Db<F>, n: u64) {
    let deadline = Instant::now() + WAIT;
    while db.stats().received < n {
        assert!(Instant::now() < deadline, "never queued: {:?}", db.stats());
        thread::sleep(Duration::from_millis(1));
    }
}

/// The bucket a batch of `len` falls in, written out from the design's
/// list "1, 2-3, 4-7, ..., 64-127, 128 or more" (M3), not computed by log.
fn expected_bucket(len: u64) -> usize {
    match len {
        1 => 0,
        2..=3 => 1,
        4..=7 => 2,
        8..=15 => 3,
        16..=31 => 4,
        32..=63 => 5,
        64..=127 => 6,
        _ => 7,
    }
}

fn diff(after: Stats, before: Stats) -> (u64, u64, u64, [u64; BATCH_SIZE_BUCKETS]) {
    let mut buckets = [0; BATCH_SIZE_BUCKETS];
    for (i, b) in buckets.iter_mut().enumerate() {
        *b = after.batch_sizes[i] - before.batch_sizes[i];
    }
    (
        after.commits - before.commits,
        after.batches - before.batches,
        after.wal_syncs - before.wal_syncs,
        buckets,
    )
}

/// Makes one batch of exactly each length in `lens`, in order, on a
/// database whose seats are at least the largest length. A first commit
/// is held in its sync while each batch queues behind it.
fn make_batches(fs: &SimFs, db: &Db<SimFs>, held: &HeldSyncs, lens: &[u32]) {
    thread::scope(|s| {
        let first = s.spawn(|| put(db, b"first"));
        held.wait_for_sync();
        let mut handles = vec![first];
        for (round, &n) in lens.iter().enumerate() {
            let start = db.stats().received;
            for i in 0..n {
                let key = [&(round as u32).to_be_bytes()[..], &i.to_be_bytes()[..]].concat();
                handles.push(s.spawn(move || put(db, &key)));
            }
            wait_received(db, start + u64::from(n));
            // The sync in front goes; the batch just queued takes its own
            // sync and is held there.
            held.let_waiting_go();
            held.wait_for_sync();
        }
        held.let_waiting_go();
        for h in handles {
            h.join().unwrap();
        }
    });
    let _ = fs;
}

/// Design 0026 Q15 blind example: "with one seat, `wal_syncs == commits`" (queued commits do not share a sync).
#[test]
fn one_seat_gives_one_sync_per_commit_even_when_commits_queue() {
    let fs = SimFs::new();
    let db = open_seats(&fs, 1);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = s.spawn(move || put(db, b"first"));
        held.wait_for_sync();
        let start = db.stats().received;
        let waiting: Vec<_> = (0..6u8)
            .map(|i| s.spawn(move || put(db, &[b'k', i])))
            .collect();
        wait_received(db, start + 6);
        held.release();
        first.join().unwrap();
        for w in waiting {
            w.join().unwrap();
        }
    });
    let after = db.stats();
    let (commits, batches, syncs, buckets) = diff(after, before);
    assert_eq!(commits, 7, "{after:?}");
    assert_eq!(
        syncs, commits,
        "one seat must mean one sync a commit: {after:?}"
    );
    assert_eq!(batches, commits, "{after:?}");
    assert_eq!(after.largest_batch, 1, "{after:?}");
    assert_eq!(buckets[0], 7, "{after:?}");
    assert_eq!(buckets[1..].iter().sum::<u64>(), 0, "{after:?}");
}

/// Design 0026 Q15 blind example: "with one seat, `wal_syncs == commits`" under free-running threads.
#[test]
fn one_seat_gives_one_sync_per_commit_under_many_threads() {
    let fs = SimFs::new();
    fs.set_sync_delay(Duration::from_micros(200));
    let db = open_seats(&fs, 1);
    let before = db.stats();
    thread::scope(|s| {
        for t in 0..8u8 {
            let db = &db;
            s.spawn(move || {
                for i in 0..10u8 {
                    put(db, &[t, i]);
                }
            });
        }
    });
    let after = db.stats();
    let (commits, batches, syncs, _) = diff(after, before);
    assert_eq!(commits, 80, "{after:?}");
    assert_eq!(syncs, commits, "{after:?}");
    assert_eq!(batches, commits, "{after:?}");
    assert_eq!(after.largest_batch, 1, "{after:?}");
}

/// Design 0026 M3/C5: a batch counts in bucket 1, 2-3, 4-7, ..., 64-127, 128+ by its size.
#[test]
fn every_batch_lands_in_the_bucket_of_its_size() {
    let lens = [2u32, 3, 4, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128];
    let fs = SimFs::new();
    let db = open_seats(&fs, MAX_BATCH);
    let before = db.stats();
    let held = fs.hold_syncs();
    make_batches(&fs, &db, &held, &lens);
    held.release();
    let after = db.stats();
    let (commits, batches, _, buckets) = diff(after, before);
    let mut want = [0u64; BATCH_SIZE_BUCKETS];
    want[expected_bucket(1)] += 1; // the first, alone
    for &n in &lens {
        want[expected_bucket(u64::from(n))] += 1;
    }
    assert_eq!(buckets, want, "{after:?}");
    assert_eq!(batches, 1 + lens.len() as u64, "{after:?}");
    assert_eq!(commits, 1 + lens.iter().map(|&n| u64::from(n)).sum::<u64>());
    assert_eq!(after.largest_batch, 128, "{after:?}");
}

/// Design 0026 Q15 blind example: "the sum of the batch-size buckets equals `batches`".
#[test]
fn the_buckets_add_up_to_the_batches() {
    let fs = SimFs::new();
    fs.set_sync_delay(Duration::from_micros(300));
    let db = open_seats(&fs, MAX_BATCH);
    thread::scope(|s| {
        for t in 0..16u8 {
            let db = &db;
            s.spawn(move || {
                for i in 0..15u8 {
                    put(db, &[t, i]);
                }
            });
        }
    });
    let st = db.stats();
    assert_eq!(st.batch_sizes.iter().sum::<u64>(), st.batches, "{st:?}");
    assert!(st.largest_batch <= MAX_BATCH as u64, "{st:?}");
    assert!(st.largest_batch >= 1, "{st:?}");
    assert_eq!(st.batch_sizes.len(), BATCH_SIZE_BUCKETS);
}

/// Design 0026 Q5: the knob caps a batch at the seats given (here 4), so more queued commits split.
#[test]
fn a_batch_never_exceeds_the_seats_given() {
    let fs = SimFs::new();
    let db = open_seats(&fs, 4);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = s.spawn(move || put(db, b"first"));
        held.wait_for_sync();
        let start = db.stats().received;
        let waiting: Vec<_> = (0..10u8)
            .map(|i| s.spawn(move || put(db, &[b'k', i])))
            .collect();
        wait_received(db, start + 10);
        held.release();
        first.join().unwrap();
        for w in waiting {
            w.join().unwrap();
        }
    });
    let after = db.stats();
    let (commits, batches, syncs, buckets) = diff(after, before);
    assert_eq!(commits, 11);
    assert_eq!(after.largest_batch, 4, "{after:?}");
    // 1 alone, then 10 waiting in batches of at most 4: 4, 4, 2.
    assert_eq!(batches, 4, "{after:?}");
    assert_eq!(syncs, 4, "{after:?}");
    assert_eq!(buckets.iter().sum::<u64>(), batches);
    assert_eq!(buckets[expected_bucket(4)], 2, "{after:?}");
}

/// Cargo.toml for `bench-knobs`: "even when on, a database opened the usual way has batches of `MAX_BATCH`".
#[test]
fn the_usual_open_still_groups_commits_with_the_feature_on() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), "/oak").unwrap();
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = s.spawn(move || put(db, b"first"));
        held.wait_for_sync();
        let start = db.stats().received;
        let waiting: Vec<_> = (0..10u8)
            .map(|i| s.spawn(move || put(db, &[b'k', i])))
            .collect();
        wait_received(db, start + 10);
        held.release();
        first.join().unwrap();
        for w in waiting {
            w.join().unwrap();
        }
    });
    let after = db.stats();
    let (_, batches, syncs, _) = diff(after, before);
    assert_eq!(after.largest_batch, 10, "{after:?}");
    assert_eq!(batches, 2, "{after:?}");
    assert_eq!(syncs, 2, "{after:?}");
}

/// Design 0026 Q1/M2: `wal_write_nanos` adds up the time each batch spends writing and syncing the WAL.
#[test]
fn sync_time_accumulates_across_batches() {
    let fs = SimFs::new();
    let db = open_seats(&fs, 1);
    fs.set_sync_delay(Duration::from_millis(5));
    let before = db.stats();
    for i in 0..3u8 {
        put(&db, &[i]);
    }
    let mid = db.stats();
    for i in 3..6u8 {
        put(&db, &[i]);
    }
    let after = db.stats();
    let first = mid.wal_write_nanos - before.wal_write_nanos;
    let second = after.wal_write_nanos - mid.wal_write_nanos;
    // Three commits, one sync each, each sync at least 5 ms.
    assert!(first >= 15_000_000, "first three took {first} ns: {mid:?}");
    assert!(
        second >= 15_000_000,
        "next three took {second} ns: {after:?}"
    );
}

/// Design 0026 C6: "with one seat the random power-loss experiment still passes" (answered commits survive).
#[test]
fn one_seat_keeps_every_answered_commit_through_power_loss() {
    for seed in 0..24u64 {
        let fs = SimFs::new();
        let db = open_seats(&fs, 1);
        // Cut the disk somewhere in the middle of the run, then the power.
        fs.fail_after(5 + seed * 7);
        let answered = Mutex::new(BTreeSet::new());
        thread::scope(|s| {
            for t in 0..4u8 {
                let db = &db;
                let answered = &answered;
                s.spawn(move || {
                    for i in 0..8u8 {
                        let key = [t, i];
                        let mut txn = db.begin();
                        if txn.put(&key, &[t ^ i; 40]).is_err() {
                            return;
                        }
                        if txn.commit().is_ok() {
                            answered.lock().unwrap().insert(key);
                        }
                    }
                });
            }
        });
        drop(db);
        fs.crash(seed);
        let db = open_seats(&fs, 1);
        let txn = db.begin();
        for key in answered.into_inner().unwrap() {
            let got = txn.get(&key).unwrap();
            assert_eq!(
                got,
                Some(vec![key[0] ^ key[1]; 40]),
                "seed {seed}, key {key:?}"
            );
        }
    }
}

/// Design 0026 Q5 (a train with seats): zero seats would take no commit, so opening with 0 is refused.
#[test]
fn zero_seats_are_refused() {
    let fs = SimFs::new();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        Db::open_with_max_batch(fs.clone(), "/oak", 0)
    }));
    match result {
        Err(_) => {}     // refused by a panic
        Ok(Err(_)) => {} // refused by an error
        Ok(Ok(db)) => {
            // Not refused: show that it would hang or misbehave.
            drop(db);
            panic!("open_with_max_batch(.., 0) was accepted");
        }
    }
}
