#!/usr/bin/env python3
"""Plants one bug at a time and reports which tests catch it.

Run from the repository root:

    python3 docs/experiments/scripts/mutants.py sim      # 20 bugs in SimFs
    python3 docs/experiments/scripts/mutants.py engine   # experiment 0007 (retired, #143)
    python3 docs/experiments/scripts/mutants.py wal      # experiment 0009
    python3 docs/experiments/scripts/mutants.py checkpoint  # experiment 0010
    python3 docs/experiments/scripts/mutants.py failure  # experiment 0011
    python3 docs/experiments/scripts/mutants.py cache    # experiment 0013
    python3 docs/experiments/scripts/mutants.py stale    # experiment 0031
    python3 docs/experiments/scripts/mutants.py check [mode...]  # patterns match once

CI runs `check`, so a pattern that stops matching fails the build (#143).
`check` only matches patterns; it does not compile the mutants.

A bug is one replacement, or a list of them for a bug that spans places.

Each bug is a text replacement in one source file. The file is restored
after every run, even if a run fails. A pattern without an exact match is
matched ignoring whitespace, so rustfmt reflowing a line does not break it,
but each must still match exactly once.
"""
import re
import subprocess
import sys

SIM = "crates/oakdb/src/fs/sim.rs"
DB = "crates/oakdb/src/db.rs"
WAL = "crates/oakdb/src/wal.rs"
CKPT = "crates/oakdb/src/checkpoint.rs"

SIM_BUGS = [
    ("unsynced writes always kept", "Landing::Lost => {}", "Landing::Lost => write_at(data, offset, &bytes),"),
    ("unsynced writes always lost", "Landing::Kept => write_at(data, offset, &bytes),", "Landing::Kept => {}"),
    ("never torn", "match draw % 3 {", "match draw % 2 {"),
    ("torn ignores sector bounds", "let stop = ((start / SECTOR + 1) * SECTOR).min(end);", "let stop = (start + 100).min(end);"),
    ("sync_dir does nothing", "file.entry_synced = true;\n            }", "let _ = file;\n            }"),
    ("files never vanish", "if !file.entry_synced && rng.coin() {", "if false && !file.entry_synced && rng.coin() {"),
    ("length changes always land", "let landed = rng.coin();\n            if landed {", "let landed = rng.coin() || true;\n            if landed {"),
    ("seed ignored", "let mut rng = Rng(seed);", "let mut rng = Rng(seed * 0);"),
    ("reads count towards fail_after", "self.with(Access::Read, |file, _| file.now.len() as u64)", "self.with(Access::Change, |file, _| file.now.len() as u64)"),
    ("lock not released on drop", "file.locked_by = None;", "let _ = file;"),
    ("old handles keep working", "disk.boot += 1;", "disk.boot += 0;"),
    ("power stays cut after a crash", "disk.down = false;", "disk.down = disk.down;"),
    ("ops miscounted", "self.ops += 1;\n        Ok(())", "self.ops += 2;\n        Ok(())"),
    ("report lies about torn sectors", "sectors.push(landed);", "sectors.push(!landed);"),
    # Writes that land their length alone (#56).
    ("never length only", "Some(zeros_from) if draw >> 63 == 1 =>", "Some(zeros_from) if false =>"),
    ("length only writes the bytes", "data.resize(grown.end, 0);", "let _ = grown; write_at(data, offset, &bytes);"),
    ("length only does not grow the file", "data.resize(grown.end, 0);", "let _ = grown;"),
    ("zeros from the offset, not the disk's end", ".then(|| offset.max(disk_len))", ".then_some(offset)"),
    ("writes inside the file land length only", "(end > disk_len).then(|| offset.max(disk_len))", "Some(offset)"),
    # The rule before the review of PR #58: the end measured when the write
    # was made, so zeros could cover bytes the disk still held.
    ("end measured when the write was made", [
        ("    Write { offset: u64, bytes: Vec<u8> },", "    Write { offset: u64, bytes: Vec<u8>, old_len: usize },"),
        ("Change::Write { offset, bytes } => {", "Change::Write { offset, bytes, old_len } => {"),
        ("let disk_len = data.len() as u64;", "let disk_len = old_len as u64;"),
        ("data.resize(grown.end, 0);", "let zeros = disk_len.max(offset) as usize..grown.end; data.resize(data.len().max(grown.end), 0); data[zeros].fill(0);"),
        ("            write_at(&mut file.now, offset, buf);\n            file.waiting.push(Change::Write {\n                offset,\n                bytes: buf.to_vec(),\n            });",
         "            let old_len = file.now.len();\n            write_at(&mut file.now, offset, buf);\n            file.waiting.push(Change::Write {\n                offset,\n                bytes: buf.to_vec(),\n                old_len,\n            });"),
    ]),
]

