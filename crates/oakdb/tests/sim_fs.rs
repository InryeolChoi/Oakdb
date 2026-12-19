//! Power cuts on the simulated file system (issue #20).
//!
//! On a crash, whatever was synced stays. Each write since the last sync is
//! kept, lost, or torn (some of its 512-byte sectors new, the rest old); a
//! write past the end of the file may land its new length alone, with
//! zeros where its bytes would be (issue #56); and a file created since its
//! directory was last synced may vanish. A seed makes every choice, so the
//! same seed always gives the same disk.
//!
//! The disk can also garble the sectors a torn write did not land, and
//! renames land in order once their directory is synced (design 0014).
//!
//! And what grew past the end of a file may hold old blocks instead of
//! zeros: blocks some file held before, as ext4 in writeback mode can
//! leave (design 0039).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oakdb::fs::sim::{
    FailedSync, Grain, GrownBytes, Landing, LengthFate, RenameFate, SimFs, Stale, StaleFrom,
    StalePiece, StaleSource, TornSector, WriteFate, BLOCK, SECTOR,
};
use oakdb::fs::{Fs, FsFile};
use oakdb::{Db, DATA_FILE};

const SEEDS: u64 = 200;
const PAGE: usize = 4096;

fn dir() -> PathBuf {
    PathBuf::from("/oak")
}

/// A simulated disk with a durable directory and an empty durable file.
fn disk() -> (SimFs, PathBuf) {
    let fs = SimFs::new();
    fs.create_dir_all(&dir()).unwrap();
    let path = dir().join("data");
    fs.open(&path).unwrap().sync_data().unwrap();
    fs.sync_dir(&dir()).unwrap();
    (fs, path)
}

/// The whole file at `path`, read through a fresh handle.
fn contents(fs: &SimFs, path: &Path) -> Vec<u8> {
    let file = fs.open(path).unwrap();
    let mut buf = vec![0; file.size().unwrap() as usize];
    file.read_exact_at(&mut buf, 0).unwrap();
    buf
}

#[test]
fn synced_writes_survive_every_crash() {
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[7; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        drop(file);

        fs.crash(seed);
        assert_eq!(contents(&fs, &path), [7; PAGE], "seed {seed}");
    }
}

#[test]
fn an_unsynced_write_is_kept_lost_or_torn_by_sector() {
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        drop(file);

        fs.crash(seed);
        let after = contents(&fs, &path);
        assert_eq!(after.len(), PAGE, "seed {seed}");
        for sector in after.chunks(SECTOR as usize) {
            let first = sector[0];
            assert!(
                (first == 1 || first == 2) && sector.iter().all(|&b| b == first),
                "seed {seed}: a sector is neither old nor new"
            );
        }
        seen.insert(match (after.contains(&1), after.contains(&2)) {
            (true, false) => "lost",
            (false, true) => "kept",
            _ => "torn",
        });
    }
    assert_eq!(seen, BTreeSet::from(["kept", "lost", "torn"]));
}

#[test]
fn unsynced_writes_are_lost_independently_of_their_order() {
    // Two writes to different pages: some seed keeps the later one and
    // loses the earlier one, as a disk that reorders its writes would.
    let mut later_only = false;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[0; 2 * PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.write_all_at(&[2; PAGE], PAGE as u64).unwrap();
        drop(file);

        fs.crash(seed);
        let after = contents(&fs, &path);
        later_only |= after[..PAGE] == [0; PAGE] && after[PAGE..] == [2; PAGE];
    }
    assert!(later_only);
}

#[test]
fn an_unsynced_length_change_can_be_lost() {
    let mut lengths = BTreeSet::new();
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.set_len(PAGE as u64).unwrap();
        drop(file);

        fs.crash(seed);
        lengths.insert(contents(&fs, &path).len());
    }
    assert_eq!(lengths, BTreeSet::from([0, PAGE]));
}

#[test]
fn a_file_created_before_its_directory_is_synced_may_vanish() {
    let mut outcomes = BTreeSet::new();
    for seed in 0..SEEDS {
        let fs = SimFs::new();
        fs.create_dir_all(&dir()).unwrap();
        let path = dir().join("new");
        let file = fs.open(&path).unwrap();
        file.write_all_at(b"oak", 0).unwrap();
        // The contents are durable, but the directory entry is not.
        file.sync_data().unwrap();
        drop(file);

        fs.crash(seed);
        let exists = fs.exists(&path);
        if exists {
            assert_eq!(contents(&fs, &path), b"oak", "seed {seed}");
        }
        outcomes.insert(exists);
    }
    assert_eq!(outcomes, BTreeSet::from([false, true]));
}

#[test]
fn a_file_whose_directory_was_synced_never_vanishes() {
    for seed in 0..SEEDS {
        let fs = SimFs::new();
        fs.create_dir_all(&dir()).unwrap();
        let path = dir().join("new");
        fs.open(&path).unwrap();
        fs.sync_dir(&dir()).unwrap();

        fs.crash(seed);
        assert!(fs.exists(&path), "seed {seed}");
    }
}

#[test]
fn directories_from_create_dir_all_never_vanish() {
    for seed in 0..SEEDS {
        let fs = SimFs::new();
        let deep = dir().join("a").join("b");
        fs.create_dir_all(&deep).unwrap();

        fs.crash(seed);
        assert!(fs.exists(&deep), "seed {seed}");
    }
}

/// Runs the same writes on a fresh disk and crashes it with `seed`.
fn crashed_disk(seed: u64) -> (Vec<u8>, bool) {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    for i in 0..20u8 {
        file.write_all_at(&[i; PAGE], u64::from(i % 5) * PAGE as u64)
            .unwrap();
        if i == 7 {
            file.sync_data().unwrap();
        }
    }
    file.set_len(3 * PAGE as u64).unwrap();
    fs.open(&dir().join("other")).unwrap();
    drop(file);

    fs.crash(seed);
    (contents(&fs, &path), fs.exists(&dir().join("other")))
}

