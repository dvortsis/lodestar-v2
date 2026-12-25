//! zstd compression for small blobs, with versioned trained dictionaries.
//!
//! File-tree blobs are a few hundred bytes, far too small for zstd to learn
//! anything from a single blob. A dictionary trained on a sample of real
//! blobs supplies the shared vocabulary (release-name tokens, extensions,
//! common folder names), which is where most of the size saving comes from.
//! Dictionaries are never deleted: every blob records the dictionary it was
//! written with.

use std::collections::HashMap;
use std::io::{self, Read};

use zstd::bulk::{Compressor, Decompressor};
use zstd::zstd_safe::{CParameter, DParameter};

/// How a blob is stored (the `codec` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// Stored as is: compression wouldn't have made it smaller.
    Raw = 0,
    /// zstd, optionally with the dictionary in the `dict_id` column.
    Zstd = 1,
}

impl Codec {
    pub fn from_id(id: i64) -> Option<Codec> {
        match id {
            0 => Some(Codec::Raw),
            1 => Some(Codec::Zstd),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compressed {
    pub codec: Codec,
    pub dict_id: Option<i64>,
    pub data: Vec<u8>,
}

/// Decompressed blobs larger than this are refused, on every read from
/// the store. It holds the largest file list metainfo's limits allow: its
/// names are within the 32 MiB of paths metainfo allows, and each of at
/// most 200,000 files adds its size, attributes and hashes. zstd sizes its
/// buffer from the frame's recorded size, so a blob that records more than
/// this is refused before anything is allocated.
pub const MAX_DECOMPRESSED: usize = 64 << 20;

/// Stored blobs larger than this are refused before they're decompressed:
/// no codec stores [`MAX_DECOMPRESSED`] bytes in more (zstd's worst case adds
/// well under 1/128 of the input, plus a fixed header).
pub const MAX_STORED: usize = MAX_DECOMPRESSED + (MAX_DECOMPRESSED >> 7) + (64 << 10);

/// The largest window a stored frame may ask for (log2): what
/// [`MAX_DECOMPRESSED`] bytes need.
const MAX_WINDOW_LOG: u32 = usize::BITS - (MAX_DECOMPRESSED - 1).leading_zeros();

/// The magic number that opens a zstd frame.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Whether `data` is exactly one zstd frame, as this crate's encoders write
/// it. Reads the frame and block headers only. Every zstd read in the store
/// checks this before it builds a decoder.
pub(crate) fn is_single_zstd_frame(data: &[u8]) -> bool {
    data.starts_with(&ZSTD_MAGIC)
        && zstd::zstd_safe::find_frame_compressed_size(data) == Ok(data.len())
}

/// The text of the error for a zstd blob that [`is_single_zstd_frame`]
/// refuses.
pub(crate) const NOT_ONE_FRAME: &str = "blob isn't a single zstd frame";

/// The error for a zstd blob that [`is_single_zstd_frame`] refuses: the
/// kind zstd's own error for a corrupt blob has.
fn not_one_frame() -> io::Error {
    io::Error::other(NOT_ONE_FRAME)
}

/// Compression contexts plus every known dictionary. One per connection;
/// contexts are reused across calls because building one (especially at
/// high levels) costs more than compressing a small blob.
pub struct BlobCodec {
    level: i32,
    dicts: HashMap<i64, Vec<u8>>,
    active: Option<i64>,
    compressor: Option<(Option<i64>, Compressor<'static>)>,
    decompressors: HashMap<Option<i64>, Decompressor<'static>>,
    /// Blobs over [`BOUNDED_FROM`] are compressed within
    /// [`BOUNDED_CONTEXT`] ([`BlobCodec::bounded`]).
    bounded: bool,
}

/// Blobs a bounded codec compresses in a context of its own are over this.
pub const BOUNDED_FROM: usize = 128 << 10;
/// The most a bounded codec's context takes while it compresses, with a
/// dictionary or without. zstd's memory isn't Rust's, so no count of what
/// the program allocates shows it: its contexts are asked for their size.
pub const BOUNDED_CONTEXT: usize = 5 << 20;
/// The most of it a bounded codec keeps for the next blob. A larger context
/// is let go at once.
pub const KEPT_CONTEXT: usize = 2 << 20;

/// A compressor that stays within [`BOUNDED_CONTEXT`] whatever it's given:
/// every blob it writes reads as any other. Its tables are smaller than the
/// level's own; its window isn't, so names that repeat far apart are still
/// found. No dictionary: a blob this large gains nothing from one.
fn bounded_compressor(level: i32) -> io::Result<Compressor<'static>> {
    let mut c = Compressor::new(level)?;
    c.set_parameter(CParameter::HashLog(17))?;
    c.set_parameter(CParameter::ChainLog(18))?;
    c.set_parameter(CParameter::ChecksumFlag(false))?;
    Ok(c)
}

/// What's kept of `raw` compressed to `data`: whichever is smaller.
fn smaller(raw: &[u8], mut data: Vec<u8>, dict_id: Option<i64>) -> Compressed {
    if data.len() < raw.len() {
        // Made for the worst case: what's kept is what it took.
        data.shrink_to_fit();
        Compressed {
            codec: Codec::Zstd,
            dict_id,
            data,
        }
    } else {
        drop(data);
        Compressed {
            codec: Codec::Raw,
            dict_id: None,
            data: raw.to_vec(),
        }
    }
}

impl std::fmt::Debug for BlobCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobCodec")
            .field("level", &self.level)
            .field("dicts", &self.dicts.keys().collect::<Vec<_>>())
            .field("active", &self.active)
            .finish()
    }
}

impl BlobCodec {
    pub fn new(level: i32) -> BlobCodec {
        BlobCodec {
            level,
            dicts: HashMap::new(),
            active: None,
            compressor: None,
            decompressors: HashMap::new(),
            bounded: false,
        }
    }

