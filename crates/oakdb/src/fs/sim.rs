//! A simulated file system in memory, for crash tests.
//!
//! [`SimFs`] keeps two copies of every file: what reads see, and what is on
//! the "disk", which is only what was synced. Until then each write and
//! length change waits in a list. [`SimFs::crash`] cuts the power and starts
//! again: each waiting change is kept, lost, or (for a write) torn so that
//! only some of its 512-byte sectors land. A write past the end of the
//! file on the disk may also land its new length alone, the grown part
//! reading as zeros. A file created since its directory was last synced may vanish,
//! and renames since then land in order up to some point.
//! A seed makes every choice, so the same seed and the same operations
//! always give the same disk.
//!
//! [`SimFs::fail_after`] cuts the power part way through the engine's work:
//! after a given number of operations that change the disk, every call
//! fails until the next crash. [`SimFs::fail_once_after`] makes one such
//! call fail with the power still on, as a disk that reports an error does.
//! What a failed sync does to the changes it was to save is
//! [`SimFs::set_failed_sync`]'s to say: they keep waiting, or, as Linux
//! does, reads still see them but the disk never gets them (issue #59).
//! [`SimFs::set_torn_sector`] says what a sector a torn write did not land
//! holds: the old bytes, or garbage where it was overwriting bytes the disk
//! held (design 0014). [`SimFs::set_grown_bytes`] says what the part of a
//! file that grew by its length alone holds: zeros, or old blocks some
//! file held before, as ext4 in writeback mode can leave (design 0039).
//!
//! [`SimFs::hold_syncs`] makes syncs wait at a gate until the test lets them
//! go, so a test can see what other threads do while a commit is syncing
//! (issue #27, design 0018).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{Fs, FsFile};

/// The unit a torn write lands in: a disk writes whole sectors or nothing.
pub const SECTOR: u64 = 512;

/// The unit a file system gives a file room in, and so the unit an old
/// block comes back in (design 0039).
pub const BLOCK: u64 = 4096;

/// A file system that lives in memory and can lose power.
///
/// Clones share the same disk, so a test can keep one and hand another to
/// the engine.
#[derive(Clone, Default)]
pub struct SimFs {
    disk: Arc<Mutex<Disk>>,
    gate: Arc<Gate>,
}

/// Where syncs wait while a test holds them ([`SimFs::hold_syncs`]). Apart
/// from the disk, so other calls go on while a sync waits.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    /// Whether syncs wait.
    held: bool,
    /// The threads of the syncs that came to the gate while it was held,
    /// in order, by name.
    arrived: Vec<Option<String>>,
    /// How many of `arrived` [`HeldSyncs::wait_for_sync`] has reported.
    reported: usize,
    /// How many of `arrived`, the first ones, may go on although syncs are
    /// held ([`HeldSyncs::let_waiting_go`]).
    let_go: usize,
    /// Whether the next sync panics ([`SimFs::panic_at_next_sync`]).
    panic_next: bool,
    /// How long each sync takes ([`SimFs::set_sync_delay`]).
    sync_delay: Duration,
}