#[test]
fn the_same_seed_always_gives_the_same_disk() {
    let mut different = BTreeSet::new();
    for seed in 0..SEEDS {
        let first = crashed_disk(seed);
        assert_eq!(first, crashed_disk(seed), "seed {seed}");
        different.insert(first);
    }
    // And the seed matters: many seeds, many different disks.
    assert!(different.len() > SEEDS as usize / 2);
}

#[test]
fn handles_from_before_a_crash_stop_working() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    file.try_lock().unwrap();

    fs.crash(1);
    let mut buf = [0u8; 1];
    assert!(file.write_all_at(b"x", 0).is_err());
    assert!(file.read_exact_at(&mut buf, 0).is_err());
    assert!(file.sync_data().is_err());
    // The process that held the lock is gone, so the lock is too.
    fs.open(&path).unwrap().try_lock().unwrap();
}

#[test]
fn fail_after_cuts_the_power_part_way() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    fs.fail_after(2);
    file.write_all_at(&[1; PAGE], 0).unwrap();
    file.sync_data().unwrap();
    // The third operation that changes the disk finds the power gone, and
    // so does everything after it, until the machine starts again.
    assert!(file.write_all_at(&[2; PAGE], 0).is_err());
    assert!(file.sync_data().is_err());
    assert!(fs.open(&path).is_err());

    fs.crash(3);
    assert_eq!(contents(&fs, &path), [1; PAGE]);
}

#[test]
fn reads_do_not_count_towards_fail_after() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    fs.fail_after(1);
    let mut buf = [0u8; PAGE];
    for _ in 0..10 {
        file.read_exact_at(&mut buf, 0).unwrap();
        file.size().unwrap();
    }
    file.sync_data().unwrap();
    assert!(file.write_all_at(&[2; PAGE], 0).is_err());
}

// A disk that fails one call with the power still on (issue #24).

#[test]
fn a_failed_sync_makes_nothing_durable_and_the_disk_works_after() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    file.sync_data().unwrap();
    file.write_all_at(&[2; PAGE], 0).unwrap();
    fs.fail_once_after(0);

    assert!(file.sync_data().is_err());

    // The power is on: reads see the write, and the next call works.
    assert_eq!(contents(&fs, &path), [2; PAGE]);
    file.write_all_at(&[3; 10], PAGE as u64).unwrap();
    // The write the sync failed on is still unsynced, so a crash can lose
    // it: some seed brings back the page as it was synced.
    let lost = (0..SEEDS).any(|seed| {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        fs.fail_once_after(0);
        assert!(file.sync_data().is_err());
        fs.crash(seed);
        contents(&fs, &path) == [1; PAGE]
    });
    assert!(lost, "a write whose sync failed always survived the crash");
}

#[test]
fn a_sync_after_a_failed_one_makes_the_writes_durable() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[2; PAGE], 0).unwrap();
    fs.fail_once_after(0);
    assert!(file.sync_data().is_err());

    file.sync_data().unwrap();

    for seed in 0..SEEDS {
        fs.crash(seed);
        assert_eq!(contents(&fs, &path), [2; PAGE], "seed {seed}");
    }
}

/// A disk whose page 0 was synced as 1s and then written as 2s, with the
/// sync of the 2s failed on a disk that forgets (issue #59).
fn with_a_forgotten_write(fs: &SimFs, path: &Path) {
    fs.set_failed_sync(FailedSync::Forgets);
    let file = fs.open(path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    file.sync_data().unwrap();
    file.write_all_at(&[2; PAGE], 0).unwrap();
    fs.fail_once_after(0);
    assert!(file.sync_data().is_err());
}

#[test]
fn a_failed_sync_that_forgets_leaves_reads_seeing_what_the_disk_lost() {
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        with_a_forgotten_write(&fs, &path);
        // Reads see the forgotten write, as the page cache does.
        assert_eq!(contents(&fs, &path), [2; PAGE]);
        let file = fs.open(&path).unwrap();
        // A later sync does not save it, and a later write of other
        // bytes does not either.
        file.write_all_at(&[3; 10], PAGE as u64).unwrap();
        file.sync_data().unwrap();

        let report = fs.crash(seed);

        assert!(report.writes.is_empty(), "seed {seed}: nothing waits");
        let mut want = vec![1; PAGE];
        want.extend([3; 10]);
        assert_eq!(contents(&fs, &path), want, "seed {seed}");
    }
}

#[test]
fn writing_the_forgotten_bytes_again_saves_them() {
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        with_a_forgotten_write(&fs, &path);
        let file = fs.open(&path).unwrap();
        let mut seen = [0; PAGE];
        file.read_exact_at(&mut seen, 0).unwrap();

        file.write_all_at(&seen, 0).unwrap();
        file.sync_data().unwrap();

        fs.crash(seed);
        assert_eq!(contents(&fs, &path), [2; PAGE], "seed {seed}");
    }
}

#[test]
fn only_a_failed_sync_forgets() {
    let (fs, path) = disk();
    fs.set_failed_sync(FailedSync::Forgets);
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    fs.fail_once_after(0);

    // A failed write changes nothing, and forgets nothing either: the
    // write before it is still there for the next sync.
    assert!(file.write_all_at(&[2; PAGE], 0).is_err());
    file.sync_data().unwrap();

    for seed in 0..SEEDS {
        fs.crash(seed);
        assert_eq!(contents(&fs, &path), [1; PAGE], "seed {seed}");
    }
}

#[test]
fn forgetting_holds_across_crashes() {
    let (fs, path) = disk();
    with_a_forgotten_write(&fs, &path);
    fs.crash(0);
    // Set once, before the crash.
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[2; PAGE], 0).unwrap();
    fs.fail_once_after(0);
    assert!(file.sync_data().is_err());
    file.sync_data().unwrap();

    fs.crash(1);

    assert_eq!(contents(&fs, &path), [1; PAGE]);
}

