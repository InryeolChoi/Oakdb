//! A header in front of each piece opening appends to the cut file (issue
//! #124, design 0043): when, from which WAL, from where in it, and how
//! long, so a person can tell the pieces apart.

use std::path::{Path, PathBuf};

use oakdb::cut::{parts, Part, PieceHeader};
use oakdb::fs::sim::SimFs;
use oakdb::fs::{Fs, FsFile};
use oakdb::{Db, CUT_FILE, WAL_FILE};

const SEEDS: u64 = 200;

fn dir() -> PathBuf {
    PathBuf::from("/oak")
}

fn put(db: &Db<SimFs>, key: &[u8], value: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, value).unwrap();
    txn.commit().unwrap();
}

fn get(db: &Db<SimFs>, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

fn contents(fs: &SimFs, path: &Path) -> Vec<u8> {
    let file = fs.open(path).unwrap();
    let mut buf = vec![0; file.size().unwrap() as usize];
    file.read_exact_at(&mut buf, 0).unwrap();
    buf
}

fn wal(fs: &SimFs) -> Vec<u8> {
    contents(fs, &dir().join(WAL_FILE))
}

fn cut(fs: &SimFs) -> Vec<u8> {
    contents(fs, &dir().join(CUT_FILE))
}

/// Bytes after the WAL's last whole commit, as a power cut in a sync or
/// a damaged record leaves them. Returns where they start.
fn junk_after_wal(fs: &SimFs, junk: &[u8]) -> u64 {
    let file = fs.open(&dir().join(WAL_FILE)).unwrap();
    let end = file.size().unwrap();
    file.write_all_at(junk, end).unwrap();
    file.sync_data().unwrap();
    end
}

/// The checkpoint and salt in the WAL header (design 0040: magic,
/// checkpoint, id, salt).
fn wal_checkpoint_and_salt(fs: &SimFs) -> (u64, u64) {
    let bytes = wal(fs);
    let u64_at = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    (u64_at(8), u64_at(24))
}

/// A database with `a = 1` committed, closed, junk after its WAL.
fn closed_with_junk(fs: &SimFs, junk: &[u8]) -> PieceHeader {
    let db = Db::open_with(fs.clone(), dir()).unwrap();
    put(&db, b"a", b"1");
    drop(db);
    let (checkpoint, salt) = wal_checkpoint_and_salt(fs);
    let wal_offset = junk_after_wal(fs, junk);
    PieceHeader {
        time: 0,
        checkpoint,
        salt,
        wal_offset,
        len: junk.len() as u64,
    }
}

#[test]
fn a_cut_tail_gets_a_header() {
    let fs = SimFs::new();
    let mut expected = closed_with_junk(&fs, &[0xAB; 100]);
    fs.set_clock(1_800_000_000);
    expected.time = 1_800_000_000;

    let db = Db::open_with(fs.clone(), dir()).unwrap();
    assert_eq!(get(&db, b"a"), Some(b"1".to_vec()));
    drop(db);

    let bytes = cut(&fs);
    assert_eq!(bytes.len(), 64 + 100);
    assert_eq!(&bytes[..8], b"oakdbcut");
    assert_eq!(
        parts(&bytes),
        vec![Part::Piece {
            at: 0,
            header: expected,
            body: &[0xAB; 100][..],
        }]
    );
}

#[test]
fn two_opens_append_two_pieces() {
    let fs = SimFs::new();
    let mut first = closed_with_junk(&fs, &[0xAB; 100]);
    fs.set_clock(1_800_000_000);
    first.time = 1_800_000_000;
    drop(Db::open_with(fs.clone(), dir()).unwrap());

    // A second power cut after the next open: its own checkpoint, salt
    // and offset.
    let mut second = closed_with_junk(&fs, &[0xCD; 30]);
    fs.set_clock(1_800_000_060);
    second.time = 1_800_000_060;
    drop(Db::open_with(fs.clone(), dir()).unwrap());

    assert_ne!(first.salt, second.salt, "each opening draws a new salt");
    let bytes = cut(&fs);
    assert_eq!(
        parts(&bytes),
        vec![
            Part::Piece {
                at: 0,
                header: first,
                body: &[0xAB; 100][..],
            },
            Part::Piece {
                at: 164,
                header: second,
                body: &[0xCD; 30][..],
            },
        ]
    );
}

#[test]
fn a_cut_file_without_headers_is_kept_and_appended_to() {
    let fs = SimFs::new();
    let expected = closed_with_junk(&fs, &[0xAB; 100]);
    // What opening appended before headers: bare bytes.
    let old = fs.open(&dir().join(CUT_FILE)).unwrap();
    old.write_all_at(&[0x11; 50], 0).unwrap();
    old.sync_data().unwrap();
    fs.sync_dir(&dir()).unwrap();

    drop(Db::open_with(fs.clone(), dir()).unwrap());

    let bytes = cut(&fs);
    assert_eq!(&bytes[..50], &[0x11; 50]);
    assert_eq!(
        parts(&bytes),
        vec![
            Part::Unlabelled {
                at: 0,
                bytes: &[0x11; 50][..],
            },
            Part::Piece {
                at: 50,
                header: expected,
                body: &[0xAB; 100][..],
            },
        ]
    );
}

#[test]
fn opening_never_reads_the_cut_file() {
    let fs = SimFs::new();
    closed_with_junk(&fs, &[0xAB; 100]);
    drop(Db::open_with(fs.clone(), dir()).unwrap());
    // Garble the whole cut file, header included.
    let file = fs.open(&dir().join(CUT_FILE)).unwrap();
    file.write_all_at(&[0xFF; 164], 0).unwrap();
    file.sync_data().unwrap();
    closed_with_junk(&fs, &[0xCD; 30]);

    let db = Db::open_with(fs.clone(), dir()).unwrap();
    assert_eq!(get(&db, b"a"), Some(b"1".to_vec()));
    drop(db);
    let bytes = cut(&fs);
    assert_eq!(bytes.len(), 164 + 64 + 30);
    assert!(matches!(
        parts(&bytes)[..],
        [Part::Unlabelled { .. }, Part::Piece { at: 164, .. }]
    ));
}

#[test]
fn an_open_with_nothing_to_cut_appends_nothing() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), dir()).unwrap();
    put(&db, b"a", b"1");
    drop(db);
    drop(Db::open_with(fs.clone(), dir()).unwrap());
    assert!(!fs.exists(&dir().join(CUT_FILE)));
}