# Retired (#143). E1 to E4 removed syncs from the engine before the WAL
# (experiment 0007), when a new database and every commit wrote pages and
# the meta page into the data file in place. Since the WAL (#22) neither
# does: a new database is its first commit in the WAL, and a commit only
# appends to the WAL. The same syncs live on elsewhere, each with its own
# mutant: the WAL's sync after a commit (W1), the new WAL's data sync
# (K4) and directory sync (W3, K5), and the checkpoint's syncs around the
# meta slot (C1, C2).
ENGINE_BUGS = []

# Engine bugs of the WAL (#22), each in db.rs or wal.rs.
WAL_BUGS = [
    ("W1 commit: no sync", WAL, "        self.file.write_all_at(&bytes, self.tail.end)?;\n        self.file.sync_data()?;", "        self.file.write_all_at(&bytes, self.tail.end)?;"),
    # Since #59 opening writes a new WAL of the whole commits only and
    # renames it in; W2 and W3 plant the same bugs there.
    # Since #140 the kept commits are chained again under a new header, so
    # W2 puts the cut bytes back after them.
    ("W2 open: tail not cut off", DB, "let (kept, crc) = wal::rechain(header, &whole[HEADER_LEN as usize..]);", "let (mut kept, crc) = wal::rechain(header, &whole[HEADER_LEN as usize..]); kept.extend_from_slice(cut);"),
    ("W3 open: no directory sync", WAL, "    fs.sync_dir(dir)?;\n    Ok(file)", "    Ok(file)"),
    ("W4 replay: pages applied without a commit", WAL, "pending.push((u64_at(PAGE_NO_AT), Box::new(image)));", "done.pages.insert(u64_at(PAGE_NO_AT), Box::new(image));"),
    ("W5 crc not chained", WAL, [("let crc = crc32c::crc32c_append(prev, &out[start..]);", "let crc = crc32c::crc32c_append(START, &out[start..]); let _ = prev;"),
                                 ("crc = crc32c::crc32c_append(crc, body);", "crc = crc32c::crc32c_append(START, body);")]),
    ("W6 commit: end not moved on", WAL, "end: self.tail.end + bytes.len() as u64,", "end: self.tail.end,"),
    ("W7 replay: bad crc ignored", WAL, "if stored != crc.to_le_bytes() {\n            return Ok(done);", "if false && stored != crc.to_le_bytes() {\n            return Ok(done);"),
    ("W9 open: cut bytes not kept", DB, "kept.write_all_at(&piece, kept.size()?)?;", "let _ = (&kept, &piece);"),
    ("W10 open: a long WAL with no commit made into a new DB", DB, "None if bytes.len() as u64 > HEADER_LEN + wal::commit_len(1) => {", "None if false => {"),
    ("W11 commit: a commit of nothing written anyway", DB, "if !next.has_dirty() && next.meta() == self.tree.meta() {", "if false {"),
    ("W8 replay: last commit's crc not kept", WAL, "            end: at as u64,\n            crc,", "            end: at as u64,\n            crc: START,"),
]
WAL_TESTS = ["--lib", "--test", "wal", "--test", "crash", "--test", "sim_fs"]