#[test]
fn a_failed_write_or_length_change_changes_nothing() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    file.sync_data().unwrap();

    fs.fail_once_after(0);
    assert!(file.write_all_at(&[2; PAGE], 0).is_err());
    fs.fail_once_after(0);
    assert!(file.set_len(1).is_err());

    assert_eq!(contents(&fs, &path), [1; PAGE]);
    let report = fs.crash(0);
    assert!(report.writes.is_empty() && report.lengths.is_empty());
}

#[test]
fn fail_once_after_fails_the_call_after_that_many_and_only_it() {
    let (fs, path) = disk();
    let ops = fs.ops();
    let file = fs.open(&path).unwrap();
    fs.fail_once_after(2);
    file.write_all_at(b"oak", 0).unwrap();
    // Reads do not count.
    file.read_exact_at(&mut [0; 3], 0).unwrap();
    file.sync_data().unwrap();

    let Err(err) = fs.open(&path) else {
        panic!("the third call worked");
    };
    // The error a disk gives for a failed read or write: EIO, 5 on Linux
    // and macOS alike.
    assert_eq!(err.raw_os_error(), Some(5), "the third call fails with EIO");

    // It is not counted, and the calls after it work.
    assert_eq!(fs.ops(), ops + 3);
    fs.sync_dir(&dir()).unwrap();
    file.write_all_at(b"tree", 0).unwrap();
    assert_eq!(fs.ops(), ops + 5);
}

#[test]
fn a_power_cut_comes_first_if_both_are_due() {
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    fs.fail_after(1);
    fs.fail_once_after(1);
    file.write_all_at(b"oak", 0).unwrap();
    assert!(file.sync_data().is_err());
    // The power is cut: every call fails, reads too, not just one call.
    assert!(file.size().is_err());
    assert!(file.sync_data().is_err());
    assert!(fs.open(&path).is_err());
}

#[test]
fn a_failure_a_power_cut_got_ahead_of_does_not_carry_over_to_the_next_boot() {
    // Review P4 of PR #57: the cut wins, and the failure is dropped with
    // the rest of what was due, not saved for the next boot.
    let (fs, path) = disk();
    let file = fs.open(&path).unwrap();
    fs.fail_after(0);
    fs.fail_once_after(0);
    assert!(file.write_all_at(b"oak", 0).is_err());

    fs.crash(0);

    let file = fs.open(&path).unwrap();
    file.write_all_at(b"tree", 0).unwrap();
    file.sync_data().unwrap();
}

#[test]
fn ops_counts_what_fail_after_counts() {
    let fs = SimFs::new();
    assert_eq!(fs.ops(), 0);
    fs.create_dir_all(&dir()).unwrap();
    let file = fs.open(&dir().join("data")).unwrap();
    file.write_all_at(b"oak", 0).unwrap();
    file.set_len(10).unwrap();
    file.sync_data().unwrap();
    fs.sync_dir(&dir()).unwrap();
    // Reads, sizes and locks do not count.
    file.read_exact_at(&mut [0; 3], 0).unwrap();
    file.size().unwrap();
    file.try_lock().unwrap();
    assert_eq!(fs.ops(), 6);

    // Cutting the power after the operations so far: the next one fails
    // and does not count.
    fs.fail_after(0);
    assert!(file.write_all_at(b"x", 0).is_err());
    assert_eq!(fs.ops(), 6);
    // The count goes on across a crash.
    fs.crash(0);
    fs.open(&dir().join("data")).unwrap();
    assert_eq!(fs.ops(), 7);
}

#[test]
fn a_crash_reports_what_became_of_each_unsynced_change() {
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        file.set_len(2 * PAGE as u64).unwrap();
        let new = dir().join("new");
        fs.open(&new).unwrap();
        drop(file);

        let report = fs.crash(seed);
        assert_eq!(report.writes.len(), 1, "seed {seed}");
        let WriteFate {
            path: written,
            offset,
            len,
            landing,
        } = &report.writes[0];
        assert_eq!((written, *offset, *len), (&path, 0, PAGE));
        // The report agrees with the disk, sector by sector.
        let after = contents(&fs, &path);
        let landed: Vec<bool> = after[..PAGE]
            .chunks(SECTOR as usize)
            .map(|sector| sector[0] == 2)
            .collect();
        match landing {
            Landing::Lost => assert!(landed.iter().all(|&l| !l), "seed {seed}"),
            Landing::Kept => assert!(landed.iter().all(|&l| l), "seed {seed}"),
            Landing::Torn { sectors } => assert_eq!(sectors, &landed, "seed {seed}"),
            Landing::LengthOnly { .. } => panic!("seed {seed}: the write was inside the file"),
            other => panic!("seed {seed}: {other:?}"),
        }
        let [LengthFate {
            path: resized,
            len,
            landed,
        }] = report.lengths.as_slice()
        else {
            panic!("seed {seed}: one length change expected");
        };
        assert_eq!((resized, *len), (&path, 2 * PAGE as u64));
        assert_eq!(*landed, after.len() == 2 * PAGE, "seed {seed}");
        assert_eq!(
            report.vanished.contains(&new),
            !fs.exists(&new),
            "seed {seed}"
        );
        seen.insert(kind(landing));
    }
    assert_eq!(seen.len(), 3);
}

/// The name of a landing, for counting which ones a test saw.
fn kind(landing: &Landing) -> &'static str {
    match landing {
        Landing::Lost => "lost",
        Landing::Kept => "kept",
        Landing::Torn { .. } => "torn",
        Landing::LengthOnly { .. } => "length only",
        _ => "unknown",
    }
}

