//! Every read of a stored torrent that serves it goes through the store's
//! serving read (`Store::torrent`, which leaves out a torrent that isn't
//! served) or, in SQL of its own, filters `flags::UNSERVED`. A source
//! scan pins the two ways around it:
//! - `Store::torrent_any` is called only from the pipeline's own work
//!   (judging, enrichment, the privacy and adult checks) and the store;
//! - outside `crates/store`, code that reads `torrents` in SQL either
//!   filters `UNSERVED` or is listed here, with what it reads.
//!
//! A new caller fails here until it's listed, so none skips the serving
//! read quietly.

use std::path::{Path, PathBuf};

/// Files that may call `torrent_any`, as paths under `crates/`.
const TORRENT_ANY: &[&str] = &[
    // The pipeline's own work on stored rows.
    "pipeline/src/adult_enrich.rs",
    "pipeline/src/core_rejudge.rs",
    "pipeline/src/core_rejudge/",
    "pipeline/src/enrich.rs",
    "pipeline/src/health/service.rs",
    "pipeline/src/identify.rs",
    "pipeline/src/unverified.rs",
    "pipeline/src/writer.rs",
    // The filters' own work: SP-4's set from stored payloads.
    "api/src/filters.rs",
    // The store itself.
    "store/src/",
];

/// Files outside `crates/store` that read `torrents` in SQL without
/// filtering `UNSERVED`, and why that serves no torrent.
const RAW_SQL: &[&str] = &[
    // Counts and the highest id, for health checks and the CLI.
    "lodestar/src/update/probation.rs",
    "lodestar/src/cli/lock.rs",
    "lodestar/src/cli/util.rs",
    "pipeline/src/lib.rs",
    // Test helpers that compare a restored copy with the live store; they serve nothing.
    "lodestar/src/update/restore_scrub.rs",
    // Test setups that delete or count rows.
    "lodestar/src/cli/rollback.rs",
    "lodestar/src/insights.rs",
    "pipeline/src/writer.rs",
    // An importer's source database (magnetico's own `torrents` table).
    "sources-importers/src/magnetico.rs",
    "sources-importers/src/magnetico/",
];

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .to_path_buf()
}

/// Every `.rs` file under each crate's `src/`, with its path under
/// `crates/`. Integration tests (`tests/`) and test-only files are left
/// out: they serve nothing.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let root = crates_dir();
    let mut files = Vec::new();
    for c in std::fs::read_dir(&root).unwrap() {
        let src = c.unwrap().path().join("src");
        if src.is_dir() {
            walk(&src, &mut files);
        }
    }
    files
        .into_iter()
        .filter_map(|p| {
            let rel = p
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let name = p.file_name().unwrap().to_string_lossy();
            let test_only = name == "tests.rs"
                || name.ends_with("_tests.rs")
                || rel.contains("/tests/")
                || name == "testing.rs";
            (!test_only).then(|| (rel, std::fs::read_to_string(&p).unwrap()))
        })
        .collect()
}

fn listed(list: &[&str], rel: &str) -> bool {
    list.iter().any(|l| {
        if l.ends_with('/') {
            rel.starts_with(l)
        } else {
            rel == *l
        }
    })
}

#[test]
fn only_the_pipelines_own_work_reads_unserved_torrents() {
    let callers: Vec<String> = sources()
        .into_iter()
        .filter(|(rel, text)| text.contains("torrent_any(") && !listed(TORRENT_ANY, rel))
        .map(|(rel, _)| rel)
        .collect();
    assert!(
        callers.is_empty(),
        "these call Store::torrent_any but aren't the pipeline's own work: {callers:?}. \
         Serve rows through Store::torrent, or list the file in TORRENT_ANY with why."
    );
}

#[test]
fn sql_that_reads_torrents_filters_what_isnt_served() {
    let reads = |text: &str| {
        ["FROM torrents", "JOIN torrents"].iter().any(|needle| {
            text.match_indices(needle).any(|(i, _)| {
                // A table name, not a prefix of another (`torrents_x`).
                let next = text[i + needle.len()..].chars().next();
                !next.is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
    };
    let readers: Vec<String> = sources()
        .into_iter()
        .filter(|(rel, text)| {
            !rel.starts_with("store/")
                && reads(text)
                && !text.contains("UNSERVED")
                && !listed(RAW_SQL, rel)
        })
        .map(|(rel, _)| rel)
        .collect();
    assert!(
        readers.is_empty(),
        "these read `torrents` in SQL without filtering flags::UNSERVED: {readers:?}. \
         Filter it, read through Store::torrent, or list the file in RAW_SQL with why."
    );
}

/// The lists name files that exist, so a rename doesn't leave one behind.
#[test]
fn every_listed_file_exists() {
    let root = crates_dir();
    for l in TORRENT_ANY.iter().chain(RAW_SQL) {
        assert!(root.join(l).exists(), "{l} is listed but isn't there");
    }
}