    /// The codec with what it takes to compress bounded, for a machine with
    /// little memory: a large blob comes out slightly larger.
    pub(crate) fn bounded(mut self) -> BlobCodec {
        self.bounded = true;
        self
    }

    pub fn add_dict(&mut self, id: i64, dict: Vec<u8>) {
        self.dicts.insert(id, dict);
    }

    /// Selects the dictionary new blobs are compressed with.
    pub fn set_active(&mut self, id: Option<i64>) {
        assert!(
            id.is_none_or(|id| self.dicts.contains_key(&id)),
            "unknown dictionary {id:?}"
        );
        self.active = id;
    }

    pub fn active(&self) -> Option<i64> {
        self.active
    }

    pub fn has_dict(&self, id: i64) -> bool {
        self.dicts.contains_key(&id)
    }

    /// A codec with the same dictionaries and level but its own contexts,
    /// for compressing on another thread or machine (the prepare step,
    /// §19.4).
    pub fn fork(&self) -> BlobCodec {
        BlobCodec {
            level: self.level,
            dicts: self.dicts.clone(),
            active: self.active,
            compressor: None,
            decompressors: HashMap::new(),
            bounded: self.bounded,
        }
    }

    pub fn compress(&mut self, raw: &[u8]) -> io::Result<Compressed> {
        if self.bounded && raw.len() > BOUNDED_FROM {
            // Let go at once, not kept beside what follows.
            let data = bounded_compressor(self.level)?.compress(raw)?;
            return Ok(smaller(raw, data, None));
        }
        let active = self.active;
        if self.compressor.as_ref().is_none_or(|(id, _)| *id != active) {
            let mut c = match active {
                Some(id) => Compressor::with_dictionary(self.level, &self.dicts[&id])?,
                None => Compressor::new(self.level)?,
            };
            // The dict_id column already says which dictionary to use.
            c.set_parameter(CParameter::DictIdFlag(false))?;
            c.set_parameter(CParameter::ChecksumFlag(false))?;
            self.compressor = Some((active, c));
        }
        let (_, c) = self.compressor.as_mut().expect("just set");
        let data = c.compress(raw)?;
        if self.bounded && c.context_mut().sizeof() > KEPT_CONTEXT {
            self.compressor = None;
        }
        Ok(smaller(raw, data, active))
    }

