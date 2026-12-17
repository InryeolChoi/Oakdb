//! The wire protocol (design 0020, sections 2 to 4; docs/protocol.md).
//!
//! Every message is a frame: a 4-byte big-endian length, then a command
//! byte, then the command's data. The length counts the command byte and
//! the data, not itself, and is at most [`MAX_FRAME_LEN`]. A client opens
//! with `HELLO`, the server answers `READY`, and from then on each `QUERY`
//! gets exactly one response, in order.
//!
//! Nothing here trusts the bytes it reads: a frame that claims more than
//! the limit is refused before its body is read, and every decoder checks
//! each length against what is left, so no input makes it panic.

use std::fmt;
use std::io::{self, IoSlice, Read, Write};
use std::ops::ControlFlow;

use oakdb_sql::{Output, Row, RowSink, SqlError, TransactionError, Value};

/// What a `HELLO` starts with, so the server can tell an Oakdb client from
/// anything else that knocks.
pub const MAGIC: [u8; 5] = *b"OAKDB";

/// The protocol version this build speaks.
pub const VERSION: u16 = 1;

/// Largest length a frame may give: its command byte and data together.
pub const MAX_FRAME_LEN: u32 = 16 * 1024 * 1024;

/// Command bytes. Responses have the top bit set.
pub mod command {
    /// Client opens: magic and version.
    pub const HELLO: u8 = 0x01;
    /// Client sends one SQL statement, as UTF-8.
    pub const QUERY: u8 = 0x02;
    /// Server accepts the HELLO: its version.
    pub const READY: u8 = 0x81;
    /// Rows a SELECT found.
    pub const ROWS: u8 = 0x82;
    /// How many rows a statement changed.
    pub const AFFECTED: u8 = 0x83;
    /// The statement ran and has nothing to show.
    pub const DONE: u8 = 0x84;
    /// Something failed: an error code and a message.
    pub const ERROR: u8 = 0x85;
}

