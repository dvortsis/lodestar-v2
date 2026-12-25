//! Who a managed companion's web login is asked of (X-sec-S6-05-b;
//! decisions `docs/decisions/2026-12-23-X-sec-S6-05-b.md`).
//!
//! One small JSON file per companion, beside its journal,
//! `<data>/companions/<id>/login.json`:
//!
//! ```json
//! {"format":1,"ask":"not_local"}
//! ```
//!
//! - No file: everyone is asked.
//! - `not_local`: nobody has to sign in from a local address.
//! - `always`: everyone is asked again, and the companion hasn't been seen
//!   to do so yet. The file goes once it has.
//!
//! It's a file and not a settings row, so nothing that writes the store
//! brings an earlier choice back: a rollback to an older snapshot, say.
//! Anything that can't be read as a choice asks everyone.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::{StateError, write_atomic};

/// The file's name inside `<data>/companions/<id>/`.
pub const LOGIN_FILE: &str = "login.json";
/// The temporary file [`save`] writes before renaming it into place.
pub const LOGIN_TMP: &str = "login.json.tmp";
const FORMAT: u32 = 1;
const MAX_FILE: u64 = 1024;

/// Who the login is asked of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoginAsk {
    /// Everyone, on this computer too.
    #[default]
    Always,
    /// Not of local addresses.
    NotLocal,
}

/// What the file says: the choice, and whether it's a way back to
/// [`LoginAsk::Always`] that the companion hasn't been seen to follow yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Choice {
    pub ask: LoginAsk,
    pub going_back: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskFile {
    format: u32,
    ask: String,
}

/// The choice in `dir`, the companion's folder. Everyone is asked unless
/// the file plainly says otherwise.
pub fn load(dir: &Path) -> Choice {
    match read(dir).as_deref() {
        Some("not_local") => Choice {
            ask: LoginAsk::NotLocal,
            going_back: false,
        },
        Some("always") => Choice {
            ask: LoginAsk::Always,
            going_back: true,
        },
        _ => Choice::default(),
    }
}

fn read(dir: &Path) -> Option<String> {
    let path = dir.join(LOGIN_FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let mut text = String::new();
    (File::open(&path).ok()?.take(MAX_FILE))
        .read_to_string(&mut text)
        .ok()?;
    let file: AskFile = serde_json::from_str(&text).ok()?;
    (file.format == FORMAT).then_some(file.ask)
}

/// Writes `ask` into `dir` atomically. The caller holds the companion's
/// operation slot.
pub fn save(dir: &Path, ask: LoginAsk) -> Result<(), StateError> {
    let ask = match ask {
        LoginAsk::Always => "always",
        LoginAsk::NotLocal => "not_local",
    };
    let file = AskFile {
        format: FORMAT,
        ask: ask.to_owned(),
    };
    let bytes = serde_json::to_vec(&file).map_err(|_| StateError::Bad)?;
    write_atomic(dir, LOGIN_FILE, LOGIN_TMP, &bytes)
}

/// Back to no choice made: everyone is asked.
pub fn clear(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(LOGIN_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether no choice is there. One that can't be read is there.
pub(crate) fn absent(dir: &Path) -> bool {
    let found = fs::symlink_metadata(dir.join(LOGIN_FILE));
    found.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Has everyone asked from now on: saved, or else the choice is removed, or
/// emptied if it can't be. Either asks everyone. The caller holds the
/// companion's operation slot.
pub(crate) fn save_always(dir: &Path) -> Result<(), StateError> {
    if save(dir, LoginAsk::Always).is_ok() {
        return Ok(());
    }
    if clear(dir).is_ok() {
        // That may have made the room it takes. Saved, it's known as yours.
        let _ = save(dir, LoginAsk::Always);
        return Ok(());
    }
    Ok(empty(&dir.join(LOGIN_FILE))?)
}

fn empty(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut o = fs::OpenOptions::new();
    o.write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    o.open(path)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyone_is_asked_however_it_can_be_saved() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(LOGIN_FILE);
        save(d.path(), LoginAsk::NotLocal).unwrap();
        save_always(d.path()).unwrap();
        assert!(load(d.path()).going_back);
        // No other file can be written: the choice goes.
        fs::create_dir_all(d.path().join(LOGIN_TMP).join("x")).unwrap();
        save_always(d.path()).unwrap();
        assert!(absent(d.path()));
        // What isn't a file is neither removed nor emptied.
        fs::create_dir_all(path.join("x")).unwrap();
        save_always(d.path()).unwrap_err();
        assert!(!absent(d.path()));
        // Emptied, it asks everyone, and it's still there.
        fs::remove_dir_all(&path).unwrap();
        fs::write(&path, r#"{"format":1,"ask":"not_local"}"#).unwrap();
        assert_eq!(load(d.path()).ask, LoginAsk::NotLocal);
        empty(&path).unwrap();
        assert_eq!(load(d.path()), Choice::default());
        assert!(!absent(d.path()));
        #[cfg(unix)]
        {
            let real = d.path().join("real");
            fs::write(&real, "kept").unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            empty(&path).unwrap_err();
            assert_eq!(fs::read(&real).unwrap(), b"kept");
        }
    }

    #[test]
    fn a_choice_round_trips() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path()), Choice::default());
        clear(d.path()).unwrap();
        for (ask, going_back) in [(LoginAsk::NotLocal, false), (LoginAsk::Always, true)] {
            save(d.path(), ask).unwrap();
            assert_eq!(load(d.path()), Choice { ask, going_back });
            assert!(!d.path().join(LOGIN_TMP).exists());
        }
        clear(d.path()).unwrap();
        assert_eq!(load(d.path()), Choice::default());
    }

    #[test]
    fn an_unreadable_choice_is_always() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(LOGIN_FILE);
        let good = r#"{"format":1,"ask":"not_local"}"#;
        fs::write(&path, good).unwrap();
        assert_eq!(load(d.path()).ask, LoginAsk::NotLocal);
        for bad in [
            String::new(),
            "not_local".into(),
            r#"{"format":2,"ask":"not_local"}"#.into(),
            r#"{"format":1,"ask":"NOT_LOCAL"}"#.into(),
            r#"{"format":1,"ask":"none"}"#.into(),
            r#"{"format":1,"ask":"not_local","x":1}"#.into(),
            format!("{good}{}", " ".repeat(MAX_FILE as usize)),
        ] {
            fs::write(&path, &bad).unwrap();
            assert_eq!(load(d.path()), Choice::default(), "{bad:.40}");
        }
        #[cfg(unix)]
        {
            let real = d.path().join("real");
            fs::write(&real, good).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            assert_eq!(load(d.path()), Choice::default(), "a link");
        }
    }
}
