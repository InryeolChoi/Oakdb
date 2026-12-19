//! Blind tests for the WAL header's database id and salt (issue #140,
//! design 0040, ADR 0007 #140 memo), written from the spec alone by a
//! tester who did not read the implementation.
//!
//! WAL header (design 0040): 0..8 magic `oakwal\0\x05`, 8..16 checkpoint,
//! 16..24 db_id, 24..32 salt, 32..36 crc. Meta slot format 5: db_id at
//! 60..68; format_version at 12..16 (design 0001), checked before the
//! checksum (design 0007).

use std::path::{Path, PathBuf};

use oakdb::fs::sim::SimFs;
use oakdb::fs::{Fs, FsFile};
use oakdb::{Db, DATA_FILE, WAL_FILE};

const HEADER: usize = 36;
const MAGIC: &[u8; 8] = b"oakwal\0\x05";
const OLD_MAGIC: &[u8; 8] = b"oakwal\0\0";

fn sim_dir() -> PathBuf {
    PathBuf::from("/oak")
}

fn put<F: Fs>(db: &Db<F>, key: &[u8], value: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, value).unwrap();
    txn.commit().unwrap();
}

fn get<F: Fs>(db: &Db<F>, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

fn read_sim(fs: &SimFs, path: &Path) -> Vec<u8> {
    let f = fs.open(path).unwrap();
    let mut buf = vec![0; f.size().unwrap() as usize];
    f.read_exact_at(&mut buf, 0).unwrap();
    buf
}

fn write_sim(fs: &SimFs, path: &Path, bytes: &[u8]) {
    let f = fs.open(path).unwrap();
    f.set_len(0).unwrap();
    f.write_all_at(bytes, 0).unwrap();
    f.sync_data().unwrap();
}

fn id(wal: &[u8]) -> &[u8] {
    &wal[16..24]
}

fn salt(wal: &[u8]) -> &[u8] {
    &wal[24..32]
}

fn sim_wal(fs: &SimFs) -> Vec<u8> {
    read_sim(fs, &sim_dir().join(WAL_FILE))
}

fn sim_with(keys: &[&str]) -> SimFs {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    for k in keys {
        put(&db, k.as_bytes(), k.as_bytes());
    }
    // Drop, not close: close checkpoints, which would empty the WAL.
    drop(db);
    fs
}

#[test]
fn a_fresh_wal_starts_with_the_format_5_magic_and_a_36_byte_header() {
    let fs = sim_with(&[]);
    let wal = sim_wal(&fs);
    assert!(wal.len() >= HEADER, "WAL is {} bytes", wal.len());
    assert_eq!(&wal[..8], MAGIC);
}

#[test]
fn after_a_checkpoint_with_nothing_new_the_wal_is_the_header_alone() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    put(&db, b"a", b"1");
    db.checkpoint().unwrap();
    let wal = sim_wal(&fs);
    assert_eq!(wal.len(), HEADER);
    assert_eq!(&wal[..8], MAGIC);
    drop(db);
}

#[test]
fn two_new_databases_differ_in_id_but_share_the_magic() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for d in [&a, &b] {
        let db = Db::open(d.path()).unwrap();
        put(&db, b"k", b"v");
        db.close().unwrap();
    }
    let wa = std::fs::read(a.path().join(WAL_FILE)).unwrap();
    let wb = std::fs::read(b.path().join(WAL_FILE)).unwrap();
    assert_eq!(&wa[..8], MAGIC);
    assert_eq!(&wb[..8], MAGIC);
    assert_ne!(id(&wa), id(&wb), "two new databases got the same id");
    assert_ne!(wa[..HEADER], wb[..HEADER]);
}

#[test]
fn reopening_keeps_the_id_and_changes_the_salt() {
    let fs = sim_with(&["a"]);
    let mut prev = sim_wal(&fs);
    for _ in 0..3 {
        let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
        drop(db);
        let now = sim_wal(&fs);
        assert_eq!(&now[..8], MAGIC);
        assert_eq!(id(&now), id(&prev), "reopening changed the id");
        assert_ne!(salt(&now), salt(&prev), "reopening kept the salt");
        prev = now;
    }
}