/// Error codes of an `ERROR` frame (design 0020, section 4). `0x01–0x1F`:
/// the statement is wrong; `0x20–0x3F`: the engine refused or stopped;
/// `0x40–0x5F`: the conversation broke. [`super::closes`] says after which
/// the server closes the connection.
pub mod code {
    /// The statement could not be read.
    pub const SYNTAX: u8 = 0x01;
    /// SQL that Oakdb does not support.
    pub const UNSUPPORTED: u8 = 0x02;
    /// No such table.
    pub const NO_SUCH_TABLE: u8 = 0x03;
    /// No such column.
    pub const NO_SUCH_COLUMN: u8 = 0x04;
    /// The table already exists.
    pub const TABLE_EXISTS: u8 = 0x05;
    /// A column is named twice.
    pub const DUPLICATE_COLUMN: u8 = 0x06;
    /// A row holds the wrong number of values.
    pub const VALUE_COUNT: u8 = 0x07;
    /// A row with this primary key exists.
    pub const DUPLICATE_KEY: u8 = 0x08;
    /// A type error: a value or an expression is not of the type its place
    /// needs (design 0027 E8: both `TypeMismatch` and `Type`).
    pub const TYPE_MISMATCH: u8 = 0x09;
    /// What the SQL layer stored cannot be read back.
    pub const SQL_CORRUPT: u8 = 0x0a;
    /// BEGIN inside a transaction, or COMMIT or ROLLBACK outside one
    /// (issue #37, design 0025 Q2). The open transaction, if any, stays as
    /// it was; the message says which.
    pub const TRANSACTION_STATE: u8 = 0x0b;
    /// A value out of range: integer overflow, division by zero, or an
    /// integer literal that does not fit in 64 bits (design 0027 E4).
    pub const ARITHMETIC: u8 = 0x0c;
    /// A NULL in a column that cannot hold one, the primary key (design
    /// 0027 E3).
    pub const NULL_KEY: u8 = 0x0d;
    /// A statement error of a kind this build has no code for.
    pub const OTHER_STATEMENT: u8 = 0x1f;
    /// Another transaction committed a write to the same key first. Running
    /// it again may work: the statement alone if it ran on its own, the
    /// whole transaction from BEGIN if this was its COMMIT (design 0025
    /// Q4).
    pub const CONFLICT: u8 = 0x20;
    /// A key is too long.
    pub const KEY_TOO_LARGE: u8 = 0x21;
    /// A value is too long.
    pub const VALUE_TOO_LARGE: u8 = 0x22;
    /// The data file is damaged.
    pub const CORRUPT: u8 = 0x23;
    /// The file system failed.
    pub const IO: u8 = 0x24;
    /// The disk failed during this commit: it may or may not be saved. The
    /// engine stopped.
    pub const OUTCOME_UNKNOWN: u8 = 0x25;
    /// The engine stopped after a disk failure; restart the server.
    pub const STOPPED: u8 = 0x26;
    /// An engine error of a kind this build has no code for.
    pub const OTHER_ENGINE: u8 = 0x3f;
    /// A frame of length zero, an unknown command, or data of the wrong
    /// shape.
    pub const MALFORMED: u8 = 0x40;
    /// A frame longer than [`super::MAX_FRAME_LEN`].
    pub const FRAME_TOO_LARGE: u8 = 0x41;
    /// The first frame is not a HELLO of this magic and version.
    pub const HANDSHAKE: u8 = 0x42;
    /// The SQL is not UTF-8.
    pub const NOT_UTF8: u8 = 0x43;
    /// The result does not fit in one frame.
    pub const RESULT_TOO_LARGE: u8 = 0x44;
    /// The server has as many connections as it takes.
    pub const TOO_MANY_CONNECTIONS: u8 = 0x45;
    /// The client's address is not on the server's allowlist.
    pub const NOT_ALLOWED: u8 = 0x46;
    /// The connection sat in a transaction, waiting for the next
    /// statement, longer than the server's idle limit; the transaction was
    /// rolled back (design 0025 Q5).
    pub const IDLE_IN_TRANSACTION: u8 = 0x47;
    /// The connection sat idle outside a transaction longer than the
    /// server's limit for that, which is off unless the server sets one.
    pub const IDLE: u8 = 0x48;
    /// The server is shutting down (design 0028 Q6). It may come without a
    /// request. A request it answers was not run, and no transaction is
    /// left open: it was rolled back, or the answer before ended it.
    pub const SHUTTING_DOWN: u8 = 0x49;
    /// The server failed in a way it should not.
    pub const INTERNAL: u8 = 0x7f;
}

/// One message: a command byte and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// One of [`command`].
    pub command: u8,
    /// The data after the command byte.
    pub payload: Vec<u8>,
}

/// Why a frame could not be read off a stream.
#[derive(Debug)]
pub enum FrameError {
    /// Reading failed.
    Io(io::Error),
    /// The stream ended inside a frame.
    Truncated,
    /// The length is zero, so there is not even a command byte.
    Empty,
    /// The length is over [`MAX_FRAME_LEN`]. The body was not read.
    TooLarge(u32),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "reading a frame failed: {e}"),
            FrameError::Truncated => f.write_str("the stream ended inside a frame"),
            FrameError::Empty => f.write_str("a frame of length 0 has no command"),
            FrameError::TooLarge(len) => write!(
                f,
                "a frame of length {len} is over the {MAX_FRAME_LEN} byte limit"
            ),
        }
    }
}

/// Why a frame's data is not the message its command says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// No message has this command byte.
    UnknownCommand(u8),
    /// The data does not have the shape of the command. Says what is
    /// wrong.
    Malformed(&'static str),
    /// A HELLO that does not start with [`MAGIC`].
    BadMagic,
    /// A QUERY whose SQL is not UTF-8.
    NotUtf8,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::UnknownCommand(c) => write!(f, "unknown command 0x{c:02x}"),
            DecodeError::Malformed(what) => write!(f, "malformed frame: {what}"),
            DecodeError::BadMagic => f.write_str("HELLO does not start with OAKDB"),
            DecodeError::NotUtf8 => f.write_str("the SQL is not UTF-8"),
        }
    }
}