# Engine bugs of checkpoints and the two meta slots (#23).
CHECKPOINT_BUGS = [
    ("C1 checkpoint: no sync before the meta slot", CKPT, "    file.sync_data()?;\n    write_slot(", "    write_slot("),
    ("C2 checkpoint: no sync after the meta slot", CKPT, "    file.sync_data()?;\n    Ok(())\n}", "    Ok(())\n}"),
    # C3 is expected to survive since PR #58: on a disk that journals the
    # emptying before the growth, losing this sync loses nothing (design
    # 0013, section 9). The sync stays as a cheap defence.
    ("C3 WAL start: no sync between emptying and the header (expected to survive)", WAL, "            self.file.set_len(0)?;\n            self.file.sync_data()?;", "            self.file.set_len(0)?;"),
    ("C4 first checkpoint: one slot only", CKPT, "0..2\n", "0..1\n"),
    ("C5 checkpoint: writes over the newest slot", CKPT, "slot.checkpoint % 2..slot.checkpoint % 2 + 1", "(slot.checkpoint + 1) % 2..(slot.checkpoint + 1) % 2 + 1"),
    ("C6 open: always slot A", DB, "(Ok(a), Ok(b)) if b.checkpoint > a.checkpoint => Ok(b),", "(Ok(a), Ok(b)) if false && b.checkpoint > a.checkpoint => Ok(b),"),
    ("C7 open: a WAL of an older checkpoint replayed", DB, "if after == slot.checkpoint => {", "if after <= slot.checkpoint => {"),
    ("C8 open: a WAL newer than every slot not refused", DB, "if after > slot.checkpoint => {", "if false && after > slot.checkpoint => {"),
    ("C9 open: a first checkpoint cut short not recovered", DB, "(Err(Error::Corrupt(_)), Some(0)) if wal_has_commit =>", "(Err(Error::Corrupt(_)), Some(0)) if false =>"),
    ("C10 replay: header not checked", WAL, "(header.encode().0 == *bytes).then_some(header)", "Some(header)"),
    ("C11 replay: chain does not start from the header", WAL, "let (mut at, mut crc) = (HEADER, done.tail.crc);", "let (mut at, mut crc) = (HEADER, START);"),
    ("C12 checkpoint: a failure does not stop the engine", DB, ".inspect_err(|e| self.shared.stop(e))", ""),
    ("C13 commit: never checkpoints", DB, "if self.wal.len() > CHECKPOINT_AFTER {", "if false {"),
    ("C14 open: data file length not checked", DB, "if u128::from(size) < pages_len(slot.meta.page_count) {", "if false {"),
    ("C15 checkpoint: runs with nothing to move", CKPT, "    if !wal.has_commits() {\n        return Ok(());\n    }\n", ""),
    # After the review of PR #55.
    ("C16 replay: a wrong header one header long refused (P1)", WAL, "if bytes.len() as u64 == HEADER_LEN {", "if false {"),
    ("C17 open: any slot error passed over before the first checkpoint (P2)", DB, "(Err(Error::Corrupt(_)), Some(0)) if wal_has_commit =>", "(Err(_), Some(0)) if wal_has_commit =>"),
    ("C18 open: data file length wraps around (S3)", DB, "u128::from(pages) * PAGE_SIZE as u128", "u128::from(pages.wrapping_mul(PAGE_SIZE as u64))"),
    ("C19 checkpoint: number wraps around (S3)", CKPT, ".checked_add(1)", ".wrapping_add(1).checked_add(0)"),
]
CHECKPOINT_TESTS = WAL_TESTS + [a for t in ["checkpoint", "checksum", "overflow", "disk_failure"] for a in ("--test", t)]