impl Gate {
    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits while the gate is held, noting the calling thread. Panics
    /// instead if [`SimFs::panic_at_next_sync`] asked for it.
    fn pass(&self) {
        let mut state = self.state();
        if std::mem::take(&mut state.panic_next) {
            drop(state);
            panic!("a sync panicked, as the test asked");
        }
        let delay = state.sync_delay;
        if !delay.is_zero() {
            drop(state);
            std::thread::sleep(delay);
            state = self.state();
        }
        if !state.held {
            return;
        }
        state
            .arrived
            .push(std::thread::current().name().map(String::from));
        let mine = state.arrived.len();
        self.changed.notify_all();
        while state.held && state.let_go < mine {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Holds every sync of a [`SimFs`] until released or dropped. From
/// [`SimFs::hold_syncs`].
pub struct HeldSyncs {
    gate: Arc<Gate>,
}

impl HeldSyncs {
    /// How long [`HeldSyncs::wait_for_sync`] waits before it gives up.
    pub const TIMEOUT: Duration = Duration::from_secs(10);

    /// Waits until one more sync than reported so far is waiting at the
    /// gate, and returns the name of the thread that called it, if it has
    /// one.
    ///
    /// # Panics
    ///
    /// If no sync comes within [`HeldSyncs::TIMEOUT`]. The gate is let go
    /// first, so the threads waiting at it can finish.
    pub fn wait_for_sync(&self) -> Option<String> {
        let deadline = Instant::now() + Self::TIMEOUT;
        let mut state = self.gate.state();
        while state.arrived.len() == state.reported {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                state.held = false;
                self.gate.changed.notify_all();
                panic!("no sync came to the gate within {:?}", Self::TIMEOUT);
            }
            state = self
                .gate
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.reported += 1;
        state.arrived[state.reported - 1].clone()
    }

    /// Lets the syncs waiting at the gate now go on, and keeps holding the
    /// ones that come after: a test can hold one commit's sync, then the
    /// next one's (issue #28).
    pub fn let_waiting_go(&self) {
        let mut state = self.gate.state();
        state.let_go = state.arrived.len();
        self.gate.changed.notify_all();
    }

    /// Lets every waiting sync go, and the ones after it pass.
    pub fn release(self) {}
}

impl Drop for HeldSyncs {
    fn drop(&mut self) {
        let mut state = self.gate.state();
        state.held = false;
        state.arrived.clear();
        state.reported = 0;
        state.let_go = 0;
        self.gate.changed.notify_all();
    }
}

#[derive(Default)]
struct Disk {
    /// Counts crashes. Handles opened before the last one stop working.
    boot: u64,
    /// The power is cut: every call fails until [`SimFs::crash`].
    down: bool,
    /// Operations that change the disk left before the power is cut.
    ops_left: Option<u64>,
    /// Operations that changed the disk so far, across crashes.
    ops: u64,
    /// Operations that change the disk left before one fails with the
    /// power on.
    fail_once_left: Option<u64>,
    /// Directories. They are always durable: [`Fs::create_dir_all`] syncs
    /// them, and nothing else makes one.
    dirs: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, File>,
    /// Gives each handle its own number, for locks.
    next_handle: u64,
    /// What a failed sync does to the changes it was to save.
    failed_sync: FailedSync,
    /// What a sector a torn write did not land holds.
    torn_sector: TornSector,
    /// Renames since their directory was last synced, oldest first.
    renames: Vec<Rename>,
    /// Gives each file its own number, so handles follow it when renamed.
    next_inode: u64,
    /// What the part of a file that grew by its length alone holds.
    grown_bytes: GrownBytes,
    /// Every block written while [`GrownBytes::Stale`] is on: what an old
    /// block can bring back.
    blocks: Blocks,
    /// Where [`Fs::random_u64`] is in its own SplitMix64 stream. Apart
    /// from crash seeds, so a seed lands the same writes as before ids
    /// were drawn; and the same on every new disk, so a test that plays a
    /// case again on a new disk writes the same bytes.
    random: u64,
    /// What [`Fs::now_unix_secs`] returns ([`SimFs::set_clock`]).
    clock: u64,
}

/// What the part of a file past its end on the disk holds when a write
/// there lands its length alone (design 0039). Draws nothing unless
/// [`GrownBytes::Stale`], so a seed gives the disk it gave before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum GrownBytes {
    /// Zeros, as [`Landing::LengthOnly`] says.
    #[default]
    Zeros,
    /// Old blocks: the file system gave the file blocks some file used
    /// before, and the new length reached the disk before the bytes did.
    /// Such a write lands as [`Landing::Stale`].
    Stale(Stale),
}

/// Where old blocks come from, and in what unit. Both fields are public,
/// so a test builds one directly. [`SimFs::set_grown_bytes`] with another
/// `Stale` while it is on replaces it: the next crash draws from the new
/// one, and the blocks remembered so far stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub grain: Grain,
    pub from: StaleFrom,
}

/// The unit old bytes come back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain {
    /// Realistic: whole [`BLOCK`]s, and only after the block that holds
    /// the end of the file on the disk, whose bytes past the end read as
    /// zeros (the kernel zeroes a page past the end of a file).
    Block,
    /// Harsh: [`SECTOR`]s, from the end of the file on the disk on, as if
    /// blocks were a sector long. It finds holes the realistic grain only
    /// reaches when a record starts on a block boundary.
    Sector,
}

impl Grain {
    /// Bytes in one unit.
    pub fn bytes(self) -> u64 {
        match self {
            Grain::Block => BLOCK,
            Grain::Sector => SECTOR,
        }
    }
}

/// What each unit of old bytes holds.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StaleFrom {
    /// A die for each unit: zeros (1 in 6), random bytes (1 in 6), the
    /// same unit of an old block of the same path (1 in 2), or any old
    /// block's unit at the same place in its unit (1 in 6). Without an
    /// old block of the same path, any old block; without any, zeros.
    Mixed,
    /// Zeros, through the old-block path: what a block never written
    /// holds.
    Zeros,
    /// Random bytes: a block of a file that is not Oakdb's.
    Random,
    /// The unit `shift` units on from this one, of the newest block
    /// written to `path` by an operation in `ops` (counted as
    /// [`SimFs::ops`] counts them, the write's own number being the count
    /// right after it), or zeros if there is none. A test names the old
    /// bytes it wants with it.
    Copy {
        path: PathBuf,
        shift: i64,
        ops: Range<u64>,
    },
}

/// One unit of old bytes a [`Landing::Stale`] left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalePiece {
    /// Where in the file it is.
    pub at: u64,
    pub len: u64,
    pub from: StaleSource,
}

/// Where a [`StalePiece`] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StaleSource {
    Zeros,
    Random,
    /// Bytes `offset..offset + len` of the file numbered `inode`, as the
    /// write numbered `op` left them when the file was at `path`.
    Block {
        path: PathBuf,
        inode: u64,
        offset: u64,
        op: u64,
    },
}

/// Every version of every block written while [`GrownBytes::Stale`] was
/// on, by the path the file had and the block's number. Writes are enough:
/// every byte a file ever held, the part a length change cut off or a
/// rename replaced included, came from one, and each version is the whole
/// block as reads saw it right after its write.
#[derive(Default)]
struct Blocks {
    versions: BTreeMap<(PathBuf, u64), Vec<Version>>,
    /// The operation of each file's last sync, by inode: blocks it wrote
    /// after that never land as old blocks of the same file in the next
    /// crash, as landing a length alone means its bytes did not land.
    synced_at: BTreeMap<u64, u64>,
}

struct Version {
    inode: u64,
    op: u64,
    bytes: Arc<[u8]>,
}

