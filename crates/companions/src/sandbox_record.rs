//! The sandbox level a managed companion's install was confirmed at
//! (X-companion-sandbox-start; decisions
//! `docs/decisions/2026-12-18-X-companion-sandbox-start.md`).
//!
//! One small JSON file per companion, beside its journal,
//! `<data>/companions/<id>/sandbox.json`:
//!
//! ```json
//! {"format":1,"level":"partial","accepted":false}
//! ```
//!
//! - `level`: the level you confirmed, at install or update, or when you
//!   accepted a lower one. Every launch compares the level this computer
//!   gives ([`crate::supervise::limits::host_sandbox`]) with it, by level
//!   alone, and a lower one isn't started.
//! - `accepted`: you gave an explicit acknowledgement (an install at
//!   `none`, or accepting a lower level).
//!
//! It's a file of its own, not a field of `state.json`, so a build rolled
//! back by an update (whose journal reader refuses unknown fields) still
//! reads its journal and ignores this file. Written atomically as the
//! journal is ([`crate::state::write_atomic`]). It holds a level and a
//! flag only.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::{StateError, write_atomic};
use crate::supervise::limits::Level;

/// The record's file name inside `<data>/companions/<id>/`.
pub const SANDBOX_FILE: &str = "sandbox.json";
/// The temporary file [`save`] writes before renaming it into place.
pub const SANDBOX_TMP: &str = "sandbox.json.tmp";
const FORMAT: u32 = 1;
const MAX_RECORD: u64 = 1024;

/// What was confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxRecord {
    pub level: Level,
    pub accepted: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordFile {
    format: u32,
    level: String,
    accepted: bool,
}

/// Reads the record in `dir` (the companion's folder); `None` only if
/// there's no file at all. A link, a file over 1 KiB, an unknown format or
/// anything malformed is [`StateError::Bad`]: never read as missing, so it
/// never gets the first launch's write.
pub fn load(dir: &Path) -> Result<Option<SandboxRecord>, StateError> {
    let path = dir.join(SANDBOX_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !meta.is_file() || meta.len() > MAX_RECORD {
        return Err(StateError::Bad);
    }
    let mut text = String::new();
    File::open(&path)?
        .take(MAX_RECORD + 1)
        .read_to_string(&mut text)
        .map_err(|_| StateError::Bad)?;
    if text.len() as u64 > MAX_RECORD {
        return Err(StateError::Bad);
    }
    let file: RecordFile = serde_json::from_str(&text).map_err(|_| StateError::Bad)?;
    if file.format != FORMAT {
        return Err(StateError::Bad);
    }
    let level = Level::from_code(&file.level).ok_or(StateError::Bad)?;
    Ok(Some(SandboxRecord {
        level,
        accepted: file.accepted,
    }))
}

/// Writes `record` into `dir` atomically. The caller holds the
/// companion's operation slot and the manager lock, as for the journal.
pub fn save(dir: &Path, record: &SandboxRecord) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(&RecordFile {
        format: FORMAT,
        level: record.level.code().to_owned(),
        accepted: record.accepted,
    })
    .map_err(|_| StateError::Bad)?;
    write_atomic(dir, SANDBOX_FILE, SANDBOX_TMP, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path()).unwrap(), None);
        for (level, accepted, text) in [
            (
                Level::Full,
                false,
                r#"{"format":1,"level":"full","accepted":false}"#,
            ),
            (
                Level::Partial,
                true,
                r#"{"format":1,"level":"partial","accepted":true}"#,
            ),
            (
                Level::None,
                true,
                r#"{"format":1,"level":"none","accepted":true}"#,
            ),
        ] {
            let r = SandboxRecord { level, accepted };
            save(d.path(), &r).unwrap();
            assert_eq!(
                fs::read_to_string(d.path().join(SANDBOX_FILE)).unwrap(),
                text
            );
            assert_eq!(load(d.path()).unwrap(), Some(r));
            assert!(!d.path().join(SANDBOX_TMP).exists());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(d.path().join(SANDBOX_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_bad_record_is_never_read_as_missing() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(SANDBOX_FILE);
        for bad in [
            "",
            "{",
            r#"{"format":2,"level":"full","accepted":false}"#,
            r#"{"format":1,"level":"Full","accepted":false}"#,
            r#"{"format":1,"level":"strong","accepted":false}"#,
            r#"{"format":1,"level":"full"}"#,
            r#"{"format":1,"level":"full","accepted":false,"extra":1}"#,
            r#"{"format":1,"level":null,"accepted":false}"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert_eq!(load(d.path()), Err(StateError::Bad), "{bad}");
        }
        // Over 1 KiB, not UTF-8, a folder.
        fs::write(&path, vec![b' '; 1025]).unwrap();
        assert_eq!(load(d.path()), Err(StateError::Bad));
        fs::write(&path, [0xff, 0xfe, b'{']).unwrap();
        assert_eq!(load(d.path()), Err(StateError::Bad));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(load(d.path()), Err(StateError::Bad));
        fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let target = outside.path().join("t");
            fs::write(&target, br#"{"format":1,"level":"full","accepted":false}"#).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert_eq!(load(d.path()), Err(StateError::Bad));
            fs::remove_file(&path).unwrap();
            // A linked temporary file is replaced as a link; its target
            // isn't written.
            std::os::unix::fs::symlink(&target, d.path().join(SANDBOX_TMP)).unwrap();
            let r = SandboxRecord {
                level: Level::None,
                accepted: true,
            };
            save(d.path(), &r).unwrap();
            assert_eq!(
                fs::read_to_string(&target).unwrap(),
                r#"{"format":1,"level":"full","accepted":false}"#
            );
            assert_eq!(load(d.path()).unwrap(), Some(r));
        }
    }

    /// The journal's reader, as every build since CMP-5 has it, ignores
    /// this file: a build rolled back by an update still reads its journal.
    #[test]
    fn the_journal_reader_ignores_this_file() {
        let d = tempfile::tempdir().unwrap();
        let rec = crate::state::Record {
            installed: Some(crate::inputs::Version::parse("5.0.2").unwrap()),
            op: None,
        };
        crate::state::save(d.path(), &rec).unwrap();
        save(
            d.path(),
            &SandboxRecord {
                level: Level::Partial,
                accepted: false,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(d.path().join(crate::state::STATE_FILE)).unwrap(),
            r#"{"format":1,"installed":"5.0.2","op":null}"#
        );
        assert_eq!(crate::state::load(d.path()).unwrap(), Some(rec));
    }
}