# Engine bugs of stopping after a disk failure (#24), and SimFs bugs of
# failing one call with the power on.
FAILURE_BUGS = [
    # Since the commit thread (#27) and group commit (#28), F1 to F11 plant
    # the same bugs in Committer and TxnOn.
    ("F1 commit: a failed WAL write does not stop the engine", DB, "            self.shared.stop(&e);\n            e\n        })?;", "            e\n        })?;"),
    ("F2 commit: a failed WAL write reports Io, not OutcomeUnknown", DB, "let e = Error::OutcomeUnknown(Arc::new(e));", "let e = Error::Io(Arc::new(e));"),
    # Commits are answered before the checkpoint since design 0021 G6; F3
    # checkpoints first and answers the stop it may leave.
    ("F3 commit: a failed checkpoint after it reports Err", DB, [
        ("            for &at in &passed {\n                batch[at].answer(Ok(()));\n            }\n        }\n        answer_later(batch, later);",
         "            self.checkpoint_if_due();\n            let outcome = self.shared.check_running();\n            for &at in &passed {\n                batch[at].answer(outcome.clone());\n            }\n        }\n        answer_later(batch, later);"),
        ("        self.checkpoint_if_due();\n    }", "    }"),
    ]),
    ("F4 commit: a failed checkpoint after it does not stop the engine", DB, "                self.shared.stop(&e);\n            }\n        }\n    }", "                let _ = e;\n            }\n        }\n    }"),
    ("F5 commit: the stop not checked holding the lock", DB, "        if let Err(e) = self.shared.check_running() {\n            for waiting in batch {\n                waiting.answer(Err(e.clone()));\n            }\n            return;\n        }\n", ""),
    ("F6 commit of nothing: the stop not checked", DB, "        if let Err(e) = db.check_running() {\n            return CommitTicket::ready(Err(e));\n        }\n        if self.writes.is_empty() {\n            return CommitTicket::ready(Ok(()));\n        }\n",
     "        if self.writes.is_empty() {\n            return CommitTicket::ready(Ok(()));\n        }\n        if let Err(e) = db.check_running() {\n            return CommitTicket::ready(Err(e));\n        }\n"),
    ("F7 get: the stop not checked", DB, "-> Result<Option<Vec<u8>>> {\n        self.db.db().check_running()?;", "-> Result<Option<Vec<u8>>> {"),
    ("F8 put: the stop not checked", DB, "value: &[u8]) -> Result<()> {\n        self.db.db().check_running()?;", "value: &[u8]) -> Result<()> {"),
    ("F9 delete: the stop not checked", DB, "pub fn delete(&mut self, key: &[u8]) -> Result<()> {\n        self.db.db().check_running()?;", "pub fn delete(&mut self, key: &[u8]) -> Result<()> {"),
    ("F10 scan: the stop not checked", DB, "        if let Err(e) = self.db.db().check_running() {\n            return Scan::stopped(tree, e);\n        }\n", ""),
    ("F11 checkpoint: the stop not checked", DB, "        self.shared.check_running()?;\n        checkpoint::run", "        checkpoint::run"),
    ("F12 stop: the cause is not kept", DB, "Some(cause) => Err(Error::Stopped(Arc::clone(cause))),", "Some(_) => Err(Error::Stopped(Arc::new(Error::AlreadyOpen))),"),
    ("S1 SimFs: a failure never ends", SIM, "            self.fail_once_left = None;\n            return Err(Fault::DiskFailed);", "            self.fail_once_left = Some(0);\n            return Err(Fault::DiskFailed);"),
    ("S2 SimFs: the countdown never moves", SIM, "&mut self.fail_once_left {\n            *left -= 1;", "&mut self.fail_once_left {\n            let _ = left;"),
    ("S3 SimFs: the failure comes before a power cut due at the same call", SIM,
     "        if self.ops_left == Some(0) {\n            self.down = true;\n            return Err(Fault::PowerCut);\n        }\n        if self.fail_once_left == Some(0) {\n            self.fail_once_left = None;\n            return Err(Fault::DiskFailed);\n        }\n",
     "        if self.fail_once_left == Some(0) {\n            self.fail_once_left = None;\n            return Err(Fault::DiskFailed);\n        }\n        if self.ops_left == Some(0) {\n            self.down = true;\n            return Err(Fault::PowerCut);\n        }\n"),
    ("S4 SimFs: the failed call is counted", SIM, "            self.fail_once_left = None;\n            return Err(Fault::DiskFailed);", "            self.fail_once_left = None;\n            self.ops += 1;\n            return Err(Fault::DiskFailed);"),
    # After the review of PR #57.
    ("S5 SimFs: a failure the power cut got ahead of carries over to the next boot (P4)", SIM, "        disk.fail_once_left = None;\n", ""),
    ("S6 SimFs: a failure gives no OS error code", SIM, "io::Error::from_raw_os_error(libc::EIO)", "io::Error::other(\"the disk failed\")"),
    ("F13 stop: the cause is a flattened copy (S6, P5)", DB, "let _ = self.stopped.set(Arc::new(cause.clone()));", "let _ = self.stopped.set(Arc::new(Error::from(std::io::Error::other(cause.to_string()))));"),
]
# commit_thread catches F5: a commit queued before a failure (#143).
FAILURE_TESTS = CHECKPOINT_TESTS + ["--test", "commit_thread"]

