//! Blind tests for the chunked tree (issue #139, design 0041), written from
//! the spec alone by a tester who did not read the implementation.
//!
//! The tree's pages now live in shared chunks of 256 pages. Nothing outside
//! the engine should notice, so these tests drive the public API across
//! chunk boundaries (256, 512, 1024+ pages) and under snapshots (design
//! 0015), page reuse (ADR 0009) and checkpoint/reopen.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use oakdb::fs::sim::SimFs;
use oakdb::fs::Fs;
use oakdb::{Db, Txn};

/// Pages per chunk (design 0041, fixed at 256).
const CHUNK: u64 = 256;
const PAGE: usize = 4096;

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn dir() -> PathBuf {
    PathBuf::from("/oak")
}

fn open(fs: &SimFs) -> Db<SimFs> {
    Db::open_with(fs.clone(), dir()).unwrap()
}

fn key(i: u32) -> Vec<u8> {
    format!("k{i:07}").into_bytes()
}

/// An inline value (key + value stays under MAX_ENTRY_LEN = 1006).
fn val(i: u32, gen: u32) -> Vec<u8> {
    let head = format!("v{i}-g{gen}-");
    let mut v = head.into_bytes();
    let seed = (i.wrapping_mul(31) ^ gen) as u8;
    v.extend((0..700).map(|j| seed.wrapping_add((j % 251) as u8)));
    v
}

fn long(seed: u32, len: usize) -> Vec<u8> {
    let mut v: Vec<u8> = (0..len)
        .map(|i| (seed as u8).wrapping_add((i % 253) as u8) ^ ((i / 4096) as u8))
        .collect();
    v[..4].copy_from_slice(&seed.to_le_bytes());
    v
}

fn check_all<F: Fs>(txn: &Txn<'_, F>, model: &Model) {
    for (k, v) in model {
        let got = txn.get(k).unwrap();
        assert!(
            got.as_deref() == Some(v.as_slice()),
            "key {:?} differs",
            String::from_utf8_lossy(k)
        );
    }
    let n = txn.scan::<&[u8]>(..).map(Result::unwrap).count();
    assert_eq!(n, model.len(), "scan count");
}

fn check_db<F: Fs>(db: &Db<F>, model: &Model) {
    check_all(&db.begin(), model);
}

/// Inserts keys in commits of `per` until `page_count` passes `target`.
fn grow_to<F: Fs>(db: &Db<F>, model: &mut Model, next: &mut u32, target: u64, per: u32) {
    while db.page_count() <= target {
        let mut t = db.begin();
        for _ in 0..per {
            let (k, v) = (key(*next), val(*next, 0));
            t.put(&k, &v).unwrap();
            model.insert(k, v);
            *next += 1;
        }
        t.commit().unwrap();
    }
}

#[test]
fn growing_past_256_512_1024_pages_keeps_every_value_through_reopen_and_checkpoint() {
    let fs = SimFs::new();
    let mut model = Model::new();
    let mut next = 0;
    {
        let db = open(&fs);
        for target in [CHUNK, 2 * CHUNK, 4 * CHUNK + 50] {
            grow_to(&db, &mut model, &mut next, target, 200);
            check_db(&db, &model);
        }
        assert!(db.page_count() > 4 * CHUNK);
        db.close().unwrap();
    }
    {
        let db = open(&fs);
        check_db(&db, &model);
        db.checkpoint().unwrap();
        check_db(&db, &model);
        // Overwrite every 3rd key, touching pages in every chunk.
        let mut t = db.begin();
        for i in (0..next).step_by(3) {
            let v = val(i, 1);
            t.put(&key(i), &v).unwrap();
            model.insert(key(i), v);
        }
        t.commit().unwrap();
        check_db(&db, &model);
        db.checkpoint().unwrap();
        db.close().unwrap();
    }
    let db = open(&fs);
    check_db(&db, &model);
}

#[test]
fn snapshot_keeps_old_values_after_many_commits_across_chunks() {
    let fs = SimFs::new();
    let db = open(&fs);
    let mut model = Model::new();
    let mut next = 0;
    grow_to(&db, &mut model, &mut next, 4 * CHUNK + 50, 250);
    let old = model.clone();
    let snap = db.begin();

    // Many small commits, each touching a key in a different region (so
    // different chunks), plus some in the same region repeatedly.
    let n = next;
    for round in 1..=60u32 {
        let mut t = db.begin();
        for step in 0..5u32 {
            let i = (round * 7919 + step * (n / 5)) % n;
            let v = val(i, round);
            t.put(&key(i), &v).unwrap();
            model.insert(key(i), v);
        }
        // Same region, again and again.
        let v = val(3, round);
        t.put(&key(3), &v).unwrap();
        model.insert(key(3), v);
        if round % 10 == 0 {
            t.delete(&key(round)).unwrap();
            model.remove(&key(round));
        }
        t.commit().unwrap();
    }
    // Grow by another chunk while the snapshot lives.
    let before = next;
    grow_to(&db, &mut model, &mut next, db.page_count() + CHUNK, 250);
    assert!(next > before);

    check_all(&snap, &old);
    check_db(&db, &model);
    drop(snap);
    db.checkpoint().unwrap();
    db.close().unwrap();
    check_db(&open(&fs), &model);
}