#[test]
fn reopening_rewrites_record_crcs_so_records_after_the_header_change() {
    // The chain starts at the header crc, so a new salt changes every
    // record that follows (design 0040). Records kept by opening must be
    // rewritten, not copied byte for byte.
    let fs = sim_with(&["a", "b"]);
    let before = sim_wal(&fs);
    assert!(before.len() > HEADER);
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    drop(db);
    let after = sim_wal(&fs);
    assert_eq!(before.len(), after.len(), "opening should keep the records");
    assert_ne!(
        before[HEADER..],
        after[HEADER..],
        "record crcs not recomputed"
    );
}

#[test]
fn a_checkpoint_keeps_the_id_and_changes_the_salt() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    put(&db, b"a", b"1");
    let mut prev = sim_wal(&fs);
    for i in 0..3u8 {
        db.checkpoint().unwrap();
        let now = sim_wal(&fs);
        assert_eq!(id(&now), id(&prev), "checkpoint changed the id");
        assert_ne!(salt(&now), salt(&prev), "checkpoint kept the salt");
        assert_ne!(now[8..16], prev[8..16], "checkpoint number did not move");
        put(&db, &[b'k', i], b"v");
        prev = sim_wal(&fs);
    }
    drop(db);
}

#[test]
fn the_meta_slots_hold_format_5_and_the_wals_id_after_a_checkpoint() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    put(&db, b"a", b"1");
    db.checkpoint().unwrap();
    db.close().unwrap();
    let data = read_sim(&fs, &sim_dir().join(DATA_FILE));
    let wal = sim_wal(&fs);
    let page = u32::from_le_bytes(data[16..20].try_into().unwrap()) as usize;
    for slot in [0, page] {
        let version = u32::from_le_bytes(data[slot + 12..slot + 16].try_into().unwrap());
        assert_eq!(version, 5, "slot at {slot}");
        assert_eq!(&data[slot + 60..slot + 68], id(&wal), "slot at {slot}");
    }
}

#[test]
fn data_survives_reopen_and_checkpoint_cycles() {
    let fs = SimFs::new();
    for round in 0..6u32 {
        let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
        for r in 0..round {
            let k = format!("r{r}");
            assert_eq!(
                get(&db, k.as_bytes()),
                Some(k.clone().into_bytes()),
                "round {round}"
            );
        }
        let k = format!("r{round}");
        put(&db, k.as_bytes(), k.as_bytes());
        if round % 2 == 0 {
            db.checkpoint().unwrap();
        }
        db.close().unwrap();
    }
}

#[test]
fn data_survives_a_crash_after_reopen_and_checkpoint() {
    let fs = SimFs::new();
    {
        let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
        put(&db, b"a", b"1");
        db.checkpoint().unwrap();
        put(&db, b"b", b"2");
        drop(db);
    }
    fs.crash(7);
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    put(&db, b"c", b"3");
    drop(db);
    fs.crash(8);
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    assert_eq!(get(&db, b"a"), Some(b"1".to_vec()));
    assert_eq!(get(&db, b"b"), Some(b"2".to_vec()));
    assert_eq!(get(&db, b"c"), Some(b"3".to_vec()));
}

#[test]
fn a_wal_with_the_old_magic_and_records_is_refused() {
    let fs = sim_with(&["a", "b"]);
    let mut wal = sim_wal(&fs);
    assert!(wal.len() > HEADER);
    wal[..8].copy_from_slice(OLD_MAGIC);
    write_sim(&fs, &sim_dir().join(WAL_FILE), &wal);
    assert!(Db::open_with(fs.clone(), sim_dir()).is_err());
}

#[test]
fn an_old_format_20_byte_header_alone_counts_as_no_header() {
    // Left ignored by the blind tester, as design 0040 said both "refused"
    // and "the format 4 data file refuses it anyway". Decided on 12-20
    // (PR #144, point 4 (b)): a WAL shorter than a header holds no
    // records whatever its format, so it counts as having no header, and
    // an old database is refused by its data file.
    let fs = sim_with(&[]);
    let mut old = sim_wal(&fs)[..20].to_vec();
    old[..8].copy_from_slice(OLD_MAGIC);
    write_sim(&fs, &sim_dir().join(WAL_FILE), &old);
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    drop(db);
    assert_eq!(&sim_wal(&fs)[..8], b"oakwal\0\x05");
}