impl Blocks {
    /// Remembers the blocks of `now` that bytes `at` touched, as written by
    /// operation `op` to the file numbered `inode` at `path`.
    fn remember(&mut self, path: &Path, inode: u64, op: u64, now: &[u8], at: Range<u64>) {
        if at.is_empty() {
            return;
        }
        for block in at.start / BLOCK..at.end.div_ceil(BLOCK) {
            let start = usize::try_from(block * BLOCK).expect("inside a file in memory");
            let mut bytes = vec![0; BLOCK as usize];
            if let Some(held) = now.get(start..) {
                let held = &held[..held.len().min(BLOCK as usize)];
                bytes[..held.len()].copy_from_slice(held);
            }
            let versions = self
                .versions
                .entry((path.to_path_buf(), block))
                .or_default();
            if versions
                .last()
                .is_some_and(|v| v.inode == inode && *v.bytes == bytes[..])
            {
                continue;
            }
            versions.push(Version {
                inode,
                op,
                bytes: bytes.into(),
            });
        }
    }

    /// Whether `version` may come back past the end of the file numbered
    /// `inode`: not if it is that file's write since its last sync.
    fn eligible(&self, version: &Version, inode: u64) -> bool {
        version.inode != inode
            || self
                .synced_at
                .get(&inode)
                .is_some_and(|&at| version.op <= at)
    }
}

/// What a sector that a torn write did not land holds after the crash
/// (design 0014).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TornSector {
    /// The bytes the disk held before: a disk writes a sector whole or
    /// not at all.
    #[default]
    KeepsOld,
    /// Garbage where the write was overwriting bytes the disk held, as a
    /// disk that loses power part way through a sector may leave. Only the
    /// bytes the write covers: the rest of the sector stays as it was
    /// (what SQLite calls powersafe overwrite), and past the end of the
    /// file on the disk nothing lands, as before.
    Garbled,
}

/// A rename not yet made durable by syncing its directory.
struct Rename {
    from: PathBuf,
    to: PathBuf,
    /// The file `to` named before, if any: what it names again if the
    /// rename does not land.
    replaced: Option<File>,
}

/// What a sync that fails with the power on does to the changes it was to
/// save (issue #59, design 0014).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailedSync {
    /// They stay unsynced, for a crash to decide or a later sync to save.
    #[default]
    KeepsWaiting,
    /// They are forgotten, as Linux marks the pages it failed to write
    /// clean: reads still see them, but no later sync saves them, and a
    /// crash drops them. Only a later write of the same bytes saves them.
    Forgets,
}

/// Why an operation that changes the disk failed.
enum Fault {
    PowerCut,
    DiskFailed,
}

impl From<Fault> for io::Error {
    fn from(fault: Fault) -> io::Error {
        match fault {
            Fault::PowerCut => power_cut(),
            Fault::DiskFailed => disk_failed(),
        }
    }
}

#[derive(Default)]
struct File {
    /// Which file this is, whatever its path.
    inode: u64,
    /// What reads see.
    now: Vec<u8>,
    /// What a crash starts from: the contents at the last sync.
    synced: Vec<u8>,
    /// Changes since the last sync, oldest first.
    waiting: Vec<Change>,
    /// The directory entry survives a crash: its directory was synced
    /// after the file was created.
    entry_synced: bool,
    /// The handle holding the lock.
    locked_by: Option<u64>,
}

enum Change {
    Write { offset: u64, bytes: Vec<u8> },
    SetLen(usize),
}

/// What a crash did to the work that was never synced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrashReport {
    /// Files that vanished because their directory was never synced.
    pub vanished: Vec<PathBuf>,
    /// Every unsynced write of the files that stayed, oldest first within
    /// a file, files in path order.
    pub writes: Vec<WriteFate>,
    /// Every unsynced length change, in the same order.
    pub lengths: Vec<LengthFate>,
    /// Every unsynced rename, oldest first. They land in order: once one
    /// does not, none after it does.
    pub renames: Vec<RenameFate>,
}

/// One unsynced rename and whether it landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameFate {
    pub from: PathBuf,
    pub to: PathBuf,
    pub landed: bool,
}

/// One unsynced write and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFate {
    pub path: PathBuf,
    pub offset: u64,
    pub len: usize,
    pub landing: Landing,
}

/// One unsynced length change and whether it landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LengthFate {
    pub path: PathBuf,
    pub len: u64,
    pub landed: bool,
}

/// Whether a call on an open file counts towards [`SimFs::fail_after`].
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Read,
    Change,
    /// A change that is a sync: if it fails, [`FailedSync`] says what
    /// becomes of the changes it was to save.
    Sync,
}

impl SimFs {
    /// An empty disk with the power on.
    pub fn new() -> Self {
        SimFs::default()
    }

    /// Makes every [`FsFile::sync_data`] wait, before it does anything,
    /// until the returned guard is released or dropped. Other calls go on.
    /// A test uses it to hold a commit in its sync and see what other
    /// threads can do meanwhile (issue #27). Only one guard at a time.
    pub fn hold_syncs(&self) -> HeldSyncs {
        let mut state = self.gate.state();
        assert!(!state.held, "syncs are already held");
        state.held = true;
        HeldSyncs {
            gate: Arc::clone(&self.gate),
        }
    }

    /// Makes every [`FsFile::sync_data`] take `delay` before it does
    /// anything, as a real disk's does, so commits sent meanwhile wait and
    /// go as one batch (issue #29, design 0024 Q3). Zero, the default, makes
    /// syncs instant.
    pub fn set_sync_delay(&self, delay: Duration) {
        self.gate.state().sync_delay = delay;
    }

    /// Makes the next [`FsFile::sync_data`] panic before it does anything,
    /// as a bug in the code that called it would. A test uses it to see
    /// what the engine does when its commit thread panics (design 0018).
    pub fn panic_at_next_sync(&self) {
        self.gate.state().panic_next = true;
    }

