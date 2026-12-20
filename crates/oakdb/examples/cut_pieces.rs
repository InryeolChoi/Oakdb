//! Lists the pieces of a database's cut file (issue #124, design 0043).
//!
//! ```sh
//! cargo run -p oakdb --example cut_pieces -- <database directory>
//! ```
//!
//! Reads the file only, so it is safe to run while the database is open,
//! though a piece being appended right then shows as torn.

use std::path::Path;

use oakdb::cut::{parts, Part, PIECE_HEADER_LEN};
use oakdb::CUT_FILE;

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: cut_pieces <database directory>");
        std::process::exit(2);
    };
    let path = Path::new(&dir).join(CUT_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!(
                "{}: none (nothing was ever cut off the WAL)",
                path.display()
            );
            return;
        }
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            std::process::exit(1);
        }
    };
    println!("{}: {} bytes", path.display(), bytes.len());
    println!("at\tkind\ttime\tcheckpoint\tsalt\twal_offset\tbytes");
    for part in parts(&bytes) {
        match part {
            Part::Piece { at, header, body } => println!(
                "{at}\tpiece\t{}\t{}\t{:#018x}\t{}\t{}",
                header.time,
                header.checkpoint,
                header.salt,
                header.wal_offset,
                body.len()
            ),
            Part::Torn { at, header, bytes } => println!(
                "{at}\ttorn\t{}\t{}\t{:#018x}\t{}\t{} of {}",
                header.time,
                header.checkpoint,
                header.salt,
                header.wal_offset,
                bytes.len(),
                header.len
            ),
            Part::Unlabelled { at, bytes } => {
                println!("{at}\tunlabelled\t-\t-\t-\t-\t{}", bytes.len())
            }
        }
    }
    println!("(each piece and torn piece also has a {PIECE_HEADER_LEN}-byte header)");
}
