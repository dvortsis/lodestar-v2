//! The generator's two profiles (X-bench-open-vocab).

use std::collections::HashSet;

use lodestar_bench::synth::{Generator, Kind, OPEN_FILES_MEAN, OPEN_LIST_SHARE, SynthTorrent};
use lodestar_metainfo::Info;
use sha2::{Digest, Sha256};

fn digest(rows: impl Iterator<Item = SynthTorrent>) -> String {
    let mut h = Sha256::new();
    for t in rows {
        h.update((t.info.len() as u64).to_le_bytes());
        h.update(&t.info);
        h.update(t.discovered_at.to_le_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Taken from the generator before the open profile was added: the size
/// gate's numbers stand on this stream. Changing it means raising
/// `synth::VERSION` too.
#[test]
fn the_default_stream_is_unchanged() {
    assert_eq!(
        digest(Generator::new(7).take(5000)),
        "8e1e4560e0bb68ded0c726f93d458dd6b318442534becd6822ddd3b6f1f425a0"
    );
}

#[test]
fn the_open_stream_depends_only_on_the_seed() {
    let first = digest(Generator::open_vocab(7).take(2000));
    assert_eq!(first, digest(Generator::open_vocab(7).take(2000)));
    assert_ne!(first, digest(Generator::open_vocab(8).take(2000)));
}

#[test]
fn the_open_profile_replaces_its_share_with_long_lists() {
    const ROWS: usize = 5000;
    let (mut lists, mut files, mut longest) = (0, 0, 0);
    let mut words = HashSet::new();
    for (open, plain) in Generator::open_vocab(7).zip(Generator::new(7)).take(ROWS) {
        assert_eq!(open.discovered_at, plain.discovered_at);
        if open.kind != Kind::OpenList {
            assert_eq!(open.info, plain.info, "a kept row is the default's");
            continue;
        }
        let info = Info::parse(&open.info).expect("an open row parses");
        lists += 1;
        files += info.files.len();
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
    let share = lists as f64 / ROWS as f64;
    assert!((share - OPEN_LIST_SHARE).abs() < 0.03, "share {share}");
    let mean = files as f64 / lists as f64;
    assert!(
        (mean - OPEN_FILES_MEAN).abs() < OPEN_FILES_MEAN * 0.2,
        "mean {mean}"
    );
    assert!(longest > 500, "no heavy tail: longest {longest}");
    // A closed list would stay in the hundreds.
    assert!(words.len() > 10_000, "only {} words", words.len());
}