    /// A stored blob's bytes, refusing one stored in more than
    /// [`MAX_STORED`], one over [`MAX_DECOMPRESSED`], or one whose frame
    /// asks for a wider window than that needs.
    pub fn decompress(
        &mut self,
        codec: Codec,
        dict_id: Option<i64>,
        data: &[u8],
    ) -> io::Result<Vec<u8>> {
        match codec {
            Codec::Raw if data.len() > MAX_DECOMPRESSED => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blob over its cap",
            )),
            Codec::Raw => Ok(data.to_vec()),
            Codec::Zstd if data.len() > MAX_STORED => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blob over its cap",
            )),
            Codec::Zstd if !is_single_zstd_frame(data) => Err(not_one_frame()),
            Codec::Zstd => {
                if !self.decompressors.contains_key(&dict_id) {
                    let mut d = match dict_id {
                        Some(id) => {
                            let dict = self.dicts.get(&id).ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::NotFound,
                                    format!("zstd dictionary {id} is missing"),
                                )
                            })?;
                            Decompressor::with_dictionary(dict)?
                        }
                        None => Decompressor::new()?,
                    };
                    d.set_parameter(DParameter::WindowLogMax(MAX_WINDOW_LOG))?;
                    self.decompressors.insert(dict_id, d);
                }
                self.decompressors
                    .get_mut(&dict_id)
                    .expect("just inserted")
                    .decompress(data, MAX_DECOMPRESSED)
            }
        }
    }
}

impl BlobCodec {
    /// [`decompress`](Self::decompress) for a blob from another machine,
    /// refusing one that holds more than `max` bytes. Read as a stream, so
    /// no more than `max + 1` bytes are ever produced or allocated, however
    /// large the blob claims to be (a worker's blob, WK-9).
    pub fn decompress_capped(
        &self,
        codec: Codec,
        dict_id: Option<i64>,
        data: &[u8],
        max: usize,
    ) -> io::Result<Vec<u8>> {
        let too_large = || io::Error::new(io::ErrorKind::InvalidData, "blob over its cap");
        match codec {
            Codec::Raw if data.len() > max => Err(too_large()),
            Codec::Raw => Ok(data.to_vec()),
            Codec::Zstd if !is_single_zstd_frame(data) => Err(not_one_frame()),
            Codec::Zstd => {
                let dict: &[u8] = match dict_id {
                    Some(id) => self.dicts.get(&id).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("zstd dictionary {id} is missing"),
                        )
                    })?,
                    None => &[],
                };
                let mut decoder =
                    zstd::stream::read::Decoder::with_dictionary(data, dict)?.single_frame();
                // The window a frame may ask for: what `max` bytes need, at
                // least 1 MiB (a dictionary widens a small blob's window),
                // never zstd's default 128 MiB.
                let window = usize::BITS - max.saturating_sub(1).leading_zeros();
                decoder.window_log_max(window.clamp(20, 27))?;
                let mut out = Vec::new();
                decoder.take(max as u64 + 1).read_to_end(&mut out)?;
                if out.len() > max {
                    return Err(too_large());
                }
                Ok(out)
            }
        }
    }
}

/// Trains a dictionary from sample blobs. Needs a few hundred samples to be
/// worthwhile; zstd fails outright on too little data.
pub fn train(samples: &[Vec<u8>], max_size: usize) -> io::Result<Vec<u8>> {
    zstd::dict::from_samples(samples, max_size)
}

