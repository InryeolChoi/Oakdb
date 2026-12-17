//! A SELECT's rows encoded straight into the response's bytes, in 16 KiB
//! chunks (issue #109, design 0036 Q1 D, Q2 C): the bytes are the ones
//! `Response::encode` and `write_frame` give for the same rows, for any
//! table; a result past the frame limit fails with the same message, and
//! the encoder stops taking rows the moment it passes the limit (N3).

use std::ops::ControlFlow;

use oakdb::fs::sim::SimFs;
use oakdb::Db;
use oakdb_server::protocol::{
    write_encoded, write_frame, Response, RowsEncoder, CHUNK_LEN, MAX_FRAME_LEN,
};
use oakdb_sql::{execute, Row, RowSink, Session, Value};
use proptest::prelude::*;

/// The bytes the server sent before this ticket: the rows collected, then
/// encoded, then written with the frame's header. `Err` is the message
/// of the `0x44` that came instead.
fn old_bytes(columns: &[String], rows: &[Vec<Value>]) -> Result<Vec<u8>, String> {
    let response = Response::Rows {
        columns: columns.to_vec(),
        rows: rows.to_vec(),
    };
    let frame = response.encode().map_err(|e| e.message)?;
    let mut out = Vec::new();
    write_frame(&mut out, &frame).unwrap();
    Ok(out)
}

/// The same rows through the direct path.
fn new_bytes(columns: &[String], rows: &[Vec<Value>]) -> Result<Vec<u8>, String> {
    let mut encoder = RowsEncoder::new();
    encoder.columns(columns);
    let every: Vec<usize> = (0..columns.len()).collect();
    for row in rows {
        if encoder.row(Row::new(row, &every)).is_break() {
            break;
        }
    }
    let encoded = encoder.finish().map_err(|e| e.message)?;
    for part in encoded.parts() {
        assert!(part.len() <= CHUNK_LEN, "a part of {} bytes", part.len());
    }
    let mut out = Vec::new();
    write_encoded(&mut out, &encoded).unwrap();
    assert_eq!(out.len(), encoded.len());
    Ok(out)
}

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<i64>().prop_map(Value::Integer),
        ".{0,40}".prop_map(Value::Text),
        // Some values longer than a chunk, so one value spans several.
        prop::collection::vec(any::<u8>(), 0..40_000).prop_map(Value::Blob),
    ]
}

