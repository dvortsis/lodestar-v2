//! How the programs Lodestar starts on Windows are started: by absolute
//! path from `System32` under the Windows folder as the kernel's own
//! `\SystemRoot` link names it ([`system_root`]), with no window,
//! `System32` as the working folder, and a minimal environment
//! ([`minimal_env`]).

use std::ffi::OsString;
#[cfg(windows)]
use std::io;
use std::path::{Path, PathBuf};

/// The Windows folder, as the kernel's own `\SystemRoot` link names it
/// (opened and its final path read back). Read once it's found; a
/// failure is tried again next time.
#[cfg(windows)]
pub fn system_root() -> io::Result<PathBuf> {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(root) = ROOT.get() {
        return Ok(root.clone());
    }
    let p = std::fs::canonicalize(r"\\?\GLOBALROOT\SystemRoot")
        .map_err(|e| io::Error::other(format!("the Windows folder: {e}")))?;
    let root = drive_path(&p).ok_or_else(|| {
        io::Error::other(format!(
            "the Windows folder: {} isn't a folder on a drive",
            p.display()
        ))
    })?;
    Ok(ROOT.get_or_init(|| root).clone())
}

/// `\\?\C:\…` as `C:\…`; `None` for any other form.
#[cfg_attr(not(windows), allow(dead_code))]
fn drive_path(p: &Path) -> Option<PathBuf> {
    let s = p.to_str()?.strip_prefix(r"\\?\")?;
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\')
        .then(|| PathBuf::from(s))
}

/// A program from `System32` ([`system_root`]) by absolute path, as
/// every program Lodestar starts on Windows is: no window, the working
/// folder `System32`, and only [`minimal_env`]'s variables.
#[cfg(windows)]
pub fn system_command(relative: &str) -> io::Result<std::process::Command> {
    let root = system_root()?;
    let system32 = root.join("System32");
    let mut cmd = std::process::Command::new(system32.join(relative));
    started_plainly(&mut cmd, &root);
    Ok(cmd)
}

/// A program from `System32` ([`system_root`]) by absolute path, as the
/// service and the portable build start theirs: no window, the working
/// folder `System32`, and this process's environment with
/// [`service_env`]'s changes.
#[cfg(windows)]
pub fn service_command(relative: &str) -> io::Result<std::process::Command> {
    use std::os::windows::process::CommandExt;
    let root = system_root()?;
    let system32 = root.join("System32");
    let mut cmd = std::process::Command::new(system32.join(relative));
    cmd.creation_flags(NO_WINDOW).current_dir(&system32);
    service_env(&mut cmd, &root);
    Ok(cmd)
}

/// `CREATE_NO_WINDOW`.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

/// The variables a service-side program never gets from this process:
/// the relaunch token, and the module path.
pub const NOT_PASSED_ON: &[&str] = &["LODESTAR_RELAUNCH_TOKEN", "PSModulePath"];

/// A service-side program's environment: this process's own, without
/// [`NOT_PASSED_ON`], and with the Windows folder's own variables and the
/// search path set from `root` as [`minimal_env`] sets them.
pub fn service_env(cmd: &mut std::process::Command, root: &Path) {
    for name in NOT_PASSED_ON {
        cmd.env_remove(name);
    }
    windows_folder_env(cmd, root);
}

/// No window, the working folder `System32` under `root`, and only
/// [`minimal_env`]'s variables: what every program the update helper
/// starts gets.
#[cfg(windows)]
pub fn started_plainly(cmd: &mut std::process::Command, root: &Path) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(NO_WINDOW)
        .current_dir(root.join("System32"));
    minimal_env(cmd, root, std::env::vars_os());
}

/// The variables passed on from this process's own environment: none that
/// names a program, a module or a search path.
const PASSED_ON: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "LOCALAPPDATA",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PUBLIC",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
];

/// Clears `cmd`'s environment and gives it the Windows folder's own
/// variables, set from `root` (`SystemRoot`, `windir`, `SystemDrive`,
/// `ComSpec`, a `PATH` of `System32`'s folders only, `PATHEXT`), and of
/// `vars` only those [`PASSED_ON`] names: no `LODESTAR_*` (the relaunch
/// token among them), no `PSModulePath`, no other search path.
pub fn minimal_env(
    cmd: &mut std::process::Command,
    root: &Path,
    vars: impl Iterator<Item = (OsString, OsString)>,
) {
    cmd.env_clear();
    windows_folder_env(cmd, root);
    for (k, v) in vars {
        if PASSED_ON.contains(&k.to_string_lossy().to_ascii_uppercase().as_str()) {
            cmd.env(k, v);
        }
    }
}

