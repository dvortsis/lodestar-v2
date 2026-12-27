//! The payload signature the floor keeps for CS-8a (§20.5.1, §20.5.2): a
//! hash of a torrent's content file sizes, the same under any name. A
//! quarantine hold keeps its torrent's signature until its name is
//! purged, and reporting or confirming a torrent adds it to `cs_sigs`.
//! A kept hold (`KEPT_RULES`) keeps its signature for as long as the hold
//! stands, past its sealed name's expiry.
//!
//! Only a **specific** payload gets one, as CS-8a judges: one that an
//! unrelated torrent can't share. Anything else could never match, and
//! adding it would put the core re-judge due for nothing.
//!
//! The rule is a copy of `lodestar_filter::payload::payload_sig`'s
//! (`crates/filter/src/payload.rs`), which can't be called from here (the
//! filter depends on the store). `crates/pipeline/tests/floor_sig_pin.rs`
//! holds the two equal, so a change to either copy fails it.

use std::sync::atomic::{AtomicU64, Ordering};

use lodestar_metainfo::File;
use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::compress::BlobCodec;
use crate::{Error, FilesBound, Result};

/// A payload at least this large is specific (the filter's
/// `SPECIFIC_BYTES`).
const SPECIFIC_BYTES: u64 = 50 << 20;
/// Or it has at least this many files of distinctive size (the filter's
/// `SPECIFIC_FILES`).
const SPECIFIC_FILES: usize = 2;
/// A size is distinctive if it's at least this and not a multiple of it.
const DISTINCTIVE: u64 = 64 << 10;

/// The biggest stored file list read for a signature: metainfo's own
/// limits (`Limits::DEFAULT`), which every list it parses is within, and
/// the store's cap on a decompressed list.
const BOUND: FilesBound = FilesBound {
    files: lodestar_metainfo::Limits::DEFAULT.max_files,
    path_bytes: lodestar_metainfo::Limits::DEFAULT.max_total_path_bytes as u64,
    segments: lodestar_metainfo::Limits::DEFAULT.max_total_path_segments as u64,
    raw_bytes: crate::compress::MAX_DECOMPRESSED,
};

/// A specific payload: CS-8a's key for it, with how many content files it
/// has and their size together, which a person can compare with what a
/// name claims. No sizes for one kept before V29.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Payload {
    pub sig: u64,
    pub files: Option<u64>,
    pub bytes: Option<u64>,
}

/// One whose sizes aren't known.
impl From<u64> for Payload {
    fn from(sig: u64) -> Payload {
        Payload {
            sig,
            files: None,
            bytes: None,
        }
    }
}

/// [`specific_sig`], with the payload's file count and size.
pub fn specific(sizes: Vec<u64>) -> Option<Payload> {
    let files = sizes.len() as u64;
    let bytes = sizes.iter().fold(0u64, |a, &s| a.saturating_add(s));
    specific_sig(sizes).map(|sig| Payload {
        sig,
        files: Some(files),
        bytes: Some(bytes),
    })
}

/// CS-8a's key for a payload whose content files (padding left out) have
/// these sizes, in any order: `None` when there are none or the payload
/// isn't specific.
pub fn specific_sig(sizes: Vec<u64>) -> Option<u64> {
    let total: u64 = sizes.iter().fold(0u64, |a, &s| a.saturating_add(s));
    let distinctive = sizes
        .iter()
        .filter(|&&s| s >= DISTINCTIVE && s % DISTINCTIVE != 0)
        .count();
    if total < SPECIFIC_BYTES && distinctive < SPECIFIC_FILES {
        return None;
    }
    lodestar_classify::payload::payload_sig_of_sizes(sizes)
}

/// What decides which of a stored torrent's flagged files count as
/// padding, from its row: its piece length, and whether it's a pure v2
/// torrent ([`crate::flags::V2`] without [`crate::flags::HYBRID`]).
pub fn layout(piece_len: u64, flags: i64) -> lodestar_classify::payload::Layout {
    lodestar_classify::payload::Layout::new(
        piece_len,
        flags & crate::flags::V2 != 0 && flags & crate::flags::HYBRID == 0,
    )
}

/// [`specific`] of a file list: the files
/// [`lodestar_classify::payload::honoured_padding`] counts as padding, by
/// `layout`, left out.
pub fn of_files(files: &[File], layout: lodestar_classify::payload::Layout) -> Option<Payload> {
    let padding = lodestar_classify::payload::honoured_padding(files, layout);
    specific(
        files
            .iter()
            .zip(padding)
            .filter(|(_, padding)| !padding)
            .map(|(f, _)| f.size)
            .collect(),
    )
}

