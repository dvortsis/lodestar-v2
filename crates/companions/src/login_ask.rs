//! What an earlier build saved of whom a managed companion's web login is
//! asked of (`docs/decisions/2026-12-26-X-prowlarr-login-always.md`). A
//! companion Lodestar runs always asks everyone, so nothing is saved now.
//!
//! It was one small JSON file per companion, beside its journal,
//! `<data>/companions/<id>/login.json`: `{"format":1,"ask":"not_local"}`, or
//! `always` for one on its way back. Either now says only that its login
//! setting may be the one chosen then, which is set back like any other but
//! isn't noted as something you changed. The file goes once the companion is
//! seen to ask everyone.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::Deserialize;

/// The file's name inside `<data>/companions/<id>/`.
pub const LOGIN_FILE: &str = "login.json";
/// The temporary file it was written to first.
pub const LOGIN_TMP: &str = "login.json.tmp";
const FORMAT: u32 = 1;
const MAX_FILE: u64 = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskFile {
    format: u32,
    ask: String,
}

/// Whether `dir`, the companion's folder, holds a choice from before.
pub fn saved(dir: &Path) -> bool {
    matches!(read(dir).as_deref(), Some("not_local" | "always"))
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

/// Removes it.
pub fn clear(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(LOGIN_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_from_before_is_read_and_removed() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(LOGIN_FILE);
        assert!(!saved(d.path()));
        clear(d.path()).unwrap();
        for ask in ["not_local", "always"] {
            fs::write(&path, format!(r#"{{"format":1,"ask":"{ask}"}}"#)).unwrap();
            assert!(saved(d.path()), "{ask}");
        }
        clear(d.path()).unwrap();
        assert!(!saved(d.path()) && !path.exists());
    }

    #[test]
    fn anything_else_is_no_choice() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(LOGIN_FILE);
        let good = r#"{"format":1,"ask":"not_local"}"#;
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
            assert!(!saved(d.path()), "{bad:.40}");
        }
        #[cfg(unix)]
        {
            let real = d.path().join("real");
            fs::write(&real, good).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            assert!(!saved(d.path()), "a link");
        }
    }
}