/// What a client sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// The first frame of every connection.
    Hello {
        /// The protocol version the client speaks.
        version: u16,
    },
    /// One SQL statement.
    Query(String),
}

/// What the server sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// The HELLO is accepted.
    Ready {
        /// The protocol version the server speaks.
        version: u16,
    },
    /// The rows a SELECT found.
    Rows {
        /// Names of the columns.
        columns: Vec<String>,
        /// The rows, each with one value per column.
        rows: Vec<Vec<Value>>,
    },
    /// How many rows the statement changed.
    Affected(u64),
    /// The statement ran and has nothing to show.
    Done,
    /// Something failed.
    Error {
        /// One of [`code`].
        code: u8,
        /// What failed, for people.
        message: String,
    },
}

/// Reads one frame. `Ok(None)` means the stream ended cleanly, between
/// frames.
pub fn read_frame(r: &mut impl Read) -> Result<Option<Frame>, FrameError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    let want = data_len(header)?;
    let mut command = [0u8; 1];
    r.read_exact(&mut command).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => FrameError::Truncated,
        _ => FrameError::Io(e),
    })?;
    // The length is only a claim: memory grows with the bytes that really
    // arrive, so connections that each claim 16 MiB and send nothing hold
    // a few KiB each, not 16 MiB (review S2).
    let mut payload = Vec::with_capacity(want.min(FIRST_READ));
    r.take(want as u64)
        .read_to_end(&mut payload)
        .map_err(FrameError::Io)?;
    if payload.len() < want {
        return Err(FrameError::Truncated);
    }
    Ok(Some(Frame {
        command: command[0],
        payload,
    }))
}

/// How many bytes of data follow the command byte of a frame whose
/// length field is `header`, or why the frame is refused: the rule every
/// frame reader keeps, blocking or async (issue #66, design 0030 Q6).
pub fn data_len(header: [u8; 4]) -> Result<usize, FrameError> {
    let len = u32::from_be_bytes(header);
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(len));
    }
    Ok(len as usize - 1)
}

/// Room a frame's data gets before any of it arrives. Past this the
/// buffer grows as bytes come.
pub const FIRST_READ: usize = 64 * 1024;

/// Writes one frame in a single write, so it leaves in as few packets as
/// it can. Fails without writing if the frame is over the limit.
pub fn write_frame(w: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let len = frame_len(frame).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a frame of {} bytes is over the limit", frame.payload.len()),
        )
    })?;
    let mut bytes = Vec::with_capacity(5 + frame.payload.len());
    bytes.extend_from_slice(&len.to_be_bytes());
    bytes.push(frame.command);
    bytes.extend_from_slice(&frame.payload);
    w.write_all(&bytes)?;
    w.flush()
}

/// The largest piece an [`EncodedFrame`] holds a SELECT's rows in: small
/// enough that the allocator serves it from blocks it reuses, well under
/// the 32 KiB from which macOS keeps freed blocks resident (experiment
/// 0025, finding E; design 0036 Q2 C).
pub const CHUNK_LEN: usize = 16 * 1024;

/// A frame ready to send: its header and its data in parts, sent with
/// vectored writes so the parts are never copied into one block (design
/// 0036 Q2 C). [`EncodedFrame::len`] is the frame's whole length on the
/// wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    header: [u8; 5],
    parts: Vec<Vec<u8>>,
}

impl EncodedFrame {
    /// The frame `frame`, its data one part, not copied. Fails if it is
    /// over the limit.
    pub fn from_frame(frame: Frame) -> Result<Self, EncodeError> {
        let len = frame_len(&frame).ok_or_else(|| EncodeError::too_large(frame.payload.len()))?;
        Ok(EncodedFrame {
            header: header(len, frame.command),
            parts: vec![frame.payload],
        })
    }