/// Stored file lists a signature was wanted from that wouldn't read
/// ([`of_stored`]), since this process started.
static UNREADABLE: AtomicU64 = AtomicU64::new(0);

/// How many stored file lists a signature was wanted from wouldn't read
/// since this process started: their torrents were held or floored all
/// the same, without a signature.
pub fn unreadable_lists() -> u64 {
    UNREADABLE.load(Ordering::Relaxed)
}

/// [`specific`] of stored torrent `id`'s file list, only when this
/// node verified the whole list itself (`import::verified_whole`: no
/// partial list, no remote worker's unverified row, no import that
/// claims more than it is). `None` otherwise, or when the list won't read
/// (counted in [`unreadable_lists`]): the torrent is still held, only
/// without a signature. A database error is returned.
pub(crate) fn of_stored(
    tx: &Transaction<'_>,
    codec: &BlobCodec,
    id: i64,
) -> Result<Option<Payload>> {
    // A row already gone has nothing to read.
    let row: Option<(i64, i64)> = tx
        .prepare_cached("SELECT piece_len, flags FROM torrents WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((piece_len, flags)) = row else {
        return Ok(None);
    };
    if !crate::import::verified_whole(tx, id)? {
        return Ok(None);
    }
    let layout = layout(u64::try_from(piece_len).unwrap_or(0), flags);
    // Nor does one whose reading panics (a bug) keep the hold from being
    // written.
    let read = std::panic::AssertUnwindSafe(|| {
        #[cfg(test)]
        crate::tests::panic_where("list");
        let tree = crate::filter::files_bounded_in(tx, codec, id, &BOUND)?;
        Ok(tree.and_then(|t| of_files(&t.files, layout)))
    });
    match std::panic::catch_unwind(read).unwrap_or(Err(Error::Panicked)) {
        Ok(sig) => Ok(sig),
        Err(Error::Sqlite(e)) => Err(Error::Sqlite(e)),
        Err(_) => {
            UNREADABLE.fetch_add(1, Ordering::Relaxed);
            Ok(None)
        }
    }
}

/// Whether `conn`'s quarantine has the signature column (V20): a
/// rollback's copy may be older.
pub(crate) fn has_column(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('quarantine') WHERE name = 'sig')",
        [],
        |r| r.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A metainfo file at `path`, flagged as padding when `flag`.
    fn file(path: &str, size: u64, flag: bool) -> File {
        File {
            path: path.split('/').map(|s| s.as_bytes().to_vec()).collect(),
            size,
            attrs: if flag {
                lodestar_metainfo::FileAttrs::PADDING
            } else {
                lodestar_metainfo::FileAttrs::empty()
            },
            symlink_target: None,
            pieces_root: None,
            hashes: lodestar_metainfo::FileHashes::default(),
        }
    }

    /// A file list's key over the files that aren't padding
    /// (`lodestar_classify::payload::honoured_padding`).
    #[test]
    fn key_view() {
        const PL: u64 = 1 << 20;
        let a = 700_000_001;
        let pad = PL - a % PL;
        let padded = [
            file("f0", a, false),
            file(".pad/1", pad, true),
            file("f1", 81_233, false),
        ];
        assert_eq!(of_files(&padded, layout(PL, 0)), specific(vec![a, 81_233]));
        // Generated lists with a flagged file under another name.
        let mut seed: u64 = 0x5eed;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for _ in 0..16 {
            let sizes = [1 + next(1 << 30), 1 + next(1 << 30)];
            let flagged = [file("f0", sizes[0], false), file("f1", sizes[1], true)];
            assert_eq!(of_files(&flagged, layout(PL, 0)), specific(sizes.to_vec()));
        }
    }

    #[test]
    fn only_a_specific_payload_has_a_signature() {
        // Small, block-aligned or single-file: not specific.
        assert_eq!(specific_sig(vec![]), None);
        assert_eq!(specific_sig(vec![1, 2, 3]), None);
        assert_eq!(specific_sig(vec![DISTINCTIVE * 3, DISTINCTIVE]), None);
        assert_eq!(specific_sig(vec![DISTINCTIVE + 1]), None);
        assert_eq!(specific_sig(vec![SPECIFIC_BYTES - 1]), None);
        // Large enough, or two distinctive sizes: specific, in any order.
        let big = specific_sig(vec![SPECIFIC_BYTES]);
        assert!(big.is_some());
        let two = specific_sig(vec![DISTINCTIVE + 1, DISTINCTIVE + 7]);
        assert_eq!(two, specific_sig(vec![DISTINCTIVE + 7, DISTINCTIVE + 1]));
        assert_eq!(
            two,
            lodestar_classify::payload::payload_sig_of_sizes(vec![
                DISTINCTIVE + 1,
                DISTINCTIVE + 7
            ])
        );
    }
}
