//! The history checker (issue #29, design 0024) run across the network,
//! on both servers (issue #101, design 0030 Q14): eight clients each run
//! random transactions of reads, appends and range scans as SQL over TCP,
//! write down what they read and wrote, and the checker looks for what
//! snapshot isolation forbids. The in-process version is
//! `crates/oakdb/tests/history.rs`; this one adds the server between the
//! clients and the engine: the protocol, the connection's session and,
//! for the async server, the worker pool.
//!
//! Each key is a row `kv (k TEXT PRIMARY KEY, v TEXT)` whose `v` holds a
//! list of names; a write reads the list and puts it back with a name of
//! its own added.

#[macro_use]
mod both;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_history::{check, Elem, History, Op, Outcome, Txn as Record, TxnId};
use oakdb_server::client::{Client, ClientError};
use oakdb_server::protocol::code;
use oakdb_server::server::Server;
use oakdb_sql::{Output, Value};

const CLIENTS: u32 = 8;
const TXNS: u32 = 2000;
const KEYS: u32 = 8;

/// How long a client waits on the server before failing instead of
/// hanging.
const TIMEOUT: Duration = Duration::from_secs(10);

/// splitmix64, as `crates/oakdb/tests/workload`, so a seed gives the same
/// plan.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn key(i: u32) -> String {
    format!("k{i:02}")
}

fn encode(list: &[Elem]) -> String {
    let names: Vec<String> = list.iter().map(Elem::to_string).collect();
    names.join(",")
}

fn decode(value: &Value) -> Vec<Elem> {
    match value {
        Value::Text(text) if text.is_empty() => Vec::new(),
        Value::Text(text) => text
            .split(',')
            .map(|name| name.parse().expect("a list holds names"))
            .collect(),
        other => panic!("a list is text, not {other:?}"),
    }
}

fn now(clock: Instant) -> u64 {
    clock.elapsed().as_nanos() as u64
}

fn connect(addr: SocketAddr) -> Client {
    let client = Client::connect(addr).unwrap();
    client.set_timeout(Some(TIMEOUT)).unwrap();
    client
}

fn rows(output: Output) -> Vec<Vec<Value>> {
    match output {
        Output::Rows { rows, .. } => rows,
        other => panic!("expected rows, got {other:?}"),
    }
}

/// Why a transaction stopped before its COMMIT.
enum Stop {
    /// A statement was refused with a conflict: certainly not committed.
    Conflict,
}

fn run_sql(client: &mut Client, sql: &str) -> Result<Output, Stop> {
    match client.query(sql) {
        Ok(output) => Ok(output),
        Err(ClientError::Server {
            code: code::CONFLICT,
            ..
        }) => Err(Stop::Conflict),
        Err(e) => panic!("{sql}: {e}"),
    }
}

/// Reads `k` in the open transaction, noting it.
fn read(client: &mut Client, ops: &mut Vec<Op>, k: &str) -> Result<Vec<Elem>, Stop> {
    let found = rows(run_sql(
        client,
        &format!("SELECT v FROM kv WHERE k = '{k}'"),
    )?);
    let value = decode(&found[0][0]);
    ops.push(Op::Read {
        key: k.to_string(),
        value: value.clone(),
    });
    Ok(value)
}