#[test]
fn a_write_past_the_end_can_land_as_its_length_alone_with_zeros() {
    // A file system can write the new length before the bytes (ext4 in
    // writeback mode, XFS): the file grows, and what grew reads as zeros.
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        drop(file);

        let report = fs.crash(seed);
        let after = contents(&fs, &path);
        let [WriteFate { landing, .. }] = report.writes.as_slice() else {
            panic!("seed {seed}: one write expected");
        };
        // The report agrees with the disk.
        match landing {
            Landing::Lost => assert!(after.is_empty(), "seed {seed}"),
            Landing::Kept => assert_eq!(after, [2; PAGE], "seed {seed}"),
            Landing::Torn { sectors } => {
                let last = sectors.iter().rposition(|&s| s).map_or(0, |i| i + 1);
                assert_eq!(after.len(), last * SECTOR as usize, "seed {seed}");
            }
            Landing::LengthOnly { zeros_from } => {
                assert_eq!(*zeros_from, 0, "seed {seed}");
                assert_eq!(after, [0; PAGE], "seed {seed}");
            }
            other => panic!("seed {seed}: {other:?}"),
        }
        seen.insert(kind(landing));
    }
    assert_eq!(
        seen,
        BTreeSet::from(["kept", "length only", "lost", "torn"])
    );
}

#[test]
fn only_the_part_past_the_old_end_reads_as_zeros() {
    // A page of ones, then two pages of twos over it: the first page was
    // inside the file when written, so landing the length alone leaves it
    // as the disk had it.
    let mut length_only = 0;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; 2 * PAGE], 0).unwrap();
        drop(file);

        let report = fs.crash(seed);
        if let Landing::LengthOnly { zeros_from } = report.writes[0].landing {
            length_only += 1;
            assert_eq!(zeros_from, PAGE as u64, "seed {seed}");
            let after = contents(&fs, &path);
            assert_eq!(after[..PAGE], [1; PAGE], "seed {seed}");
            assert_eq!(after[PAGE..], [0; PAGE], "seed {seed}");
        }
    }
    assert!(length_only > 0);
}

#[test]
fn a_write_beyond_the_end_reads_as_zeros_from_its_offset() {
    let mut length_only = 0;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], 2 * PAGE as u64).unwrap();
        drop(file);

        let report = fs.crash(seed);
        if let Landing::LengthOnly { zeros_from } = report.writes[0].landing {
            length_only += 1;
            assert_eq!(zeros_from, 2 * PAGE as u64, "seed {seed}");
            let after = contents(&fs, &path);
            assert_eq!(after[..PAGE], [1; PAGE], "seed {seed}");
            assert_eq!(after[PAGE..], [0; 2 * PAGE], "seed {seed}");
        }
    }
    assert!(length_only > 0);
}

#[test]
fn zeros_never_cover_bytes_the_disk_still_holds() {
    // A page of ones, emptied without a sync, then a short write at 0. A
    // file system journals the emptying before the growth, so the write's
    // length alone lands only on an emptied file: then it is 20 zeros. If
    // the emptying is lost, the write is inside the file on the disk, and
    // the old bytes are never zeroed.
    let mut zeros = 0;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.set_len(0).unwrap();
        file.write_all_at(&[2; 20], 0).unwrap();
        drop(file);

        let report = fs.crash(seed);
        let after = contents(&fs, &path);
        let length_only = matches!(report.writes[0].landing, Landing::LengthOnly { .. });
        if report.lengths[0].landed {
            if length_only {
                zeros += 1;
                assert_eq!(after, [0; 20], "seed {seed}");
            }
        } else {
            assert!(!length_only, "seed {seed}: zeros over the old page");
            assert_eq!(after.len(), PAGE, "seed {seed}");
            assert_eq!(after[20..], [1; PAGE - 20], "seed {seed}");
            assert!(!after[..20].contains(&0), "seed {seed}");
        }
    }
    assert!(zeros > 0);
}

#[test]
fn a_write_into_grown_space_is_inside_the_file_once_the_growth_landed() {
    // Growing a file with set_len leaves zeros, and lands or not. A write
    // into the grown part lands its length alone only if the growth was
    // lost, when it is past the end on the disk after all.
    let mut length_only_without_growth = 0;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.set_len(2 * PAGE as u64).unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        drop(file);

        let report = fs.crash(seed);
        let length_only = matches!(report.writes[0].landing, Landing::LengthOnly { .. });
        if report.lengths[0].landed {
            assert!(!length_only, "seed {seed}");
        } else if length_only {
            length_only_without_growth += 1;
            assert_eq!(contents(&fs, &path), [0; PAGE], "seed {seed}");
        }
    }
    assert!(length_only_without_growth > 0);
}

// The engine on the simulated disk.

/// Commits key `i` for `i` in `0..commits`, with values long enough that
/// some commits split a leaf and change the meta page, and others do not.
fn commit_keys(db: &Db<SimFs>, commits: u32) {
    for i in 0..commits {
        let mut txn = db.begin();
        txn.put(&i.to_be_bytes(), &vec![i as u8; 300]).unwrap();
        txn.commit().unwrap();
    }
}

#[test]
fn the_engine_keeps_every_commit_through_a_crash() {
    // A crash right after each commit in turn, so the last commit before
    // it is sometimes one that changed the meta page and sometimes not.
    for commits in 1..=40 {
        for seed in 0..20 {
            let fs = SimFs::new();
            let db = Db::open_with(fs.clone(), dir()).unwrap();
            commit_keys(&db, commits);
            // Work that was never committed, cut off by the crash.
            let mut txn = db.begin();
            txn.put(b"uncommitted", b"x").unwrap();
            drop(txn);
            drop(db);

            fs.crash(seed);
            let db = Db::open_with(fs.clone(), dir()).unwrap();
            let txn = db.begin();
            for i in 0..commits {
                assert_eq!(
                    txn.get(&i.to_be_bytes()).unwrap(),
                    Some(vec![i as u8; 300]),
                    "{commits} commits, seed {seed}, key {i}"
                );
            }
            assert_eq!(txn.get(b"uncommitted").unwrap(), None);
        }
    }
}

