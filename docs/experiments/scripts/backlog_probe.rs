// Experiment 0029: rustc -O backlog_probe.rs && ./backlog_probe

// Bind a std listener, never accept, and connect clients one by one until
// one fails or hangs. Prints how many got in (= effective backlog) and how the
// next one failed.
use std::net::{TcpListener, TcpStream};
use std::time::Duration;
fn main() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    let mut held = Vec::new();
    for i in 0..400 {
        match TcpStream::connect_timeout(&a, Duration::from_millis(1500)) {
            Ok(s) => held.push(s),
            Err(e) => { println!("connected {i}; next failed: {e:?}"); break; }
        }
    }
    // Did the held ones survive? Try writing then reading with a short timeout.
    let mut reset = 0;
    use std::io::{Read, Write};
    for s in &mut held {
        if s.set_read_timeout(Some(Duration::from_millis(5))).is_err() { reset += 1; continue; }
        let _ = s.write_all(b"x");
        let mut b = [0u8; 1];
        if let Err(e) = s.read(&mut b) { if e.kind() == std::io::ErrorKind::ConnectionReset { reset += 1; } }
    }
    println!("held {} reset afterwards {}", held.len(), reset);
}