# Engine bugs of trusting the page cache when opening (#59), and SimFs
# bugs of a failed sync that forgets, a torn sector that is garbled, and
# renames (design 0014).
SLOT_AGAIN = "            if wal_checkpoint.is_some_and(|after| after < slot.checkpoint) {\n                checkpoint::write_slot(&file, slot)?;\n            }\n"
CACHE_BUGS = [
    ("K1 open: the meta slot never written again", DB, SLOT_AGAIN, ""),
    ("K2 open: the meta slot written again even when the WAL follows it", DB, "wal_checkpoint.is_some_and(|after| after < slot.checkpoint)", "wal_checkpoint.is_some_and(|after| after <= slot.checkpoint)"),
    ("K3 open: the WAL written again over itself, not to a new file", WAL, [
        ("    let file = fs.open(&new)?;", "    let file = fs.open(&dir.join(WAL_FILE))?;"),
        ("    fs.rename(&new, &dir.join(WAL_FILE))?;\n", ""),
    ]),
    ("K4 open: the new WAL not synced before the rename", WAL, "    file.sync_data()?;\n    fs.rename(", "    fs.rename("),
    ("K5 open: the directory not synced after the rename", WAL, "    fs.sync_dir(dir)?;\n    Ok(file)", "    Ok(file)"),
    ("K6 open: the meta slot written again after the new WAL", DB, [
        ("        if let Some(slot) = base {\n" + SLOT_AGAIN + "        }\n", ""),
        ("        let mut wal = Wal::new(wal_file, tail, header, in_wal);\n", "        let mut wal = Wal::new(wal_file, tail, header, in_wal);\n        if let Some(slot) = base {\n" + SLOT_AGAIN + "        }\n"),
    ]),
    ("K7 open: a new WAL file left longer than what was written", WAL, "    file.set_len(len)?;\n", ""),
    ("K8 SimFs: a sync saves what reads see", SIM, [
        ("            for change in std::mem::take(&mut file.waiting) {", "            file.synced.clone_from(&file.now);\n            for change in std::mem::take(&mut file.waiting).into_iter().take(0) {"),
    ]),
    ("K9 SimFs: a failed sync never forgets", SIM, "                file.waiting.clear();", "                let _ = file;"),
    ("K10 SimFs: a failed write forgets too", SIM, "            if access == Access::Sync {\n                disk.after_failed_sync", "            if access != Access::Read {\n                disk.after_failed_sync"),
    ("K11 SimFs: a crash resets forgetting", SIM, "        disk.fail_once_left = None;\n", "        disk.fail_once_left = None;\n        disk.failed_sync = FailedSync::KeepsWaiting;\n"),
    ("G1 SimFs: a disk that garbles keeps the old bytes", SIM, "                            garble(data, start..stop);", "                            let _ = (start, stop);"),
    ("G2 SimFs: garbling covers the whole sector, not just the bytes written", SIM, "                            garble(data, start..stop);", "                            garble(data, start / SECTOR * SECTOR..(start / SECTOR + 1) * SECTOR);"),
    ("G3 SimFs: garbling also hits sectors that landed", SIM, "                        if landed {\n                            let piece", "                        if landed && torn_sector == TornSector::KeepsOld {\n                            let piece"),
    ("R1 SimFs: the newest renames land, not the oldest", SIM, "            landed: i < landed,", "            landed: i >= renames.len() - landed,"),
    ("R2 SimFs: a directory sync leaves renames unsynced", SIM, "            disk.renames.drain(..=last);", "            let _ = last;"),
    ("R3 SimFs: a rename that does not land loses the file it replaced", SIM, "        if let Some(replaced) = rename.replaced {\n            disk.files.insert(rename.to, replaced);\n        }\n", ""),
    ("R4 SimFs: no rename ever lands before a sync", SIM, "    let landed = rng.below(renames.len() + 1);", "    let landed = rng.below(1);"),
    ("R5 SimFs: a failed rename still renames", SIM, "        disk.change()?;\n        if from == to {", "        let _ = disk.change();\n        if from == to {"),
]
CACHE_TESTS = CHECKPOINT_TESTS + ["--test", "fs_contract", "--test", "single_page"]

