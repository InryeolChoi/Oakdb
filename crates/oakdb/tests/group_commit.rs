//! Group commit (issue #28, design 0021, ADR 0007): the commit thread takes
//! every commit waiting for it, up to `MAX_BATCH`, writes them to the WAL
//! at once and syncs once, then answers them all.
//!
//! Batches are made without sleeping: `SimFs::hold_syncs` holds one commit
//! in its sync while others queue up behind it, and `Db::stats().received`
//! tells the test when they are all waiting. `HeldSyncs::let_waiting_go`
//! then lets that sync go and holds the batch's own.

mod batches;

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use batches::*;
use oakdb::fs::sim::{SimFs, TornSector};
use oakdb::{Error, BATCH_SIZE_BUCKETS, CHECKPOINT_AFTER, COMMIT_THREAD, MAX_BATCH};

#[test]
fn commits_waiting_behind_a_sync_share_the_next_one() {
    let fs = SimFs::new();
    let db = open(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    let ops_while_held = thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let ops = fs.ops();
        let waiting: Vec<_> = (0..5u8)
            .map(|i| send(s, db, writing(db, &[vec![b'k', i]], b"v")))
            .collect();
        held.release();
        first.join().unwrap().unwrap();
        for commit in waiting {
            commit.join().unwrap().unwrap();
        }
        fs.ops() - ops
    });
    let after = db.stats();
    // Six commits in two batches: the first alone, then the five that
    // waited behind it, with one sync for the five.
    assert_eq!(delta(after, before), (6, 2, 2, 0), "{after:?}");
    assert_eq!(after.largest_batch, 5);
    // The first's sync, then one write and one sync for the five.
    assert_eq!(ops_while_held, 3);
    drop(db);
    let db = open(&fs);
    for i in 0..5u8 {
        assert_eq!(get(&db, &[b'k', i]), Some(b"v".to_vec()));
    }
}

#[test]
fn a_batch_holds_at_most_max_batch_commits() {
    let fs = SimFs::new();
    let db = open(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let n = u32::try_from(MAX_BATCH).unwrap() + 2;
        let start = db.stats().received;
        let waiting: Vec<_> = (0..n)
            .map(|i| {
                let txn = writing(db, &[i.to_be_bytes().to_vec()], b"v");
                s.spawn(move || txn.commit())
            })
            .collect();
        wait_received(db, start + u64::from(n));
        held.release();
        first.join().unwrap().unwrap();
        for commit in waiting {
            commit.join().unwrap().unwrap();
        }
    });
    let after = db.stats();
    assert_eq!(after.largest_batch, MAX_BATCH as u64, "{after:?}");
    // The first, a full batch, and the two left over.
    assert_eq!(after.batches - before.batches, 3, "{after:?}");
    assert_eq!(after.wal_syncs - before.wal_syncs, 3, "{after:?}");
}

/// Benchmark 0019 (issue #122): the default seats 512 commits, so 512
/// waiting commits share one batch and one sync, and the 513th does not.
#[test]
fn the_default_batch_seats_512_commits() {
    let fs = SimFs::new();
    let db = open(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let n = 513u32;
        let start = db.stats().received;
        let waiting: Vec<_> = (0..n)
            .map(|i| {
                let txn = writing(db, &[i.to_be_bytes().to_vec()], b"v");
                s.spawn(move || txn.commit())
            })
            .collect();
        wait_received(db, start + u64::from(n));
        held.release();
        first.join().unwrap().unwrap();
        for commit in waiting {
            commit.join().unwrap().unwrap();
        }
    });
    let after = db.stats();
    assert_eq!(after.largest_batch, 512, "{after:?}");
    // The first, 512 together, and the one left over.
    assert_eq!(after.batches - before.batches, 3, "{after:?}");
    assert_eq!(after.wal_syncs - before.wal_syncs, 3, "{after:?}");
}

/// Which bucket of `Stats::batch_sizes` a batch of `len` commits counts
/// in: 1, 2-3, 4-7, ..., 64-127, 128 and more.
fn bucket(len: u64) -> usize {
    usize::try_from(len.ilog2())
        .unwrap()
        .min(BATCH_SIZE_BUCKETS - 1)
}