    /// Cuts the power after `ops` more operations that change the disk:
    /// writes, length changes, syncs, directory creation, and opens (of an
    /// existing file too). Reads, sizes and locks do not count. The next
    /// such operation after those finds the power gone and fails without
    /// touching the disk, and so does every call after it, reads included,
    /// until [`SimFs::crash`]. Until that operation comes, reads still work:
    /// `fail_after(0)` cuts the power at the next change, not at once.
    pub fn fail_after(&self, ops: u64) {
        self.disk().ops_left = Some(ops);
    }

    /// Makes one operation that changes the disk fail with the power still
    /// on, after `ops` more of them succeed, counted as
    /// [`SimFs::fail_after`] counts them. The failing operation changes
    /// nothing and is not counted. A failed sync makes nothing durable: the
    /// changes it was to save stay unsynced, for a crash to decide or a
    /// later sync to save. The operations after it work again (issue #24).
    /// It fails with EIO, as a disk does. [`SimFs::set_failed_sync`] can
    /// make a failed sync forget the changes instead. If the power is cut
    /// at that operation or before, the cut wins and [`SimFs::crash`]
    /// drops the failure: it does not carry over to the next boot.
    pub fn fail_once_after(&self, ops: u64) {
        self.disk().fail_once_left = Some(ops);
    }

    /// Sets what a sync failed by [`SimFs::fail_once_after`] does to the
    /// changes it was to save. It holds across crashes, as it is the
    /// operating system's way. A failed directory sync leaves the entries
    /// unsynced either way.
    pub fn set_failed_sync(&self, failed_sync: FailedSync) {
        self.disk().failed_sync = failed_sync;
    }

    /// Sets what a sector that a torn write did not land holds after a
    /// crash. It holds across crashes, as it is the disk's way.
    pub fn set_torn_sector(&self, torn_sector: TornSector) {
        self.disk().torn_sector = torn_sector;
    }

    /// Sets what the part of a file that grew by its length alone holds
    /// after a crash (design 0039). It holds across crashes, as it is the
    /// file system's way. While it is [`GrownBytes::Stale`] the disk
    /// remembers every block written, which old blocks come from; so turn
    /// it on before the writes whose blocks should come back.
    pub fn set_grown_bytes(&self, grown_bytes: GrownBytes) {
        self.disk().grown_bytes = grown_bytes;
    }

    /// Makes [`Fs::now_unix_secs`] return `secs` from now on. It is 0 until
    /// a test sets it, so a test that does not care writes the same bytes
    /// every time.
    pub fn set_clock(&self, secs: u64) {
        self.disk().clock = secs;
    }

    /// How many operations that change the disk have succeeded since the
    /// disk was made, counted as [`SimFs::fail_after`] counts them.
    pub fn ops(&self) -> u64 {
        self.disk().ops
    }

    /// Cuts the power now, decides with `seed` what of the unsynced work
    /// reached the disk, and starts again with the power on. Handles opened
    /// before stop working and their locks are released. A
    /// [`SimFs::fail_after`] or [`SimFs::fail_once_after`] still due is
    /// dropped. Returns what happened to each unsynced change.
    pub fn crash(&self, seed: u64) -> CrashReport {
        let mut disk = self.disk();
        let mut rng = Rng(seed);
        // Files in path order, so the choices do not depend on the order of
        // anything but the operations.
        let mut report = CrashReport::default();
        undo_renames(&mut disk, &mut rng, &mut report);
        let torn_sector = disk.torn_sector;
        let files = std::mem::take(&mut disk.files);
        let disk = &mut *disk;
        let grown = match &disk.grown_bytes {
            GrownBytes::Zeros => None,
            GrownBytes::Stale(stale) => Some((stale, &disk.blocks)),
        };
        for (path, file) in files {
            if !file.entry_synced && rng.coin() {
                report.vanished.push(path);
                continue;
            }
            let mut data = file.synced;
            let grown = grown.map(|(stale, blocks)| Grown {
                stale,
                blocks,
                inode: file.inode,
            });
            for change in file.waiting {
                apply_after_crash(
                    &path,
                    &mut data,
                    change,
                    torn_sector,
                    grown,
                    &mut rng,
                    &mut report,
                );
            }
            disk.files.insert(
                path,
                File {
                    inode: file.inode,
                    now: data.clone(),
                    synced: data,
                    entry_synced: true,
                    ..File::default()
                },
            );
        }
        // Whatever was written before the crash may come back as an old
        // block from now on, of the same file too.
        let ops = disk.ops;
        if disk.grown_bytes != GrownBytes::Zeros {
            for file in disk.files.values() {
                disk.blocks.synced_at.insert(file.inode, ops);
            }
        }
        disk.boot += 1;
        disk.down = false;
        disk.ops_left = None;
        disk.fail_once_left = None;
        report
    }

    /// Whether a file or directory is at `path`.
    pub fn exists(&self, path: &Path) -> bool {
        let disk = self.disk();
        disk.is_dir(path) || disk.files.contains_key(path)
    }

    fn disk(&self) -> MutexGuard<'_, Disk> {
        lock(&self.disk)
    }
}