    /// The frame's data, in the parts it is held in.
    pub fn parts(&self) -> impl Iterator<Item = &[u8]> {
        self.parts.iter().map(Vec::as_slice)
    }

    /// The header and the parts, in the order they are sent.
    pub fn slices(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(&self.header[..]).chain(self.parts())
    }

    /// The bytes on the wire: header and data.
    pub fn len(&self) -> usize {
        self.slices().map(<[u8]>::len).sum()
    }

    /// Never: a frame has at least its header.
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// A frame's header: its length field and command byte.
fn header(len: u32, command: u8) -> [u8; 5] {
    let l = len.to_be_bytes();
    [l[0], l[1], l[2], l[3], command]
}

/// How many slices one vectored write is given at most: far under any
/// system's `IOV_MAX`, and enough that a 16 MiB frame takes few writes.
pub const SLICES_PER_WRITE: usize = 64;

/// Writes `frame` with vectored writes, each up to [`SLICES_PER_WRITE`]
/// slices, until all of it is written, then flushes: for any writer, a
/// buffer or a client's socket. The servers write the same slices with
/// the write limit's progress clock instead (design 0035).
pub fn write_encoded(w: &mut impl Write, frame: &EncodedFrame) -> io::Result<()> {
    let mut sent = Sending::new(frame);
    while let Some(slices) = sent.next_slices() {
        let n = match w.write_vectored(&slices) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        sent.advance(n);
    }
    w.flush()
}

/// How far an [`EncodedFrame`] is written: which slice, and how far into
/// it. Both servers write through it, so they send the same bytes.
pub struct Sending<'a> {
    slices: Vec<&'a [u8]>,
    at: usize,
    into: usize,
}

impl<'a> Sending<'a> {
    /// Nothing of `frame` written yet.
    pub fn new(frame: &'a EncodedFrame) -> Self {
        Sending {
            // Sized once: grown by doubling, the list of a frame near the
            // limit (about 1 024 slices) became a block of 32 KiB (review
            // S2 of PR #113).
            slices: {
                let mut slices = Vec::with_capacity(frame.slices().count());
                slices.extend(frame.slices().filter(|s| !s.is_empty()));
                slices
            },
            at: 0,
            into: 0,
        }
    }

    /// The next slices to write, at most [`SLICES_PER_WRITE`], or `None`
    /// once all is written.
    pub fn next_slices(&self) -> Option<Vec<IoSlice<'a>>> {
        if self.at >= self.slices.len() {
            return None;
        }
        let end = (self.at + SLICES_PER_WRITE).min(self.slices.len());
        let mut out = Vec::with_capacity(end - self.at);
        out.push(IoSlice::new(&self.slices[self.at][self.into..]));
        out.extend(
            self.slices[self.at + 1..end]
                .iter()
                .map(|s| IoSlice::new(s)),
        );
        Some(out)
    }

    /// Counts `n` more bytes written.
    pub fn advance(&mut self, mut n: usize) {
        while n > 0 {
            let left = self.slices[self.at].len() - self.into;
            if n < left {
                self.into += n;
                return;
            }
            n -= left;
            self.at += 1;
            self.into = 0;
        }
    }
}

/// Encodes a SELECT's answer as its rows are read, into a `ROWS` frame
/// whose bytes are the ones [`Response::encode`] gives for the same rows
/// (issue #109, design 0036 Q1 D, Q2 C). The rows go into
/// [`CHUNK_LEN`]-byte chunks, which never grow or move, so no row is held
/// as a [`Value`] past its turn and no block larger than a chunk is taken
/// (one with many long column names aside).
///
/// The moment the data passes the frame limit it lets go of everything
/// it wrote and stops the scan, instead of building the whole result
/// first (12-17 design sweep, N3): [`RowsEncoder::finish`] then gives the
/// error, whose message is the one `encode` gives.
#[derive(Debug, Default)]
pub struct RowsEncoder {
    /// The column count, the names, and room for the row count.
    head: Vec<u8>,
    /// The rows' values.
    chunks: Vec<Vec<u8>>,
    /// Bytes of data so far: the head and the chunks.
    len: usize,
    rows: u64,
    /// Whether the columns came: the statement was a SELECT.
    started: bool,
    failed: Option<EncodeError>,
}

