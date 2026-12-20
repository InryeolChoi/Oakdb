//! Old blocks past the end of the WAL (issue #123, design 0039).
//!
//! On ext4 in writeback mode a power cut can leave a file longer, with
//! old blocks where its new bytes would be. Commits go at the end of the
//! WAL, so reopening reads them. Each test here makes one case of design
//! 0039 section 2-2 happen on the simulated disk, and checks what
//! reopening does with it:
//!
//! - A, B, C, D: zeros, random bytes, a record of an older WAL, and a copy
//!   of an earlier record in a later place are refused by the crc chain.
//! - F, G, H: the holes design 0039 found, closed by a database id and a
//!   salt in the WAL header (#140, design 0040). A commit opening cut off
//!   does not come back after a second crash, another database's commit
//!   is not replayed, and another database's header alone in an emptied
//!   WAL counts as no header.
//! - A whole WAL of another database is refused (design 0040 Q4).
//!
//! The old bytes come in sectors (the harsh grain, design 0039 Q5) unless
//! a test says otherwise: a record starts on a block boundary only by
//! chance, and with whole blocks the block that holds the end reads as
//! zeros.

use std::ops::Range;
use std::path::{Path, PathBuf};

use oakdb::cut::{parts, Part};
use oakdb::fs::sim::{CrashReport, Grain, GrownBytes, Landing, SimFs, Stale, StaleFrom};
use oakdb::fs::{Fs, FsFile};
use oakdb::{Db, CUT_FILE, WAL_FILE};

const DIR: &str = "/oak";
const OTHER: &str = "/other";
/// Crash seeds tried before a test gives up finding the landing it needs.
const TRIES: u64 = 500;

fn wal_of(dir: &str) -> PathBuf {
    Path::new(dir).join(WAL_FILE)
}

fn stale(grain: Grain, from: StaleFrom) -> GrownBytes {
    GrownBytes::Stale(Stale { grain, from })
}

fn sectors(from: StaleFrom) -> GrownBytes {
    stale(Grain::Sector, from)
}

fn put(db: &Db<SimFs>, key: &str, value: &str) -> oakdb::Result<()> {
    let mut txn = db.begin();
    txn.put(key.as_bytes(), value.as_bytes())?;
    txn.commit()
}

fn get(db: &Db<SimFs>, key: &str) -> Option<String> {
    let value = db.begin().get(key.as_bytes()).unwrap()?;
    Some(String::from_utf8(value).unwrap())
}

/// Commits `key = value` with the power cut in its sync: the commit's
/// bytes are written to the WAL and never synced. Returns the operations
/// the write may have been, for a [`StaleFrom::Copy`] of its blocks.
fn cut_in_commit(fs: &SimFs, db: &Db<SimFs>, key: &str, value: &str) -> Range<u64> {
    let before = fs.ops();
    fs.fail_after(1);
    assert!(
        put(db, key, value).is_err(),
        "the power was to go in the sync"
    );
    before + 1..before + 2
}

