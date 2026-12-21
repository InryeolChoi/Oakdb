# Oakdb

한국어: [README.md](README.md)

[![CI](https://github.com/InryeolChoi/Oakdb/actions/workflows/ci.yml/badge.svg)](https://github.com/InryeolChoi/Oakdb/actions/workflows/ci.yml)

Oakdb is a small database written in Rust. Like SQLite, it puts **a simple SQL layer on top of a B+Tree key-value engine**, and it adds two things SQLite does not do: **several transactions can write at the same time**, and it runs as **a server that clients connect to over the network**. It started as a way to learn DBMS internals (storage engine, crash recovery, concurrency, transactions) by building them, and every step from design to retrospective is written down, in Korean, under [`docs/`](docs/).

**An analogy**: SQLite is a shop with one checkout. The next customer waits until the one in front has paid. Oakdb lets every customer fill their own basket, and rings up everyone standing at the checkout in one go (group commit). If two people grab the same item, whoever pays first gets it.

## How it differs from SQLite

| | SQLite | Oakdb |
|---|---|---|
| Storage | B+Tree, 4 KB pages | The same. The page format follows SQLite's, plus a CRC-32C checksum on every page ([ADR 0008](docs/adr/0008-follow-sqlite-page-format.md)). The files are not compatible |
| Concurrent writes | One write transaction at a time | Transactions run at the same time; only commits are taken in line. When two write the same key, **the first to commit wins** (first-committer-wins); the isolation level is **snapshot isolation** ([ADR 0006](docs/adr/0006-parallel-transactions-serialized-commit.md)) |
| Writing to disk | A sync per commit | Commits waiting in line share one sync (group commit, [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md)) |
| How you use it | A library inside your program | A library, plus **a network server** with its own binary protocol ([`docs/protocol.md`](docs/protocol.md)) and a CLI ([ADR 0005](docs/adr/0005-differentiators-concurrent-writers-and-network-server.md)) |
| SQL | Nearly all of it | Basic single-table statements only (see "Known limits") |

## Crates

| Crate | What it does |
|---|---|
| [`oakdb`](crates/oakdb) | The storage engine: B+Tree, WAL, checkpoints, transactions, group commit |
| [`oakdb-sql`](crates/oakdb-sql) | Turns SQL into the engine's key-value calls |
| [`oakdb-server`](crates/oakdb-server) | The server, the protocol and the CLI. The binary is called `oakdb` |
| [`oakdb-history`](crates/oakdb-history) | Finds snapshot isolation violations in a transaction history |
| [`oakdb-bench`](crates/oakdb-bench) | Benchmark tools, SQLite comparisons included |

## Build and test

Rust 1.89 or later. Runs on macOS and Linux (Windows is out of scope).

| To | Run |
|---|---|
| Build (server binary included) | `cargo build --release` |
| Run the workspace tests | `cargo test --all` |
| Check formatting and run Clippy | `cargo fmt --all --check` and `cargo clippy --all-targets -- -D warnings` |
| See the history checker catch planted bugs | `cargo test -p oakdb --features planted-bugs --test planted_bugs` |

On each push and pull request, GitHub Actions runs formatting checks, Clippy, workspace and planted-bug tests, a check for planted-bug patterns, and a network benchmark smoke test on x86-64 Linux, ARM64 Linux, and ARM64 macOS. On the same runners, loom checks a commit-queue model with two clients and at most two thread preemptions. [CI workflow](.github/workflows/ci.yml)

## Using the engine as a library

It is not on crates.io. Clone the repository and depend on it by path: `oakdb = { path = "<Oakdb checkout>/crates/oakdb" }`.

```rust
use oakdb::{Db, Error};

fn main() -> oakdb::Result<()> {
    // Creates an empty database if the directory does not exist.
    let db = Db::open("/tmp/oakdb-example")?;

    // Writes gather in the transaction and land with one commit.
    let mut txn = db.begin();
    txn.put(b"apple", b"red")?;
    txn.put(b"banana", b"yellow")?;
    txn.commit()?; // once this returns Ok, a power cut cannot undo it

    // Reads see the snapshot taken when the transaction began.
    let txn = db.begin();
    assert_eq!(txn.get(b"apple")?, Some(b"red".to_vec()));
    for entry in txn.scan("a".."c") {
        let (key, value) = entry?;
        println!("{} = {}", String::from_utf8_lossy(&key), String::from_utf8_lossy(&value));
    }
    txn.rollback();

    // Two transactions write the same key: the first to commit wins.
    let mut a = db.begin();
    let mut b = db.begin();
    a.put(b"apple", b"green")?;
    b.put(b"apple", b"blue")?;
    a.commit()?;
    assert!(matches!(b.commit(), Err(Error::Conflict { .. })));

    db.close()
}
```

It prints `apple = red` and `banana = yellow`. A `Db` can be shared between threads; to carry a transaction across an `.await` or to another thread, call `begin_owned()` on an `Arc<Db>`.

## Server and CLI

```sh
# The server creates the data directory if needed. Port 7878 by default, local clients only.
target/release/oakdb serve --data ./mydb

# In another terminal. Statements end with `;`, and `\q` quits.
target/release/oakdb cli
```

```text
CREATE TABLE fruit (id INTEGER PRIMARY KEY, name TEXT);
OK
INSERT INTO fruit VALUES (1, 'apple'), (2, 'banana');
INSERT 2
SELECT * FROM fruit WHERE id >= 1;
 id | name
----+--------
  1 | apple
  2 | banana
(2 rows)
```

The table lists common flags. Run `target/release/oakdb --help` for the full list.

| Flag | Meaning | Default |
|---|---|---|
| `--data <dir>` | Database directory (required) | — |
| `--port <n>` | TCP port, 0 for any free one | 7878 |
| `--allow <ip or cidr>` | Allow connections from this IPv4 address or range. Repeatable. Loopback is always allowed. An entry outside loopback makes the server listen on `0.0.0.0`. Otherwise it listens on `127.0.0.1` | none (loopback only) |
| `--allow-file <file>` | The same list from a file, one entry per line | — |
| `--io thread\|async` | A thread per connection, or tasks on a few tokio worker threads | `thread` |
| `--async-workers <n>` | Worker threads for `--io async` | one per CPU core |
| `--max-connections <n>` | Connections taken at once | 512 |
| `--idle-in-transaction-timeout <s>` | Roll back and close a connection that waits this long for its next statement inside a transaction | 60 |
| `--shutdown-grace <s>` | Time open transactions get to finish on shutdown | 10 |
| `cli --host <host> --port <n>` | The server the CLI connects to | 127.0.0.1, 7878 |

- **Shutdown**: on SIGINT (Ctrl-C) or SIGTERM the server refuses new connections, answers the statements still running, checkpoints and exits. A second signal stops it at once.
- For example, `target/release/oakdb serve --data ./mydb --port 7979 --io async --allow 192.168.0.0/24` listens on `0.0.0.0:7979` and lets in loopback and `192.168.0.x` only.

## Guarantees

| Promise | In plain words | Source |
|---|---|---|
| **Snapshot isolation** | A transaction reads a picture of the database taken when it began. When two write the same key, the later commit fails with `Conflict` and writes nothing. **Write skew is allowed**: two transactions that read and write different keys can together break a rule ("at least one doctor on call"). This is not serializable isolation | [ADR 0006](docs/adr/0006-parallel-transactions-serialized-commit.md), [`CONTEXT.md`](CONTEXT.md) |
| **An acknowledged commit survives power loss** | Once `commit()` returns `Ok`, a power cut cannot take it away. A commit not yet answered is either all there or not there at all | [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md) (group commit, redo-only WAL) |
| **The same promises on macOS and Linux** | Only the way of forcing data to disk differs (macOS `F_FULLFSYNC`, Linux `fsync`/`fdatasync`), in one file I/O module. CI runs the same tests on both | [ADR 0003](docs/adr/0003-support-macos-and-linux.md) |
| **A failed sync stops the engine** | If the disk says it could not write, the engine does not retry. That commit gets `OutcomeUnknown` and every request after it gets `Stopped`. Reopening clears it, and the commit is then either all there or not at all | [ADR 0007](docs/adr/0007-redo-only-page-image-wal.md), [experiment 0011](docs/experiments/0011-disk-failure.md) |
| **The allowlist is not authentication** | `--allow` only looks at where a client comes from. Addresses can be spoofed on the same network, nothing is encrypted, and an allowed client can read and change every table. Open it only to networks you trust | [`docs/protocol.md`](docs/protocol.md), section 7 |

## Known limits

| Limit | What | Source |
|---|---|---|
| **The database must fit in RAM** | Opening reads every page of the data file into memory, and pages are never read from disk again until close. There is no page cache | [ADR 0011](docs/adr/0011-whole-database-in-memory.md) |
| **Reopen time grows with database size** | Opening reads the whole data file. On the Mac M3: 10 MiB 36 ms, 1 GiB 318 ms, 4 GiB 2.6 s; Linux runner 1 GiB 550 ms ([benchmark 0020](docs/benchmarks/0020-tree-clone-cost.md) H5). The target is to **reopen 4 GiB within 5 s on a Mac using the benchmark 0020 procedure**. After the chunked-tree change, 12 opens in the same boot benefited from the OS file cache and took a median of 3.56 s (2.99–4.07 s). Page-cache design starts if reopening exceeds 5 s under those conditions | [#154](https://github.com/InryeolChoi/Oakdb/issues/154), [ADR 0011](docs/adr/0011-whole-database-in-memory.md) |
| **SQL scope** | Single-table `CREATE TABLE` (primary key required), `INSERT`, `SELECT ... WHERE` (primary key lookup, range, simple conditions), `UPDATE`, `DELETE`, `BEGIN`/`COMMIT`/`ROLLBACK`. Column types `INTEGER`, `TEXT`, `BLOB`; values may be `NULL`. Unsupported SQL gets a clear error | Spec [#12](https://github.com/InryeolChoi/Oakdb/issues/12) |
| **Out of scope** | JOIN, secondary indexes, aggregate functions, subqueries, serializable isolation, replication and distribution, PostgreSQL wire compatibility, user authentication and permissions, document and vector models, Windows | Spec #12 |

## Oakdb in numbers

Every number is copied as is from its source document. "Mac M3" is an Apple M3 with 8 cores, macOS 27.0.1, internal SSD (APFS, `F_FULLFSYNC`); "runner" is a shared GitHub Actions machine, read for direction only.

### Benchmarks

| What | Result | Machine | Source |
|---|---|---|---|
| 16 threads writing, Oakdb ÷ SQLite (a connection per thread, WAL + `synchronous=FULL`, `fullfsync=1`, `checkpoint_fullfsync=1`) | **6.91×** (448.6 → 3,100.5 commits/s, 95% CI [6.65, 7.33]) | Mac M3 | [0010](docs/benchmarks/0010-concurrent-writes.md) H1 |
| Same, one SQLite connection shared behind a `Mutex` | **7.06×** (437.9 → 3,089.5, CI [6.70, 7.40]) | Mac M3 | 0010 H1 |
| Group commit on ÷ off, 16 threads | **8.39×** (385.5 → 3,234.7, CI [8.18, 9.28]) | Mac M3 | 0010 H2 |
| The same two, 16 threads | Oakdb ÷ SQLite **3.2×**, on ÷ off **6.6×** | Ubuntu runner | 0010 |
| Over the network, 64 clients, autocommit INSERT, Oakdb ÷ SQLite (behind the same server) | **21.1×** (474 → 10,005 requests/s, CI [20.5, 21.8]) | Mac M3 | [0013](docs/benchmarks/0013-network-clients.md) H4 |
| Group commit over the network: 1 → 64 clients | **26.2×** (416 → 10,890 requests/s) | Mac M3 | 0013 H2 |
| Read throughput, 64 → 512 connections | **0.969×** (196,884 → 190,839/s): threads are not the bottleneck up to 512 connections | Mac M3 | 0013 H3 |
| Commits/s after the chunked tree, 1 GiB database, 1 thread | 282 → **5,129** (sync also fell from 322 to 141 µs on a different runner) | Linux runner | [0021](docs/benchmarks/0021-chunked-tree.md) |
| Same change, 4 GiB database, 1 thread | 135 → **332** (2.5×) | Mac M3 | 0021 |

With a single thread, SQLite is 2.3× faster on the Linux runner (the round trip to the commit thread, 0010). Group commit pays off only when others are waiting.

### Fault experiments

The power-cut experiments use a fake disk (`SimFs`) that drops or tears unsynced writes according to a seed. They do not depend on the OS, and their regression tests run in CI on both.

| Experiment | Result | Source |
|---|---|---|
| Random power cuts with the WAL (release, seeds 10,000–109,999) | **100,000 / 100,000** kept the promise; acknowledged commits lost: 0 | [0009](docs/experiments/0009-power-cuts-with-the-wal.md) |
| Power cuts with checkpoints mixed in (seeds 0–99,999), plus every cut point swept | **100,000 / 100,000**; points that break: **0** | [0010](docs/experiments/0010-power-cuts-with-checkpoints.md) |
| The disk fails with the power on (once at every disk operation of commit, checkpoint and open) | Broken promises: **0** | [0011](docs/experiments/0011-disk-failure.md) |
| History checker: the real engine / deliberately planted bugs | **0** violations (hundreds of write skews each time, allowed) / every bug caught under its expected name | [0016](docs/experiments/0016-history-checker.md) |
| `kill -9` the server mid-transaction (real disk, 20 rounds) | All 25,596 acknowledged commits present, half-applied transactions: **0** | [0019](docs/experiments/0019-multi-client-transactions.md) (Mac M3) |
| Power cut while appending to `oakdb.wal.cut` (14 points × 2,000 seeds) | Of 28,000 cuts, pieces lost: **0**; torn pieces read as whole: **0** | [0032](docs/experiments/0032-wal-cut-crash.md) |

## Operations note: `oakdb.wal.cut`

A database directory holds `oakdb.data` (the data file), `oakdb.wal` (the WAL) and sometimes `oakdb.wal.cut`. The cut file is a **lost-and-found box**. Opening replays the WAL and stops where a checksum first fails; instead of throwing away the bytes after that point, it appends them here.

| Question | Answer |
|---|---|
| What is in it | The tails that opening cut off the WAL. Each piece has a 64-byte header (when it was appended, the cut WAL's checkpoint and salt, the offset, the length, CRCs). The engine **never reads** this file; it only appends |
| When does it grow | **Only when opening after a power cut or WAL corruption.** A normal close and open adds nothing. After a power cut, one open adds at most one batch + 64 bytes (no acknowledged commits). After corruption in the middle of the WAL, everything after it: up to 4 MiB + one batch + 64 bytes, and it may hold acknowledged commits. The same tail can be appended twice |
| Can I delete it | **Yes, any time the database is closed.** Not while it is open |
| Deleted values | Bytes of deleted values may remain in it. The "zero the bytes of deleted cells" promise does not cover this file |
| Size limit | None. If it keeps growing, power cuts or disk corruption are frequent; check the disk first |

To list its pieces (it only reads, so it is safe while the database is open):

```sh
cargo run -p oakdb --example cut_pieces -- ./mydb
```

```text
./mydb/oakdb.wal.cut: 412 bytes
at	kind	time	checkpoint	salt	wal_offset	bytes
0	unlabelled	-	-	-	-	50
50	torn	1800000000	0	0x0000000000001234	4182	40 of 100
154	piece	1800000000	0	0x0000000000001234	4182	100
318	piece	1800000060	2	0x0000000000005678	36	30
(each piece and torn piece also has a 64-byte header)
```

`piece` is a whole piece, `torn` one cut short by a power loss while appending, and `unlabelled` bytes without a header (such as tails appended before headers existed). The output above is from a sample file made by [`cut_encode.py`](docs/experiments/scripts/cut_encode.py). Details: [design 0043](docs/design/0043-wal-cut-header.md) and the #124 note in ADR 0007.

## Map of the docs

The [v1 documentation map](docs/README.md) links each feature to its design, fault experiments, benchmarks, retrospective, and A/B evidence.

The docs are in Korean.

| Where | What |
|---|---|
| [`CONTEXT.md`](CONTEXT.md) | Glossary, so docs, code and issues call each concept by one name |
| [`docs/adr/`](docs/adr/) | Hard-to-reverse decisions and why (language, scope, concurrency, WAL, memory, ...) |
| [`docs/design/`](docs/design/) | Per feature: the options, their trade-offs, and the choice |
| [`docs/experiments/`](docs/experiments/) | Fault experiments (power cuts, disk failures, killing the server) and A/B experiments |
| [`docs/benchmarks/`](docs/benchmarks/) | Benchmark results, raw data (`data/`), charts (`img/`) |
| [`docs/retros/`](docs/retros/) | What each feature taught |
| [`docs/learning/`](docs/learning/) | Concept explainers (B-tree vs LSM, Rust and pages, a DB picture book) |
| [`docs/research/`](docs/research/) | Research done before starting (engine trade-offs, SQLite's gaps, concurrent writes, recovery) |
| [`docs/protocol.md`](docs/protocol.md) | The binary protocol between server and clients |

**How it is built**: every feature goes through four steps. (1) Design: lay out the options and trade-offs in plain language, and a person chooses (an ADR if it is hard to reverse). (2) Build: AI writes the tests first. (3) Verify: code review, fault experiments, benchmarks (performance claims get an A/B test with an A/A control). (4) Retrospective. Each ticket gets its own branch and pull request, and merges only when CI passes on both OSes.