impl RowsEncoder {
    /// An encoder that has been given nothing.
    pub fn new() -> Self {
        RowsEncoder::default()
    }

    /// Whether a SELECT gave it its columns.
    pub fn started(&self) -> bool {
        self.started
    }

    /// Bytes it holds now, for tests that check it lets go.
    pub fn held(&self) -> usize {
        self.head.capacity() + self.chunks.iter().map(Vec::capacity).sum::<usize>()
    }

    /// The frame, or why it cannot be sent.
    pub fn finish(mut self) -> Result<EncodedFrame, EncodeError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let rows = u32::try_from(self.rows).map_err(|_| EncodeError {
            message: format!("the row count {} does not fit its length field", self.rows),
        })?;
        let len = u32::try_from(self.len + 1)
            .ok()
            .filter(|len| *len <= MAX_FRAME_LEN)
            .ok_or_else(|| EncodeError::too_large(self.len))?;
        let at = self.head.len() - 4;
        self.head[at..].copy_from_slice(&rows.to_be_bytes());
        let mut parts = Vec::with_capacity(self.chunks.len() + 1);
        parts.push(self.head);
        parts.append(&mut self.chunks);
        Ok(EncodedFrame {
            header: header(len, command::ROWS),
            parts,
        })
    }

    /// Fails with `e`, letting go of what was written.
    fn fail(&mut self, e: EncodeError) -> ControlFlow<()> {
        self.head = Vec::new();
        self.chunks = Vec::new();
        self.failed = Some(e);
        ControlFlow::Break(())
    }

    /// Appends `bytes` to the chunks, starting a new one when the last is
    /// full.
    fn put(&mut self, mut bytes: &[u8]) {
        self.len += bytes.len();
        while !bytes.is_empty() {
            let chunk = match self.chunks.last_mut() {
                Some(chunk) if chunk.len() < CHUNK_LEN => chunk,
                _ => {
                    if self.chunks.is_empty() {
                        // Room for every chunk a frame can have, so the
                        // list never grows into a big block either.
                        self.chunks
                            .reserve_exact(MAX_FRAME_LEN as usize / CHUNK_LEN + 1);
                    }
                    self.chunks.push(Vec::with_capacity(CHUNK_LEN));
                    self.chunks.last_mut().expect("just pushed")
                }
            };
            let n = bytes.len().min(CHUNK_LEN - chunk.len());
            chunk.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
    }

    fn put_value(&mut self, value: &Value) -> Result<(), EncodeError> {
        match value {
            Value::Null => self.put(&[NULL]),
            Value::Integer(i) => {
                self.put(&[INTEGER]);
                self.put(&i.to_be_bytes());
            }
            Value::Text(s) => {
                self.put(&[TEXT]);
                self.put(&len32(s.len(), "text length")?);
                self.put(s.as_bytes());
            }
            Value::Blob(b) => {
                self.put(&[BLOB]);
                self.put(&len32(b.len(), "blob length")?);
                self.put(b);
            }
        }
        Ok(())
    }
}

impl RowSink for RowsEncoder {
    fn columns(&mut self, names: &[String]) {
        self.started = true;
        let mut head = Vec::new();
        let written = put_len::<u16>(&mut head, names.len(), "column count").and_then(|()| {
            for name in names {
                put_len::<u16>(&mut head, name.len(), "column name")?;
                head.extend_from_slice(name.as_bytes());
            }
            Ok(())
        });
        if let Err(e) = written {
            let _ = self.fail(e);
            return;
        }
        // The row count, known at the end.
        head.extend_from_slice(&[0; 4]);
        self.len = head.len();
        self.head = head;
    }

