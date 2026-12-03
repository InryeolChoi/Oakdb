//! SQLite behind Oakdb's protocol (issue #39, design 0029 Q9 K2): the same
//! front of house, a connection a thread speaking the same frames, with
//! SQLite's kitchen behind it. Not SQLite's own server (it has none) but
//! what someone wrapping SQLite in a server would build, as rqlite and
//! sqld do.
//!
//! SQLite is set up as durable as Oakdb (design 0026 Q6: WAL,
//! `synchronous=FULL`, `fullfsync=ON`) in one of ticket 18's two ways:
//! a SQLite connection to each network connection with a busy timeout
//! (S1), or one SQLite connection all take turns at under a mutex (S2).

use std::io::{self, BufReader, BufWriter, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use oakdb_server::protocol::{code, read_frame, write_frame, Request, Response, VERSION};
use oakdb_sql::Value;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode};

use crate::net::preload_statements;

/// How the server holds SQLite (design 0026 Q6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    /// A SQLite connection to each network connection, opened on its
    /// thread, with a busy timeout.
    S1,
    /// One SQLite connection under a mutex. A transaction keeps the mutex
    /// from `BEGIN` to its end.
    S2,
}

impl Setup {
    /// The name the binary takes and prints.
    pub fn name(self) -> &'static str {
        match self {
            Setup::S1 => "s1",
            Setup::S2 => "s2",
        }
    }
}

/// A SQLite server bound to a port, not yet serving.
pub struct SqliteServer {
    listener: TcpListener,
    file: PathBuf,
    shared: Option<Arc<Mutex<Connection>>>,
}

/// Each connection thread's stack: the Oakdb server's (design 0029 Q16).
const STACK: usize = 256 * 1024;

impl SqliteServer {
    /// Makes the database at `file` with `preload` rows and `hot`
    /// counters, the same as Oakdb's (design 0029 Q3), and binds to a free
    /// port on the loopback.
    pub fn bind(file: &Path, setup: Setup, preload: usize, hot: usize) -> io::Result<Self> {
        Self::bind_port(file, setup, preload, hot, 0)
    }

    /// [`SqliteServer::bind`] on `port`.
    pub fn bind_port(
        file: &Path,
        setup: Setup,
        preload: usize,
        hot: usize,
        port: u16,
    ) -> io::Result<Self> {
        let conn = crate::connect(file, true);
        conn.execute_batch("BEGIN").map_err(io::Error::other)?;
        for sql in preload_statements(preload, hot) {
            conn.execute_batch(&sql).map_err(io::Error::other)?;
        }
        conn.execute_batch("COMMIT").map_err(io::Error::other)?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(io::Error::other)?;
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        Ok(SqliteServer {
            listener,
            file: file.to_owned(),
            shared: (setup == Setup::S2).then(|| Arc::new(Mutex::new(conn))),
        })
    }

    /// Where the server listens.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("a bound listener has an address")
    }

    /// Serves connections, each on a thread of its own, until the process
    /// ends.
    pub fn run(self) {
        for stream in self.listener.incoming() {
            let Ok(stream) = stream else { continue };
            let held = match &self.shared {
                Some(shared) => Held::Shared(Arc::clone(shared)),
                None => Held::Own(self.file.clone()),
            };
            let _ = thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || serve(stream, held));
        }
    }
}

/// How a connection thread reaches SQLite.
enum Held {
    /// S1: the file, to open a connection on the thread (so no SQLite
    /// connection crosses threads).
    Own(PathBuf),
    /// S2: the one connection.
    Shared(Arc<Mutex<Connection>>),
}