/// The whole file at `path`.
fn contents(fs: &SimFs, path: &Path) -> Vec<u8> {
    let file = fs.open(path).unwrap();
    let mut bytes = vec![0; file.size().unwrap() as usize];
    file.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

/// Whether the crash left old bytes past the end of the WAL in `dir`.
fn stale_wal(report: &CrashReport, dir: &str) -> bool {
    report
        .writes
        .iter()
        .any(|w| w.path == wal_of(dir) && matches!(w.landing, Landing::Stale { .. }))
}

/// Whether the crash lost the write to the WAL in `dir` whole.
fn lost_wal(report: &CrashReport, dir: &str) -> bool {
    report
        .writes
        .iter()
        .any(|w| w.path == wal_of(dir) && w.landing == Landing::Lost)
}

/// The bytes of the one piece in the cut file `bytes` (design 0043).
fn cut_piece(bytes: &[u8]) -> Vec<u8> {
    match &parts(bytes)[..] {
        [Part::Piece { body, .. }] => body.to_vec(),
        other => panic!("the cut file holds one piece, not {other:?}"),
    }
}

/// The first crash seed for which `scenario` returns something: it plays
/// the case from scratch and returns `None` if the crash did not land the
/// way the case needs.
fn first<T>(mut scenario: impl FnMut(u64) -> Option<T>) -> T {
    (0..TRIES)
        .find_map(&mut scenario)
        .unwrap_or_else(|| panic!("no crash seed below {TRIES} landed as the case needs"))
}

/// A, B, C, D: a database with `k1 = one` in an acknowledged commit, and
/// `k2 = two` cut short in its sync; the WAL grew by the length of that
/// commit, filled as `grown` says. `prepare` runs on the opened database
/// first and returns what `grown` needs. Reopens, checks the promise, and
/// returns what opening cut off the WAL (the old bytes it refused).
fn refused<P>(
    prepare: impl Fn(&SimFs, &Db<SimFs>) -> P,
    mut grown: impl FnMut(&P) -> GrownBytes,
) -> Vec<u8> {
    first(|seed| {
        let fs = SimFs::new();
        // On from the start, so the disk remembers every block.
        fs.set_grown_bytes(sectors(StaleFrom::Zeros));
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        put(&db, "k1", "one").unwrap();
        let prepared = prepare(&fs, &db);
        fs.set_grown_bytes(grown(&prepared));
        cut_in_commit(&fs, &db, "k2", "two");
        drop(db);
        let report = fs.crash(seed);
        if !stale_wal(&report, DIR) {
            return None;
        }
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        assert_eq!(get(&db, "k1").as_deref(), Some("one"), "seed {seed}");
        assert_eq!(get(&db, "k2"), None, "seed {seed}: old bytes were replayed");
        drop(db);
        Some(cut_piece(&contents(&fs, &Path::new(DIR).join(CUT_FILE))))
    })
}

#[test]
fn a_zeros_grown_tail_is_refused() {
    let cut = refused(|_, _| (), |_| sectors(StaleFrom::Zeros));
    assert!(!cut.is_empty() && cut.iter().all(|&b| b == 0));
}

#[test]
fn a_random_grown_tail_is_refused() {
    let cut = refused(|_, _| (), |_| sectors(StaleFrom::Random));
    assert!(cut.iter().any(|&b| b != 0));
}

/// C: the first record of an older WAL of this database in the very place
/// it was written, right after the header: the header of the WAL that
/// follows the checkpoint differs only in its checkpoint number, and so
/// does every crc chained on from it.
#[test]
fn a_record_of_an_older_wal_in_its_own_place_is_refused() {
    let mut older_record = Vec::new();
    let cut = refused(
        |fs, db| {
            // The WAL before the checkpoint: header, creation, `k1`.
            let before = contents(fs, &wal_of(DIR));
            let ops = 0..fs.ops() + 1;
            db.checkpoint().unwrap();
            (before, ops)
        },
        |(before, ops)| {
            older_record = before.clone();
            sectors(StaleFrom::Copy {
                path: wal_of(DIR),
                shift: 0,
                ops: ops.clone(),
            })
        },
    );
    // The old bytes were the older WAL's records from byte 36 on.
    assert_eq!(cut, older_record[36..36 + cut.len()]);
}

/// The header is 36 bytes, and the first commit (the creation) is 4146.
const FIRST_RECORD: u64 = 36;

/// D: the first record of this very WAL again, in a later place: the
/// chain there carries on from the commit before, not from the header.
/// Records start on the same byte of a sector only after 37 one-page
/// commits, so the test makes as many as it takes.
#[test]
fn an_earlier_record_of_this_wal_in_a_later_place_is_refused() {
    let mut first_records = Vec::new();
    let cut = refused(
        |fs, db| {
            let mut end = contents(fs, &wal_of(DIR)).len() as u64;
            let mut i = 0;
            while end % 512 != FIRST_RECORD {
                put(db, &format!("n{i}"), "x").unwrap();
                end = contents(fs, &wal_of(DIR)).len() as u64;
                i += 1;
                assert!(
                    i < 400,
                    "no commit ended on byte {FIRST_RECORD} of a sector"
                );
            }
            let wal = contents(fs, &wal_of(DIR));
            (wal, end)
        },
        |(wal, end)| {
            first_records = wal.clone();
            sectors(StaleFrom::Copy {
                path: wal_of(DIR),
                shift: -((end / 512) as i64),
                ops: 0..u64::MAX,
            })
        },
    );
    let first = FIRST_RECORD as usize;
    assert_eq!(cut, first_records[first..first + cut.len()]);
}

/// F, the zombie commit (design 0039 section 2-3). `k2 = zombie` is cut
/// short and lost; opening cuts the WAL back to `k1`, and a read sees no
/// `k2`. The next commit, `k3 = new`, goes in the same place and is cut
/// short too, and the WAL grows by its length with the lost commit's old
/// blocks there. The lost commit was written in that place after the same
/// records, but under the header of the opening before, whose salt was
/// another: its crc does not check out (design 0040 Q2).
///
/// Before #140 `k2` came back: no commit answered, yet a commit opening
/// said was never there was (design 0039 Q1 counts that as breaking the
/// promise).
#[test]
fn a_commit_opening_cut_off_does_not_come_back_after_a_second_crash() {
    // The first crash must lose the commit whole.
    let boot_one = |fs: &SimFs| -> Range<u64> {
        fs.set_grown_bytes(sectors(StaleFrom::Zeros));
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        put(&db, "k1", "one").unwrap();
        cut_in_commit(fs, &db, "k2", "zombie")
    };
    let seed_one = first(|seed| {
        let fs = SimFs::new();
        boot_one(&fs);
        lost_wal(&fs.crash(seed), DIR).then_some(seed)
    });
    first(|seed| {
        let fs = SimFs::new();
        let zombie = boot_one(&fs);
        fs.crash(seed_one);
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        assert_eq!(get(&db, "k2"), None, "the first crash lost k2");
        fs.set_grown_bytes(sectors(StaleFrom::Copy {
            path: wal_of(DIR),
            shift: 0,
            ops: zombie.clone(),
        }));
        cut_in_commit(&fs, &db, "k3", "new");
        drop(db);
        if !stale_wal(&fs.crash(seed), DIR) {
            return None;
        }
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        assert_eq!(get(&db, "k1").as_deref(), Some("one"));
        assert_eq!(get(&db, "k2"), None, "seed {seed}: the zombie came back");
        assert_eq!(get(&db, "k3"), None);
        Some(())
    });
}

/// G (design 0039 section 2-4). Before #140 every new database's WAL
/// started with the same 4166 bytes, the header of checkpoint 0 and the
/// creation commit, so another new database's first commit, in the same
/// place of an old block, checked out in this one. Now each database's
/// header holds its own id (design 0040 Q1), and so does every crc after
/// it.
#[test]
fn another_new_databases_first_commit_is_not_replayed() {
    first(|seed| {
        let fs = SimFs::new();
        fs.set_grown_bytes(sectors(StaleFrom::Zeros));
        let other = Db::open_with(fs.clone(), OTHER).unwrap();
        put(&other, "x", "from A").unwrap();
        drop(other);
        let ours = {
            let db = Db::open_with(fs.clone(), DIR).unwrap();
            drop(db);
            contents(&fs, &wal_of(DIR))
        };
        let theirs = contents(&fs, &wal_of(OTHER));
        // The same magic and checkpoint, and from the id on, not the same.
        assert_eq!(ours[..16], theirs[..16]);
        assert_ne!(ours[16..24], theirs[16..24], "two databases drew one id");
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        fs.set_grown_bytes(sectors(StaleFrom::Copy {
            path: wal_of(OTHER),
            shift: 0,
            ops: 0..u64::MAX,
        }));
        cut_in_commit(&fs, &db, "y", "from B");
        drop(db);
        if !stale_wal(&fs.crash(seed), DIR) {
            return None;
        }
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        assert_eq!(
            get(&db, "x"),
            None,
            "seed {seed}: the other database's commit"
        );
        assert_eq!(get(&db, "y"), None);
        Some(())
    });
}

/// H. A checkpoint empties the WAL, syncs, and writes the header of the
/// next checkpoint; the power goes before that header is synced, and the
/// 36 bytes hold another database's header of a later checkpoint. Its crc
/// checks out, but its id is not the one the meta slot holds, and nothing
/// follows it: opening counts it as no header and starts the WAL again
/// (design 0040 Q4). With whole blocks: the WAL was empty, so its first
/// block is a new one.
///
/// Before #140 opening believed it, found no meta slot that new, and
/// failed.
#[test]
fn another_databases_header_alone_counts_as_no_header() {
    // The other database's WAL follows checkpoint 2: the operation that
    // wrote that header.
    let other_header = |fs: &SimFs| -> Range<u64> {
        let other = Db::open_with(fs.clone(), OTHER).unwrap();
        put(&other, "x", "1").unwrap();
        other.checkpoint().unwrap();
        put(&other, "x", "2").unwrap();
        other.checkpoint().unwrap();
        // The header's write and its sync are the checkpoint's last two.
        fs.ops() - 1..fs.ops()
    };
    // How many operations this database's checkpoint takes.
    let checkpoint_ops = {
        let fs = SimFs::new();
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        put(&db, "k1", "one").unwrap();
        let before = fs.ops();
        db.checkpoint().unwrap();
        fs.ops() - before
    };
    first(|seed| {
        let fs = SimFs::new();
        fs.set_grown_bytes(stale(Grain::Block, StaleFrom::Zeros));
        let header = other_header(&fs);
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        put(&db, "k1", "one").unwrap();
        fs.set_grown_bytes(stale(
            Grain::Block,
            StaleFrom::Copy {
                path: wal_of(OTHER),
                shift: 0,
                ops: header,
            },
        ));
        // The power goes in the sync of the new header.
        fs.fail_after(checkpoint_ops - 1);
        assert!(db.checkpoint().is_err());
        drop(db);
        if !stale_wal(&fs.crash(seed), DIR) {
            return None;
        }
        let db = Db::open_with(fs.clone(), DIR)
            .unwrap_or_else(|e| panic!("seed {seed}: opening failed: {e}"));
        assert_eq!(get(&db, "k1").as_deref(), Some("one"), "seed {seed}");
        assert_eq!(get(&db, "x"), None);
        // And the WAL it started again takes commits.
        put(&db, "k2", "two").unwrap();
        drop(db);
        let db = Db::open_with(fs.clone(), DIR).unwrap();
        assert_eq!(get(&db, "k2").as_deref(), Some("two"));
        Some(())
    });
}

/// A WAL of another database with records in it is not something a power
/// cut leaves: a person put it there. Opening refuses it rather than
/// throw its commits away (design 0040 Q4), and changes nothing.
#[test]
fn a_whole_wal_of_another_database_is_refused() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), DIR).unwrap();
    put(&db, "k1", "one").unwrap();
    // So the data file's meta slot holds this database's id.
    db.checkpoint().unwrap();
    drop(db);
    let other = Db::open_with(fs.clone(), OTHER).unwrap();
    put(&other, "x", "1").unwrap();
    drop(other);
    let theirs = contents(&fs, &wal_of(OTHER));
    let wal = fs.open(&wal_of(DIR)).unwrap();
    wal.write_all_at(&theirs, 0).unwrap();
    wal.sync_data().unwrap();

    let Err(err) = Db::open_with(fs.clone(), DIR) else {
        panic!("another database's WAL was opened");
    };
    assert!(err.to_string().contains("another database"), "{err}");
    assert_eq!(
        contents(&fs, &wal_of(DIR)),
        theirs,
        "the refused WAL was changed"
    );
}