    fn row(&mut self, row: Row<'_>) -> ControlFlow<()> {
        if self.failed.is_some() {
            return ControlFlow::Break(());
        }
        for value in row.values() {
            if let Err(e) = self.put_value(value) {
                return self.fail(e);
            }
        }
        self.rows += 1;
        // Where `Response::encode` looks, so the message is the same.
        if self.len >= MAX_FRAME_LEN as usize {
            let e = EncodeError::too_large(self.len);
            return self.fail(e);
        }
        ControlFlow::Continue(())
    }
}

/// `len` as a big-endian u32, or why it does not fit: the message
/// [`put_len`] gives.
fn len32(len: usize, what: &'static str) -> Result<[u8; 4], EncodeError> {
    u32::try_from(len)
        .map(u32::to_be_bytes)
        .map_err(|_| EncodeError {
            message: format!("the {what} {len} does not fit its length field"),
        })
}

/// The length field of `frame`, or `None` if it is over the limit.
pub fn frame_len(frame: &Frame) -> Option<u32> {
    u32::try_from(frame.payload.len() + 1)
        .ok()
        .filter(|len| *len <= MAX_FRAME_LEN)
}

/// The code an `ERROR` frame carries for `e`.
pub fn error_code(e: &SqlError) -> u8 {
    match e {
        SqlError::Syntax { .. } => code::SYNTAX,
        SqlError::Unsupported(_) => code::UNSUPPORTED,
        SqlError::NoSuchTable(_) => code::NO_SUCH_TABLE,
        SqlError::NoSuchColumn { .. } => code::NO_SUCH_COLUMN,
        SqlError::TableExists(_) => code::TABLE_EXISTS,
        SqlError::DuplicateColumn(_) => code::DUPLICATE_COLUMN,
        SqlError::ValueCount { .. } => code::VALUE_COUNT,
        SqlError::DuplicateKey { .. } => code::DUPLICATE_KEY,
        SqlError::TypeMismatch { .. } | SqlError::Type(_) => code::TYPE_MISMATCH,
        SqlError::Arithmetic(_) => code::ARITHMETIC,
        SqlError::NullKey { .. } => code::NULL_KEY,
        SqlError::Corrupt(_) => code::SQL_CORRUPT,
        SqlError::TransactionConflict(_) => code::CONFLICT,
        SqlError::Transaction(TransactionError::AlreadyBegun | TransactionError::NotBegun) => {
            code::TRANSACTION_STATE
        }
        SqlError::Engine(e) => match e {
            oakdb::Error::Conflict { .. } => code::CONFLICT,
            oakdb::Error::KeyTooLarge { .. } => code::KEY_TOO_LARGE,
            oakdb::Error::ValueTooLarge { .. } => code::VALUE_TOO_LARGE,
            oakdb::Error::Corrupt(_) => code::CORRUPT,
            oakdb::Error::Io(_) => code::IO,
            oakdb::Error::OutcomeUnknown(_) => code::OUTCOME_UNKNOWN,
            oakdb::Error::Stopped(_) => code::STOPPED,
            _ => code::OTHER_ENGINE,
        },
        _ => code::OTHER_STATEMENT,
    }
}

impl Request {
    /// The frame that carries this request.
    pub fn encode(&self) -> Frame {
        match self {
            Request::Hello { version } => {
                let mut payload = MAGIC.to_vec();
                payload.extend_from_slice(&version.to_be_bytes());
                Frame {
                    command: command::HELLO,
                    payload,
                }
            }
            Request::Query(sql) => Frame {
                command: command::QUERY,
                payload: sql.as_bytes().to_vec(),
            },
        }
    }

