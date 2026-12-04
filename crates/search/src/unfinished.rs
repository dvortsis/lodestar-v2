//! What a commit cut short leaves in an index directory, cleared when a
//! writer opens (X-index-enospc-recover).
//!
//! tantivy writes a segment's delete file, `<segment>.<opstamp>.del`, with
//! create-new, and collects the files no commit refers to only after a
//! commit succeeds or a merge ends. When the disk fills partway through a commit, the
//! delete file it was writing stays behind. A fresh writer resumes from the
//! last commit and replays the same work, so its commit reaches the same
//! opstamp, names the same file and fails on it, every time and after a
//! restart too. Meanwhile no commit lands, so the deletes and replacements
//! since the last one never reach search.
//!
//! So each writer, once it holds the index's lock, first runs tantivy's
//! collection (the files `.managed.json` lists that no commit refers to,
//! freeing their space) and then removes any delete file past the latest
//! commit's opstamp. tantivy lists a new file in `.managed.json` before
//! creating it, so the collection is what clears a cut-short commit; the
//! scan is a backstop for a file that list doesn't name. No commit has
//! ever referred to such a file, so no reader can be using it.

use std::path::Path;

use tantivy::directory::error::DeleteError;
use tantivy::{Directory, Index, IndexWriter, Opstamp};

use crate::index::{Error, Result};

/// Clears what a cut-short commit left in `index`, whose files are in
/// `root` (none for a RAM index, which a restart starts afresh). `writer`
/// must hold the index's lock, so no commit runs meanwhile. Only regular
/// files the listing of `root` itself names are removed: a symlink or a
/// directory is never followed or touched. A failure to remove a stale
/// delete file is returned: the next commit would fail on it anyway, and
/// the caller retries the open after a backoff.
pub(crate) fn clear(index: &Index, writer: &IndexWriter, root: Option<&Path>) -> Result<()> {
    // A collection that fails (a file still mapped on Windows) leaves
    // only space behind, never a name a commit reuses.
    if let Err(e) = writer.garbage_collect_files().wait() {
        lodestar_log::log_event!(
            crate::log_events::INDEX_COLLECT_FAILED,
            error = crate::log_events::error(&Error::Tantivy(e))
        );
    }
    let Some(root) = root else { return Ok(()) };
    let committed = index.load_metas()?.opstamp;
    for entry in std::fs::read_dir(root).map_err(Error::Unfinished)? {
        let entry = entry.map_err(Error::Unfinished)?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| is_unfinished_delete(n, committed)) else {
            continue;
        };
        // The entry's own type: a symlink reads as one, not as its target.
        if !entry.file_type().map_err(Error::Unfinished)?.is_file() {
            continue;
        }
        match index.directory().delete(Path::new(name)) {
            Ok(()) | Err(DeleteError::FileDoesNotExist(_)) => {}
            Err(DeleteError::IoError { io_error, filepath }) => {
                return Err(Error::Unfinished(std::io::Error::new(
                    io_error.kind(),
                    format!("removing {}: {io_error}", filepath.display()),
                )));
            }
        }
    }
    Ok(())
}

/// Whether `name` is a segment's delete file (`<32 hex>.<opstamp>.del`)
/// for an opstamp past `committed`, the latest commit's.
pub(crate) fn is_unfinished_delete(name: &str, committed: Opstamp) -> bool {
    let Some((segment, opstamp)) = name
        .strip_suffix(".del")
        .and_then(|stem| stem.split_once('.'))
    else {
        return false;
    };
    segment.len() == 32
        && segment.bytes().all(|b| b.is_ascii_hexdigit())
        && !opstamp.is_empty()
        && opstamp.bytes().all(|b| b.is_ascii_digit())
        && opstamp.parse::<Opstamp>().is_ok_and(|o| o > committed)
}