#[test]
fn each_batch_counts_once_in_the_bucket_of_its_size() {
    // A batch of one, then one of five, then the most a batch holds.
    let fs = SimFs::new();
    let db = open(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let waiting: Vec<_> = (0..5u8)
            .map(|i| send(s, db, writing(db, &[vec![b'k', i]], b"v")))
            .collect();
        held.let_waiting_go();
        first.join().unwrap().unwrap();
        held.wait_for_sync();
        let n = u32::try_from(MAX_BATCH).unwrap();
        let start = db.stats().received;
        let full: Vec<_> = (0..n)
            .map(|i| {
                let txn = writing(db, &[i.to_be_bytes().to_vec()], b"v");
                s.spawn(move || txn.commit())
            })
            .collect();
        wait_received(db, start + u64::from(n));
        held.release();
        for commit in waiting.into_iter().chain(full) {
            commit.join().unwrap().unwrap();
        }
    });
    let after = db.stats();
    let mut grew = [0u64; BATCH_SIZE_BUCKETS];
    for (at, (a, b)) in after.batch_sizes.iter().zip(before.batch_sizes).enumerate() {
        grew[at] = a - b;
    }
    let mut want = [0u64; BATCH_SIZE_BUCKETS];
    for len in [1, 5, MAX_BATCH as u64] {
        want[bucket(len)] += 1;
    }
    assert_eq!(grew, want, "{after:?}");
    assert_eq!(after.batch_sizes.iter().sum::<u64>(), after.batches);
    assert!(
        after.wal_write_nanos > before.wal_write_nanos,
        "writing the WAL took no time: {after:?}"
    );
}

#[test]
fn the_buckets_split_at_powers_of_two() {
    assert_eq!(BATCH_SIZE_BUCKETS, 8);
    let edges = [
        (1, 0),
        (2, 1),
        (3, 1),
        (4, 2),
        (7, 2),
        (8, 3),
        (127, 6),
        (128, 7),
    ];
    for (len, at) in edges {
        assert_eq!(bucket(len), at, "batch of {len}");
    }
}

#[test]
fn of_two_commits_in_one_batch_writing_one_key_the_later_conflicts() {
    // Both began before either committed, so the second to arrive must
    // fail as it would in separate batches: otherwise it overwrites the
    // first's write without seeing it, a lost update.
    let fs = SimFs::new();
    let db = open(&fs);
    put(&db, b"k", b"0");
    let before = db.stats();
    let held = fs.hold_syncs();
    let (b, c) = thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let b = writing(db, &[b"k".to_vec()], b"b");
        let c = writing(db, &[b"k".to_vec(), b"other".to_vec()], b"c");
        let b = send(s, db, b);
        let c = send(s, db, c);
        held.release();
        first.join().unwrap().unwrap();
        (b.join().unwrap(), c.join().unwrap())
    });
    b.unwrap();
    match c {
        Err(Error::Conflict { key }) => assert_eq!(key, b"k"),
        other => panic!("expected a conflict on k, got {other:?}"),
    }
    let after = db.stats();
    assert_eq!(delta(after, before), (2, 2, 2, 1), "{after:?}");
    assert_eq!(after.largest_batch, 2);
    assert_eq!(get(&db, b"k"), Some(b"b".to_vec()));
    assert_eq!(get(&db, b"other"), None);
    drop(db);
    let db = open(&fs);
    assert_eq!(get(&db, b"k"), Some(b"b".to_vec()));
    assert_eq!(get(&db, b"other"), None);
}

#[test]
fn a_batch_shows_all_at_once_and_only_after_its_sync() {
    let fs = SimFs::new();
    let db = open(&fs);
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let b = send(s, db, writing(db, &[b"b".to_vec()], b"2"));
        let c = send(s, db, writing(db, &[b"c".to_vec()], b"3"));
        held.let_waiting_go();
        // The batch of b and c is written and held in its sync.
        assert_eq!(held.wait_for_sync().as_deref(), Some(COMMIT_THREAD));
        first.join().unwrap().unwrap();
        assert_eq!(get(db, b"a"), Some(b"1".to_vec()));
        assert_eq!(get(db, b"b"), None, "b shows before its sync");
        assert_eq!(get(db, b"c"), None, "c shows before its sync");
        held.release();
        b.join().unwrap().unwrap();
        c.join().unwrap().unwrap();
    });
    assert_eq!(get(&db, b"b"), Some(b"2".to_vec()));
    assert_eq!(get(&db, b"c"), Some(b"3".to_vec()));
}