# Old blocks past the end of a grown WAL (design 0039, experiment 0031):
# two engine bugs the crc chain must not have (E5), and SimFs bugs of the
# old-block model.
STALE_BUGS = [
    ("T1 crc not chained (design 0039 E5 1)", WAL, [("let crc = crc32c::crc32c_append(prev, &out[start..]);", "let crc = crc32c::crc32c_append(START, &out[start..]); let _ = prev;"),
                                                     ("crc = crc32c::crc32c_append(crc, body);", "crc = crc32c::crc32c_append(START, body);")]),
    ("T2 header crc without the checkpoint number (design 0039 E5 2)", WAL, "let crc = crc32c::crc32c_append(START, &header[..HEADER_BODY]);", "let crc = crc32c::crc32c_append(START, &header[..CHECKPOINT_AT]);"),
    ("V1 SimFs: old bytes never land", SIM, "                if !pieces.is_empty() {", "                if false && !pieces.is_empty() {"),
    ("V2 SimFs: whole blocks start at the end, not after its block", SIM, "Grain::Block => from.div_ceil(BLOCK) * BLOCK,", "Grain::Block => from,"),
    ("V3 SimFs: old bytes from the start of their block, not their place in it", SIM, "let start = (offset % BLOCK) as usize;", "let start = 0;"),
    ("V4 SimFs: a copy ignores its range of operations", SIM, "ops.contains(&v.op) && self.blocks.eligible(v, self.inode)", "self.blocks.eligible(v, self.inode)"),
    ("V5 SimFs: the very write's own bytes come back as old bytes", SIM, "version.inode != inode || self.synced_at", "true || self.synced_at"),
    ("V6 SimFs: blocks written are not remembered", SIM, "            disk.blocks.remember(path, self.inode, op, &file.now, at);", "            let _ = (path, op, &file.now, at);"),
    ("V7 SimFs: old blocks drawn before the landing is", SIM, "            let mut landing = Landing::roll(rng, zeros_from);\n            if let", "            let _ = rng.next();\n            let mut landing = Landing::roll(rng, zeros_from);\n            if let"),
    ("V8 SimFs: a shift is ignored", SIM, "let Some(index) = index.checked_add_signed(*shift) else {", "let Some(index) = index.checked_add_signed(0 * *shift) else {"),
]
STALE_TESTS = ["--test", "stale_wal_tail", "--test", "sim_fs", "--test", "crash"]

REAL_DISK = [a for t in ["single_page", "delete_and_overwrite", "split", "multi_level", "scan", "overflow", "checksum"] for a in ("--test", t)]


def plant(name, text, old, new):
    """Replaces the one place `old` occurs.

    An exact match comes first, because indentation can tell two places
    apart. Without one, whitespace is ignored, so a line rustfmt reflowed
    still matches. Either way the pattern must match exactly once.
    """
    if text.count(old) == 1:
        return text.replace(old, new)
    pattern = r"\s*".join(re.escape(c) for c in old if not c.isspace())
    found = list(re.finditer(pattern, text))
    assert len(found) == 1, f"{name}: pattern found {len(found)} times, not exactly once"
    return text[: found[0].start()] + new + text[found[0].end():]