/// Experiment 0032 E1: the power goes at each operation of the opening
/// that cuts the tail (and after its last), and each crash seed lands the unsynced writes its
/// own way. The next opening keeps every acknowledged commit, and the cut
/// file holds at least one whole piece of the tail; a piece cut short is
/// read as torn or unlabelled, never as a whole piece. `OAKDB_CUT_SEEDS`
/// sets the seeds per operation (20 by default); the counts are printed
/// for the experiment's record.
#[test]
fn a_power_cut_while_appending_loses_no_piece() {
    let seeds: u64 = std::env::var("OAKDB_CUT_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(SEEDS / 10);
    let junk = [0xAB; 3000];
    // What the cut file held after the next opening, by the kinds of its
    // parts in order: "P" piece, "T" torn, "U" unlabelled.
    let mut seen = std::collections::BTreeMap::<String, u64>::new();
    // Every operation of the opening, and one past them: the opening
    // done, the crash right after.
    let opening_ops = {
        let fs = SimFs::new();
        closed_with_junk(&fs, &junk);
        let before = fs.ops();
        drop(Db::open_with(fs.clone(), dir()).unwrap());
        fs.ops() - before
    };
    for ops in 0..=opening_ops {
        for seed in 0..seeds {
            let fs = SimFs::new();
            let expected = closed_with_junk(&fs, &junk);
            fs.fail_after(ops);
            let _ = Db::open_with(fs.clone(), dir());
            fs.crash(seed);

            let db = Db::open_with(fs.clone(), dir()).unwrap();
            assert_eq!(get(&db, b"a"), Some(b"1".to_vec()), "ops {ops} seed {seed}");
            drop(db);

            let bytes = cut(&fs);
            let all = parts(&bytes);
            let mut whole = 0;
            let mut kinds = String::new();
            for part in &all {
                match part {
                    Part::Piece { header, body, .. } => {
                        assert_eq!(header.checkpoint, expected.checkpoint);
                        assert_eq!(header.salt, expected.salt);
                        assert_eq!(header.wal_offset, expected.wal_offset);
                        assert_eq!(*body, &junk[..], "ops {ops} seed {seed}");
                        whole += 1;
                        kinds.push('P');
                    }
                    Part::Torn { .. } => kinds.push('T'),
                    Part::Unlabelled { .. } => kinds.push('U'),
                }
            }
            assert!(whole >= 1, "ops {ops} seed {seed}: {all:?}");
            *seen.entry(kinds).or_default() += 1;
        }
    }
    eprintln!("cut file parts after the next opening: {seen:?}");
    // Some crash left a piece cut short in front of the whole one.
    assert!(seen.keys().any(|kinds| kinds.len() > 1), "{seen:?}");
}