/// Decides how many of the unsynced renames landed, oldest first, as a
/// journaling file system commits directory changes in order, and puts
/// back the files of those that did not. Draws nothing if there are none,
/// so a seed gives the disk it gave before renames were added.
fn undo_renames(disk: &mut Disk, rng: &mut Rng, report: &mut CrashReport) {
    let renames = std::mem::take(&mut disk.renames);
    if renames.is_empty() {
        return;
    }
    let landed = rng.below(renames.len() + 1);
    for (i, rename) in renames.iter().enumerate() {
        report.renames.push(RenameFate {
            from: rename.from.clone(),
            to: rename.to.clone(),
            landed: i < landed,
        });
    }
    for (i, rename) in renames.into_iter().enumerate().rev() {
        let file = disk
            .files
            .remove(&rename.to)
            .expect("a renamed file stays until undone");
        if i < landed {
            // Its new name is on the disk, and with it the file.
            disk.files.insert(
                rename.to,
                File {
                    entry_synced: true,
                    ..file
                },
            );
            continue;
        }
        disk.files.insert(rename.from, file);
        if let Some(replaced) = rename.replaced {
            disk.files.insert(rename.to, replaced);
        }
    }
}

fn lock(disk: &Mutex<Disk>) -> MutexGuard<'_, Disk> {
    // A panic inside a call leaves the disk as it was, or with one change
    // fully made: every change is a single step. So a poisoned lock still
    // guards a whole disk, and dropping a handle never panics.
    disk.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a crash does to one unsynced write. More ways may be added as
/// the simulated disk learns new faults.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Landing {
    Lost,
    Kept,
    /// Each 512-byte sector of the file the write touches lands or not:
    /// `sectors[i]` says whether the `i`-th sector it touches landed.
    Torn {
        sectors: Vec<bool>,
    },
    /// The file's new length landed but the bytes did not, as on a file
    /// system that can write the length before the contents. Only a write
    /// past the end of the file on the disk, as the changes before it left
    /// it, lands this way: its bytes from `zeros_from` (that end, or its
    /// offset if later) to its own end read as zeros, and the bytes before
    /// stay as the disk has them. So zeros never cover bytes the disk
    /// still holds: a file system grows a file only after every length
    /// change it journaled before.
    LengthOnly {
        zeros_from: u64,
    },
    /// As [`Landing::LengthOnly`], on a disk whose grown bytes are
    /// [`GrownBytes::Stale`]: the bytes from `zeros_from` on read as
    /// zeros except for `pieces`, which hold old bytes (design 0039). A
    /// landing that would leave no piece is [`Landing::LengthOnly`].
    Stale {
        zeros_from: u64,
        pieces: Vec<StalePiece>,
    },
}

impl Landing {
    /// Kept, lost or torn, each a third of the time. A write past the end
    /// of the file on the disk, whose part from `zeros_from` on is new,
    /// lands only its length in half the cases it would be lost. That takes no more draws
    /// than before, so a seed gives the disk it gave before this landing
    /// was added unless a write past the end was lost. The tiny bias of
    /// `%` does not matter here.
    fn roll(rng: &mut Rng, zeros_from: Option<u64>) -> Landing {
        let draw = rng.next();
        match draw % 3 {
            0 => match zeros_from {
                // `% 3` used the low end of the draw; the top bit is a
                // second coin from the same draw, so no draw is added.
                Some(zeros_from) if draw >> 63 == 1 => Landing::LengthOnly { zeros_from },
                _ => Landing::Lost,
            },
            1 => Landing::Kept,
            _ => Landing::Torn {
                sectors: Vec::new(),
            },
        }
    }
}

/// What part of a change that was never synced lands on the disk, noted
/// in `report`.
fn apply_after_crash(
    path: &Path,
    data: &mut Vec<u8>,
    change: Change,
    torn_sector: TornSector,
    grown: Option<Grown<'_>>,
    rng: &mut Rng,
    report: &mut CrashReport,
) {
    match change {
        Change::SetLen(len) => {
            let landed = rng.coin();
            if landed {
                data.resize(len, 0);
            }
            report.lengths.push(LengthFate {
                path: path.to_path_buf(),
                len: len as u64,
                landed,
            });
        }
        Change::Write { offset, bytes } => {
            let end = offset + bytes.len() as u64;
            let disk_len = data.len() as u64;
            let zeros_from = (end > disk_len).then(|| offset.max(disk_len));
            let mut landing = Landing::roll(rng, zeros_from);
            if let (Landing::LengthOnly { zeros_from }, Some(grown)) = (&landing, grown) {
                // Drawn after the roll, so a seed lands the same writes
                // as on a disk of zeros.
                let pieces = grown.pieces(path, *zeros_from, end, rng);
                if !pieces.is_empty() {
                    landing = Landing::Stale {
                        zeros_from: *zeros_from,
                        pieces: pieces.iter().map(|(piece, _)| piece.clone()).collect(),
                    };
                    let new_len = usize::try_from(end).expect("checked when written");
                    data.resize(new_len, 0);
                    for (piece, bytes) in pieces {
                        write_at(data, piece.at, &bytes);
                    }
                }
            }
            match landing {
                Landing::Lost => {}
                Landing::Kept => write_at(data, offset, &bytes),
                Landing::LengthOnly { .. } => {
                    // Everything past the disk's end is new, so growing
                    // the file with zeros is all there is to it.
                    let grown = range(offset, bytes.len()).expect("checked when written");
                    data.resize(grown.end, 0);
                }
                // Its bytes are in place already.
                Landing::Stale { .. } => {}
                Landing::Torn { ref mut sectors } => {
                    // Sectors are counted from the start of the file. A
                    // torn write past the end leaves the file as long as
                    // the end of the last piece that landed, never past
                    // the end of the write.
                    let mut start = offset;
                    while start < end {
                        let stop = ((start / SECTOR + 1) * SECTOR).min(end);
                        let landed = rng.coin();
                        if landed {
                            let piece = (start - offset) as usize..(stop - offset) as usize;
                            write_at(data, start, &bytes[piece]);
                        } else if torn_sector == TornSector::Garbled {
                            garble(data, start..stop);
                        }
                        sectors.push(landed);
                        start = stop;
                    }
                }
            }
            report.writes.push(WriteFate {
                path: path.to_path_buf(),
                offset,
                len: bytes.len(),
                landing,
            });
        }
    }
}

