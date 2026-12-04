//! The real-name judgment set in `bench/relevance/real` (M8-REL-2): it
//! loads, every judged key is in its own corpus, it passes its gate, and
//! the gate fails when a known-good result drops out of the results.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn set_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("relevance")
        .join("real")
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn relevance(dir: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_relevance"))
        .arg("--dir")
        .arg(dir)
        .args(extra)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn explain(o: &Output) -> String {
    format!(
        "{:?}\n{}\n{}",
        o.status,
        stdout(o),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// A copy of the set in a temporary folder, so a test can change it.
fn copy_of_set() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for f in ["corpus.txt", "judgments.txt", "baseline.txt"] {
        std::fs::copy(set_dir().join(f), tmp.path().join(f)).unwrap();
    }
    tmp
}

/// The torrent keys `corpus.txt` defines: the first word of each
/// unindented, non-comment line.
fn corpus_keys(corpus: &str) -> HashSet<String> {
    corpus
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter(|l| !l.starts_with(char::is_whitespace))
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .collect()
}

/// The set is checked here on its own terms, independently of the bin's
/// parser: enough queries to measure, every judged key in the corpus, the
/// sources recorded, and `x` used only where the query negates a word.
#[test]
fn the_set_is_well_formed() {
    let dir = set_dir();
    let keys = corpus_keys(&read(&dir, "corpus.txt"));
    assert!(keys.len() >= 80, "{} torrents", keys.len());
    let mut queries = 0;
    let mut query = String::new();
    for (n, line) in read(&dir, "judgments.txt").lines().enumerate() {
        if let Some(q) = line.strip_prefix("? ") {
            queries += 1;
            query = q.to_string();
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(grade @ ("0" | "1" | "2" | "3" | "x")) = words.next() else {
            continue;
        };
        if grade == "x" {
            assert!(
                query.split_whitespace().any(|w| w.starts_with('-')),
                "judgments.txt:{}: x in {query:?}, which negates nothing",
                n + 1
            );
        }
        for key in words {
            assert!(
                keys.contains(key),
                "judgments.txt:{}: {key} is not in corpus.txt",
                n + 1
            );
        }
    }
    assert!(queries >= 40, "{queries} queries");
    let sources = read(&dir, "SOURCES.md");
    assert!(
        sources.contains("| Licence |"),
        "SOURCES.md has no licence table"
    );
}

#[test]
fn the_committed_set_passes_its_gate() {
    let o = relevance(&set_dir(), &["--gate"]);
    assert!(o.status.success(), "{}", explain(&o));
    let out = stdout(&o);
    assert!(out.contains("forbidden   0 queries"), "{out}");
    assert!(out.contains("PASS"), "{out}");
}

/// Renaming the 1922 Nosferatu leaves the query "nosferatu" with nothing
/// to find. The baseline's `inputs` line is refreshed for the changed
/// corpus, so the NDCG floor, not the changed-inputs check, is what fails.
#[test]
fn the_gate_fails_when_a_known_good_result_drops_out() {
    let tmp = copy_of_set();
    let dir = tmp.path();
    let corpus = read(dir, "corpus.txt");
    let line = "nosf | 812M | Nosferatu (1922).webm";
    assert!(corpus.contains(line), "the corpus no longer has {line:?}");
    let renamed = corpus.replace(line, "nosf | 812M | Untitled (1922).webm");
    std::fs::write(dir.join("corpus.txt"), renamed).unwrap();

    let committed = read(dir, "baseline.txt");
    let written = relevance(dir, &["--write-baseline"]);
    assert!(written.status.success(), "{}", explain(&written));
    let inputs = |b: &str| {
        b.lines()
            .find(|l| l.starts_with("inputs "))
            .unwrap()
            .to_string()
    };
    let new_inputs = inputs(&read(dir, "baseline.txt"));
    assert_ne!(new_inputs, inputs(&committed));
    let floor = committed.replace(&inputs(&committed), &new_inputs);
    std::fs::write(dir.join("baseline.txt"), floor).unwrap();

    let o = relevance(dir, &["--gate"]);
    assert!(!o.status.success(), "{}", explain(&o));
    let out = stdout(&o);
    let verdict = out
        .lines()
        .find(|l| l.contains("baseline    NDCG@10"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(verdict.ends_with("FAIL"), "{out}");
    assert!(!out.contains("changed since the baseline"), "{out}");
}
