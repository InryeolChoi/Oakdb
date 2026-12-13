//! A client: connects, says HELLO, and sends one statement at a time.

use std::fmt;
use std::io::{self, BufReader, Read};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use oakdb_sql::{transaction_command, Output, TransactionCommand};

use crate::protocol::{closes, read_frame, write_frame, FrameError, Request, Response, VERSION};

/// Why a request got no result.
#[derive(Debug)]
pub enum ClientError {
    /// The network failed.
    Io(io::Error),
    /// The server sent something this client cannot read.
    Protocol(String),
    /// The server answered with an error.
    Server {
        /// One of [`crate::protocol::code`].
        code: u8,
        /// What failed.
        message: String,
    },
    /// The server closed the connection.
    Closed,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "{e}"),
            ClientError::Protocol(what) => write!(f, "protocol error: {what}"),
            ClientError::Server { code, message } => write!(f, "ERROR 0x{code:02x} {message}"),
            ClientError::Closed => f.write_str("connection closed by server"),
        }
    }
}

impl ClientError {
    /// Whether the server did not answer in time. A read that times out
    /// is `WouldBlock` on Linux and macOS (`EAGAIN`) and `TimedOut`
    /// elsewhere; a connection that times out is `TimedOut` (review S2,
    /// ADR 0003).
    pub fn is_timeout(&self) -> bool {
        matches!(self, ClientError::Io(e)
            if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock))
    }
}

impl std::error::Error for ClientError {}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        ClientError::Io(e)
    }
}

/// A connection to an Oakdb server.
#[derive(Debug)]
pub struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    /// Whether the server's session for this connection has a transaction
    /// open, worked out from what was sent and answered.
    in_transaction: bool,
}

impl Client {
    /// Connects and does the handshake. A server that turns the client
    /// away (allowlist, connection limit, version) gives
    /// [`ClientError::Server`].
    pub fn connect(addr: impl ToSocketAddrs) -> Result<Client, ClientError> {
        Client::handshake(TcpStream::connect(addr)?, None)
    }

    /// Says HELLO on a new connection and reads the answer, by `until` if
    /// given.
    fn handshake(writer: TcpStream, until: Option<Instant>) -> Result<Client, ClientError> {
        writer.set_nodelay(true)?;
        let mut client = Client {
            reader: BufReader::new(writer.try_clone()?),
            writer,
            in_transaction: false,
        };
        match client.call_by(&Request::Hello { version: VERSION }, until)? {
            Response::Ready { version: VERSION } => Ok(client),
            Response::Ready { version } => Err(ClientError::Protocol(format!(
                "the server speaks protocol {version}, this client speaks {VERSION}"
            ))),
            other => Err(unexpected(&other)),
        }
    }