#[test]
fn a_new_database_survives_a_crash_right_after_opening() {
    for seed in 0..SEEDS {
        let fs = SimFs::new();
        drop(Db::open_with(fs.clone(), dir()).unwrap());

        fs.crash(seed);
        assert!(fs.exists(&dir().join(DATA_FILE)), "seed {seed}");
        Db::open_with(fs.clone(), dir()).unwrap();
    }
}

/// A disk whose file at `path` was synced as 1s, then written as 2s at
/// `at` without a sync, and crashed with `seed` on a disk that garbles.
fn garbled(seed: u64, at: std::ops::Range<usize>) -> (Vec<u8>, Landing) {
    let (fs, path) = disk();
    fs.set_torn_sector(TornSector::Garbled);
    let file = fs.open(&path).unwrap();
    file.write_all_at(&[1; PAGE], 0).unwrap();
    file.sync_data().unwrap();
    file.write_all_at(&vec![2; at.len()], at.start as u64)
        .unwrap();
    drop(file);
    let report = fs.crash(seed);
    (contents(&fs, &path), report.writes[0].landing.clone())
}

#[test]
fn a_disk_that_garbles_leaves_garbage_in_the_sectors_a_torn_write_missed() {
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let (after, landing) = garbled(seed, 0..PAGE);
        assert_eq!(after.len(), PAGE, "seed {seed}");
        for (i, sector) in after.chunks(SECTOR as usize).enumerate() {
            let landed = match &landing {
                Landing::Kept => true,
                Landing::Lost => false,
                Landing::Torn { sectors } => sectors[i],
                other => panic!("seed {seed}: {other:?}"),
            };
            let want = match (&landing, landed) {
                (_, true) => 2,
                (Landing::Lost, false) => 1,
                // Neither the old bytes nor the new ones.
                _ => !1,
            };
            assert!(sector.iter().all(|&b| b == want), "seed {seed}, sector {i}");
            seen.insert(want);
        }
    }
    assert_eq!(seen, BTreeSet::from([1, 2, !1]));
}

#[test]
fn a_disk_that_garbles_touches_only_the_bytes_the_write_covers() {
    // Powersafe overwrite: the rest of a sector a write covers in part
    // stays as it was.
    for seed in 0..SEEDS {
        let (after, _) = garbled(seed, 100..700);
        assert!(after[..100].iter().all(|&b| b == 1), "seed {seed}");
        assert!(after[700..].iter().all(|&b| b == 1), "seed {seed}");
    }
}

#[test]
fn a_disk_that_garbles_leaves_nothing_past_the_end_a_torn_write_missed() {
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        fs.set_torn_sector(TornSector::Garbled);
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        drop(file);

        let report = fs.crash(seed);
        let after = contents(&fs, &path);
        if let Landing::Torn { sectors } = &report.writes[0].landing {
            let landed = sectors.iter().rposition(|&l| l).map_or(0, |i| i + 1);
            assert_eq!(after.len(), landed * SECTOR as usize, "seed {seed}");
            for (sector, &landed) in after.chunks(SECTOR as usize).zip(sectors) {
                let want = if landed { 2 } else { 0 };
                assert!(sector.iter().all(|&b| b == want), "seed {seed}");
            }
        }
    }
}

#[test]
fn a_disk_that_garbles_lands_the_same_sectors_for_a_seed() {
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], 0).unwrap();
        drop(file);
        let report = fs.crash(seed);
        assert_eq!(
            report.writes[0].landing,
            garbled(seed, 0..PAGE).1,
            "seed {seed}"
        );
    }
}

/// A disk with `old` synced at `dir()/b` and `new` synced at `dir()/a`,
/// both entries durable, then `a` renamed to `b` without a directory sync.
fn renamed(old: &[u8], new: &[u8]) -> SimFs {
    let fs = SimFs::new();
    fs.create_dir_all(&dir()).unwrap();
    for (name, bytes) in [("b", old), ("a", new)] {
        let file = fs.open(&dir().join(name)).unwrap();
        file.write_all_at(bytes, 0).unwrap();
        file.sync_data().unwrap();
    }
    fs.sync_dir(&dir()).unwrap();
    fs.rename(&dir().join("a"), &dir().join("b")).unwrap();
    fs
}

#[test]
fn a_rename_moves_the_file_and_its_open_handles() {
    let fs = SimFs::new();
    fs.create_dir_all(&dir()).unwrap();
    let file = fs.open(&dir().join("a")).unwrap();
    file.write_all_at(b"oak", 0).unwrap();
    fs.open(&dir().join("b"))
        .unwrap()
        .write_all_at(b"old", 0)
        .unwrap();

    fs.rename(&dir().join("a"), &dir().join("b")).unwrap();

    assert!(!fs.exists(&dir().join("a")));
    assert_eq!(contents(&fs, &dir().join("b")), b"oak");
    file.write_all_at(b"!", 3).unwrap();
    assert_eq!(contents(&fs, &dir().join("b")), b"oak!");
}

#[test]
fn an_unsynced_rename_lands_whole_or_not_at_all() {
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let fs = renamed(b"old", b"new");
        let report = fs.crash(seed);
        let landed = report.renames[0].landed;
        assert_eq!(
            report.renames,
            [RenameFate {
                from: dir().join("a"),
                to: dir().join("b"),
                landed
            }]
        );
        if landed {
            assert_eq!(contents(&fs, &dir().join("b")), b"new", "seed {seed}");
            assert!(!fs.exists(&dir().join("a")), "seed {seed}");
        } else {
            assert_eq!(contents(&fs, &dir().join("b")), b"old", "seed {seed}");
            assert_eq!(contents(&fs, &dir().join("a")), b"new", "seed {seed}");
        }
        seen.insert(landed);
    }
    assert_eq!(seen, BTreeSet::from([false, true]));
}

