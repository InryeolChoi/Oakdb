//! The pieces of the cut file (issue #124, design 0043).
//!
//! Opening appends what it cuts off the WAL to [`CUT_FILE`], so a commit
//! lost to a damaged record can still be looked at by hand. Each piece has
//! a header in front, saying when it was appended, from which WAL, from
//! where in it, and how long it is:
//!
//! ```text
//! 0..8    magic       "oakdbcut"
//! 8..12   version     u32 = 1
//! 12..16  reserved    u32 = 0
//! 16..24  time        u64   unix seconds (Fs::now_unix_secs)
//! 24..32  checkpoint  u64   of the WAL's header
//! 32..40  salt        u64   of the WAL's header
//! 40..48  wal_offset  u64   where in the WAL the cut starts
//! 48..56  len         u64   bytes that follow
//! 56..60  body_crc    u32   CRC-32C of those bytes
//! 60..64  header_crc  u32   CRC-32C of the 60 bytes before
//! ```
//!
//! Integers are little-endian. The engine only ever appends to the file and
//! never reads it; [`parts`] is for people and tools. A file written before
//! headers starts with bare bytes, which it reads as [`Part::Unlabelled`].
//!
//! [`CUT_FILE`]: crate::CUT_FILE

const MAGIC: &[u8; 8] = b"oakdbcut";
const VERSION: u32 = 1;
/// Bytes of a piece's header.
pub const PIECE_HEADER_LEN: u64 = HEADER as u64;
const HEADER: usize = 64;
const TIME_AT: usize = 16;
const CHECKPOINT_AT: usize = 24;
const SALT_AT: usize = 32;
const OFFSET_AT: usize = 40;
const LEN_AT: usize = 48;
const BODY_CRC_AT: usize = 56;
const HEADER_CRC_AT: usize = 60;

/// What the header of a piece says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PieceHeader {
    /// When opening appended it, in seconds since the unix epoch.
    pub time: u64,
    /// The checkpoint in the header of the WAL it was cut off.
    pub checkpoint: u64,
    /// The salt in the header of that WAL (design 0040).
    pub salt: u64,
    /// Where in that WAL it starts: the end of the last whole commit.
    pub wal_offset: u64,
    /// Bytes that follow the header.
    pub len: u64,
}

/// A part of the cut file, as [`parts`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part<'a> {
    /// A piece whose header and bytes are all there and check out.
    Piece {
        at: u64,
        header: PieceHeader,
        body: &'a [u8],
    },
    /// A header that checks out, followed by fewer bytes than it says or
    /// by bytes whose crc differs: an append the power cut short. `bytes`
    /// runs from after the header to the next header that checks out, or
    /// to the end of the file.
    Torn {
        at: u64,
        header: PieceHeader,
        bytes: &'a [u8],
    },
    /// Bytes with no header: appended before headers (design 0043), or a
    /// piece whose header itself did not land.
    Unlabelled { at: u64, bytes: &'a [u8] },
}