/// The delete files past the latest commit in `index`'s `root`, for tests.
#[cfg(test)]
pub(crate) fn unfinished_deletes(index: &Index, root: &Path) -> Vec<String> {
    let committed = index.load_metas().unwrap().opstamp;
    let mut names: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .filter_map(|e| e.unwrap().file_name().into_string().ok())
        .filter(|n| is_unfinished_delete(n, committed))
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const SEGMENT: &str = "0123456789abcdef0123456789ABCDEF";

    #[test]
    fn only_a_delete_file_past_the_commit_matches() {
        assert!(is_unfinished_delete(&format!("{SEGMENT}.8.del"), 7));
        for (name, committed) in [
            (format!("{SEGMENT}.7.del"), 7),
            (format!("{SEGMENT}.6.del"), 7),
            (format!("{SEGMENT}.8.idx"), 7),
            (format!("{SEGMENT}.del"), 7),
            (format!("{SEGMENT}..del"), 7),
            (format!("{SEGMENT}.+8.del"), 7),
            (format!("{SEGMENT}.8.del.tmp"), 7),
            (format!("{}.8.del", &SEGMENT[1..]), 7),
            (format!("{SEGMENT}0.8.del"), 7),
            (format!("{}g.8.del", &SEGMENT[1..]), 7),
            (format!("{SEGMENT}.99999999999999999999999.del"), 7),
            ("meta.json".to_owned(), 0),
            (".managed.json".to_owned(), 0),
        ] {
            assert!(!is_unfinished_delete(&name, committed), "{name}");
        }
    }

    /// A stray delete file past the commit, one `.managed.json` never
    /// listed, goes when a writer opens; the committed delete file, the
    /// segments and anything else stay, and the next commit lands.
    #[test]
    fn a_writer_opening_clears_a_stray_delete_file_and_keeps_the_rest() {
        use tantivy::collector::Count;
        use tantivy::directory::MmapDirectory;
        use tantivy::query::AllQuery;
        use tantivy::schema::{INDEXED, Schema};
        use tantivy::{Term, doc};

        let tmp = tempfile::tempdir().unwrap();
        let mut schema = Schema::builder();
        let id = schema.add_u64_field("id", INDEXED);
        let index = Index::create(
            MmapDirectory::open(tmp.path()).unwrap(),
            schema.build(),
            Default::default(),
        )
        .unwrap();
        let mut writer: IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        for i in 0..3u64 {
            writer.add_document(doc!(id => i)).unwrap();
        }
        writer.commit().unwrap();
        writer.delete_term(Term::from_field_u64(id, 1));
        writer.commit().unwrap();
        drop(writer);
        let metas = index.load_metas().unwrap();
        let segment = metas.segments[0].id().uuid_string();
        let committed = metas.opstamp;
        let listing = || -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(tmp.path())
                .unwrap()
                .filter_map(|e| e.unwrap().file_name().into_string().ok())
                .collect();
            names.sort();
            names
        };
        let before = listing();
        assert!(before.iter().any(|n| n.ends_with(".del")), "{before:?}");
        let stray = format!("{segment}.{}.del", committed + 3);
        std::fs::write(tmp.path().join(&stray), b"cut short").unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"kept").unwrap();

        let mut writer: IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        clear(&index, &writer, Some(tmp.path())).unwrap();
        let mut want = before.clone();
        want.push("notes.txt".to_owned());
        want.sort();
        let mut after = listing();
        after.retain(|n| !n.ends_with(".lock"));
        want.retain(|n| !n.ends_with(".lock"));
        assert_eq!(after, want);
        assert!(unfinished_deletes(&index, tmp.path()).is_empty());

        writer.add_document(doc!(id => 3u64)).unwrap();
        writer.commit().unwrap();
        let reader = index.reader().unwrap();
        assert_eq!(reader.searcher().search(&AllQuery, &Count).unwrap(), 3);
    }

    /// A symlink or a directory under a stale delete file's name is left
    /// alone, and so is what the symlink points to.
    #[test]
    #[cfg(unix)]
    fn a_link_or_a_directory_under_the_name_is_never_touched() {
        use tantivy::directory::MmapDirectory;
        use tantivy::schema::{INDEXED, Schema};

        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut schema = Schema::builder();
        schema.add_u64_field("id", INDEXED);
        let index = Index::create(
            MmapDirectory::open(tmp.path()).unwrap(),
            schema.build(),
            Default::default(),
        )
        .unwrap();
        let committed = index.load_metas().unwrap().opstamp;
        let target = outside.path().join("kept");
        std::fs::write(&target, b"kept").unwrap();
        let link = tmp.path().join(format!("{SEGMENT}.{}.del", committed + 1));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dir = tmp.path().join(format!("{SEGMENT}.{}.del", committed + 2));
        std::fs::create_dir(&dir).unwrap();

        let writer: IndexWriter = index.writer_with_num_threads(1, 15 << 20).unwrap();
        clear(&index, &writer, Some(tmp.path())).unwrap();
        assert!(link.symlink_metadata().is_ok(), "the link was removed");
        assert_eq!(std::fs::read(&target).unwrap(), b"kept");
        assert!(dir.is_dir(), "the directory was removed");
    }

    proptest! {
        #[test]
        fn a_segment_delete_file_matches_only_past_the_commit(
            segment in "[0-9a-fA-F]{32}",
            opstamp in any::<u64>(),
            committed in any::<u64>(),
        ) {
            let name = format!("{segment}.{opstamp}.del");
            prop_assert_eq!(is_unfinished_delete(&name, committed), opstamp > committed);
        }

        /// Names one slip away from a delete file's: a segment a character
        /// short or long or not hex, an opstamp signed, empty or not a
        /// number, another suffix.
        #[test]
        fn a_near_miss_never_matches(
            segment in prop_oneof![
                "[0-9a-fA-F]{31}",
                "[0-9a-fA-F]{33}",
                "[0-9a-fA-F]{0,31}[g-zG-Z_-][0-9a-fA-F]{0,31}",
            ],
            opstamp in prop_oneof!["[+-][0-9]{1,5}", "", "[0-9]{0,3}[a-z .][0-9]{0,3}"],
            suffix in prop_oneof![Just(".del"), Just(".del.tmp"), Just(".idx"), Just("del")],
            committed in 0u64..10,
        ) {
            for name in [
                format!("{segment}.{opstamp}{suffix}"),
                format!("{SEGMENT}.{opstamp}.del"),
                format!("{segment}.99.del"),
            ] {
                prop_assert!(!is_unfinished_delete(&name, committed), "{}", name);
            }
        }

        #[test]
        fn any_other_name_never_matches(name in "(?s).{0,80}", committed in any::<u64>()) {
            let shaped = name.strip_suffix(".del").and_then(|s| s.split_once('.')).is_some_and(
                |(seg, op)| {
                    seg.len() == 32
                        && seg.bytes().all(|b| b.is_ascii_hexdigit())
                        && !op.is_empty()
                        && op.bytes().all(|b| b.is_ascii_digit())
                },
            );
            prop_assume!(!shaped);
            prop_assert!(!is_unfinished_delete(&name, committed));
        }
    }
}