/// Inputs that [`is_single_zstd_frame`](super::is_single_zstd_frame)
/// refuses, for the store's tests.
#[cfg(test)]
pub(crate) mod foreign_blobs {
    /// Every input the check refuses, each built around `frame`, a frame
    /// this store's encoder wrote, with a label.
    pub(crate) fn refused(frame: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
        let skippable = |inner: &[u8]| {
            let mut v = vec![0x50, 0x2A, 0x4D, 0x18, 4, 0, 0, 0, 1, 2, 3, 4];
            v.extend_from_slice(inner);
            v
        };
        let mut changed = frame.to_vec();
        changed[0] = 0x27;
        vec![
            ("changed magic", changed.clone()),
            ("changed magic after a frame", [frame, &changed].concat()),
            ("skippable frame first", skippable(frame)),
            ("skippable frame alone", skippable(&[])),
            (
                "skippable frame after a frame",
                [frame, &skippable(&[])].concat(),
            ),
            ("two frames", [frame, frame].concat()),
            ("trailing bytes", [frame, &[0][..]].concat()),
            ("cut short", frame[..frame.len() - 1].to_vec()),
            ("magic only", frame[..4].to_vec()),
            ("empty", Vec::new()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(i: usize) -> Vec<u8> {
        format!(
            "Some.Show.Name.S01E{i:02}.1080p.WEB-DL.DDP5.1.H.264-GROUP.mkv \
             Some.Show.Name.S01E{i:02}.1080p.WEB-DL.DDP5.1.H.264-GROUP.nfo {}",
            i * 7919
        )
        .into_bytes()
    }

    /// About `len` bytes of names, as a file tree holds.
    fn names(len: usize) -> Vec<u8> {
        let mut x = 0x9e37_79b9_7f4a_7c15_u64;
        let mut out = Vec::new();
        while out.len() < len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let word = ["Pilot", "Winter", "Return", "Garden"][(x % 4) as usize];
            out.extend(format!("{word}.E{:02}.{:x}.mkv", x % 24, x % 65_536).bytes());
        }
        out
    }

    /// The memory zstd takes isn't Rust's: only its context tells it. At the
    /// level a worker uses, a small blob's is kept, and a large one's is
    /// bounded and let go.
    #[test]
    fn a_bounded_codecs_context_stays_small() {
        const LEVEL: i32 = 19;
        for len in [BOUNDED_FROM + 1, 600_000, 4 << 20] {
            let mut c = bounded_compressor(LEVEL).unwrap();
            c.compress(&names(len)).unwrap();
            let context = c.context_mut().sizeof();
            assert!(context <= BOUNDED_CONTEXT, "{len}: {context}");
            assert!(context > 0);
        }
        let samples: Vec<Vec<u8>> = (0..2_000).map(|n| names(200 + n)).collect();
        let dict = train(&samples, 112_640).unwrap();
        let mut codec = BlobCodec::new(LEVEL).bounded();
        codec.add_dict(1, dict);
        codec.set_active(Some(1));
        for len in [900, 30_000, BOUNDED_FROM - 100, 4 << 20] {
            let raw = names(len);
            let z = codec.compress(&raw).unwrap();
            assert_eq!(z.dict_id.is_none(), raw.len() > BOUNDED_FROM, "{len}");
            let back = codec.decompress(z.codec, z.dict_id, &z.data).unwrap();
            assert!(back == raw);
            let kept = |c: &mut BlobCodec| {
                let c = c.compressor.as_mut();
                c.map_or(0, |(_, c)| c.context_mut().sizeof())
            };
            assert!(kept(&mut codec) <= KEPT_CONTEXT, "{len}");
            assert_eq!(
                kept(&mut codec) > 0,
                len == 900,
                "{len}: a usual one's is kept"
            );
            // Unbounded, the same blob shows what the one just used took.
            if raw.len() <= BOUNDED_FROM {
                let mut whole = codec.fork();
                whole.bounded = false;
                whole.compress(&raw).unwrap();
                let took = kept(&mut whole);
                assert!(took <= BOUNDED_CONTEXT, "{len}: {took}");
            }
        }
    }

    /// Only a large blob differs from what the store's own codec writes, and
    /// that by a few percent.
    #[test]
    fn bounding_a_codec_changes_large_blobs_alone() {
        let (mut store, mut bounded) = (BlobCodec::new(19), BlobCodec::new(19).bounded());
        for len in [1, 900, 30_000, BOUNDED_FROM - 100] {
            let raw = names(len);
            assert_eq!(
                store.compress(&raw).unwrap(),
                bounded.compress(&raw).unwrap()
            );
        }
        // Names once each, and the same ones in several folders.
        for raw in [names(2 << 20), names(500_000).repeat(4)] {
            let (a, b) = (
                store.compress(&raw).unwrap(),
                bounded.compress(&raw).unwrap(),
            );
            let (full, len) = (a.data.len(), b.data.len());
            assert!(len <= full + full / 20, "{len} against {full}");
            assert!(store.decompress(b.codec, b.dict_id, &b.data).unwrap() == raw);
        }
    }

    #[test]
    fn roundtrip_without_dict() {
        let mut c = BlobCodec::new(3);
        let raw = sample(1).repeat(4);
        let z = c.compress(&raw).unwrap();
        assert_eq!(z.codec, Codec::Zstd);
        assert_eq!(z.dict_id, None);
        assert!(z.data.len() < raw.len());
        assert_eq!(c.decompress(z.codec, z.dict_id, &z.data).unwrap(), raw);
    }

    #[test]
    fn incompressible_data_is_stored_raw() {
        let mut c = BlobCodec::new(3);
        let z = c.compress(b"ab").unwrap();
        assert_eq!(z.codec, Codec::Raw);
        assert_eq!(c.decompress(z.codec, z.dict_id, &z.data).unwrap(), b"ab");
    }

    #[test]
    fn dictionary_helps_small_blobs() {
        let samples: Vec<_> = (0..1000).map(sample).collect();
        let dict = train(&samples, 16 << 10).unwrap();
        let mut plain = BlobCodec::new(19);
        let mut with_dict = BlobCodec::new(19);
        with_dict.add_dict(7, dict);
        with_dict.set_active(Some(7));
        let raw = sample(1234);
        let a = plain.compress(&raw).unwrap();
        let b = with_dict.compress(&raw).unwrap();
        assert_eq!(b.dict_id, Some(7));
        assert!(
            b.data.len() * 2 < a.data.len(),
            "{} vs {}",
            b.data.len(),
            a.data.len()
        );
        assert_eq!(
            with_dict.decompress(b.codec, b.dict_id, &b.data).unwrap(),
            raw
        );
        // Older blobs stay readable after switching dictionaries.
        with_dict.set_active(None);
        let c = with_dict.compress(&raw).unwrap();
        assert_eq!(
            with_dict.decompress(c.codec, c.dict_id, &c.data).unwrap(),
            raw
        );
        assert_eq!(
            with_dict.decompress(b.codec, b.dict_id, &b.data).unwrap(),
            raw
        );
    }

    #[test]
    fn missing_dictionary_and_garbage_are_errors() {
        let mut c = BlobCodec::new(3);
        assert!(c.decompress(Codec::Zstd, Some(1), b"xxxx").is_err());
        assert!(
            c.decompress(Codec::Zstd, None, b"definitely not zstd")
                .is_err()
        );
    }

    /// A blob is read only within [`MAX_DECOMPRESSED`]: one exactly at the
    /// cap reads back, one a byte over it doesn't, whatever its codec; and
    /// a zstd blob stored in more than [`MAX_STORED`] isn't decoded.
    #[test]
    fn a_decompress_stays_within_its_cap() {
        let mut codec = BlobCodec::new(1);
        let at = vec![7u8; MAX_DECOMPRESSED];
        let over = vec![7u8; MAX_DECOMPRESSED + 1];
        let z = |raw: &[u8]| zstd::bulk::compress(raw, 1).unwrap();
        assert_eq!(
            codec.decompress(Codec::Zstd, None, &z(&at)).unwrap().len(),
            MAX_DECOMPRESSED
        );
        assert!(codec.decompress(Codec::Zstd, None, &z(&over)).is_err());
        assert!(codec.decompress(Codec::Raw, None, &at).is_ok());
        assert!(codec.decompress(Codec::Raw, None, &over).is_err());
        // A zstd blob stored in more than the cap needs isn't decoded.
        let stored = vec![0u8; MAX_STORED + 1];
        let refused = codec.decompress(Codec::Zstd, None, &stored).unwrap_err();
        assert_eq!(refused.to_string(), "blob over its cap");
    }

    /// A zstd bomb (a few KiB that would expand to 1 GiB) is refused at the
    /// cap, having produced at most the cap and one byte: the decoder is a
    /// stream read through `take`, never sized from the frame's own claim.
    #[test]
    fn a_capped_decompress_refuses_a_bomb_at_its_cap() {
        let mut codec = BlobCodec::new(19);
        let mut bomb = Vec::new();
        {
            // A window the cap allows, so it's the stream cap that stops it.
            let mut enc = zstd::stream::write::Encoder::new(&mut bomb, 19).unwrap();
            enc.window_log(20).unwrap();
            let zeros = vec![0u8; 1 << 20];
            for _ in 0..1024 {
                std::io::Write::write_all(&mut enc, &zeros).unwrap();
            }
            enc.finish().unwrap();
        }
        assert!(bomb.len() < 64 << 10, "{} bytes", bomb.len());
        let start = std::time::Instant::now();
        let err = codec
            .decompress_capped(Codec::Zstd, None, &bomb, 1 << 20)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // Stopped at the cap: nowhere near the time 1 GiB would take.
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // Raw blobs are capped too; a known size passes exactly.
        assert!(
            codec
                .decompress_capped(Codec::Raw, None, &[1; 9], 8)
                .is_err()
        );
        assert_eq!(
            codec
                .decompress_capped(Codec::Raw, None, &[1; 8], 8)
                .unwrap()
                .len(),
            8
        );
        let small = codec.compress(&sample(3)).unwrap();
        let out = codec
            .decompress_capped(small.codec, small.dict_id, &small.data, sample(3).len())
            .unwrap();
        assert_eq!(out, sample(3));
        // A dictionary nobody shipped is refused, not guessed.
        assert_eq!(
            codec
                .decompress_capped(Codec::Zstd, Some(42), &small.data, 1 << 20)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    /// A frame that asks for a 128 MiB window (and states no size) is
    /// refused before the window is allocated: the window is capped by
    /// what the blob's own cap needs.
    #[test]
    fn a_capped_decompress_refuses_a_huge_window() {
        let mut frame = Vec::new();
        {
            let mut enc = zstd::stream::write::Encoder::new(&mut frame, 3).unwrap();
            enc.window_log(27).unwrap();
            enc.include_contentsize(false).unwrap();
            std::io::Write::write_all(&mut enc, &sample(1)).unwrap();
            enc.finish().unwrap();
        }
        let codec = BlobCodec::new(3);
        assert!(
            codec
                .decompress_capped(Codec::Zstd, None, &frame, 1 << 20)
                .is_err()
        );
        // The same bytes with a window that fits are read as usual.
        let mut small = Vec::new();
        {
            let mut enc = zstd::stream::write::Encoder::new(&mut small, 3).unwrap();
            enc.window_log(20).unwrap();
            std::io::Write::write_all(&mut enc, &sample(1)).unwrap();
            enc.finish().unwrap();
        }
        assert_eq!(
            codec
                .decompress_capped(Codec::Zstd, None, &small, 1 << 20)
                .unwrap(),
            sample(1)
        );
    }

    #[test]
    fn a_blob_the_store_did_not_write_is_refused() {
        let mut c = BlobCodec::new(3);
        let raw = sample(1).repeat(4);
        let z = c.compress(&raw).unwrap();
        assert_eq!(z.codec, Codec::Zstd);
        assert!(is_single_zstd_frame(&z.data));
        for (what, data) in foreign_blobs::refused(&z.data) {
            assert!(!is_single_zstd_frame(&data), "{what}");
            let err = c.decompress(Codec::Zstd, None, &data).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Other, "{what}");
            assert_eq!(err.to_string(), NOT_ONE_FRAME, "{what}");
            let err = c
                .decompress_capped(Codec::Zstd, None, &data, MAX_DECOMPRESSED)
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Other, "{what}");
            assert_eq!(err.to_string(), NOT_ONE_FRAME, "{what}");
        }
        // The frame itself still reads, at both sites.
        assert_eq!(c.decompress(Codec::Zstd, None, &z.data).unwrap(), raw);
        assert_eq!(
            c.decompress_capped(Codec::Zstd, None, &z.data, raw.len())
                .unwrap(),
            raw
        );
    }

    #[test]
    fn a_blob_with_a_dictionary_still_reads() {
        let samples: Vec<Vec<u8>> = (0..400).map(sample).collect();
        let dict = train(&samples, 4096).unwrap();
        let mut c = BlobCodec::new(3);
        c.add_dict(1, dict);
        c.set_active(Some(1));
        let raw = sample(7);
        let z = c.compress(&raw).unwrap();
        assert_eq!(z.codec, Codec::Zstd);
        assert!(is_single_zstd_frame(&z.data));
        for (what, data) in foreign_blobs::refused(&z.data) {
            assert!(
                c.decompress(Codec::Zstd, z.dict_id, &data).is_err(),
                "{what}"
            );
            assert!(
                c.decompress_capped(Codec::Zstd, z.dict_id, &data, MAX_DECOMPRESSED)
                    .is_err(),
                "{what}"
            );
        }
        assert_eq!(c.decompress(z.codec, z.dict_id, &z.data).unwrap(), raw);
    }
}