#[test]
fn a_failed_batch_sync_leaves_every_commit_in_it_in_doubt() {
    let fs = SimFs::new();
    let db = open(&fs);
    put(&db, b"before", b"0");
    let held = fs.hold_syncs();
    let (first, batch) = thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let batch: Vec<_> = [b"b", b"c", b"d"]
            .into_iter()
            .map(|key| send(s, db, writing(db, &[key.to_vec()], b"v")))
            .collect();
        held.let_waiting_go();
        held.wait_for_sync();
        // The batch's sync fails.
        fs.fail_once_after(0);
        held.release();
        let first = first.join().unwrap();
        let batch: Vec<_> = batch.into_iter().map(|t| t.join().unwrap()).collect();
        (first, batch)
    });
    first.unwrap();
    for result in &batch {
        assert!(
            matches!(result, Err(Error::OutcomeUnknown(_))),
            "{result:?}"
        );
    }
    let mut after = db.begin();
    assert!(matches!(after.put(b"e", b"v"), Err(Error::Stopped(_))));
    assert!(matches!(after.commit(), Err(Error::Stopped(_))));
    assert!(matches!(db.checkpoint(), Err(Error::Stopped(_))));
    drop(db);
    let db = open(&fs);
    assert_eq!(get(&db, b"before"), Some(b"0".to_vec()));
    assert_eq!(get(&db, b"a"), Some(b"1".to_vec()));
    let landed: Vec<_> = [b"b", b"c", b"d"]
        .into_iter()
        .map(|key| get(&db, key).is_some())
        .collect();
    assert!(
        landed.iter().all(|&l| l) || landed.iter().all(|&l| !l),
        "half a batch landed: {landed:?}"
    );
    assert_eq!(get(&db, b"e"), None);
}

/// Values that show where each commit is in the WAL.
const SECOND: &[u8] = b"second-commit-value";
const THIRD: &[u8] = b"third-commit-value";

#[test]
fn a_checkpoint_request_cuts_a_batch() {
    // A checkpoint runs after the commits sent before it and before the
    // ones sent after it, so it ends one batch and the next begins.
    let fs = SimFs::new();
    let db = open(&fs);
    let before = db.stats();
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let first = hold_first(s, db, &held, b"a", b"1");
        let second = send(s, db, writing(db, &[b"b".to_vec()], SECOND));
        let start = db.stats().received;
        let checkpoint = s.spawn(move || db.checkpoint());
        wait_received(db, start + 1);
        let third = send(s, db, writing(db, &[b"c".to_vec()], THIRD));
        held.release();
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
        checkpoint.join().unwrap().unwrap();
        third.join().unwrap().unwrap();
    });
    let after = db.stats();
    assert_eq!(after.batches - before.batches, 3, "{after:?}");
    assert_eq!(after.largest_batch, 1, "{after:?}");
    // The checkpoint emptied the WAL of the second commit; the third came
    // after it. All three keys share one leaf, so the third's page image
    // holds the second's value too, but only once: had the checkpoint run
    // before the second, the WAL would hold the second's own image as
    // well, and had it run after the third, neither.
    let wal = wal_bytes(&fs);
    assert!(
        find(&wal, THIRD).is_some(),
        "the checkpoint ran after the third"
    );
    let seconds = wal.windows(SECOND.len()).filter(|w| *w == SECOND).count();
    assert_eq!(seconds, 1, "the checkpoint ran before the second");
}

#[test]
fn a_commit_is_answered_before_the_checkpoint_it_sets_off() {
    // The batch is durable once synced: its answer does not wait for the
    // checkpoint that follows it (design 0021 G6).
    let fs = SimFs::new();
    let db = open(&fs);
    let value = vec![7; 3000];
    let mut i = 0u32;
    while wal_bytes(&fs).len() as u64 <= CHECKPOINT_AFTER - 256 * 1024 {
        let mut txn = db.begin();
        for _ in 0..16 {
            txn.put(&i.to_be_bytes(), &value).unwrap();
            i += 1;
        }
        txn.commit().unwrap();
    }
    let held = fs.hold_syncs();
    thread::scope(|s| {
        let db = &db;
        let (done, answered) = mpsc::channel();
        let mut txn = db.begin();
        for k in 0..100u32 {
            txn.put(&(i + k).to_be_bytes(), &value).unwrap();
        }
        s.spawn(move || {
            let _ = done.send(txn.commit());
        });
        // The commit's sync, then the checkpoint's first.
        held.wait_for_sync();
        held.let_waiting_go();
        held.wait_for_sync();
        let answer = answered.recv_timeout(Duration::from_secs(3));
        held.release();
        assert!(
            matches!(answer, Ok(Ok(()))),
            "the commit waited for the checkpoint: {answer:?}"
        );
    });
    // The sync held after the commit's was the checkpoint's. A checkpoint
    // asked for now runs after it, and finds the WAL empty.
    db.checkpoint().unwrap();
    assert!(wal_bytes(&fs).len() < 1024);
}