/// What a crash needs to land old blocks in one file.
#[derive(Clone, Copy)]
struct Grown<'a> {
    stale: &'a Stale,
    blocks: &'a Blocks,
    /// The file the write is to.
    inode: u64,
}

impl Grown<'_> {
    /// The old bytes a write to `path` that grew the file from `from` to
    /// `end` by its length alone leaves, unit by unit, with where each
    /// came from. The rest of `from..end` reads as zeros.
    fn pieces(
        &self,
        path: &Path,
        from: u64,
        end: u64,
        rng: &mut Rng,
    ) -> Vec<(StalePiece, Vec<u8>)> {
        let unit = self.stale.grain.bytes();
        let mut start = match self.stale.grain {
            // The block that holds the end stays the file's own.
            Grain::Block => from.div_ceil(BLOCK) * BLOCK,
            Grain::Sector => from,
        };
        let mut pieces = Vec::new();
        while start < end {
            let stop = ((start / unit + 1) * unit).min(end);
            let len = stop - start;
            let (from, bytes) = self.unit(path, start, len, rng);
            pieces.push((
                StalePiece {
                    at: start,
                    len,
                    from,
                },
                bytes,
            ));
            start = stop;
        }
        pieces
    }

    /// The old bytes `at..at + len` hold, all inside one unit.
    fn unit(&self, path: &Path, at: u64, len: u64, rng: &mut Rng) -> (StaleSource, Vec<u8>) {
        let unit = self.stale.grain.bytes();
        let index = at / unit;
        let within = at % unit;
        let zeros = (StaleSource::Zeros, vec![0; len as usize]);
        match &self.stale.from {
            StaleFrom::Zeros => zeros,
            StaleFrom::Random => random(len, rng),
            StaleFrom::Copy { path, shift, ops } => {
                let Some(index) = index.checked_add_signed(*shift) else {
                    return zeros;
                };
                let newest =
                    self.blocks
                        .versions
                        .get(&(path.clone(), index * unit / BLOCK))
                        .and_then(|versions| {
                            versions.iter().rev().find(|v| {
                                ops.contains(&v.op) && self.blocks.eligible(v, self.inode)
                            })
                        });
                match newest {
                    Some(version) => self.copy(path, version, index * unit + within, len),
                    None => zeros,
                }
            }
            StaleFrom::Mixed => match rng.below(6) {
                0 => zeros,
                1 => random(len, rng),
                die => {
                    let same_place = || {
                        let versions = self
                            .blocks
                            .versions
                            .get(&(path.to_path_buf(), at / BLOCK))?;
                        let eligible: Vec<&Version> = versions
                            .iter()
                            .filter(|v| self.blocks.eligible(v, self.inode))
                            .collect();
                        (!eligible.is_empty()).then_some(eligible)
                    };
                    if die < 5 {
                        if let Some(eligible) = same_place() {
                            let version = eligible[rng.below(eligible.len())];
                            return self.copy(path, version, at, len);
                        }
                    }
                    self.anywhere(at, len, rng).unwrap_or(zeros)
                }
            },
        }
    }

    /// The same place in its unit of any old block, of any file: in a
    /// unit drawn from every unit of every version.
    fn anywhere(&self, at: u64, len: u64, rng: &mut Rng) -> Option<(StaleSource, Vec<u8>)> {
        let unit = self.stale.grain.bytes();
        let per_block = usize::try_from(BLOCK / unit).expect("a few units");
        let eligible: Vec<(&Path, u64, &Version)> = self
            .blocks
            .versions
            .iter()
            .flat_map(|((path, block), versions)| {
                versions
                    .iter()
                    .filter(|v| self.blocks.eligible(v, self.inode))
                    .map(move |v| (path.as_path(), *block, v))
            })
            .collect();
        if eligible.is_empty() {
            return None;
        }
        let pick = rng.below(eligible.len() * per_block);
        let (path, block, version) = eligible[pick / per_block];
        let unit_at = block * BLOCK + (pick % per_block) as u64 * unit;
        Some(self.copy(path, version, unit_at + at % unit, len))
    }

    /// Bytes `offset..offset + len` of the file `version` is a block of.
    fn copy(
        &self,
        path: &Path,
        version: &Version,
        offset: u64,
        len: u64,
    ) -> (StaleSource, Vec<u8>) {
        let start = (offset % BLOCK) as usize;
        let bytes = version.bytes[start..start + len as usize].to_vec();
        let from = StaleSource::Block {
            path: path.to_path_buf(),
            inode: version.inode,
            offset,
            op: version.op,
        };
        (from, bytes)
    }
}

/// `len` random bytes.
fn random(len: u64, rng: &mut Rng) -> (StaleSource, Vec<u8>) {
    let mut bytes = Vec::with_capacity(len as usize);
    while (bytes.len() as u64) < len {
        bytes.extend_from_slice(&rng.next().to_le_bytes());
    }
    bytes.truncate(len as usize);
    (StaleSource::Random, bytes)
}

/// Garbles the bytes of `at` the disk holds: each is flipped, so it is
/// neither what was there nor the same bytes written again. Takes no
/// draws, so a seed lands the same sectors either way.
fn garble(data: &mut [u8], at: Range<u64>) {
    // The range was checked by [`range`] when the write was made.
    let start = usize::try_from(at.start).expect("checked when written");
    let end = usize::try_from(at.end).expect("checked when written");
    for byte in data.iter_mut().take(end).skip(start) {
        *byte = !*byte;
    }
}

