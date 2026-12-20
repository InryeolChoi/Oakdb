//! A short value that is deleted or replaced leaves nothing of itself in
//! the data file or the WAL once a checkpoint has run (#121, design 0042).
//! A checkpoint empties the WAL, so the WAL checks after closing only
//! confirm that; `the_leaf_logged_again_after_a_delete_does_not_carry_the_value`
//! is the one that looks at page copies in the WAL.
//!
//! Only values are promised. A deleted key can live on as a separator in
//! an internal page.
//!
//! The promise stops there: the bytes `oakdb.wal.cut` set aside, blocks the
//! file system freed, and the WAL's older page images before a checkpoint
//! are out of scope (ADR 0009). Long values already left nothing behind
//! (`tests/overflow.rs`).

use oakdb::{Db, DATA_FILE, WAL_FILE};

/// Short enough to stay in its leaf, and unlike anything else the tests
/// write, so finding it means the old bytes are still there.
const SECRET: &[u8] = b"oak-short-secret-7f3a";

fn put(db: &Db, key: &[u8], value: &[u8]) {
    let mut txn = db.begin();
    txn.put(key, value).unwrap();
    txn.commit().unwrap();
}

fn delete(db: &Db, key: &[u8]) {
    let mut txn = db.begin();
    txn.delete(key).unwrap();
    txn.commit().unwrap();
}

fn get(db: &Db, key: &[u8]) -> Option<Vec<u8>> {
    db.begin().get(key).unwrap()
}

/// Neighbours around the secret, so its leaf keeps live cells and is
/// written again rather than emptied and freed.
fn put_neighbours(db: &Db, count: u32) {
    let mut txn = db.begin();
    for i in 0..count {
        txn.put(format!("n{i:05}").as_bytes(), format!("v{i:05}").as_bytes())
            .unwrap();
    }
    txn.commit().unwrap();
}

/// Closes the database, which checkpoints, and fails if either file still
/// holds `needle`.
fn assert_gone_after_close(db: Db, root: &std::path::Path, needle: &[u8], case: &str) {
    db.close().unwrap();
    for name in [DATA_FILE, WAL_FILE] {
        let file = std::fs::read(root.join(name)).unwrap();
        assert!(
            !file.windows(needle.len()).any(|w| w == needle),
            "{name} still holds the old value ({case})"
        );
    }
}

#[test]
fn a_deleted_short_value_is_in_neither_file_after_a_checkpoint() {
    // With a checkpoint between the put and the delete too, so the value
    // reaches the data file before it is deleted.
    for checkpoint_between in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = Db::open(root.path()).unwrap();
        put_neighbours(&db, 10);
        put(&db, b"k", SECRET);
        if checkpoint_between {
            db.checkpoint().unwrap();
        }

        delete(&db, b"k");
        assert_eq!(get(&db, b"n00003"), Some(b"v00003".to_vec()));

        let case = format!("checkpoint between: {checkpoint_between}");
        assert_gone_after_close(db, root.path(), SECRET, &case);
    }
}

#[test]
fn a_replaced_short_value_is_in_neither_file_after_a_checkpoint() {
    // Same length, shorter and longer: each puts the new cell elsewhere in
    // the page and leaves the old one behind.
    let replacements: [&[u8]; 3] = [b"replacement-same-len!", b"short", &[b'x'; 300]];
    for checkpoint_between in [false, true] {
        for replacement in replacements {
            let root = tempfile::tempdir().unwrap();
            let db = Db::open(root.path()).unwrap();
            put_neighbours(&db, 10);
            put(&db, b"k", SECRET);
            if checkpoint_between {
                db.checkpoint().unwrap();
            }

            put(&db, b"k", replacement);
            assert_eq!(get(&db, b"k"), Some(replacement.to_vec()));

            let case = format!(
                "replacement of {} bytes, checkpoint between: {checkpoint_between}",
                replacement.len()
            );
            assert_gone_after_close(db, root.path(), SECRET, &case);
        }
    }
}

#[test]
fn a_deleted_short_value_stays_gone_through_compaction_and_splits() {
    // Delete the secret, then write enough that its leaf compacts and
    // splits several times. Neither may carry the old bytes along.
    let root = tempfile::tempdir().unwrap();
    let db = Db::open(root.path()).unwrap();
    put_neighbours(&db, 10);
    put(&db, b"k", SECRET);
    db.checkpoint().unwrap();
    delete(&db, b"k");

    let mut txn = db.begin();
    for i in 0..2000u32 {
        txn.put(format!("m{i:05}").as_bytes(), &[b'y'; 40]).unwrap();
    }
    txn.commit().unwrap();
    assert!(db.page_count() > 3, "the writes split the leaf");

    assert_gone_after_close(db, root.path(), SECRET, "compaction and splits");
}

#[test]
fn many_deleted_and_replaced_values_leave_nothing_in_a_multi_level_tree() {
    // Every value is distinct, so any one left behind shows.
    let secret = |i: u32| format!("oak-gone-{i:05}-secret");
    let root = tempfile::tempdir().unwrap();
    let db = Db::open(root.path()).unwrap();
    let mut txn = db.begin();
    for i in 0..3000u32 {
        txn.put(format!("k{i:05}").as_bytes(), secret(i).as_bytes())
            .unwrap();
    }
    txn.commit().unwrap();
    db.checkpoint().unwrap();

    // Delete the even keys and replace the odd ones, a few per commit so
    // the leaves are rewritten many times.
    for chunk in (0..3000u32).collect::<Vec<_>>().chunks(50) {
        let mut txn = db.begin();
        for &i in chunk {
            let key = format!("k{i:05}");
            if i % 2 == 0 {
                txn.delete(key.as_bytes()).unwrap();
            } else {
                txn.put(key.as_bytes(), b"kept").unwrap();
            }
        }
        txn.commit().unwrap();
    }
    assert_eq!(get(&db, b"k00001"), Some(b"kept".to_vec()));
    assert_eq!(get(&db, b"k00002"), None);

    db.close().unwrap();
    for name in [DATA_FILE, WAL_FILE] {
        let file = std::fs::read(root.path().join(name)).unwrap();
        assert!(
            !file.windows(9).any(|w| w == b"oak-gone-"),
            "{name} still holds an old value"
        );
    }
}

#[test]
fn the_leaf_logged_again_after_a_delete_does_not_carry_the_value() {
    // The WAL keeps a full copy of every page a commit changes. Once the
    // secret is checkpointed and gone from the WAL, every later copy of its
    // leaf is one made after the delete, so none may hold it. Checked
    // before any checkpoint, while the copies are still in the WAL.
    for replace in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let db = Db::open(root.path()).unwrap();
        put_neighbours(&db, 10);
        put(&db, b"k", SECRET);
        db.checkpoint().unwrap();

        if replace {
            put(&db, b"k", b"replacement-same-len!");
        } else {
            delete(&db, b"k");
        }
        // Commit to the same leaf again, so it is logged once more.
        put(&db, b"n00004", b"changed");

        let wal = std::fs::read(root.path().join(WAL_FILE)).unwrap();
        assert!(
            wal.windows(b"changed".len()).any(|w| w == b"changed"),
            "the later commit is in the WAL"
        );
        assert!(
            !wal.windows(SECRET.len()).any(|w| w == SECRET),
            "a WAL copy of the leaf holds the old value (replace: {replace})"
        );
        drop(db);
    }
}
