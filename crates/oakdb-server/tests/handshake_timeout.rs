//! A client gives up on a server that never answers its HELLO (issue #97).

use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use oakdb_server::client::{Client, ClientError};

#[test]
fn connect_timeout_gives_up_on_a_server_that_never_says_ready() {
    // Accepts and then says nothing, as a server out of threads did.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let silent = thread::spawn(move || listener.accept().map(|(s, _)| s));

    let (done, outcome) = mpsc::channel();
    thread::spawn(move || {
        let at = Instant::now();
        let result = Client::connect_timeout(addr, Duration::from_millis(300));
        let _ = done.send((result.map(|_| ()), at.elapsed()));
    });
    let (result, took) = outcome
        .recv_timeout(Duration::from_secs(10))
        .expect("connect_timeout came back within 10 s");
    match result {
        Err(ClientError::Io(e)) => assert!(
            matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            "{e:?}"
        ),
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(took >= Duration::from_millis(300), "{took:?}");
    drop(silent.join());
}

/// Review S1/P1 and the blind tester: the timeout is one deadline for the
/// whole handshake, not a limit on each read. A server that drips its
/// READY a byte at a time must not stretch it.
#[test]
fn connect_timeout_is_one_deadline_for_the_whole_handshake() {
    use std::io::{Read, Write};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let dripping = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut hello = [0u8; 64];
        let _ = s.read(&mut hello);
        use oakdb_server::protocol::{write_frame, Response, VERSION};
        let mut framed = Vec::new();
        let ready = Response::Ready { version: VERSION }.encode().unwrap();
        write_frame(&mut framed, &ready).unwrap();
        for byte in framed {
            if s.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(150));
        }
    });

    let at = Instant::now();
    let result = Client::connect_timeout(addr, Duration::from_millis(300));
    let took = at.elapsed();
    assert!(
        matches!(&result, Err(e) if e.is_timeout()),
        "expected a timeout, got {:?}",
        result.map(|_| ())
    );
    assert!(took < Duration::from_millis(700), "{took:?}");
    drop(dripping.join());
}
