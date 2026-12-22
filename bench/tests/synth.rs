//! The generator's two profiles (X-bench-open-vocab).

use std::collections::HashSet;

use lodestar_bench::synth::{
    Generator, Kind, OPEN_FILES_MEAN, OPEN_LIST_SHARE, OPEN_SHORT_MEAN, SynthTorrent,
};
use lodestar_bencode::{OwnedValue, decode, to_vec};
use lodestar_metainfo::Info;
use sha2::{Digest, Sha256};

fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn digest(rows: impl Iterator<Item = SynthTorrent>) -> String {
    let mut h = Sha256::new();
    for t in rows {
        h.update((t.info.len() as u64).to_le_bytes());
        h.update(&t.info);
        h.update(t.discovered_at.to_le_bytes());
    }
    hex(h)
}

/// Takes the sizes out of an info dictionary. They come from `ln` and `exp`,
/// which may differ in the last bit between platforms, and that bit moves a
/// padding file's length and name with it. Lengths add up in `total`; the
/// piece placeholders, which only count pieces, are dropped.
fn strip_sizes(v: &mut OwnedValue, total: &mut u64) {
    match v {
        OwnedValue::Dict(d) => {
            let padding = matches!(d.get(&b"attr"[..]), Some(OwnedValue::Bytes(a)) if a == b"p");
            if padding {
                d.remove(&b"path"[..]);
                d.remove(&b"length"[..]);
            }
            if let Some(OwnedValue::Int(n)) = d.remove(&b"length"[..]) {
                *total += n as u64;
            }
            d.remove(&b"pieces"[..]);
            for v in d.values_mut() {
                strip_sizes(v, total);
            }
        }
        OwnedValue::List(l) => l.iter_mut().for_each(|v| strip_sizes(v, total)),
        _ => {}
    }
}

/// Both values were recorded by running this code against `synth.rs` as it
/// was before the open profile (main at 830f91e5): the size gate's numbers
/// stand on this stream. Changing it means raising `synth::VERSION` too.
/// Everything but the sizes must match exactly; their sum may be off by the
/// last bit of a few.
#[test]
fn the_default_stream_is_unchanged() {
    const SHAPE: &str = "2fa0bc028b523bd8fa6acd8f16afa9046141d3445f9f2f73843c7b35c60fb0bd";
    const BYTES: u64 = 54_364_855_860_723;
    let mut h = Sha256::new();
    let mut total = 0;
    for t in Generator::new(7).take(5000) {
        let mut info = decode(&t.info).unwrap().to_owned_value();
        strip_sizes(&mut info, &mut total);
        let info = to_vec(&info);
        h.update((info.len() as u64).to_le_bytes());
        h.update(&info);
        h.update(t.discovered_at.to_le_bytes());
    }
    assert_eq!(hex(h), SHAPE);
    assert!(
        total.abs_diff(BYTES) < 100_000,
        "{total} bytes, not {BYTES}"
    );
}

#[test]
fn the_open_stream_depends_only_on_the_seed() {
    let first = digest(Generator::open_vocab(7).take(2000));
    assert_eq!(first, digest(Generator::open_vocab(7).take(2000)));
    assert_ne!(first, digest(Generator::open_vocab(8).take(2000)));
}

#[test]
fn the_open_profile_mixes_long_and_short_lists() {
    const ROWS: usize = 5000;
    // (rows, files) for the full lists and the short ones.
    let (mut full, mut short) = ((0, 0), (0, 0));
    let mut longest = 0;
    let mut words = HashSet::new();
    for open in Generator::open_vocab(7).take(ROWS) {
        let info = Info::parse(&open.info).expect("an open row parses");
        let tally = match open.kind {
            Kind::OpenList => &mut full,
            Kind::OpenShort => &mut short,
            other => panic!("an open row of kind {other:?}"),
        };
        tally.0 += 1;
        tally.1 += info.files.len();
        longest = longest.max(info.files.len());
        for f in &info.files {
            let path = f.path.join(&b'/');
            let path = String::from_utf8_lossy(&path);
            words.extend(
                path.split(|c: char| !c.is_alphabetic())
                    .map(str::to_lowercase),
            );
        }
    }
    let share = full.0 as f64 / ROWS as f64;
    assert!((share - OPEN_LIST_SHARE).abs() < 0.03, "share {share}");
    for ((rows, files), want) in [(full, OPEN_FILES_MEAN), (short, OPEN_SHORT_MEAN)] {
        let mean = files as f64 / rows as f64;
        assert!((mean - want).abs() < want * 0.2, "mean {mean} for {want}");
    }
    assert!(longest > 500, "no heavy tail: longest {longest}");
    // A closed list would stay in the hundreds.
    assert!(words.len() > 8_000, "only {} words", words.len());
}