/// The bytes opening appends to the cut file for `body`: its header, then
/// `body`.
pub(crate) fn piece(header: PieceHeader, body: &[u8]) -> Vec<u8> {
    debug_assert_eq!(header.len, body.len() as u64);
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for field in [
        header.time,
        header.checkpoint,
        header.salt,
        header.wal_offset,
        header.len,
    ] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    out.extend_from_slice(&crc32c::crc32c(body).to_le_bytes());
    let crc = crc32c::crc32c(&out[..HEADER_CRC_AT]);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// The header at the start of `bytes`, with the crc it gives its body, if
/// one is there and checks out.
fn header_at(bytes: &[u8]) -> Option<(PieceHeader, u32)> {
    let header = bytes.get(..HEADER)?;
    let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let u64_at = |i: usize| u64::from_le_bytes(header[i..i + 8].try_into().unwrap());
    if &header[..8] != MAGIC
        || u32_at(8) != VERSION
        || u32_at(HEADER_CRC_AT) != crc32c::crc32c(&header[..HEADER_CRC_AT])
    {
        return None;
    }
    Some((
        PieceHeader {
            time: u64_at(TIME_AT),
            checkpoint: u64_at(CHECKPOINT_AT),
            salt: u64_at(SALT_AT),
            wal_offset: u64_at(OFFSET_AT),
            len: u64_at(LEN_AT),
        },
        u32_at(BODY_CRC_AT),
    ))
}

/// Where the first header that checks out is in `bytes` at `from` or
/// after, or the end.
fn next_header(bytes: &[u8], from: usize) -> usize {
    (from..bytes.len())
        .find(|&at| header_at(&bytes[at..]).is_some())
        .unwrap_or(bytes.len())
}

/// Splits the bytes of a cut file into its parts, in order: a header that
/// checks out starts a piece, which ends where its length says if its
/// bytes check out too ([`Part::Piece`]), else at the next header
/// ([`Part::Torn`]). Bytes before a header are [`Part::Unlabelled`].
pub fn parts(bytes: &[u8]) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let Some((header, body_crc)) = header_at(&bytes[at..]) else {
            let next = next_header(bytes, at + 1);
            parts.push(Part::Unlabelled {
                at: at as u64,
                bytes: &bytes[at..next],
            });
            at = next;
            continue;
        };
        let start = at + HEADER;
        let body = usize::try_from(header.len)
            .ok()
            .and_then(|len| start.checked_add(len))
            .and_then(|end| bytes.get(start..end))
            .filter(|body| crc32c::crc32c(body) == body_crc);
        match body {
            Some(body) => {
                parts.push(Part::Piece {
                    at: at as u64,
                    header,
                    body,
                });
                at = start + body.len();
            }
            None => {
                let next = next_header(bytes, start);
                parts.push(Part::Torn {
                    at: at as u64,
                    header,
                    bytes: &bytes[start..next],
                });
                at = next;
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(len: u64) -> PieceHeader {
        PieceHeader {
            time: 1_800_000_000,
            checkpoint: 3,
            salt: 0x5A,
            wal_offset: 4182,
            len,
        }
    }

    #[test]
    fn a_piece_reads_back_as_written() {
        let bytes = piece(header(5), b"hello");
        assert_eq!(bytes.len() as u64, PIECE_HEADER_LEN + 5);
        assert_eq!(&bytes[..8], b"oakdbcut");
        assert_eq!(
            parts(&bytes),
            vec![Part::Piece {
                at: 0,
                header: header(5),
                body: b"hello",
            }]
        );
    }

    #[test]
    fn the_layout_is_the_one_design_0043_gives() {
        let bytes = piece(header(5), b"hello");
        let u64_at = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        assert_eq!(&bytes[8..16], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(u64_at(16), 1_800_000_000);
        assert_eq!(u64_at(24), 3);
        assert_eq!(u64_at(32), 0x5A);
        assert_eq!(u64_at(40), 4182);
        assert_eq!(u64_at(48), 5);
        assert_eq!(&bytes[56..60], &crc32c::crc32c(b"hello").to_le_bytes());
        assert_eq!(&bytes[60..64], &crc32c::crc32c(&bytes[..60]).to_le_bytes());
    }

    #[test]
    fn an_empty_file_has_no_parts() {
        assert_eq!(parts(&[]), vec![]);
    }

    #[test]
    fn an_intact_body_keeps_an_embedded_header_as_bytes() {
        let mut body = b"prefix".to_vec();
        body.extend_from_slice(&piece(header(5), b"inner"));
        body.extend_from_slice(b"suffix");

        let outer = header(body.len() as u64);
        let mut bytes = piece(outer, &body);
        let next_at = bytes.len() as u64;
        bytes.extend_from_slice(&piece(header(4), b"next"));
        assert_eq!(
            parts(&bytes),
            vec![
                Part::Piece {
                    at: 0,
                    header: outer,
                    body: &body,
                },
                Part::Piece {
                    at: next_at,
                    header: header(4),
                    body: b"next",
                },
            ]
        );
    }

    /// An append cut short, then the next opening's whole piece of the
    /// same tail: two parts, the torn one first.
    #[test]
    fn a_torn_piece_is_told_apart_from_the_whole_one_after_it() {
        let whole = piece(header(100), &[0xAB; 100]);
        let mut bytes = whole[..64 + 40].to_vec();
        bytes.extend_from_slice(&whole);
        assert_eq!(
            parts(&bytes),
            vec![
                Part::Torn {
                    at: 0,
                    header: header(100),
                    bytes: &[0xAB; 40],
                },
                Part::Piece {
                    at: 104,
                    header: header(100),
                    body: &[0xAB; 100],
                },
            ]
        );
    }

    #[test]
    fn a_piece_whose_bytes_did_not_land_is_torn() {
        let mut bytes = piece(header(100), &[0xAB; 100]);
        bytes[64 + 50..].fill(0);
        assert!(matches!(parts(&bytes)[..], [Part::Torn { at: 0, .. }]));
    }

    #[test]
    fn a_damaged_header_is_unlabelled_up_to_the_next_header() {
        let mut bytes = piece(header(10), &[0xAB; 10]);
        bytes[20] ^= 1;
        let next = bytes.len();
        bytes.extend_from_slice(&piece(header(3), b"abc"));
        let all = parts(&bytes);
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[0],
            Part::Unlabelled {
                at: 0,
                bytes: &bytes[..next],
            }
        );
        assert!(matches!(all[1], Part::Piece { at, .. } if at == next as u64));
    }

    /// The magic alone, in bytes with no header, does not start a piece.
    #[test]
    fn the_magic_without_a_header_that_checks_out_is_unlabelled() {
        let mut bytes = vec![0x11; 30];
        bytes.extend_from_slice(b"oakdbcut");
        bytes.extend_from_slice(&[0; 100]);
        assert_eq!(
            parts(&bytes),
            vec![Part::Unlabelled {
                at: 0,
                bytes: &bytes[..],
            }]
        );
    }

    /// A header that says more bytes than any file holds.
    #[test]
    fn a_length_past_any_file_is_torn() {
        let mut bytes = piece(header(3), b"abc");
        bytes[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
        let crc = crc32c::crc32c(&bytes[..60]);
        bytes[60..64].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(parts(&bytes)[..], [Part::Torn { .. }]));
    }
}