    /// The request `frame` carries. Takes the frame, so a 16 MiB query is
    /// not copied (review S9).
    pub fn decode(frame: Frame) -> Result<Request, DecodeError> {
        match frame.command {
            command::HELLO => {
                let mut r = Reader::new(&frame.payload);
                if r.take(MAGIC.len()).ok() != Some(&MAGIC[..]) {
                    return Err(DecodeError::BadMagic);
                }
                let version = r.u16()?;
                r.end()?;
                Ok(Request::Hello { version })
            }
            command::QUERY => String::from_utf8(frame.payload)
                .map(Request::Query)
                .map_err(|_| DecodeError::NotUtf8),
            other => Err(DecodeError::UnknownCommand(other)),
        }
    }
}

impl Response {
    /// The frame that carries this response, or why it cannot be sent:
    /// a length does not fit its field, or the frame is over
    /// [`MAX_FRAME_LEN`]. Nothing is cut short to fit (review S7).
    pub fn encode(&self) -> Result<Frame, EncodeError> {
        let mut p = Vec::new();
        let command = match self {
            Response::Ready { version } => {
                p.extend_from_slice(&version.to_be_bytes());
                command::READY
            }
            Response::Rows { columns, rows } => {
                put_len::<u16>(&mut p, columns.len(), "column count")?;
                for name in columns {
                    put_len::<u16>(&mut p, name.len(), "column name")?;
                    p.extend_from_slice(name.as_bytes());
                }
                put_len::<u32>(&mut p, rows.len(), "row count")?;
                for row in rows {
                    for value in row {
                        put_value(&mut p, value)?;
                    }
                    if p.len() >= MAX_FRAME_LEN as usize {
                        return Err(EncodeError::too_large(p.len()));
                    }
                }
                command::ROWS
            }
            Response::Affected(n) => {
                p.extend_from_slice(&n.to_be_bytes());
                command::AFFECTED
            }
            Response::Done => command::DONE,
            Response::Error { code, message } => {
                p.push(*code);
                p.extend_from_slice(message.as_bytes());
                command::ERROR
            }
        };
        let frame = Frame {
            command,
            payload: p,
        };
        match frame_len(&frame) {
            Some(_) => Ok(frame),
            None => Err(EncodeError::too_large(frame.payload.len())),
        }
    }

    /// The response `frame` carries.
    pub fn decode(frame: Frame) -> Result<Response, DecodeError> {
        let mut r = Reader::new(&frame.payload);
        let response = match frame.command {
            command::READY => Response::Ready { version: r.u16()? },
            command::ROWS => {
                let width = r.u16()? as usize;
                let mut columns = Vec::with_capacity(width);
                for _ in 0..width {
                    let len = r.u16()? as usize;
                    columns.push(r.utf8(len)?);
                }
                let count = r.u32()?;
                if width == 0 && count > 0 {
                    return Err(DecodeError::Malformed("rows without columns"));
                }
                // Nothing is reserved for `count`: every row takes at least
                // a byte per column, so a count larger than the bytes left
                // fails at the first missing value, having grown `rows` only
                // as far as the bytes went (review S8).
                let mut rows = Vec::new();
                for _ in 0..count {
                    let mut row = Vec::with_capacity(width);
                    for _ in 0..width {
                        row.push(r.value()?);
                    }
                    rows.push(row);
                }
                Response::Rows { columns, rows }
            }
            command::AFFECTED => Response::Affected(u64::from_be_bytes(r.array()?)),
            command::DONE => Response::Done,
            command::ERROR => {
                let code = r.u8()?;
                let rest = r.rest();
                let message = String::from_utf8(rest.to_vec()).map_err(|_| DecodeError::NotUtf8)?;
                Response::Error { code, message }
            }
            other => return Err(DecodeError::UnknownCommand(other)),
        };
        r.end()?;
        Ok(response)
    }
}