#[test]
fn the_judge_tells_each_way_of_breaking() {
    let base: Model = [(b"x".to_vec(), b"0".to_vec())].into();
    let tried = |result| Tried {
        keys: vec![b"a".to_vec(), b"b".to_vec()],
        value: b"v".to_vec(),
        result,
    };
    let unknown = || Err(Error::OutcomeUnknown(std::io::Error::other("x").into()));
    let with = |keys: &[&[u8]]| {
        let mut m = base.clone();
        m.extend(keys.iter().map(|k| (k.to_vec(), b"v".to_vec())));
        m
    };
    assert!(judge(&with(&[b"a", b"b"]), &base, &[tried(Ok(()))]).is_ok());
    assert!(judge(&with(&[b"a"]), &base, &[tried(Ok(()))]).is_err());
    assert!(judge(&with(&[]), &base, &[tried(unknown())]).is_ok());
    assert!(judge(&with(&[b"a", b"b"]), &base, &[tried(unknown())]).is_ok());
    assert!(judge(&with(&[b"b"]), &base, &[tried(unknown())]).is_err());
    assert!(judge(
        &with(&[b"a"]),
        &base,
        &[tried(Err(Error::Conflict { key: vec![] }))]
    )
    .is_err());
    assert!(judge(&with(&[b"z"]), &base, &[]).is_err());
    assert!(judge(&Model::new(), &base, &[]).is_err());
}

#[test]
fn a_power_cut_anywhere_in_a_batch_keeps_acknowledged_commits_and_whole_batches() {
    // Ops after the first commit's sync is let go: its sync, the batch's
    // write, the batch's sync. Cut the power at each, and once past them.
    for cut in 0..4 {
        for seed in 0..12u64 {
            let fs = SimFs::new();
            if seed % 2 == 1 {
                fs.set_torn_sector(TornSector::Garbled);
            }
            let db = open(&fs);
            put(&db, b"before", b"0");
            let base = all(&db);
            let held = fs.hold_syncs();
            let tried = thread::scope(|s| {
                let db = &db;
                let first_keys = keys_of(0, 0);
                let first = s.spawn({
                    let txn = writing(db, &first_keys, b"first");
                    move || txn.commit()
                });
                held.wait_for_sync();
                let batch: Vec<_> = (1..4u8)
                    .map(|t| {
                        let keys = keys_of(t, 0);
                        let value = vec![b'v', t];
                        let handle = send(s, db, writing(db, &keys, &value));
                        (keys, value, handle)
                    })
                    .collect();
                fs.fail_after(cut);
                held.release();
                let mut tried = vec![Tried {
                    keys: first_keys,
                    value: b"first".to_vec(),
                    result: first.join().unwrap(),
                }];
                tried.extend(batch.into_iter().map(|(keys, value, h)| Tried {
                    keys,
                    value,
                    result: h.join().unwrap(),
                }));
                tried
            });
            drop(db);
            fs.crash(seed);
            let db = open(&fs);
            let got = all(&db);
            if let Err(e) = judge(&got, &base, &tried) {
                panic!("cut {cut}, seed {seed}: {e}");
            }
            // The batch lands whole or not at all: it is one WAL commit.
            let landed: Vec<bool> = tried[1..]
                .iter()
                .map(|t| got.get(&t.keys[0]) == Some(&t.value))
                .collect();
            assert!(
                landed.iter().all(|&l| l) || landed.iter().all(|&l| !l),
                "cut {cut}, seed {seed}: half a batch landed: {landed:?}"
            );
        }
    }
}

#[test]
fn power_cuts_among_threads_keep_every_acknowledged_commit() {
    power_cuts_among_threads(open);
}