/// Writes `bytes` at `offset`, filling any gap with zeros. The range was
/// checked by [`range`] when the write was made.
fn write_at(data: &mut Vec<u8>, offset: u64, bytes: &[u8]) {
    let at = range(offset, bytes.len()).expect("checked when written");
    if data.len() < at.end {
        data.resize(at.end, 0);
    }
    data[at].copy_from_slice(bytes);
}

/// The bytes `offset..offset + len` as memory indexes, or the error a real
/// file gives for an offset no file can reach. A file in memory cannot be
/// sparse: a large offset takes that much memory.
fn range(offset: u64, len: usize) -> io::Result<Range<usize>> {
    usize::try_from(offset)
        .ok()
        .and_then(|start| Some(start..start.checked_add(len)?))
        .filter(|r| u64::try_from(r.end).is_ok_and(|end| end <= i64::MAX as u64))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset too large for a file"))
}

/// The parent directory of `path`, or `None` at the root.
fn parent(path: &Path) -> Option<&Path> {
    path.parent().filter(|p| !p.as_os_str().is_empty())
}

fn is_root(path: &Path) -> bool {
    parent(path).is_none() && path.file_name().is_none()
}

impl Disk {
    /// Fails if the power is cut or [`SimFs::fail_once_after`] is due, and
    /// counts one operation that changes the disk.
    fn change(&mut self) -> Result<(), Fault> {
        if self.down {
            return Err(Fault::PowerCut);
        }
        // A power cut due at this operation comes before a failure due at
        // it, which the crash then drops with the rest.
        if self.ops_left == Some(0) {
            self.down = true;
            return Err(Fault::PowerCut);
        }
        if self.fail_once_left == Some(0) {
            self.fail_once_left = None;
            return Err(Fault::DiskFailed);
        }
        if let Some(left) = &mut self.ops_left {
            *left -= 1;
        }
        if let Some(left) = &mut self.fail_once_left {
            *left -= 1;
        }
        self.ops += 1;
        Ok(())
    }

    fn is_dir(&self, path: &Path) -> bool {
        is_root(path) || self.dirs.contains(path)
    }

    /// What a sync of the file numbered `inode` that failed with `fault`
    /// does to the changes it was to save: [`FailedSync`] says. A power
    /// cut leaves them for the crash to decide.
    fn after_failed_sync(&mut self, inode: u64, fault: &Fault) {
        if matches!(fault, Fault::DiskFailed) && self.failed_sync == FailedSync::Forgets {
            if let Some(file) = self.file_mut(inode) {
                file.waiting.clear();
            }
        }
    }

    /// The file numbered `inode`, under whatever name it has now.
    fn file_mut(&mut self, inode: u64) -> Option<&mut File> {
        self.files.values_mut().find(|file| file.inode == inode)
    }
}

fn power_cut() -> io::Error {
    io::Error::other("the power is cut")
}

/// What [`SimFs::fail_once_after`] fails with: EIO, what a disk reports
/// for a write or sync it could not do.
fn disk_failed() -> io::Error {
    io::Error::from_raw_os_error(libc::EIO)
}

/// An open file on a [`SimFs`].
pub struct SimFile {
    disk: Arc<Mutex<Disk>>,
    gate: Arc<Gate>,
    /// The file, followed through renames.
    inode: u64,
    /// The boot this handle was opened in.
    boot: u64,
    handle: u64,
}

impl Fs for SimFs {
    type File = SimFile;

    /// The next number of the disk's own stream. Not an operation: it
    /// changes nothing on the disk, so it does not move [`SimFs::ops`].
    fn random_u64(&self) -> io::Result<u64> {
        let mut disk = self.disk();
        let mut rng = Rng(disk.random);
        let n = rng.next();
        disk.random = rng.0;
        Ok(n)
    }

    /// The time [`SimFs::set_clock`] set. Not an operation either.
    fn now_unix_secs(&self) -> u64 {
        self.disk().clock
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        let mut disk = self.disk();
        disk.change()?;
        let missing: Vec<&Path> = path.ancestors().take_while(|p| !disk.is_dir(p)).collect();
        if let Some(file) = missing.iter().find(|p| disk.files.contains_key(**p)) {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{} is a file", file.display()),
            ));
        }
        for dir in missing {
            disk.dirs.insert(dir.to_path_buf());
        }
        Ok(())
    }

    fn open(&self, path: &Path) -> io::Result<SimFile> {
        let mut disk = self.disk();
        disk.change()?;
        if disk.is_dir(path) {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!("{} is a directory", path.display()),
            ));
        }
        if let Some(dir) = parent(path) {
            if disk.files.contains_key(dir) {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{} is a file", dir.display()),
                ));
            }
            if !disk.is_dir(dir) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no directory for {}", path.display()),
                ));
            }
        }
        if !disk.files.contains_key(path) {
            disk.next_inode += 1;
            let inode = disk.next_inode;
            disk.files.insert(
                path.to_path_buf(),
                File {
                    inode,
                    ..File::default()
                },
            );
        }
        let inode = disk.files[path].inode;
        disk.next_handle += 1;
        Ok(SimFile {
            disk: Arc::clone(&self.disk),
            gate: Arc::clone(&self.gate),
            inode,
            boot: disk.boot,
            handle: disk.next_handle,
        })
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let mut disk = self.disk();
        disk.change()?;
        if !disk.is_dir(dir) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no directory {}", dir.display()),
            ));
        }
        for (path, file) in disk.files.iter_mut() {
            if parent(path) == Some(dir) {
                file.entry_synced = true;
            }
        }
        // Renames land in order, so those in `dir` are only durable once
        // every rename before them is: syncing makes all up to the last
        // one in `dir` durable.
        if let Some(last) = disk
            .renames
            .iter()
            .rposition(|r| parent(&r.to) == Some(dir))
        {
            disk.renames.drain(..=last);
        }
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut disk = self.disk();
        if parent(from) != parent(to) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the simulated disk renames only within a directory",
            ));
        }
        if !disk.files.contains_key(from) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no file {}", from.display()),
            ));
        }
        disk.change()?;
        if from == to {
            return Ok(());
        }
        let file = disk.files.remove(from).expect("checked above");
        let replaced = disk.files.insert(to.to_path_buf(), file);
        disk.renames.push(Rename {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            replaced,
        });
        Ok(())
    }
}