#[test]
fn a_rename_whose_directory_was_synced_survives_every_crash() {
    for seed in 0..SEEDS {
        let fs = renamed(b"old", b"new");
        fs.sync_dir(&dir()).unwrap();
        let report = fs.crash(seed);
        assert!(report.renames.is_empty());
        assert_eq!(contents(&fs, &dir().join("b")), b"new", "seed {seed}");
        assert!(!fs.exists(&dir().join("a")), "seed {seed}");
    }
}

#[test]
fn renames_land_in_order() {
    let mut landed = BTreeSet::new();
    for seed in 0..SEEDS {
        let fs = renamed(b"old", b"new");
        let file = fs.open(&dir().join("a")).unwrap();
        file.write_all_at(b"newer", 0).unwrap();
        file.sync_data().unwrap();
        fs.rename(&dir().join("a"), &dir().join("b")).unwrap();

        let report = fs.crash(seed);
        let fates: Vec<bool> = report.renames.iter().map(|r| r.landed).collect();
        assert!(
            fates != [false, true],
            "seed {seed}: a later rename landed alone"
        );
        let want: &[u8] = match fates[..] {
            [true, true] => b"newer",
            [true, false] => b"new",
            _ => b"old",
        };
        assert_eq!(contents(&fs, &dir().join("b")), want, "seed {seed}");
        landed.insert(fates);
    }
    assert_eq!(landed.len(), 3);
}

#[test]
fn a_rename_of_a_new_file_that_does_not_land_may_lose_the_file() {
    let mut vanished = false;
    for seed in 0..SEEDS {
        let fs = SimFs::new();
        fs.create_dir_all(&dir()).unwrap();
        let file = fs.open(&dir().join("a")).unwrap();
        file.write_all_at(b"oak", 0).unwrap();
        file.sync_data().unwrap();
        fs.rename(&dir().join("a"), &dir().join("b")).unwrap();

        let report = fs.crash(seed);
        if !report.renames[0].landed {
            assert!(!fs.exists(&dir().join("b")), "seed {seed}");
            vanished |= !fs.exists(&dir().join("a"));
        }
    }
    assert!(vanished);
}

#[test]
fn a_failed_rename_changes_nothing() {
    let fs = SimFs::new();
    fs.create_dir_all(&dir()).unwrap();
    fs.open(&dir().join("a"))
        .unwrap()
        .write_all_at(b"new", 0)
        .unwrap();
    fs.open(&dir().join("b"))
        .unwrap()
        .write_all_at(b"old", 0)
        .unwrap();
    fs.fail_once_after(0);
    assert!(fs.rename(&dir().join("a"), &dir().join("b")).is_err());
    assert_eq!(contents(&fs, &dir().join("a")), b"new");
    assert_eq!(contents(&fs, &dir().join("b")), b"old");
}

// Old blocks past the end (design 0039).

/// A disk whose file at `path` held `old` at offset 0, written and cut
/// off again, so its blocks are old blocks of this path; then `held`
/// bytes of 1s, synced; then `grow` bytes of 2s written right after them
/// without a sync. Grown bytes come out as `grown` says, given the
/// operations that wrote `old` (for a [`StaleFrom::Copy`] of them alone).
/// Returns the file after a crash with `seed`, and what became of the
/// write of 2s.
fn grown(
    grown: impl Fn(std::ops::Range<u64>) -> GrownBytes,
    old: &[u8],
    held: usize,
    grow: usize,
    seed: u64,
) -> (Vec<u8>, Landing) {
    let (fs, path) = disk();
    // On from the start, so the disk remembers every block written.
    fs.set_grown_bytes(grown(0..0));
    let file = fs.open(&path).unwrap();
    let before = fs.ops();
    file.write_all_at(old, 0).unwrap();
    fs.set_grown_bytes(grown(before + 1..fs.ops() + 1));
    file.set_len(0).unwrap();
    file.write_all_at(&vec![1; held], 0).unwrap();
    file.sync_data().unwrap();
    file.write_all_at(&vec![2; grow], held as u64).unwrap();
    drop(file);
    let report = fs.crash(seed);
    let [WriteFate { landing, .. }] = report.writes.as_slice() else {
        panic!("seed {seed}: one unsynced write expected");
    };
    (contents(&fs, &path), landing.clone())
}

/// A [`grown`] knob that does not look at the operations.
fn fixed(grown: GrownBytes) -> impl Fn(std::ops::Range<u64>) -> GrownBytes {
    move |_| grown.clone()
}

/// A [`grown`] knob that copies the old blocks of `data`, shifted by
/// `shift` grains.
fn old_of_data(grain: Grain, shift: i64) -> impl Fn(std::ops::Range<u64>) -> GrownBytes {
    move |ops| {
        stale(
            grain,
            StaleFrom::Copy {
                path: dir().join("data"),
                shift,
                ops,
            },
        )
    }
}

fn stale(grain: Grain, from: StaleFrom) -> GrownBytes {
    GrownBytes::Stale(Stale { grain, from })
}

/// The pieces of a stale landing, or `None` for any other landing.
fn pieces(landing: &Landing) -> Option<(u64, &[StalePiece])> {
    match landing {
        Landing::Stale { zeros_from, pieces } => Some((*zeros_from, pieces)),
        _ => None,
    }
}