/// The Windows folder's own variables, set from `root`: `SystemRoot`,
/// `windir`, `SystemDrive`, `ComSpec`, `PATHEXT`, and a `PATH` of
/// `System32`'s folders only.
fn windows_folder_env(cmd: &mut std::process::Command, root: &Path) {
    let system32 = root.join("System32");
    let mut path = OsString::new();
    for (i, p) in [
        system32.clone(),
        root.to_path_buf(),
        system32.join("Wbem"),
        system32.join(r"WindowsPowerShell\v1.0"),
    ]
    .iter()
    .enumerate()
    {
        if i > 0 {
            path.push(";");
        }
        path.push(p);
    }
    let drive: String = root.to_string_lossy().chars().take(2).collect();
    cmd.env("SystemRoot", root)
        .env("windir", root)
        .env("SystemDrive", drive)
        .env("ComSpec", system32.join("cmd.exe"))
        .env("PATH", path)
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_get_the_windows_folders_variables_and_few_others() {
        let mut cmd = std::process::Command::new("x");
        let root = Path::new(r"D:\Win");
        let vars = [
            ("LODESTAR_RELAUNCH_TOKEN", "t"),
            ("PSModulePath", r"C:\elsewhere"),
            ("Path", r"C:\elsewhere"),
            ("SystemRoot", r"C:\elsewhere"),
            ("ComSpec", r"C:\elsewhere\cmd.exe"),
            ("PATHEXT", ".PS1"),
            ("Temp", r"C:\t"),
            ("ProgramFiles", r"C:\Program Files"),
        ];
        minimal_env(
            &mut cmd,
            root,
            vars.iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        let set: std::collections::BTreeMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        let get = |k: &str| set.get(k).map(String::as_str);
        assert_eq!(get("SystemRoot"), Some(r"D:\Win"));
        assert_eq!(get("windir"), Some(r"D:\Win"));
        assert_eq!(get("SystemDrive"), Some("D:"));
        // Joined as the platform joins (`\` on Windows), so the test runs
        // everywhere.
        let s32 = root.join("System32");
        let shown = |p: PathBuf| p.to_string_lossy().into_owned();
        assert_eq!(get("ComSpec"), Some(shown(s32.join("cmd.exe")).as_str()));
        let path = [
            shown(s32.clone()),
            shown(root.to_path_buf()),
            shown(s32.join("Wbem")),
            shown(s32.join(r"WindowsPowerShell\v1.0")),
        ]
        .join(";");
        assert_eq!(get("PATH"), Some(path.as_str()));
        assert_eq!(get("PATHEXT"), Some(".COM;.EXE;.BAT;.CMD"));
        assert_eq!(get("Temp"), Some(r"C:\t"));
        assert_eq!(get("ProgramFiles"), Some(r"C:\Program Files"));
        assert_eq!(set.len(), 8, "{set:?}");
    }

    /// A service-side program keeps this process's environment, the
    /// `LODESTAR_*` settings among it, but never the relaunch token or the
    /// module path, and gets the Windows folder's own variables.
    #[test]
    fn service_programs_keep_the_environment_but_its_token_and_module_path() {
        let mut cmd = std::process::Command::new("x");
        let root = Path::new(r"D:\Win");
        service_env(&mut cmd, root);
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(removed, ["LODESTAR_RELAUNCH_TOKEN", "PSModulePath"]);
        let set: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_some())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for k in [
            "SystemRoot",
            "windir",
            "SystemDrive",
            "ComSpec",
            "PATH",
            "PATHEXT",
        ] {
            assert!(set.iter().any(|s| s == k), "{k}: {set:?}");
        }
        assert_eq!(set.len(), 6, "nothing else is changed: {set:?}");
        #[cfg(windows)]
        assert_eq!(NOT_PASSED_ON[0], crate::windows::relaunch::MARKER);
    }

    #[test]
    fn the_windows_folder_is_a_drive_path() {
        assert_eq!(
            drive_path(Path::new(r"\\?\C:\Windows")),
            Some(PathBuf::from(r"C:\Windows"))
        );
        assert_eq!(drive_path(Path::new(r"\\?\UNC\host\share")), None);
        assert_eq!(drive_path(Path::new(r"C:\Windows")), None);
        assert_eq!(drive_path(Path::new(r"\\?\C:")), None);
    }
}
