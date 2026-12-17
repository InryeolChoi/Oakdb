//! The write limit's clock (issue #105, design 0035). A response that
//! gets less than [`MIN_PROGRESS`] out within `--write-timeout` closes the
//! connection (Q1 B): a client that reads nothing, or only a trickle, does
//! not keep its seat, and one that reads at least that much per limit is
//! never cut.
//!
//! Both servers count progress the same way (Q2 M1): they write without
//! waiting, with the same system call ([`send_now`]), add up the bytes
//! the system took, and, when it takes nothing, wait for room for at most
//! a [`TICK`] and try again. The system's "room to write" only wakes them
//! early; it differs between macOS and Linux and between `poll` and a
//! socket's write timeout (experiment 0024, finding D), so it decides
//! nothing. Both write the slices of [`Sending`], so they send the same
//! bytes.
//!
//! The thread server's socket blocks, for its reads. `MSG_DONTWAIT` does
//! not stop a send on it from waiting on macOS (a write of an unread
//! answer waited 24 s with it), so the socket is made non-blocking for as
//! long as a response is written, and blocking again after (design 0035
//! Q3: T1 as decided, with T3's switch). It waits in `poll`, and uses no
//! `SO_SNDTIMEO`. The async server's socket never blocks; it waits on
//! tokio's `writable`.

use std::io::{self, IoSlice};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use crate::protocol::{EncodedFrame, Sending};
use crate::server::TICK;

/// How much of a response must go out within the write limit to count as
/// progress (design 0035 Q1 B, Q4 N1): the 64 KiB a real client reads at
/// a time (design 0032 I2). Over the default 60 s that is about 1.1 KB/s.
/// A response with less than this left counts as progress once it is all
/// out.
pub const MIN_PROGRESS: usize = 64 * 1024;

/// When a response last made progress, and how much has gone out since.
/// It is given the time instead of reading the clock, so it can be tested
/// without a socket.
#[derive(Debug, Clone)]
pub struct Progress {
    limit: Option<Duration>,
    /// When the response last made progress, or started.
    since: Instant,
    /// Bytes taken since `since`, still short of [`MIN_PROGRESS`].
    owed: usize,
    /// Bytes of the response not yet taken.
    left: usize,
}

impl Progress {
    /// A response of `len` bytes starting at `now`, under `limit` (`None`:
    /// no limit).
    pub fn new(limit: Option<Duration>, len: usize, now: Instant) -> Self {
        Progress {
            limit,
            since: now,
            owed: 0,
            left: len,
        }
    }

    /// The system took `n` more bytes at `now`.
    pub fn wrote(&mut self, n: usize, now: Instant) {
        self.left = self.left.saturating_sub(n);
        self.owed += n;
        if self.owed >= MIN_PROGRESS || self.left == 0 {
            self.since = now;
            self.owed = 0;
        }
    }

    /// Whether the limit has passed at `now` without progress.
    pub fn expired(&self, now: Instant) -> bool {
        self.limit
            .is_some_and(|limit| now.saturating_duration_since(self.since) >= limit)
    }

    /// How long to wait for room before trying again at `now`: a
    /// [`TICK`], or less when the limit runs out sooner, and at least a
    /// millisecond.
    pub fn wait(&self, now: Instant) -> Duration {
        let wait = match self.limit {
            Some(limit) => limit
                .saturating_sub(now.saturating_duration_since(self.since))
                .min(TICK),
            None => TICK,
        };
        wait.max(Duration::from_millis(1))
    }

    /// The error a connection ends with once the limit has passed: it says
    /// why, for the log (design 0035 Q5 P4).
    pub fn error(&self) -> io::Error {
        let secs = self.limit.unwrap_or_default().as_secs_f64();
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "did not read its response: under {} KiB went out in {secs}s",
                MIN_PROGRESS / 1024
            ),
        )
    }
}

/// Writes `frame` on `stream`, a blocking socket, making progress within
/// `limit` as [`Progress`] counts it: the thread server's one way to write
/// (design 0035 Q3, Q5 P2). A frame that goes out at the first try, as
/// most do, costs the write and the two switches of the socket's mode.
pub(crate) fn write_within(
    stream: &TcpStream,
    frame: &EncodedFrame,
    limit: Option<Duration>,
) -> io::Result<()> {
    let _blocking_again = NonBlocking::new(stream)?;
    let mut sent = Sending::new(frame);
    let mut clock = Progress::new(limit, frame.len(), Instant::now());
    while let Some(slices) = sent.next_slices() {
        match send_now(stream.as_raw_fd(), &slices) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                sent.advance(n);
                clock.wrote(n, Instant::now());
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let now = Instant::now();
                if clock.expired(now) {
                    return Err(clock.error());
                }
                wait_for_room(stream, clock.wait(now))?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The thread server's socket, non-blocking until this is dropped.
struct NonBlocking<'s>(&'s TcpStream);

impl<'s> NonBlocking<'s> {
    fn new(stream: &'s TcpStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(NonBlocking(stream))
    }
}

impl Drop for NonBlocking<'_> {
    fn drop(&mut self) {
        // If this fails the socket is broken, and the next read says so.
        let _ = self.0.set_nonblocking(false);
    }
}