impl From<Output> for Response {
    fn from(output: Output) -> Self {
        match output {
            Output::Rows { columns, rows } => Response::Rows { columns, rows },
            Output::Affected(n) => Response::Affected(n),
            Output::Done => Response::Done,
        }
    }
}

/// Value tags: the same as the SQL layer's row values (design 0017, 2-2).
const NULL: u8 = 0x00;
const INTEGER: u8 = 0x01;
const TEXT: u8 = 0x02;
const BLOB: u8 = 0x03;

/// Writes `len` as a big-endian `T`, or fails if it does not fit.
fn put_len<T>(p: &mut Vec<u8>, len: usize, what: &'static str) -> Result<(), EncodeError>
where
    T: TryFrom<usize> + BeBytes,
{
    let field = T::try_from(len).map_err(|_| EncodeError {
        message: format!("the {what} {len} does not fit its length field"),
    })?;
    field.put(p);
    Ok(())
}

/// The length fields of the protocol: u16 and u32, big-endian.
trait BeBytes {
    fn put(self, p: &mut Vec<u8>);
}

impl BeBytes for u16 {
    fn put(self, p: &mut Vec<u8>) {
        p.extend_from_slice(&self.to_be_bytes());
    }
}

impl BeBytes for u32 {
    fn put(self, p: &mut Vec<u8>) {
        p.extend_from_slice(&self.to_be_bytes());
    }
}

fn put_value(p: &mut Vec<u8>, value: &Value) -> Result<(), EncodeError> {
    match value {
        Value::Null => p.push(NULL),
        Value::Integer(i) => {
            p.push(INTEGER);
            p.extend_from_slice(&i.to_be_bytes());
        }
        Value::Text(s) => {
            p.push(TEXT);
            put_len::<u32>(p, s.len(), "text length")?;
            p.extend_from_slice(s.as_bytes());
        }
        Value::Blob(b) => {
            p.push(BLOB);
            put_len::<u32>(p, b.len(), "blob length")?;
            p.extend_from_slice(b);
        }
    }
    Ok(())
}

/// Why a response cannot be sent as a frame. The server sends
/// [`code::RESULT_TOO_LARGE`] with this message instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodeError {
    /// What does not fit.
    pub message: String,
}

impl EncodeError {
    fn too_large(payload: usize) -> Self {
        EncodeError {
            message: format!(
                "the result is over {payload} bytes, past the {MAX_FRAME_LEN} byte frame limit"
            ),
        }
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Whether the server closes the connection after an `ERROR` with this
/// code. The one place that says so (review S10); `docs/protocol.md`
/// section 6 lists the same codes.
pub fn closes(code: u8) -> bool {
    matches!(
        code,
        code::MALFORMED
            | code::FRAME_TOO_LARGE
            | code::HANDSHAKE
            | code::TOO_MANY_CONNECTIONS
            | code::NOT_ALLOWED
            | code::IDLE_IN_TRANSACTION
            | code::IDLE
            | code::SHUTTING_DOWN
            | code::INTERNAL
    )
}

/// Reads a payload front to back, checking every length against what is
/// left.
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { rest: bytes }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if n > self.rest.len() {
            return Err(DecodeError::Malformed("data ends early"));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn utf8(&mut self, len: usize) -> Result<String, DecodeError> {
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| DecodeError::NotUtf8)
    }

    fn value(&mut self) -> Result<Value, DecodeError> {
        Ok(match self.u8()? {
            NULL => Value::Null,
            INTEGER => Value::Integer(i64::from_be_bytes(self.array()?)),
            TEXT => {
                let len = self.u32()? as usize;
                Value::Text(self.utf8(len)?)
            }
            BLOB => {
                let len = self.u32()? as usize;
                Value::Blob(self.take(len)?.to_vec())
            }
            _ => return Err(DecodeError::Malformed("unknown value tag")),
        })
    }

    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.rest)
    }

    fn end(&self) -> Result<(), DecodeError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Malformed("data goes on past the message"))
        }
    }
}