def run(args):
    # Every test binary runs, so the list names every test that caught it.
    r = subprocess.run(["cargo", "test", "-q", "-j", "2", "--no-fail-fast"] + args, capture_output=True, text=True)
    out = r.stdout + r.stderr
    failed = sorted({l.strip() for l in out.splitlines() if l.startswith("    ") and re.fullmatch(r"[a-z_:]+", l.strip())})
    return ("caught" if r.returncode else "missed") + (f" {failed}" if failed else "")


def engine(bugs, tests, label):
    """Plants each bug, which may change one of several files in places."""
    originals = {path: open(path).read() for path in (DB, WAL, CKPT, SIM)}
    try:
        for name, path, *change in bugs:
            pairs = change[0] if len(change) == 1 else [tuple(change)]
            text = originals[path]
            for old, new in pairs:
                text = plant(name, text, old, new)
            open(path, "w").write(text)
            print(name)
            print(f"  {label}:", run(tests))
            open(path, "w").write(originals[path])
    finally:
        for path, text in originals.items():
            open(path, "w").write(text)


def check(names):
    """Plants every bug of the named modes (all by default) in memory,
    without running tests, and lists those whose patterns no longer match."""
    texts = {path: open(path).read() for path in (DB, WAL, CKPT, SIM)}
    modes = {"sim": (SIM, SIM_BUGS), "engine": (DB, ENGINE_BUGS), "wal": (None, WAL_BUGS),
             "checkpoint": (None, CHECKPOINT_BUGS), "failure": (None, FAILURE_BUGS),
             "cache": (None, CACHE_BUGS), "stale": (None, STALE_BUGS)}
    broken = 0
    for mode in names or modes:
        path, bugs = modes[mode]
        bad = []
        for name, *rest in bugs:
            where, change = (path, rest) if path else (rest[0], rest[1:])
            pairs = change[0] if len(change) == 1 else [tuple(change)]
            text = texts[where]
            try:
                for old, new in pairs:
                    text = plant(name, text, old, new)
            except AssertionError as e:
                bad.append(str(e))
        print(f"{mode}: {len(bugs) - len(bad)} of {len(bugs)} bugs match exactly once")
        for line in bad:
            print("  " + line)
        broken += len(bad)
    sys.exit(1 if broken else 0)


def main():
    which = sys.argv[1] if len(sys.argv) > 1 else "sim"
    if which == "check":
        return check(sys.argv[2:])
    if which == "wal":
        return engine(WAL_BUGS, WAL_TESTS, "WAL, crash and sim tests")
    if which == "checkpoint":
        return engine(CHECKPOINT_BUGS, CHECKPOINT_TESTS, "checkpoint, WAL, crash and sim tests")
    if which == "cache":
        return engine(CACHE_BUGS, CACHE_TESTS, "disk failure, checkpoint, WAL, crash and sim tests")
    if which == "stale":
        return engine(STALE_BUGS, STALE_TESTS, "stale tail, sim and crash tests")
    if which == "failure":
        return engine(FAILURE_BUGS, FAILURE_TESTS, "disk failure, checkpoint, WAL, crash and sim tests")
    path, bugs = (SIM, SIM_BUGS) if which == "sim" else (DB, ENGINE_BUGS)
    if not bugs:
        return print("engine: retired (#143), see docs/experiments/0007-missing-syncs.md")
    original = open(path).read()
    try:
        for name, *change in bugs:
            pairs = change[0] if len(change) == 1 else [tuple(change)]
            text = original
            for old, new in pairs:
                text = plant(name, text, old, new)
            open(path, "w").write(text)
            print(name)
            if which == "sim":
                print("  sim tests:", run(["--lib", "--test", "sim_fs", "--test", "fs_contract"]))
            else:
                print("  real-disk tests:   ", run(REAL_DISK))
                print("  model (real disk): ", run(["--test", "model", "--", "--skip", "simulated"]))
                print("  sim crash tests:   ", run(["--test", "sim_fs"]))
    finally:
        open(path, "w").write(original)


if __name__ == "__main__":
    main()