impl SimFile {
    /// Runs `f` on this file, if the power is on and the handle is from
    /// this boot.
    fn with<T>(&self, access: Access, f: impl FnOnce(&mut File, u64) -> T) -> io::Result<T> {
        let mut disk = lock(&self.disk);
        if disk.boot != self.boot {
            return Err(io::Error::other("the file was opened before a crash"));
        }
        if access == Access::Read {
            if disk.down {
                return Err(power_cut());
            }
        } else if let Err(fault) = disk.change() {
            if access == Access::Sync {
                disk.after_failed_sync(self.inode, &fault);
            }
            return Err(fault.into());
        }
        let file = disk.file_mut(self.inode).ok_or_else(|| {
            io::Error::other(
                "the file was replaced by a rename; the simulated disk does not keep it",
            )
        })?;
        Ok(f(file, self.handle))
    }
}

impl SimFile {
    /// Remembers the blocks of this file that the write it just made to
    /// `at` touched, while [`GrownBytes::Stale`] is on. Right after the
    /// write, under a second lock: nothing else changes this file between
    /// the two, as the engine writes a file from one thread at a time.
    fn remember(&self, at: Range<u64>) {
        let mut disk = lock(&self.disk);
        if disk.grown_bytes == GrownBytes::Zeros || disk.boot != self.boot {
            return;
        }
        let disk = &mut *disk;
        let op = disk.ops;
        if let Some((path, file)) = disk.files.iter().find(|(_, f)| f.inode == self.inode) {
            disk.blocks.remember(path, self.inode, op, &file.now, at);
        }
    }

    /// Notes that this file was just synced: its blocks written before
    /// may come back as its own old blocks.
    fn remember_sync(&self) {
        let mut disk = lock(&self.disk);
        if disk.grown_bytes == GrownBytes::Zeros || disk.boot != self.boot {
            return;
        }
        let op = disk.ops;
        disk.blocks.synced_at.insert(self.inode, op);
    }
}

impl FsFile for SimFile {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.with(Access::Read, |file, _| {
            if buf.is_empty() {
                return Ok(());
            }
            let bytes = range(offset, buf.len())
                .ok()
                .and_then(|at| file.now.get(at))
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end"))?;
            buf.copy_from_slice(bytes);
            Ok(())
        })?
    }

    fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        range(offset, buf.len())?;
        self.with(Access::Change, |file, _| {
            write_at(&mut file.now, offset, buf);
            file.waiting.push(Change::Write {
                offset,
                bytes: buf.to_vec(),
            });
        })?;
        self.remember(offset..offset + buf.len() as u64);
        Ok(())
    }

    fn size(&self) -> io::Result<u64> {
        self.with(Access::Read, |file, _| file.now.len() as u64)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let len = range(len, 0)?.end;
        self.with(Access::Change, |file, _| {
            file.now.resize(len, 0);
            file.waiting.push(Change::SetLen(len));
        })
    }

    fn try_lock(&self) -> io::Result<()> {
        self.with(Access::Read, |file, handle| match file.locked_by {
            Some(holder) if holder != handle => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the file is locked",
            )),
            _ => {
                file.locked_by = Some(handle);
                Ok(())
            }
        })?
    }

    fn sync_data(&self) -> io::Result<()> {
        self.gate.pass();
        // The waiting changes land on what the disk holds, not what reads
        // see: the two differ once a failed sync forgot changes.
        self.with(Access::Sync, |file, _| {
            for change in std::mem::take(&mut file.waiting) {
                match change {
                    Change::Write { offset, bytes } => write_at(&mut file.synced, offset, &bytes),
                    Change::SetLen(len) => file.synced.resize(len, 0),
                }
            }
        })?;
        self.remember_sync();
        Ok(())
    }
}

impl Drop for SimFile {
    /// Releases the file's lock, as closing a real file does.
    fn drop(&mut self) {
        let mut disk = lock(&self.disk);
        if disk.boot != self.boot {
            return;
        }
        let handle = self.handle;
        if let Some(file) = disk.file_mut(self.inode) {
            if file.locked_by == Some(handle) {
                file.locked_by = None;
            }
        }
    }
}

/// SplitMix64: a small random number generator written out here, so a seed
/// gives the same disk whatever crate versions are in use.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }

    /// A number below `n`. The tiny bias of `%` does not matter here.
    fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).expect("a count fits in a u64");
        usize::try_from(self.next() % n).expect("below a usize")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix64_gives_its_published_values() {
        // The first outputs for seed 1234567, from the reference code.
        let mut rng = Rng(1234567);
        assert_eq!(rng.next(), 6457827717110365317);
        assert_eq!(rng.next(), 3203168211198807973);
    }
}