#[test]
fn grown_bytes_are_zeros_unless_asked_and_a_seed_gives_the_disk_it_gave_before() {
    // The knob is off by default, and turning it on changes nothing but
    // the writes that land their length alone (design 0039 Q8).
    let old = vec![9; 3 * PAGE];
    let mut stale_seen = 0;
    for seed in 0..SEEDS {
        let default = grown(fixed(GrownBytes::default()), &old, 100, 2 * PAGE, seed);
        let zeros = grown(fixed(GrownBytes::Zeros), &old, 100, 2 * PAGE, seed);
        assert_eq!(default, zeros, "seed {seed}");
        let on = grown(
            fixed(stale(Grain::Sector, StaleFrom::Mixed)),
            &old,
            100,
            2 * PAGE,
            seed,
        );
        match (&default.1, &on.1) {
            (
                Landing::LengthOnly { zeros_from },
                Landing::Stale {
                    zeros_from: from, ..
                },
            ) => {
                assert_eq!(zeros_from, from, "seed {seed}");
                assert_eq!(default.0.len(), on.0.len(), "seed {seed}");
                stale_seen += 1;
            }
            _ => assert_eq!(default, on, "seed {seed}"),
        }
    }
    assert!(stale_seen > 0);
}

#[test]
fn old_blocks_come_only_after_the_block_that_holds_the_end_on_the_disk() {
    // Realistic grain: the block the disk's end is in reads zeros past
    // the end, as the kernel zeroes a page past the end of a file; whole
    // blocks after it may be old.
    let old = vec![9; 4 * PAGE];
    let mut seen = 0;
    for seed in 0..SEEDS {
        let (after, landing) = grown(
            fixed(stale(Grain::Block, StaleFrom::Random)),
            &old,
            100,
            3 * PAGE,
            seed,
        );
        let Some((zeros_from, pieces)) = pieces(&landing) else {
            continue;
        };
        seen += 1;
        assert_eq!(zeros_from, 100, "seed {seed}");
        assert_eq!(after.len(), 100 + 3 * PAGE, "seed {seed}");
        assert!(after[..100].iter().all(|&b| b == 1), "seed {seed}");
        assert!(after[100..PAGE].iter().all(|&b| b == 0), "seed {seed}");
        let at: Vec<(u64, u64)> = pieces.iter().map(|p| (p.at, p.len)).collect();
        assert_eq!(
            at,
            [(4096, 4096), (8192, 4096), (12288, 100)],
            "seed {seed}"
        );
        assert!(pieces.iter().all(|p| p.from == StaleSource::Random));
        // Random bytes, not zeros and not what was written.
        assert!(after[PAGE..].iter().any(|&b| b != 0), "seed {seed}");
        assert!(after[PAGE..].iter().any(|&b| b != 2), "seed {seed}");
    }
    assert!(seen > 0);
}

#[test]
fn the_harsh_grain_puts_old_bytes_right_after_the_end_by_sector() {
    let old = vec![9; 4 * PAGE];
    let mut seen = 0;
    for seed in 0..SEEDS {
        let (after, landing) = grown(
            fixed(stale(Grain::Sector, StaleFrom::Zeros)),
            &old,
            100,
            PAGE,
            seed,
        );
        let Some((zeros_from, pieces)) = pieces(&landing) else {
            continue;
        };
        seen += 1;
        assert_eq!(zeros_from, 100);
        let at: Vec<u64> = pieces.iter().map(|p| p.at).collect();
        assert_eq!(
            at,
            [100, 512, 1024, 1536, 2048, 2560, 3072, 3584, 4096],
            "seed {seed}"
        );
        assert_eq!(pieces[0].len, 412);
        assert_eq!(pieces[8].len, 100);
        assert!(after[100..].iter().all(|&b| b == 0), "seed {seed}");
    }
    assert!(seen > 0);
}

#[test]
fn an_old_block_keeps_its_place_in_the_block() {
    // The 9s the file held before at bytes 100.. come back at the same
    // bytes: a block is reused whole, so an old byte stays where it was in
    // its block.
    let mut old = vec![0; 3 * PAGE];
    for (i, b) in old.iter_mut().enumerate() {
        *b = (i % 251) as u8 + 3;
    }
    let mut seen = 0;
    for seed in 0..SEEDS {
        for grain in [Grain::Block, Grain::Sector] {
            let (after, landing) = grown(old_of_data(grain, 0), &old, 100, 2 * PAGE, seed);
            let Some((_, pieces)) = pieces(&landing) else {
                continue;
            };
            seen += 1;
            // Pieces of an old block of this path come from the write of
            // `old`, the newest version of those blocks.
            let first = pieces[0].at as usize;
            assert_eq!(first, if grain == Grain::Block { PAGE } else { 100 });
            assert_eq!(
                after[first..],
                old[first..100 + 2 * PAGE],
                "seed {seed} {grain:?}"
            );
            for piece in pieces {
                let StaleSource::Block { path, offset, .. } = &piece.from else {
                    panic!("seed {seed}: {piece:?}");
                };
                assert_eq!(path, &dir().join("data"));
                assert_eq!(*offset, piece.at);
            }
        }
    }
    assert!(seen > 0);
}

#[test]
fn a_shifted_copy_brings_another_block_of_the_path_to_the_same_place_in_its_block() {
    let mut old = vec![0; 3 * PAGE];
    for (i, b) in old.iter_mut().enumerate() {
        *b = (i % 251) as u8 + 3;
    }
    let mut seen = 0;
    for seed in 0..SEEDS {
        let (after, landing) = grown(old_of_data(Grain::Sector, -1), &old, PAGE, PAGE, seed);
        let Some((_, pieces)) = pieces(&landing) else {
            continue;
        };
        seen += 1;
        // Sector i of the grown page holds sector i - 1 of the file.
        assert_eq!(pieces[0].at, PAGE as u64);
        assert_eq!(
            after[PAGE..],
            old[PAGE - SECTOR as usize..2 * PAGE - SECTOR as usize],
            "seed {seed}"
        );
    }
    assert!(seen > 0);
}