/// One client: HELLO, then statements until it closes.
fn serve(stream: TcpStream, held: Held) {
    let _ = stream.set_nodelay(true);
    let Ok(write_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut writer = BufWriter::new(write_half);
    let mut send = |r: Response| -> io::Result<()> {
        let frame = r.encode().map_err(|e| io::Error::other(format!("{e:?}")))?;
        write_frame(&mut writer, &frame)?;
        writer.flush()
    };
    match read_frame(&mut reader).ok().flatten().map(Request::decode) {
        Some(Ok(Request::Hello { .. })) => {
            if send(Response::Ready { version: VERSION }).is_err() {
                return;
            }
        }
        _ => {
            let _ = send(error(code::HANDSHAKE, "the first frame must be HELLO"));
            return;
        }
    }
    let own = match &held {
        Held::Own(file) => Some(crate::connect(file, true)),
        Held::Shared(_) => None,
    };
    // S2: the shared connection, kept locked while a transaction is open.
    let mut locked: Option<MutexGuard<'_, Connection>> = None;
    loop {
        let sql = match read_frame(&mut reader).map(|f| f.map(Request::decode)) {
            Ok(None) => return,
            Ok(Some(Ok(Request::Query(sql)))) => sql,
            _ => {
                let _ = send(error(code::MALFORMED, "a frame this server cannot read"));
                return;
            }
        };
        let response = match (&own, &held) {
            (Some(conn), _) => run(conn, &sql),
            (None, Held::Shared(shared)) => {
                let guard = match locked.take() {
                    Some(guard) => guard,
                    None => shared.lock().unwrap_or_else(PoisonError::into_inner),
                };
                let response = run(&guard, &sql);
                if !guard.is_autocommit() {
                    locked = Some(guard);
                }
                response
            }
            (None, Held::Own(_)) => unreachable!("S1 opens its own connection"),
        };
        if send(response).is_err() {
            return;
        }
    }
}

fn error(code: u8, message: &str) -> Response {
    Response::Error {
        code,
        message: message.to_owned(),
    }
}

/// SQLite's plain `BEGIN` is deferred: a transaction that read and then
/// writes after another connection committed fails at once with
/// `SQLITE_BUSY_SNAPSHOT`, without waiting. `BEGIN IMMEDIATE` takes the
/// write lock first, as ticket 18's S1 did (design 0029 G1). Any other
/// statement is run as it came.
pub fn rewrite(sql: &str) -> &str {
    let words: Vec<String> = sql
        .trim()
        .trim_end_matches(';')
        .split_whitespace()
        .map(str::to_ascii_uppercase)
        .collect();
    match words.as_slice() {
        [b] if b == "BEGIN" => "BEGIN IMMEDIATE",
        [b, t] if b == "BEGIN" && t == "TRANSACTION" => "BEGIN IMMEDIATE",
        _ => sql,
    }
}

/// The protocol code of a SQLite error: busy is a conflict (0x20), so
/// clients start over as they do on Oakdb's; a primary key taken is 0x08;
/// anything else is a statement error.
pub fn error_code(e: &rusqlite::Error) -> u8 {
    match e {
        rusqlite::Error::SqliteFailure(f, _) => match f.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => code::CONFLICT,
            ErrorCode::ConstraintViolation
                if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
                    || f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
            {
                code::DUPLICATE_KEY
            }
            _ => code::OTHER_STATEMENT,
        },
        _ => code::OTHER_STATEMENT,
    }
}

/// Runs one statement and turns what it gave into a response.
fn run(conn: &Connection, sql: &str) -> Response {
    match statement(conn, rewrite(sql)) {
        Ok(response) => response,
        Err(e) => error(error_code(&e), &e.to_string()),
    }
}

fn statement(conn: &Connection, sql: &str) -> rusqlite::Result<Response> {
    // Parsed every time, as Oakdb parses every statement.
    let mut stmt = conn.prepare(sql)?;
    if stmt.column_count() > 0 {
        let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let width = columns.len();
        let mut rows = Vec::new();
        let mut found = stmt.query([])?;
        while let Some(row) = found.next()? {
            let mut values = Vec::with_capacity(width);
            for i in 0..width {
                values.push(match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => Value::Integer(n),
                    ValueRef::Real(x) => Value::Text(x.to_string()),
                    ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
                    ValueRef::Blob(b) => Value::Blob(b.to_vec()),
                });
            }
            rows.push(values);
        }
        return Ok(Response::Rows { columns, rows });
    }
    stmt.execute([])?;
    let first = sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    Ok(match first.as_str() {
        "INSERT" | "UPDATE" | "DELETE" => Response::Affected(conn.changes()),
        _ => Response::Done,
    })
}
