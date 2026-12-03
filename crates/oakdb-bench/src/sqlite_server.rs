//! SQLite behind Oakdb's protocol (issue #39, design 0029 Q9 K2).

use std::io;
use std::net::SocketAddr;
use std::path::Path;

/// How the server holds SQLite (design 0026 Q6, S1 and S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setup {
    S1,
    S2,
}

pub struct SqliteServer;

impl SqliteServer {
    pub fn bind(_file: &Path, _setup: Setup, _preload: usize, _hot: usize) -> io::Result<Self> {
        todo!()
    }
    pub fn local_addr(&self) -> SocketAddr {
        todo!()
    }
    pub fn run(self) {
        todo!()
    }
}

pub fn rewrite(_sql: &str) -> &str {
    todo!()
}
pub fn error_code(_e: &rusqlite::Error) -> u8 {
    todo!()
}