#[test]
fn a_copy_takes_the_newest_version_in_its_range_of_operations_or_zeros() {
    // Three versions of block 1, written at operations base + 2, + 3 and
    // + 4 (the open is base + 1): the range picks which one comes back.
    // The write of 2s is not one of them: its bytes did not land.
    let mut seen = 0;
    for seed in 0..SEEDS {
        let mut stale_landing = false;
        for (ops, want) in [(0..3, 5), (0..4, 6), (3..u64::MAX, 7), (0..2, 0)] {
            let (fs, path) = disk();
            let base = fs.ops();
            let ops = base + ops.start..base.saturating_add(ops.end);
            fs.set_grown_bytes(stale(
                Grain::Block,
                StaleFrom::Copy {
                    path: path.clone(),
                    shift: 0,
                    ops: ops.clone(),
                },
            ));
            let file = fs.open(&path).unwrap();
            for fill in [5u8, 6, 7] {
                file.write_all_at(&[fill; 2 * PAGE], 0).unwrap();
            }
            file.set_len(PAGE as u64).unwrap();
            file.sync_data().unwrap();
            file.write_all_at(&[2; PAGE], PAGE as u64).unwrap();
            drop(file);
            let report = fs.crash(seed);
            if pieces(&report.writes[0].landing).is_none() {
                continue;
            }
            stale_landing = true;
            let after = contents(&fs, &path);
            assert!(
                after[PAGE..].iter().all(|&b| b == want),
                "seed {seed}, ops {ops:?}"
            );
        }
        seen += u32::from(stale_landing);
    }
    assert!(seen > 0);
}

#[test]
fn mixed_old_blocks_come_from_every_source_and_the_same_seed_gives_the_same_disk() {
    // Zeros, random bytes, this path's old blocks, and another file's.
    let run = |seed: u64| {
        let (fs, path) = disk();
        fs.set_grown_bytes(stale(Grain::Sector, StaleFrom::Mixed));
        let other = fs.open(&dir().join("other")).unwrap();
        other.write_all_at(&[4; 4 * PAGE], 0).unwrap();
        other.sync_data().unwrap();
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[9; 4 * PAGE], 0).unwrap();
        file.set_len(0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; 4 * PAGE], 0).unwrap();
        drop((file, other));
        let report = fs.crash(seed);
        (contents(&fs, &path), report)
    };
    let mut seen = BTreeSet::new();
    for seed in 0..SEEDS {
        let (after, report) = run(seed);
        assert_eq!((after.clone(), report.clone()), run(seed), "seed {seed}");
        let Some((_, pieces)) = pieces(&report.writes[0].landing) else {
            continue;
        };
        for piece in pieces {
            let bytes = &after[piece.at as usize..(piece.at + piece.len) as usize];
            let what = match &piece.from {
                StaleSource::Zeros => {
                    assert!(bytes.iter().all(|&b| b == 0));
                    "zeros"
                }
                StaleSource::Random => "random",
                StaleSource::Block { path, .. } if path.ends_with("other") => {
                    assert!(bytes.iter().all(|&b| b == 4));
                    "other file"
                }
                StaleSource::Block { .. } => {
                    // This path's old 9s. Never the 2s of the very write:
                    // landing its length alone means its bytes did not.
                    assert!(bytes.iter().all(|&b| b == 9), "seed {seed}");
                    "same path"
                }
                other => panic!("{other:?}"),
            };
            seen.insert(what);
        }
    }
    assert_eq!(
        seen,
        BTreeSet::from(["other file", "random", "same path", "zeros"])
    );
}

#[test]
fn old_blocks_stay_on_the_disk_across_crashes() {
    // A block a file held before a crash can come back after it.
    let mut seen = 0;
    for seed in 0..SEEDS {
        let (fs, path) = disk();
        fs.set_grown_bytes(stale(
            Grain::Block,
            StaleFrom::Copy {
                path: path.clone(),
                shift: 0,
                ops: 0..u64::MAX,
            },
        ));
        let file = fs.open(&path).unwrap();
        file.write_all_at(&[9; 2 * PAGE], 0).unwrap();
        drop(file);
        fs.crash(seed);
        let file = fs.open(&path).unwrap();
        file.set_len(PAGE as u64).unwrap();
        file.write_all_at(&[1; PAGE], 0).unwrap();
        file.sync_data().unwrap();
        file.write_all_at(&[2; PAGE], PAGE as u64).unwrap();
        drop(file);
        let report = fs.crash(seed);
        if pieces(&report.writes[0].landing).is_some() {
            seen += 1;
            assert_eq!(contents(&fs, &path)[PAGE..], [9; PAGE], "seed {seed}");
        }
    }
    assert!(seen > 0);
    assert_eq!(BLOCK, PAGE as u64);
}

#[test]
fn a_seed_lands_the_writes_it_landed_before_old_blocks_came() {
    // Pinned from origin/main before design 0039: one write past the end,
    // crashed with seeds 0..24. Old blocks must not draw before the
    // landing, with the knob off or on.
    const BEFORE: &str = "KTKLKTTLKKKLSKTTTSKSLKTK";
    for grown in [GrownBytes::Zeros, stale(Grain::Sector, StaleFrom::Mixed)] {
        let landed: String = (0..24)
            .map(|seed| {
                let (fs, path) = disk();
                fs.set_grown_bytes(grown.clone());
                let file = fs.open(&path).unwrap();
                file.write_all_at(&[2; PAGE], 0).unwrap();
                drop(file);
                match &fs.crash(seed).writes[0].landing {
                    Landing::Lost => 'L',
                    Landing::Kept => 'K',
                    Landing::Torn { .. } => 'T',
                    Landing::LengthOnly { .. } | Landing::Stale { .. } => 'S',
                    _ => '?',
                }
            })
            .collect();
        assert_eq!(landed, BEFORE, "{grown:?}");
    }
}
