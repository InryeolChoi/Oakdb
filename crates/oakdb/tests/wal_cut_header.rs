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

/// The WAL can contain intact commits beyond the first bad record. A
/// power cut during opening must not lose the evidence of that suffix.
#[test]
fn a_cut_during_recovery_keeps_the_suffix_of_a_damaged_wal() {
    let seed_count =
        std::env::var("OAKDB_CUT_DAMAGED_SEEDS").map_or(20, |value| value.parse::<u64>().unwrap());
    assert!(seed_count > 0);

    let damaged_wal = || {
        let fs = SimFs::new();
        let db = Db::open_with(fs.clone(), dir()).unwrap();
        put(&db, b"a", b"1");
        let after_a = wal(&fs).len();
        put(&db, b"b", b"2");
        let after_b = wal(&fs).len();
        put(&db, b"c", b"3");
        drop(db);

        let (checkpoint, salt) = wal_checkpoint_and_salt(&fs);
        let mut original = wal(&fs);
        assert!(after_a + 20 < after_b && after_b < original.len());
        let offset = after_a + 20;
        original[offset] ^= 1;
        let file = fs.open(&dir().join(WAL_FILE)).unwrap();
        file.write_all_at(&original[offset..=offset], offset as u64)
            .unwrap();
        file.sync_data().unwrap();
        let suffix = original.split_off(after_a);
        let expected = PieceHeader {
            time: 0,
            checkpoint,
            salt,
            wal_offset: after_a as u64,
            len: suffix.len() as u64,
        };
        (fs, expected, suffix)
    };

    let (fs, _, _) = damaged_wal();
    let before = fs.ops();
    drop(Db::open_with(fs.clone(), dir()).unwrap());
    let opening_ops = fs.ops() - before;

    for after_ops in 0..=opening_ops {
        for seed in 0..seed_count {
            let case = format!("cut after {after_ops} opening operations, seed {seed}");
            let (fs, expected, suffix) = damaged_wal();
            fs.fail_after(after_ops);
            let _ = Db::open_with(fs.clone(), dir());
            fs.crash(seed);

            let db =
                Db::open_with(fs.clone(), dir()).unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(get(&db, b"a"), Some(b"1".to_vec()), "{case}");
            assert_eq!(get(&db, b"b"), None, "{case}: damaged commit replayed");
            assert_eq!(get(&db, b"c"), None, "{case}: replay passed the damage");
            drop(db);
            assert_eq!(wal(&fs).len() as u64, expected.wal_offset, "{case}");

            let bytes = cut(&fs);
            let mut whole = 0;
            for part in parts(&bytes) {
                if let Part::Piece { header, body, .. } = part {
                    assert_eq!(header, expected, "{case}");
                    assert_eq!(body, suffix, "{case}");
                    whole += 1;
                }
            }
            assert!(whole > 0, "{case}: no whole copy of the damaged WAL suffix");
        }
    }
    eprintln!(
        "{} damaged WAL recoveries; {opening_ops} opening operations; {seed_count} seeds per cut",
        (opening_ops + 1) * seed_count
    );
}

/// Sweep both openings separately. The first cut can leave a different
/// set of writes for the second opening, so measure that opening on the
/// same first-cut state before sweeping its operations.
#[test]
fn two_power_cuts_while_appending_lose_no_piece() {
    let seed_count =
        std::env::var("OAKDB_CUT_TWICE_SEEDS").map_or(8, |value| value.parse::<u64>().unwrap());
    assert!(seed_count > 0);

    let junk = [0xAB; 3000];
    let fs = SimFs::new();
    closed_with_junk(&fs, &junk);
    let before = fs.ops();
    drop(Db::open_with(fs.clone(), dir()).unwrap());
    let first_opening_ops = fs.ops() - before;

    let mut cases = 0;
    let mut second_opening_ops_seen = std::collections::BTreeSet::new();
    for first_cut in 0..=first_opening_ops {
        for first_seed in 0..seed_count {
            let after_first_cut = || {
                let fs = SimFs::new();
                let expected = closed_with_junk(&fs, &junk);
                fs.fail_after(first_cut);
                let _ = Db::open_with(fs.clone(), dir());
                fs.crash(first_seed);
                (fs, expected)
            };
            let (fs, _) = after_first_cut();
            let before = fs.ops();
            drop(Db::open_with(fs.clone(), dir()).unwrap());
            let second_opening_ops = fs.ops() - before;
            second_opening_ops_seen.insert(second_opening_ops);

            for second_cut in 0..=second_opening_ops {
                let (fs, expected) = after_first_cut();
                // Give the two outages different, reproducible outcomes.
                let second_seed = first_seed ^ (1 << 32);
                fs.fail_after(second_cut);
                let _ = Db::open_with(fs.clone(), dir());
                fs.crash(second_seed);

                let case = format!("first cut {first_cut} seed {first_seed}, second cut {second_cut} seed {second_seed}");
                let db = Db::open_with(fs.clone(), dir())
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(get(&db, b"a"), Some(b"1".to_vec()), "{case}");
                drop(db);

                let bytes = cut(&fs);
                let mut whole = 0;
                for part in parts(&bytes) {
                    if let Part::Piece { header, body, .. } = part {
                        assert_eq!(header, expected, "{case}");
                        assert_eq!(body, junk, "{case}");
                        whole += 1;
                    }
                }
                assert!(whole > 0, "{case}: no whole piece");
                cases += 1;
            }
        }
    }
    eprintln!(
        "{cases} double power cuts; first opening {first_opening_ops} operations, second {second_opening_ops_seen:?}"
    );
}

