//! The node's parse pool ([`lodestar_sources::parse`]), re-exported where
//! the pipeline's stages and tests have always found it.

pub use lodestar_sources::parse::*;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A v1 info dict written straight to bytes: `files` files of `segs`
    /// path segments of `seg` bytes each (after a unique first one), a
    /// name of `name` bytes and `pieces` bytes of piece hashes.
    pub(crate) fn dict(
        files: usize,
        segs: usize,
        seg: usize,
        name: usize,
        pieces: usize,
    ) -> Vec<u8> {
        let mut out = b"d5:filesl".to_vec();
        for i in 0..files {
            out.extend_from_slice(b"d6:lengthi1e4:pathl");
            let id = i.to_string();
            out.extend_from_slice(format!("{}:{id}", id.len()).as_bytes());
            for _ in 0..segs {
                out.extend_from_slice(format!("{seg}:").as_bytes());
                out.extend(std::iter::repeat_n(b'a', seg));
            }
            out.extend_from_slice(b"ee");
        }
        out.extend_from_slice(format!("e4:name{name}:").as_bytes());
        out.extend(std::iter::repeat_n(b'n', name));
        out.extend_from_slice(b"12:piece lengthi16384e6:pieces");
        out.extend_from_slice(format!("{pieces}:").as_bytes());
        out.extend(std::iter::repeat_n(0u8, pieces));
        out.push(b'e');
        out
    }

    /// The main pool's floor holds the largest upload, whatever the fetch
    /// bound.
    #[test]
    fn the_floor_holds_the_largest_upload() {
        let upload = &crate::local_torrent::LIMITS;
        assert!(reserve(upload, crate::local_torrent::MAX_BYTES) <= main_floor());
        assert!(
            Parses::main(1 << 20)
                .reserve_for(upload, crate::local_torrent::MAX_BYTES)
                .is_ok()
        );
    }
}