/// One transaction: one to four steps, each a read (45%), an append (45%)
/// or a scan of a range of keys (10%), half of them followed by a pause of
/// up to 200µs, as `crates/oakdb/tests/workload` does.
fn transaction(client: &mut Client, rng: &mut Rng, id: TxnId, clock: Instant) -> Record {
    let steps = 1 + rng.below(4);
    let begin = now(clock);
    let mut ops = Vec::new();
    run_sql(client, "BEGIN").unwrap_or_else(|_| panic!("BEGIN conflicted"));
    let mut steps_result = Ok(());
    let mut appends = 0;
    for _ in 0..steps {
        let roll = rng.below(100);
        let k = rng.below(u64::from(KEYS)) as u32;
        let step = if roll < 45 {
            read(client, &mut ops, &key(k)).map(drop)
        } else if roll < 90 {
            read(client, &mut ops, &key(k)).and_then(|mut list| {
                let elem = Elem::new(id, appends);
                list.push(elem);
                run_sql(
                    client,
                    &format!(
                        "UPDATE kv SET v = '{}' WHERE k = '{}'",
                        encode(&list),
                        key(k)
                    ),
                )?;
                ops.push(Op::Append { key: key(k), elem });
                appends += 1;
                Ok(())
            })
        } else {
            let end = k + 1 + rng.below(u64::from(KEYS - k)) as u32;
            run_sql(
                client,
                &format!(
                    "SELECT k, v FROM kv WHERE k >= '{}' AND k < '{}'",
                    key(k),
                    key(end)
                ),
            )
            .map(|found| {
                let found: BTreeMap<String, Vec<Elem>> = rows(found)
                    .into_iter()
                    .map(|row| match &row[0] {
                        Value::Text(k) => (k.clone(), decode(&row[1])),
                        other => panic!("a key is text, not {other:?}"),
                    })
                    .collect();
                for i in k..end {
                    ops.push(Op::Read {
                        key: key(i),
                        value: found.get(&key(i)).cloned().unwrap_or_default(),
                    });
                }
            })
        };
        if step.is_err() {
            steps_result = step;
            break;
        }
        if rng.below(2) == 0 {
            thread::sleep(Duration::from_micros(rng.below(200)));
        }
    }
    let outcome = match steps_result {
        Err(Stop::Conflict) => {
            // The statement's conflict ends nothing by itself; the
            // transaction is still open, so end it.
            let _ = client.query("ROLLBACK");
            Outcome::Fail
        }
        Ok(()) => match client.query("COMMIT") {
            Ok(_) => Outcome::Ok,
            Err(ClientError::Server {
                code: code::CONFLICT,
                ..
            }) => Outcome::Fail,
            Err(ClientError::Server {
                code: code::OUTCOME_UNKNOWN,
                ..
            }) => Outcome::Info,
            Err(e) => panic!("COMMIT: {e}"),
        },
    };
    Record {
        id,
        outcome,
        begin,
        end: now(clock),
        ops,
    }
}

both_io! {

/// A server on a fresh in-memory database holding the eight keys, each an
/// empty list.
fn server() -> SocketAddr {
    let db = Db::open_with(SimFs::new(), "/oak").unwrap();
    let server = Server::bind(db, io_config().with(|c| c.port = 0)).unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    let mut client = connect(addr);
    client
        .query("CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT)")
        .unwrap();
    for i in 0..KEYS {
        client
            .query(&format!("INSERT INTO kv VALUES ('{}', '')", key(i)))
            .unwrap();
    }
    addr
}

fn run(addr: SocketAddr, seed: u64) -> History {
    let clock = Instant::now();
    let per_client = TXNS / CLIENTS;
    let mut txns: Vec<Record> = (0..CLIENTS)
        .map(|c| {
            thread::spawn(move || {
                let mut client = connect(addr);
                let mut rng = Rng(seed ^ (u64::from(c) + 1).wrapping_mul(0xA24B_AED4_963E_E407));
                (0..per_client)
                    .map(|seq| transaction(&mut client, &mut rng, TxnId::new(c, seq), clock))
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    txns.sort_by_key(|t| t.begin);
    let last = rows(connect(addr).query("SELECT k, v FROM kv").unwrap())
        .into_iter()
        .map(|row| match &row[0] {
            Value::Text(k) => (k.clone(), decode(&row[1])),
            other => panic!("a key is text, not {other:?}"),
        })
        .collect();
    History {
        txns,
        last: Some(last),
    }
}

#[test]
fn transactions_across_the_network_show_no_snapshot_isolation_anomaly() {
    for seed in [1, 2, 3] {
        let history = run(server(), seed);
        let report = check(&history).unwrap();
        eprintln!(
            "{IO_FLAG} seed {seed}: {} txns, {} committed, {} anomalies, {} write skews",
            report.txns,
            report.committed,
            report.anomalies.len(),
            report.write_skews
        );
        assert!(
            report.anomalies.is_empty(),
            "{IO_FLAG} seed {seed}: {}",
            report.anomalies[0]
        );
        // Enough commits and enough conflicts that the check meant
        // something: eight clients on eight keys collide often.
        assert!(report.committed > 1000, "{IO_FLAG}: only {} committed", report.committed);
        assert!(
            report.txns - report.committed > 50,
            "{IO_FLAG}: only {} did not commit",
            report.txns - report.committed
        );
    }
}

}