/// One vectored write on `fd`, a non-blocking socket: as much of `slices`
/// as the system takes now, or `WouldBlock`. Both servers write with it.
pub(crate) fn send_now(fd: RawFd, slices: &[IoSlice<'_>]) -> io::Result<usize> {
    // SAFETY: `msghdr` is plain data; all zeros is "no address, no control
    // data". `IoSlice` is ABI-compatible with `iovec` on Unix, and the
    // slices outlive the call, which only reads them.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = slices.as_ptr() as *mut libc::iovec;
        msg.msg_iovlen = slices.len() as _;
        libc::sendmsg(fd, &msg, FLAGS)
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// On Linux, a closed peer is an error, not a `SIGPIPE`, as the standard
/// library's own writes do. macOS has no such flag; Rust programs ignore
/// `SIGPIPE` there.
#[cfg(target_os = "linux")]
const FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const FLAGS: libc::c_int = 0;

/// Waits at most `wait` for the system to say there is room to write on
/// `stream`. Whatever it says, the caller tries again: this only wakes it
/// early.
fn wait_for_room(stream: &TcpStream, wait: Duration) -> io::Result<()> {
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    let ms = wait.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    // SAFETY: one valid `pollfd`, for the length of the call.
    if unsafe { libc::poll(&mut fd, 1, ms) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(60);

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_response_that_takes_nothing_expires_at_the_limit() {
        let t0 = Instant::now();
        let clock = Progress::new(Some(LIMIT), 1 << 20, t0);
        assert!(!clock.expired(at(t0, 59_999)));
        assert!(clock.expired(at(t0, 60_000)));
    }

    #[test]
    fn a_byte_now_and_then_is_not_progress() {
        // A byte every second, 60 a limit: the old clock started again at
        // each one and never ran out.
        let t0 = Instant::now();
        let mut clock = Progress::new(Some(LIMIT), 1 << 20, t0);
        for s in 1..60 {
            clock.wrote(1, at(t0, s * 1000));
        }
        assert!(clock.expired(at(t0, 60_000)));
    }

    #[test]
    fn a_trickle_just_under_the_floor_expires() {
        let t0 = Instant::now();
        let mut clock = Progress::new(Some(LIMIT), 1 << 20, t0);
        clock.wrote(MIN_PROGRESS - 1, at(t0, 30_000));
        assert!(clock.expired(at(t0, 60_000)));
    }

    #[test]
    fn the_floor_each_limit_never_expires() {
        let t0 = Instant::now();
        let mut clock = Progress::new(Some(LIMIT), 100 << 20, t0);
        for k in 1..=10u64 {
            // Taken in pieces, the last one just before the limit.
            clock.wrote(MIN_PROGRESS / 2, at(t0, k * 60_000 - 20_000));
            clock.wrote(MIN_PROGRESS / 2, at(t0, k * 60_000 - 1));
            assert!(!clock.expired(at(t0, k * 60_000)), "limit {k}");
        }
    }

    #[test]
    fn a_small_response_all_out_is_progress() {
        let t0 = Instant::now();
        let mut clock = Progress::new(Some(LIMIT), 100, t0);
        clock.wrote(100, at(t0, 59_000));
        assert!(!clock.expired(at(t0, 60_000)));
    }

    #[test]
    fn with_no_limit_it_never_expires() {
        let t0 = Instant::now();
        let clock = Progress::new(None, 1 << 20, t0);
        assert!(!clock.expired(at(t0, 1 << 40)));
        assert_eq!(clock.wait(at(t0, 1 << 40)), TICK);
    }

    #[test]
    fn it_waits_a_tick_or_until_the_limit_and_at_least_a_millisecond() {
        let t0 = Instant::now();
        let clock = Progress::new(Some(LIMIT), 1 << 20, t0);
        assert_eq!(clock.wait(t0), TICK);
        assert_eq!(clock.wait(at(t0, 59_950)), Duration::from_millis(50));
        assert_eq!(clock.wait(at(t0, 60_500)), Duration::from_millis(1));
    }

    #[test]
    fn the_error_says_why() {
        let clock = Progress::new(Some(Duration::from_millis(600)), 1, Instant::now());
        let e = clock.error();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            e.to_string(),
            "did not read its response: under 64 KiB went out in 0.6s"
        );
    }
}