#[test]
fn a_data_file_of_meta_format_4_is_refused() {
    let fs = SimFs::new();
    let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
    put(&db, b"a", b"1");
    db.checkpoint().unwrap();
    db.close().unwrap();
    let path = sim_dir().join(DATA_FILE);
    let mut data = read_sim(&fs, &path);
    let page = u32::from_le_bytes(data[16..20].try_into().unwrap()) as usize;
    for slot in [0, page] {
        data[slot + 12..slot + 16].copy_from_slice(&4u32.to_le_bytes());
    }
    write_sim(&fs, &path, &data);
    assert!(Db::open_with(fs.clone(), sim_dir()).is_err());
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn another_databases_whole_wal_is_refused_with_nothing_changed() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    {
        let db = Db::open(a.path()).unwrap();
        put(&db, b"mine", b"1");
        db.checkpoint().unwrap();
        put(&db, b"mine2", b"2");
        drop(db);
    }
    {
        let db = Db::open(b.path()).unwrap();
        put(&db, b"theirs", b"x");
        drop(db); // keep the record in the WAL
    }
    let own_wal = std::fs::read(a.path().join(WAL_FILE)).unwrap();
    let other = std::fs::read(b.path().join(WAL_FILE)).unwrap();
    assert!(other.len() > HEADER);
    std::fs::write(a.path().join(WAL_FILE), &other).unwrap();
    let before = snapshot(a.path());
    let r = Db::open(a.path());
    assert!(r.is_err(), "another database's WAL was opened");
    drop(r);
    assert_eq!(snapshot(a.path()), before, "refusing changed files");

    std::fs::write(a.path().join(WAL_FILE), &own_wal).unwrap();
    let db = Db::open(a.path()).unwrap();
    assert_eq!(get(&db, b"mine"), Some(b"1".to_vec()));
    assert_eq!(get(&db, b"mine2"), Some(b"2".to_vec()));
    assert_eq!(get(&db, b"theirs"), None);
}

#[test]
fn another_databases_header_alone_opens_as_no_header() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let a_id;
    {
        let db = Db::open(a.path()).unwrap();
        put(&db, b"mine", b"1");
        db.checkpoint().unwrap();
        db.close().unwrap();
        let wal = std::fs::read(a.path().join(WAL_FILE)).unwrap();
        a_id = id(&wal).to_vec();
    }
    {
        // A higher checkpoint number than A's: case H.
        let db = Db::open(b.path()).unwrap();
        for i in 0..4u8 {
            put(&db, &[i], b"x");
            db.checkpoint().unwrap();
        }
        db.close().unwrap();
    }
    let other = std::fs::read(b.path().join(WAL_FILE)).unwrap();
    assert_eq!(other.len(), HEADER);
    assert_ne!(id(&other), &a_id[..]);
    std::fs::write(a.path().join(WAL_FILE), &other).unwrap();

    let db = Db::open(a.path()).unwrap();
    assert_eq!(get(&db, b"mine"), Some(b"1".to_vec()));
    put(&db, b"more", b"2");
    db.close().unwrap();
    let wal = std::fs::read(a.path().join(WAL_FILE)).unwrap();
    assert_eq!(id(&wal), &a_id[..], "restart did not take the slot's id");

    let db = Db::open(a.path()).unwrap();
    assert_eq!(get(&db, b"mine"), Some(b"1".to_vec()));
    assert_eq!(get(&db, b"more"), Some(b"2".to_vec()));
}

#[test]
fn a_sim_disk_gives_the_same_bytes_twice() {
    let run = || {
        let fs = SimFs::new();
        let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
        put(&db, b"a", b"1");
        db.checkpoint().unwrap();
        put(&db, b"b", b"2");
        db.close().unwrap();
        let db = Db::open_with(fs.clone(), sim_dir()).unwrap();
        db.close().unwrap();
        (sim_wal(&fs), read_sim(&fs, &sim_dir().join(DATA_FILE)))
    };
    assert_eq!(run(), run());
}

#[test]
fn sim_random_numbers_are_not_constant() {
    let fs = SimFs::new();
    let a = fs.random_u64().unwrap();
    let b = fs.random_u64().unwrap();
    assert_ne!(a, b);
    let fs2 = SimFs::new();
    assert_eq!(fs2.random_u64().unwrap(), a, "fixed seed: same first draw");
}