/// Reads of the cut file through a [`CountingFs`], shared by its files.
type Reads = std::sync::Arc<std::sync::atomic::AtomicU64>;

/// A [`SimFs`] that counts reads of the cut file and passes every call on.
#[derive(Clone)]
struct CountingFs {
    inner: SimFs,
    cut_reads: Reads,
}

struct CountingFile {
    inner: <SimFs as Fs>::File,
    /// The counter, for a handle of the cut file only.
    cut_reads: Option<Reads>,
}

impl Fs for CountingFs {
    type File = CountingFile;

    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        self.inner.create_dir_all(path)
    }

    fn open(&self, path: &Path) -> std::io::Result<CountingFile> {
        Ok(CountingFile {
            inner: self.inner.open(path)?,
            cut_reads: (path.file_name() == Some(CUT_FILE.as_ref()))
                .then(|| std::sync::Arc::clone(&self.cut_reads)),
        })
    }

    fn sync_dir(&self, dir: &Path) -> std::io::Result<()> {
        self.inner.sync_dir(dir)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.inner.rename(from, to)
    }

    fn random_u64(&self) -> std::io::Result<u64> {
        self.inner.random_u64()
    }

    fn now_unix_secs(&self) -> u64 {
        self.inner.now_unix_secs()
    }
}

impl FsFile for CountingFile {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        if let Some(reads) = &self.cut_reads {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.read_exact_at(buf, offset)
    }

    fn write_all_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()> {
        self.inner.write_all_at(buf, offset)
    }

    fn size(&self) -> std::io::Result<u64> {
        self.inner.size()
    }

    fn set_len(&self, len: u64) -> std::io::Result<()> {
        self.inner.set_len(len)
    }

    fn try_lock(&self) -> std::io::Result<()> {
        self.inner.try_lock()
    }

    fn sync_data(&self) -> std::io::Result<()> {
        self.inner.sync_data()
    }
}

/// Opening appends to the cut file and reads none of it (design 0043),
/// whether there is a cut file already or not.
#[test]
fn opening_reads_the_cut_file_zero_times() {
    let fs = SimFs::new();
    closed_with_junk(&fs, &[0xAB; 100]);
    let counting = CountingFs {
        inner: fs.clone(),
        cut_reads: Reads::default(),
    };
    drop(Db::open_with(counting.clone(), dir()).unwrap());
    // Again, with a piece in the cut file now.
    closed_with_junk(&fs, &[0xCD; 30]);
    drop(Db::open_with(counting.clone(), dir()).unwrap());

    assert_eq!(parts(&cut(&fs)).len(), 2, "both opens appended");
    assert_eq!(
        counting.cut_reads.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

proptest::proptest! {
    /// `parts` takes any bytes without panicking, and its parts, joined
    /// back with their headers, are the bytes in order with no gap.
    #[test]
    fn parts_never_panics_and_covers_every_byte(
        bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2048),
        pieces in proptest::collection::vec(
            (proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64), 0usize..80),
            0..4,
        ),
    ) {
        // Random bytes alone hardly ever hold a header, so real pieces,
        // some cut short, are mixed in.
        let mut input = bytes;
        for (body, keep) in pieces {
            let whole = whole_piece(&body);
            let keep = keep.min(whole.len());
            let at = input.len() / 2;
            input.splice(at..at, whole[..whole.len() - keep / 2].iter().copied());
        }
        let mut joined = Vec::new();
        for part in parts(&input) {
            let (at, bytes) = match part {
                Part::Piece { at, body, .. } => (at, &input[at as usize..at as usize + 64 + body.len()]),
                Part::Torn { at, bytes, .. } => (at, &input[at as usize..at as usize + 64 + bytes.len()]),
                Part::Unlabelled { at, bytes } => (at, bytes),
            };
            proptest::prop_assert_eq!(at as usize, joined.len());
            joined.extend_from_slice(bytes);
        }
        proptest::prop_assert_eq!(joined, input);
    }
}

/// The bytes of a piece of `body`, built by hand from design 0043's layout.
fn whole_piece(body: &[u8]) -> Vec<u8> {
    let mut out = b"oakdbcut".to_vec();
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for field in [7u64, 1, 2, 36, body.len() as u64] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    out.extend_from_slice(&crc32c(body).to_le_bytes());
    let crc = crc32c(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// CRC-32C, written out so the test does not lean on the crate's.
fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82F6_3B78 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}
