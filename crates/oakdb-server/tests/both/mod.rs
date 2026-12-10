//! Runs a test file's tests against both servers (issue #66, design 0030
//! Q8): `both_io! { ... }` puts the file's items in two modules,
//! `io_thread` and `io_async`, each with `IO` (and `IO_FLAG`, its
//! `--io` value) set to its server and `io_config()` a default
//! configuration for it. A failing test's name says which server failed.

macro_rules! both_io {
    ($($body:tt)*) => {
        mod io_thread {
            #![allow(unused_imports, dead_code)]
            use super::*;
            const IO: oakdb_server::server::Io = oakdb_server::server::Io::Thread;
            const IO_FLAG: &str = "thread";
            fn io_config() -> oakdb_server::server::Config {
                oakdb_server::server::Config::default().with(|c| c.io = IO)
            }
            $($body)*
        }
        mod io_async {
            #![allow(unused_imports, dead_code)]
            use super::*;
            const IO: oakdb_server::server::Io = oakdb_server::server::Io::Async;
            const IO_FLAG: &str = "async";
            fn io_config() -> oakdb_server::server::Config {
                oakdb_server::server::Config::default().with(|c| c.io = IO)
            }
            $($body)*
        }
    };
}
