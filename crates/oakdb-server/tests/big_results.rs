//! Large SELECTs on both servers, now that rows are encoded as they are
//! read (issue #109, design 0036): a result made of many rows past the
//! frame limit is `0x44` and the connection goes on; a row that fails
//! mid-scan leaves no half-written frame, only an `ERROR`; and what the
//! server sends is, byte for byte, what it sent before.

#[macro_use]
mod both;

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::Duration;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_server::protocol::{code, read_frame, write_frame, Request, Response, VERSION};
use oakdb_server::server::Server;
use oakdb_sql::{execute, Output};

const TIMEOUT: Duration = Duration::from_secs(60);

fn frame_bytes(sql: &str) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, &Request::Query(sql.into()).encode()).unwrap();
    out
}

/// The whole frame the server sends next on `s`, header included.
fn raw_answer(s: &mut TcpStream) -> Vec<u8> {
    let frame = read_frame(s).unwrap().expect("the server closed");
    let mut out = Vec::new();
    write_frame(&mut out, &frame).unwrap();
    out
}

fn ask(s: &mut TcpStream, sql: &str) -> Response {
    s.write_all(&frame_bytes(sql)).unwrap();
    Response::decode(read_frame(s).unwrap().expect("the server closed")).unwrap()
}

/// `n` rows of about 1 KiB each in table `t`, put in before the server
/// starts.
fn filled(n: usize) -> Db<SimFs> {
    let db = Db::open_with(SimFs::new(), "/db").unwrap();
    execute(&db, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").unwrap();
    let text = "y".repeat(1000);
    for start in (0..n).step_by(500) {
        let rows: Vec<String> = (start..(start + 500).min(n))
            .map(|id| format!("({id}, '{text}')"))
            .collect();
        execute(&db, &format!("INSERT INTO t VALUES {}", rows.join(", "))).unwrap();
    }
    db
}

/// Puts a row in table 1 under `id` that no row decoding reads.
fn damage(db: &Db<SimFs>, id: u64) {
    let mut key = vec![0x01, 0, 0, 0, 1];
    key.extend_from_slice(&(id ^ (1 << 63)).to_be_bytes());
    let mut txn = db.begin();
    txn.put(&key, &[0xEE]).unwrap();
    txn.commit().unwrap();
}

both_io! {

fn start(db: Db<SimFs>) -> SocketAddr {
    let server = Server::bind(db, io_config().with(|c| c.port = 0)).unwrap();
    let addr = server.local_addr();
    thread::spawn(move || server.run());
    addr
}

fn said_hello(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(TIMEOUT)).unwrap();
    write_frame(&mut s, &Request::Hello { version: VERSION }.encode()).unwrap();
    assert_eq!(
        Response::decode(read_frame(&mut s).unwrap().unwrap()).unwrap(),
        Response::Ready { version: VERSION }
    );
    s
}

#[test]
fn many_rows_past_the_frame_limit_are_0x44_and_the_connection_goes_on() {
    // About 20 MiB of rows, none of them large.
    let addr = start(filled(20_000));
    let mut s = said_hello(addr);
    match ask(&mut s, "SELECT * FROM t") {
        Response::Error { code, message } => {
            assert_eq!(code, code::RESULT_TOO_LARGE, "{message}");
            assert!(message.starts_with("the result is over "), "{message}");
        }
        other => panic!("{other:?}"),
    }
    // Inside a transaction too, which stays open.
    assert_eq!(ask(&mut s, "BEGIN"), Response::Done);
    assert!(matches!(
        ask(&mut s, "SELECT v FROM t"),
        Response::Error { code: code::RESULT_TOO_LARGE, .. }
    ));
    match ask(&mut s, "SELECT id FROM t WHERE id < 3") {
        Response::Rows { rows, .. } => assert_eq!(rows.len(), 3),
        other => panic!("{other:?}"),
    }
    assert_eq!(ask(&mut s, "COMMIT"), Response::Done);
}

#[test]
fn a_row_that_fails_mid_scan_is_an_error_and_no_half_frame() {
    // About 4 MiB of good rows come first, so the encoder has written
    // many chunks when the damaged row stops it.
    let db = filled(4_000);
    damage(&db, 1_000_000);
    let addr = start(db);
    let mut s = said_hello(addr);
    for _ in 0..2 {
        match ask(&mut s, "SELECT * FROM t") {
            Response::Error { code, .. } => assert_eq!(code, code::SQL_CORRUPT),
            other => panic!("{other:?}"),
        }
        // The next answer is whole: nothing of the failed one is left on
        // the wire before it.
        match ask(&mut s, "SELECT id FROM t WHERE id = 7") {
            Response::Rows { rows, .. } => assert_eq!(rows.len(), 1),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_bytes_sent_are_the_bytes_sent_before() {
    let db = Db::open_with(SimFs::new(), "/db").unwrap();
    execute(&db, "CREATE TABLE m (id INTEGER PRIMARY KEY, t TEXT, b BLOB, n INTEGER)").unwrap();
    for id in -40i64..400 {
        let t = match id % 4 {
            0 => "NULL".to_string(),
            1 => "''".to_string(),
            _ => format!("'한글 {}'", "z".repeat((id.unsigned_abs() % 300) as usize)),
        };
        let b = if id % 5 == 0 { "NULL".to_string() } else { format!("X'{:02x}00ff'", id & 0xff) };
        execute(&db, &format!("INSERT INTO m VALUES ({id}, {t}, {b}, {})", id * -977)).unwrap();
    }
    let queries = [
        "SELECT * FROM m",
        "SELECT b, t FROM m WHERE id > 10 AND id < 200",
        "SELECT n FROM m WHERE id = 5",
        "SELECT id FROM m WHERE id = 99999",
    ];
    let expected: Vec<Vec<u8>> = queries
        .iter()
        .map(|sql| {
            let Output::Rows { columns, rows } = execute(&db, sql).unwrap() else {
                panic!("{sql}")
            };
            let frame = Response::Rows { columns, rows }.encode().unwrap();
            let mut out = Vec::new();
            write_frame(&mut out, &frame).unwrap();
            out
        })
        .collect();
    let addr = start(db);
    let mut s = said_hello(addr);
    for (sql, want) in queries.iter().zip(&expected) {
        s.write_all(&frame_bytes(sql)).unwrap();
        assert!(raw_answer(&mut s) == *want, "{sql}: the bytes differ");
    }
}

}
