//! BitTorrent metainfo: the v1/v2/hybrid info dictionary (what BEP 9 delivers
//! from the DHT) and full `.torrent` files (imports only).
//!
//! Every input is treated as hostile: sizes, file counts, path depth and
//! lengths are capped by [`Limits`], arithmetic is checked, and parsing never
//! panics. Anomalies that don't make a torrent unusable (a piece count that
//! disagrees with the file sizes, suspicious path segments, an inconsistent
//! hybrid) are reported as [`Warning`]s rather than rejected, because the goal
//! is to capture everything that's out there; classification decides later
//! what to do with odd torrents.
//!
//! Names and paths keep their **raw bytes** plus the [`TextEncoding`] they
//! were judged to be in, so decoding can be redone when detection improves.

mod archive;
mod display;
mod error;
mod hash;
mod info;
mod readings;
mod text;
mod torrent;

pub use archive::{ArchiveForms, archive_forms, archive_info, archive_safe};
pub use display::{format_char, hidden_char};
pub use error::{Error, Warning};
pub use hash::{InfoHash, InfoHashV2, ParseHashError};
pub use info::{
    DECODED_PER_BYTE, DECODED_SLACK, File, FileAttrs, FileHashes, Info, Limits, ListSize,
    MIN_DECODE_CEILING, MetaVersion, ParseOptions, info_without_pieces,
};
pub use readings::{
    OtherReadings, ReadingsTooLarge, legacy_bytes, other_reading, other_readings, reads_within,
    writes_back,
};
pub use text::{Text, TextEncoding};
pub use torrent::TorrentFile;