    /// [`Client::connect`] with one deadline, `timeout` from now, for
    /// making the connection and for the whole handshake: a server that
    /// never answers, or answers a byte at a time, gives
    /// [`ClientError::Io`], for which [`ClientError::is_timeout`] holds.
    /// A zero `timeout` gives up at once. Once connected, the client waits
    /// forever again, as after [`Client::connect`] (issue #97).
    pub fn connect_timeout(
        addr: impl ToSocketAddrs,
        timeout: Duration,
    ) -> Result<Client, ClientError> {
        let until = Instant::now() + timeout;
        let mut last = io::Error::new(io::ErrorKind::InvalidInput, "no address to connect to");
        for addr in addr.to_socket_addrs()? {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::from(io::ErrorKind::TimedOut).into());
            }
            match TcpStream::connect_timeout(&addr, left) {
                Ok(writer) => {
                    // A HELLO fits in an empty send buffer, so writing it
                    // does not wait; this only bounds the worst case.
                    writer.set_write_timeout(Some(left))?;
                    let client = Client::handshake(writer, Some(until))?;
                    client.set_timeout(None)?;
                    return Ok(client);
                }
                Err(e) => last = e,
            }
        }
        Err(last.into())
    }

    /// How long to wait on the server before failing; `None` waits forever.
    pub fn set_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.writer.set_read_timeout(timeout)?;
        self.writer.set_write_timeout(timeout)
    }

    /// Runs one SQL statement on the server. BEGIN, COMMIT and ROLLBACK
    /// open and end a transaction that lasts across calls; see
    /// [`Client::in_transaction`].
    pub fn query(&mut self, sql: &str) -> Result<Output, ClientError> {
        let result = self.call(&Request::Query(sql.to_string()));
        if let Err(ClientError::Io(_) | ClientError::Protocol(_)) = &result {
            // A read that timed out, or an answer that made no sense: a
            // late response would be taken for the next one, so this
            // connection is done. Closing it also tells the server, which
            // rolls back what it held once it sees the close (review S6).
            let _ = self.writer.shutdown(Shutdown::Both);
        }
        self.in_transaction = match (&result, transaction_command(sql)) {
            // The connection is over, and with it the transaction.
            (Err(ClientError::Server { code, .. }), _) if closes(*code) => false,
            (Err(ClientError::Io(_) | ClientError::Closed | ClientError::Protocol(_)), _) => false,
            (Ok(Response::Done), Some(TransactionCommand::Begin)) => true,
            // COMMIT and ROLLBACK end it whatever the answer: a conflict
            // or a failed sync ends it too, and one sent with none open
            // found none.
            (_, Some(TransactionCommand::Commit | TransactionCommand::Rollback)) => false,
            // A BEGIN refused, or any other statement: no change.
            _ => self.in_transaction,
        };
        match result? {
            Response::Rows { columns, rows } => Ok(Output::Rows { columns, rows }),
            Response::Affected(n) => Ok(Output::Affected(n)),
            Response::Done => Ok(Output::Done),
            other => Err(unexpected(&other)),
        }
    }

    /// Whether this connection has a transaction open on the server: a
    /// BEGIN was answered `DONE`, and no COMMIT or ROLLBACK was sent since
    /// (issue #37, design 0025 Q3). The client works it out from what it
    /// sent and what came back, by the protocol's rule; it asks the server
    /// nothing. Once the connection breaks, it is `false`: the server
    /// rolls back the transaction of a connection that ends.
    ///
    /// After [`ClientError::Io`], a timeout from [`Client::set_timeout`]
    /// included, the client closes the connection and this is `false` at
    /// once, but the server may still hold the transaction for a moment:
    /// until it finishes the statement it was running and sees the close.
    /// A COMMIT that timed out may have committed; read the data again on
    /// a new connection to know. Every later call on this `Client` fails.
    pub fn in_transaction(&self) -> bool {
        self.in_transaction
    }

    /// Sends `request` and reads its response; an `ERROR` response becomes
    /// [`ClientError::Server`].
    fn call(&mut self, request: &Request) -> Result<Response, ClientError> {
        self.call_by(request, None)
    }

    /// [`Client::call`], reading the response by `until` if given.
    fn call_by(
        &mut self,
        request: &Request,
        until: Option<Instant>,
    ) -> Result<Response, ClientError> {
        let frame = request.encode();
        if let Err(e) = write_frame(&mut self.writer, &frame) {
            // The server may have refused us and closed: its error is
            // worth more than the broken pipe.
            return match self.read_by(until) {
                Ok(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
                _ => Err(ClientError::Io(e)),
            };
        }
        match self.read_by(until)? {
            Response::Error { code, message } => Err(ClientError::Server { code, message }),
            response => Ok(response),
        }
    }

    /// Reads one response, failing once `until` has passed if given.
    fn read_by(&mut self, until: Option<Instant>) -> Result<Response, ClientError> {
        let read = match until {
            None => read_frame(&mut self.reader),
            Some(until) => read_frame(&mut Deadline {
                reader: &mut self.reader,
                socket: &self.writer,
                until,
            }),
        };
        let frame = match read {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(FrameError::Truncated) => return Err(ClientError::Closed),
            Err(FrameError::Io(e)) => return Err(ClientError::Io(e)),
            Err(e) => return Err(ClientError::Protocol(e.to_string())),
        };
        Response::decode(frame).map_err(|e| ClientError::Protocol(e.to_string()))
    }
}

fn unexpected(response: &Response) -> ClientError {
    ClientError::Protocol(format!("unexpected response {response:?}"))
}

/// Reads with one deadline for every read a frame takes: each read waits
/// only for what is left of it, so a server that answers a byte at a
/// time cannot stretch it (issue #97, review S1).
struct Deadline<'a> {
    reader: &'a mut BufReader<TcpStream>,
    /// The same socket as `reader`'s: its read timeout is the socket's.
    socket: &'a TcpStream,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.socket.set_read_timeout(Some(left))?;
        self.reader.read(buf)
    }
}