#[test]
fn freed_pages_reused_in_same_commit_leave_a_held_snapshot_intact() {
    let fs = SimFs::new();
    let db = open(&fs);
    let len = 200 * PAGE; // ~200 overflow pages per value
    let mut model = Model::new();
    let mut t = db.begin();
    for s in 0..6u32 {
        let v = long(s, len);
        t.put(&key(s), &v).unwrap();
        model.insert(key(s), v);
    }
    t.commit().unwrap();
    assert!(db.page_count() > 4 * CHUNK);
    let old = model.clone();
    let snap = db.begin();
    let pages_before = db.page_count();

    // One commit: free three values and write three same-sized new ones.
    let mut t = db.begin();
    for s in 0..3u32 {
        t.delete(&key(s)).unwrap();
        model.remove(&key(s));
    }
    for s in 100..103u32 {
        let v = long(s, len);
        t.put(&key(s), &v).unwrap();
        model.insert(key(s), v);
    }
    t.commit().unwrap();

    // Overwrite the rest in place (their pages freed and reused).
    for s in 3..6u32 {
        let v = long(s + 1000, len);
        let mut t = db.begin();
        t.put(&key(s), &v).unwrap();
        t.commit().unwrap();
        model.insert(key(s), v);
    }

    check_all(&snap, &old);
    check_db(&db, &model);
    // Reuse: the file should not have grown by anything like 6 values.
    let grown = db.page_count() - pages_before;
    assert!(
        grown < 3 * 200,
        "page_count grew by {grown}: freed pages seem not reused"
    );
    drop(snap);
    db.checkpoint().unwrap();
    db.close().unwrap();
    check_db(&open(&fs), &model);
}

#[test]
fn overflow_values_spanning_chunk_boundaries_read_back_intact() {
    let fs = SimFs::new();
    let mut model = Model::new();
    {
        let db = open(&fs);
        // A few small keys first so the overflow chains start off-boundary.
        let mut t = db.begin();
        for i in 0..20u32 {
            t.put(&key(i), &val(i, 0)).unwrap();
            model.insert(key(i), val(i, 0));
        }
        t.commit().unwrap();
        // Sizes chosen so chains cross 256-page boundaries at odd offsets.
        for (s, pages) in [(500u32, 300usize), (501, 257), (502, 511), (503, 1)] {
            let v = long(s, pages * PAGE + 123);
            let mut t = db.begin();
            t.put(&key(s), &v).unwrap();
            t.commit().unwrap();
            model.insert(key(s), v);
        }
        assert!(db.page_count() > 4 * CHUNK);
        check_db(&db, &model);
        db.close().unwrap();
    }
    {
        let db = open(&fs);
        check_db(&db, &model);
        db.checkpoint().unwrap();
        check_db(&db, &model);
        db.close().unwrap();
    }
    check_db(&open(&fs), &model);
}

#[test]
fn concurrent_writers_and_readers_see_consistent_snapshots() {
    let fs = SimFs::new();
    let db = open(&fs);
    const WRITERS: u32 = 4;
    const PAIRS: u32 = 40;
    const ROUNDS: u32 = 15;
    let filler = vec![7u8; 600];
    // Preload so the tree spans several chunks.
    let mut model = Model::new();
    let mut next = 1_000_000;
    grow_to(&db, &mut model, &mut next, 2 * CHUNK + 20, 250);

    let pair_key = |w: u32, p: u32, side: u8| format!("w{w}-p{p:03}-{}", side as char).into_bytes();
    let pair_val = |round: u32, filler: &[u8]| {
        let mut v = round.to_le_bytes().to_vec();
        v.extend_from_slice(filler);
        v
    };
    let done = AtomicBool::new(false);

    std::thread::scope(|s| {
        let mut writers = Vec::new();
        for w in 0..WRITERS {
            let (db, filler) = (&db, &filler);
            writers.push(s.spawn(move || {
                for round in 1..=ROUNDS {
                    let mut t = db.begin();
                    for p in 0..PAIRS {
                        let v = pair_val(round, filler);
                        t.put(&pair_key(w, p, b'a'), &v).unwrap();
                        t.put(&pair_key(w, p, b'b'), &v).unwrap();
                    }
                    // Each writer owns its keys, so no conflicts expected.
                    t.commit().unwrap();
                }
            }));
        }
        for _ in 0..3 {
            let (db, done) = (&db, &done);
            s.spawn(move || {
                let mut last = [0u32; WRITERS as usize];
                while !done.load(Ordering::Acquire) {
                    let t = db.begin();
                    for w in 0..WRITERS {
                        let mut round_seen = None;
                        for p in 0..PAIRS {
                            let a = t.get(&pair_key(w, p, b'a')).unwrap();
                            let b = t.get(&pair_key(w, p, b'b')).unwrap();
                            assert_eq!(a, b, "torn pair w{w} p{p}");
                            let r = a.map(|v| u32::from_le_bytes(v[..4].try_into().unwrap()));
                            match round_seen {
                                None => round_seen = Some(r),
                                Some(prev) => assert_eq!(prev, r, "torn commit w{w}"),
                            }
                        }
                        let r = round_seen.flatten().unwrap_or(0);
                        assert!(r >= last[w as usize], "went back in time w{w}");
                        last[w as usize] = r;
                    }
                    // Re-reading the same snapshot gives the same answer.
                    let again = t.get(&pair_key(0, 0, b'a')).unwrap();
                    assert_eq!(again, t.get(&pair_key(0, 0, b'b')).unwrap());
                }
            });
        }
        for h in writers {
            h.join().unwrap();
        }
        done.store(true, Ordering::Release);
    });

    let t = db.begin();
    for w in 0..WRITERS {
        for p in 0..PAIRS {
            let v = t.get(&pair_key(w, p, b'a')).unwrap().unwrap();
            assert_eq!(u32::from_le_bytes(v[..4].try_into().unwrap()), ROUNDS);
        }
    }
    for (k, v) in &model {
        assert_eq!(t.get(k).unwrap().as_deref(), Some(v.as_slice()));
    }
}