fn table() -> impl Strategy<Value = (Vec<String>, Vec<Vec<Value>>)> {
    prop::collection::vec("[a-z]{0,12}", 1..5).prop_flat_map(|columns| {
        let width = columns.len();
        let rows = prop::collection::vec(prop::collection::vec(value(), width), 0..40);
        (Just(columns), rows)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn the_direct_bytes_are_the_old_bytes((columns, rows) in table()) {
        prop_assert_eq!(new_bytes(&columns, &rows), old_bytes(&columns, &rows));
    }
}

/// Over the limit, the same `0x44` message, and no row is taken after the
/// one that passed it.
#[test]
fn past_the_limit_the_same_error_and_the_encoder_stops_at_once() {
    let columns = vec!["b".to_string()];
    let blob = Value::Blob(vec![7; 1024 * 1024]);
    let rows: Vec<Vec<Value>> = (0..40).map(|_| vec![blob.clone()]).collect();
    let old = old_bytes(&columns, &rows).unwrap_err();
    assert_eq!(new_bytes(&columns, &rows).unwrap_err(), old);

    let mut encoder = RowsEncoder::new();
    encoder.columns(&columns);
    let mut taken = 0;
    for row in &rows {
        taken += 1;
        if encoder.row(Row::new(row, &[0])).is_break() {
            break;
        }
    }
    // 16 rows of a bit over 1 MiB pass 16 MiB.
    assert_eq!(taken, 16, "took rows past the limit");
    assert!(
        encoder.held() < CHUNK_LEN,
        "{} bytes still held after the limit passed",
        encoder.held()
    );
    assert!(encoder.row(Row::new(&rows[0], &[0])) == ControlFlow::Break(()));
    assert_eq!(encoder.finish().unwrap_err().message, old);
}

/// A result exactly at the limit is sent; one byte more is not.
#[test]
fn the_limit_is_where_it_was() {
    let columns = vec!["b".to_string()];
    // Payload: 2 + (2 + 1) + 4 for the head, 1 + 4 + n for the blob; the
    // frame's length is the payload and its command byte.
    let fits = MAX_FRAME_LEN as usize - 1 - (2 + 3 + 4) - 5;
    for n in [fits - 1, fits, fits + 1] {
        let rows = vec![vec![Value::Blob(vec![1; n])]];
        assert_eq!(
            new_bytes(&columns, &rows),
            old_bytes(&columns, &rows),
            "{n}"
        );
    }
    assert!(new_bytes(&columns, &[vec![Value::Blob(vec![1; fits])]]).is_ok());
    assert!(new_bytes(&columns, &[vec![Value::Blob(vec![1; fits + 1])]]).is_err());
}

/// What a column of a random table holds.
#[derive(Debug, Clone, Copy)]
enum Kind {
    Integer,
    Text,
    Blob,
}

fn literal(kind: Kind, seed: u64, null: bool) -> String {
    if null {
        return "NULL".into();
    }
    match kind {
        Kind::Integer => format!("{}", (seed as i64).wrapping_mul(2_654_435_761)),
        Kind::Text => format!("'t{}{}'", seed, "é".repeat((seed % 5) as usize)),
        Kind::Blob => {
            let bytes: String = (0..seed % 9)
                .map(|i| format!("{:02x}", (seed + i) % 256))
                .collect();
            format!("X'{bytes}'")
        }
    }
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![Just(Kind::Integer), Just(Kind::Text), Just(Kind::Blob)]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// A random table in a database, read through a session: the direct
    /// path and the old one send the same bytes.
    #[test]
    fn a_random_table_reads_the_same_both_ways(
        kinds in prop::collection::vec(kind(), 0..4),
        rows in 0usize..60,
        nulls in any::<u64>(),
        low in -5i64..70,
    ) {
        let db = Db::open_with(SimFs::new(), "/db").unwrap();
        let mut create = vec!["id INTEGER PRIMARY KEY".to_string()];
        for (i, k) in kinds.iter().enumerate() {
            create.push(format!("c{i} {}", match k {
                Kind::Integer => "INTEGER",
                Kind::Text => "TEXT",
                Kind::Blob => "BLOB",
            }));
        }
        execute(&db, &format!("CREATE TABLE t ({})", create.join(", "))).unwrap();
        for id in 0..rows {
            let mut values = vec![id.to_string()];
            for (i, k) in kinds.iter().enumerate() {
                let null = (nulls >> ((id + i) % 64)) & 1 == 1;
                values.push(literal(*k, (id * 31 + i) as u64, null));
            }
            execute(&db, &format!("INSERT INTO t VALUES ({})", values.join(", "))).unwrap();
        }
        let mut session = Session::new(&db);
        for sql in [
            "SELECT * FROM t".to_string(),
            format!("SELECT id FROM t WHERE id >= {low}"),
            format!("SELECT * FROM t WHERE id = {low}"),
        ] {
            let Ok(oakdb_sql::Output::Rows { columns, rows }) = execute(&db, &sql) else {
                panic!("{sql}");
            };
            let old = old_bytes(&columns, &rows).unwrap();
            let mut encoder = RowsEncoder::new();
            let prepared = session.prepare(&sql).unwrap();
            session.start_prepared_into(prepared, &mut encoder).wait().unwrap();
            let mut new = Vec::new();
            write_encoded(&mut new, &encoder.finish().unwrap()).unwrap();
            prop_assert_eq!(new, old, "{}", sql);
        }
    }
}

/// A socket takes as much of a write as it has room for, often less than
/// asked and across the slices' edges (review S1 of PR #113). A writer
/// that takes at most `step` bytes a call, from however many slices, must
/// still get every byte, in order.
struct Trickle {
    out: Vec<u8>,
    step: usize,
}

impl std::io::Write for Trickle {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.step);
        self.out.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        let mut n = 0;
        for buf in bufs {
            let take = buf.len().min(self.step - n);
            self.out.extend_from_slice(&buf[..take]);
            n += take;
            if n == self.step {
                break;
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn short_writes_across_the_chunks_edges_send_every_byte() {
    let columns = vec!["id".to_string(), "v".to_string()];
    let rows: Vec<Vec<Value>> = (0..300)
        .map(|i| vec![Value::Integer(i), Value::Blob(vec![i as u8; 997])])
        .collect();
    let want = old_bytes(&columns, &rows).unwrap();
    let mut encoder = RowsEncoder::new();
    encoder.columns(&columns);
    for row in &rows {
        let _ = encoder.row(Row::new(row, &[0, 1]));
    }
    let encoded = encoder.finish().unwrap();
    assert!(encoded.parts().count() > 2, "the rows span several chunks");
    for step in [1, 7, CHUNK_LEN - 1, CHUNK_LEN + 3] {
        let mut w = Trickle {
            out: Vec::new(),
            step,
        };
        write_encoded(&mut w, &encoded).unwrap();
        assert!(w.out == want, "step {step}: the bytes differ");
    }
}
