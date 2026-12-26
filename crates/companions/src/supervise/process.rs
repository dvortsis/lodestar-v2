//! Starting one companion process (plan §4 CMP-4a, Q3, Q7).
//!
//! - **Environment.** Linux and other Unixes: cleared, then `TMPDIR` in the
//!   companion's folder and the template's variables. Windows: the base a process needs
//!   (`SystemRoot`, `TEMP`/`TMP` and `USERPROFILE`/`APPDATA` in the
//!   companion's folder, `PATH` limited to the system directories), then
//!   the template's variables, which may not replace that base.
//! - **Working directory:** `<data>/companions/<id>/home/`, 0700 on Unix,
//!   created without following links.
//! - **Temporary files:** `temp/` in that folder, on every system: the
//!   sandbox grants no `/tmp`. It's emptied before each start.
//! - **Streams:** stdin is null; stdout and stderr are piped to the log
//!   ring ([`super::logs`]).
//! - **Executable:** an absolute path to a regular file (not a link), from
//!   CMP-2's layout (`Install::executable`). `PATH` is never searched.
//! - **Privilege:** never elevated. Lodestar refuses to start a companion
//!   while it runs as root or an administrator.
//! - **After spawn** an [`AfterSpawn`] hook gets the child (CMP-4b applies
//!   its limits there); a refusal kills the child.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::inputs::CompanionId;

use super::pidfile::{self, PidfileError};

/// A template's environment variable name: `[A-Za-z_][A-Za-z0-9_]{0,63}`,
/// and none that changes how programs load (`LD_*`, `DYLD_*`) or, on
/// Windows, the base Lodestar sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvName(String);

/// Names a template may not set.
const RESERVED: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "APPDATA",
];

impl EnvName {
    pub fn parse(name: &str) -> Result<EnvName, SpawnError> {
        let b = name.as_bytes();
        let ok = !b.is_empty()
            && b.len() <= 64
            && (b[0].is_ascii_alphabetic() || b[0] == b'_')
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_');
        let upper = name.to_ascii_uppercase();
        if !ok
            || upper.starts_with("LD_")
            || upper.starts_with("DYLD_")
            || RESERVED.contains(&upper.as_str())
        {
            return Err(SpawnError::BadEnvName);
        }
        Ok(EnvName(name.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What to start. Its `Debug` shows env names, never values.
#[derive(Clone)]
pub struct SpawnSpec {
    pub id: CompanionId,
    /// `Install::executable(version, entry's executable)`.
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    /// The template's variables. Values may hold credentials: they're
    /// never logged or put in an error.
    pub env: Vec<(EnvName, OsString)>,
    /// Lodestar's data folder.
    pub data_dir: PathBuf,
    /// Honoured only in test builds (`cfg(test)` or the `testing`
    /// feature), where CI runners are root or elevated: start anyway.
    /// Ignored in every other build, so shipped callers set `false`.
    pub allow_privileged: bool,
}

impl fmt::Debug for SpawnSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("SpawnSpec")
            .field("id", &self.id)
            .field("executable", &self.executable)
            .field("args", &self.args.len())
            .field("env", &names)
            .field("data_dir", &self.data_dir)
            .finish()
    }
}

/// Why a companion wasn't started. Codes only: no paths, env values or
/// output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpawnError {
    /// Lodestar runs as root or an administrator.
    Privileged,
    /// Whether Lodestar is an administrator couldn't be determined.
    PrivilegeUnknown,
    /// The executable isn't an absolute path to a regular file.
    BadExecutable,
    BadEnvName,
    /// The id is `run`, the records folder's name.
    ReservedId,
    /// The working directory couldn't be made private.
    WorkDir,
    /// The OS refused to start it.
    Start(io::ErrorKind),
    /// The [`AfterSpawn`] hook refused it; it was killed.
    Hook(&'static str),
    /// It couldn't be recorded for orphan cleanup; it was killed.
    Record(PidfileError),
    /// What an earlier run started couldn't all be stopped in time
    /// ([`super::contain::sweep`]); nothing was started.
    Lingering,
}

/// [`SpawnError::code`] for a port another program holds.
pub const PORT_IN_USE: &str = "port_in_use";

impl SpawnError {
    pub fn code(&self) -> &'static str {
        match self {
            SpawnError::Privileged => "privileged",
            SpawnError::PrivilegeUnknown => "privilege_unknown",
            SpawnError::BadExecutable => "bad_executable",
            SpawnError::BadEnvName => "bad_env_name",
            SpawnError::ReservedId => "reserved_id",
            SpawnError::WorkDir => "work_dir",
            SpawnError::Start(std::io::ErrorKind::AddrInUse) => PORT_IN_USE,
            SpawnError::Start(_) => "start_failed",
            SpawnError::Hook(code) => code,
            SpawnError::Record(e) => e.code(),
            SpawnError::Lingering => "stop_incomplete",
        }
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpawnError::Start(k) => write!(f, "the companion couldn't start: {k}"),
            other => write!(f, "the companion couldn't start: {}", other.code()),
        }
    }
}

impl std::error::Error for SpawnError {}

/// Runs right after a companion is spawned, before it's recorded or
/// supervised: CMP-4b's resource limits and sandbox. An error kills it.
pub trait AfterSpawn: Send + Sync {
    fn applied(&self, child: &tokio::process::Child) -> Result<(), &'static str>;
}

/// No hook.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoHook;

impl AfterSpawn for NoHook {
    fn applied(&self, _: &tokio::process::Child) -> Result<(), &'static str> {
        Ok(())
    }
}

/// `<data>/companions/run` holds the records, so no companion may be
/// called `run`.
pub fn is_reserved(id: &CompanionId) -> bool {
    id.as_str() == "run"
}

/// `<data>/companions/<id>/home`: the companion's working directory and,
/// on Windows, its profile.
pub fn home_dir(data_dir: &Path, id: &CompanionId) -> PathBuf {
    data_dir.join("companions").join(id.as_str()).join("home")
}

/// Creates `dir` if missing (never through a link) and checks it's a real
/// directory.
pub(crate) fn real_dir(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if fs::symlink_metadata(dir)?.file_type().is_dir() {
        Ok(())
    } else {
        Err(io::ErrorKind::NotADirectory.into())
    }
}

/// The folder in `home` a companion's temporary files go to.
const TEMP: &str = "temp";

/// How deep [`empty`] goes into folders.
#[cfg(unix)]
const TEMP_DEPTH: usize = 32;

/// `home`'s [`TEMP`] folder: there, 0700 and empty, as far as it can be: a
/// file that can't be deleted only takes room. The companion chose what's in
/// it, so everything goes by the folder that's open, never by a path that
/// could name something else by then, and no link is followed. A link in its
/// place is refused.
#[cfg(unix)]
fn fresh_temp(home: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, Mode, fchmod, mkdirat};
    let home = open_dir(CWD, home)?;
    match mkdirat(&home, TEMP, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(e) => return Err(e.into()),
    }
    let temp = open_dir(&home, TEMP)?;
    fchmod(&temp, Mode::RWXU)?;
    empty(&temp, TEMP_DEPTH);
    Ok(())
}

/// Opens the folder `name` in `at`; anything else there, a link included, is
/// an error and isn't opened.
#[cfg(unix)]
fn open_dir(
    at: impl std::os::fd::AsFd,
    name: impl rustix::path::Arg,
) -> rustix::io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(at, name, flags, Mode::empty())
}

/// Deletes what's in the open folder `dir`, down to `depth` folders.
#[cfg(unix)]
fn empty(dir: &std::os::fd::OwnedFd, depth: usize) {
    use rustix::fs::{AtFlags, Dir, unlinkat};
    let Ok(entries) = Dir::read_from(dir) else {
        return;
    };
    // Read whole first: deleting while reading can skip some.
    let names: Vec<_> = entries
        .flatten()
        .map(|e| e.file_name().to_owned())
        .filter(|n| !matches!(n.to_bytes(), b"." | b".."))
        .collect();
    for name in names {
        // A link or a file is deleted itself; a folder can't be, this way.
        if unlinkat(dir, &name, AtFlags::empty()).is_ok() {
            continue;
        }
        if depth > 1
            && let Ok(below) = open_dir(dir, &name)
        {
            empty(&below, depth - 1);
        }
        let _ = unlinkat(dir, &name, AtFlags::REMOVEDIR);
    }
}

/// The same on Windows, where the standard library deletes a folder by its
/// handles and a link or a junction as itself.
#[cfg(not(unix))]
fn fresh_temp(home: &Path) -> io::Result<()> {
    let temp = home.join(TEMP);
    if fs::symlink_metadata(&temp).is_ok_and(|m| m.file_type().is_dir()) {
        let _ = fs::remove_dir_all(&temp);
    }
    pidfile::private_dir(&temp).map_err(io::Error::other)
}

/// Creates the companion's folders down to `home` and its `temp` (0700),
/// that one empty, and returns `home`.
fn work_dir(data_dir: &Path, id: &CompanionId) -> Result<PathBuf, SpawnError> {
    let home = home_dir(data_dir, id);
    let made = || -> Result<(), PidfileError> {
        for dir in [
            data_dir.join("companions"),
            data_dir.join("companions").join(id.as_str()),
        ] {
            real_dir(&dir)?;
        }
        pidfile::private_dir(&home)?;
        fresh_temp(&home)?;
        Ok(())
    };
    made().map_err(|_| SpawnError::WorkDir)?;
    Ok(home)
}

/// Whether this process runs as root or an administrator.
pub fn privileged() -> Result<bool, SpawnError> {
    #[cfg(unix)]
    {
        Ok(rustix::process::geteuid().is_root())
    }
    #[cfg(windows)]
    {
        // Only a definite answer is kept: a failed probe is asked again.
        static ADMIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if let Some(admin) = ADMIN.get() {
            return Ok(*admin);
        }
        let script = "$i = [Security.Principal.WindowsIdentity]::GetCurrent(); \
             $p = [Security.Principal.WindowsPrincipal]::new($i); \
             $i.IsSystem -or $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)";
        let admin = match pidfile::windows::powershell(script)
            .as_deref()
            .map(str::trim)
        {
            Some("True") => true,
            Some("False") => false,
            _ => return Err(SpawnError::PrivilegeUnknown),
        };
        Ok(*ADMIN.get_or_init(|| admin))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(SpawnError::PrivilegeUnknown)
    }
}

/// The environment the companion gets.
fn environment(spec: &SpawnSpec, home: &Path) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let temp = home.join(TEMP).into_os_string();
    if !cfg!(windows) {
        env.push(("TMPDIR".into(), temp));
    } else {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        let sys = |sub: &str| {
            let mut p = PathBuf::from(&root);
            if !sub.is_empty() {
                p.push(sub);
            }
            p.into_os_string()
        };
        let path = std::env::join_paths([sys("System32"), sys(""), sys(r"System32\Wbem")])
            .unwrap_or_default();
        env.extend([
            ("SystemRoot".into(), root.clone()),
            ("PATH".into(), path),
            ("TEMP".into(), temp.clone()),
            ("TMP".into(), temp),
            ("USERPROFILE".into(), home.as_os_str().to_owned()),
            ("APPDATA".into(), home.as_os_str().to_owned()),
        ]);
    }
    env.extend(
        spec.env
            .iter()
            .map(|(k, v)| (OsString::from(k.as_str()), v.clone())),
    );
    env
}

/// Kills the group a just-spawned, unreaped companion leads (Unix).
fn kill_group(pid: u32) {
    #[cfg(unix)]
    if let Some(p) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// A started companion: the child (stdout and stderr still piped) and
/// its pid.
#[derive(Debug)]
pub struct Started {
    pub child: tokio::process::Child,
    pub pid: u32,
    /// Its entry among the companions this process started
    /// ([`super::contain`]); [`super::contain::Leader::reaped`] once its
    /// wait has collected it.
    pub leader: super::contain::Leader,
}

/// Starts the companion: checks, folders, spawn, the hook, the record.
/// Must run inside a Tokio runtime, on a thread that may block (on
/// Windows the identity checks run PowerShell): the supervisor calls it
/// through `spawn_blocking`.
pub fn spawn(spec: &SpawnSpec, hook: &dyn AfterSpawn) -> Result<Started, SpawnError> {
    #[cfg(any(test, feature = "testing"))]
    let allow = spec.allow_privileged;
    #[cfg(not(any(test, feature = "testing")))]
    let allow = {
        let _ = spec.allow_privileged;
        false
    };
    if !allow && privileged()? {
        return Err(SpawnError::Privileged);
    }
    if is_reserved(&spec.id) {
        return Err(SpawnError::ReservedId);
    }
    let exe = &spec.executable;
    let regular = fs::symlink_metadata(exe).is_ok_and(|m| m.file_type().is_file());
    if !exe.is_absolute() || !regular {
        return Err(SpawnError::BadExecutable);
    }
    let home = work_dir(&spec.data_dir, &spec.id)?;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(&spec.args)
        .env_clear()
        .envs(environment(spec, &home))
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // If the supervising task is dropped, the companion dies with it.
        .kill_on_drop(true);
    // Its own process group, so a stop or kill reaches whatever it starts
    // (FlareSolverr's browser). Windows uses CMP-4b's Job Object instead.
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Registered under the lock a sweep takes, so no sweep lists it as a stray.
    let spawning = super::contain::Spawning::begin();
    let mut child = cmd.spawn().map_err(|e| SpawnError::Start(e.kind()))?;
    let Some(pid) = child.id() else {
        return Err(SpawnError::Start(io::ErrorKind::Other));
    };
    let Ok(leader) = spawning.register(pid) else {
        kill_group(pid);
        let _ = child.start_kill();
        return Err(SpawnError::Start(io::ErrorKind::Other));
    };
    if let Err(code) = hook.applied(&child) {
        kill_group(pid);
        let _ = child.start_kill();
        return Err(SpawnError::Hook(code));
    }
    if let Err(e) = pidfile::record(&spec.data_dir, &spec.id, pid) {
        // Unsupported platforms have no identity: nothing to record, and
        // nothing would ever be killed from a record. One that already
        // exited, or is about to, has none either, and can't be orphaned:
        // its status is kept for the caller's `wait`.
        let exited = e == PidfileError::NoIdentity && ended_soon(&mut child);
        let unsupported = !cfg!(any(target_os = "linux", windows));
        if !(e == PidfileError::NoIdentity && (exited || unsupported)) {
            kill_group(pid);
            let _ = child.start_kill();
            return Err(SpawnError::Record(e));
        }
    }
    Ok(Started { child, pid, leader })
}

/// How long a process whose identity is gone may take to finish exiting.
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether the child has exited, given [`EXIT_WAIT`] to: its executable is
/// let go of a moment before it can be waited for. Blocks.
fn ended_soon(child: &mut tokio::process::Child) -> bool {
    let until = std::time::Instant::now() + EXIT_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if cfg!(target_os = "linux") && std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_names_are_checked() {
        for ok in ["QBT_PROFILE", "_X", "a1"] {
            assert!(EnvName::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "1A",
            "A-B",
            "A B",
            "LD_PRELOAD",
            "ld_library_path",
            "DYLD_X",
            "Path",
            "TEMP",
            "TMPDIR",
            "SystemRoot",
        ] {
            assert_eq!(EnvName::parse(bad), Err(SpawnError::BadEnvName), "{bad}");
        }
        assert!(EnvName::parse(&"A".repeat(65)).is_err());
    }

    /// What a run left in `temp` is gone at the next start, a link in it as a
    /// link, and the rest of its home stays.
    #[test]
    fn the_temp_folder_starts_empty() {
        let data = tempfile::tempdir().unwrap();
        let id = CompanionId::parse("prowlarr").unwrap();
        let home = work_dir(data.path(), &id).unwrap();
        let temp = home.join(TEMP);
        assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
        fs::write(home.join("config.xml"), b"kept").unwrap();
        fs::write(temp.join("tmpA1.tmp"), b"x").unwrap();
        fs::create_dir_all(temp.join("a/b/c")).unwrap();
        fs::write(temp.join("a/b/c/d"), b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            symlink(&home, temp.join("to-home")).unwrap();
            symlink(home.join("config.xml"), temp.join("a/to-file")).unwrap();
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(work_dir(data.path(), &id).unwrap(), home);
        assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
        assert_eq!(fs::read(home.join("config.xml")).unwrap(), b"kept");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&temp).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    /// Folders in folders without end can't hold up a start.
    #[cfg(unix)]
    #[test]
    fn a_very_deep_temp_folder_is_left() {
        let data = tempfile::tempdir().unwrap();
        let id = CompanionId::parse("prowlarr").unwrap();
        let temp = work_dir(data.path(), &id).unwrap().join(TEMP);
        let deep: PathBuf = std::iter::repeat_n("d", TEMP_DEPTH + 5).collect();
        fs::create_dir_all(temp.join(deep)).unwrap();
        fs::write(temp.join("beside"), b"x").unwrap();
        work_dir(data.path(), &id).unwrap();
        assert_eq!(fs::read_dir(&temp).unwrap().count(), 1);
    }

    /// The folder that was opened is emptied, whatever stands in its place
    /// or in a folder's below it by then.
    #[cfg(unix)]
    #[test]
    fn a_swap_meanwhile_deletes_nothing_else() {
        use std::os::unix::fs::symlink;
        let data = tempfile::tempdir().unwrap();
        let at = |p: &str| data.path().join(p);
        fs::create_dir_all(at("temp/sub")).unwrap();
        fs::create_dir(at("lodestar")).unwrap();
        for file in ["temp/sub/old", "lodestar/store.db"] {
            fs::write(at(file), b"x").unwrap();
        }
        let open = open_dir(rustix::fs::CWD, &at("temp")).unwrap();
        fs::rename(at("temp"), at("moved")).unwrap();
        symlink(at("lodestar"), at("temp")).unwrap();
        fs::rename(at("moved/sub"), at("sub")).unwrap();
        symlink(at("lodestar"), at("moved/sub")).unwrap();
        empty(&open, TEMP_DEPTH);
        assert_eq!(fs::read_dir(at("moved")).unwrap().count(), 0);
        assert!(at("lodestar/store.db").exists());
        assert!(at("sub/old").exists());
        assert!(open_dir(rustix::fs::CWD, &at("temp")).is_err());
    }

    /// A link in its place is refused, not followed: what it names stays.
    #[cfg(unix)]
    #[test]
    fn a_link_for_the_temp_folder_is_not_followed() {
        let data = tempfile::tempdir().unwrap();
        let id = CompanionId::parse("prowlarr").unwrap();
        let home = work_dir(data.path(), &id).unwrap();
        fs::write(data.path().join("lodestar.db"), b"kept").unwrap();
        fs::remove_dir(home.join(TEMP)).unwrap();
        std::os::unix::fs::symlink(data.path(), home.join(TEMP)).unwrap();
        assert_eq!(work_dir(data.path(), &id), Err(SpawnError::WorkDir));
        assert!(data.path().join("lodestar.db").exists());
    }

    /// A junction in it goes as itself, and one in its place is refused:
    /// what they lead to stays. Making one takes no rights.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_not_followed() {
        let data = tempfile::tempdir().unwrap();
        let id = CompanionId::parse("prowlarr").unwrap();
        let home = work_dir(data.path(), &id).unwrap();
        let kept = data.path().join("kept");
        fs::create_dir(&kept).unwrap();
        fs::write(kept.join("store.db"), b"x").unwrap();
        let junction = |at: &Path| {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([at, &kept])
                .output();
            assert!(made.is_ok_and(|o| o.status.success()));
        };
        fs::create_dir(home.join("temp").join("a")).unwrap();
        junction(&home.join("temp").join("to-kept"));
        junction(&home.join("temp").join("a").join("to-kept"));
        work_dir(data.path(), &id).unwrap();
        assert_eq!(fs::read_dir(home.join("temp")).unwrap().count(), 0);
        assert!(kept.join("store.db").exists());
        fs::remove_dir(home.join("temp")).unwrap();
        junction(&home.join("temp"));
        assert_eq!(work_dir(data.path(), &id), Err(SpawnError::WorkDir));
        assert!(kept.join("store.db").exists());
    }

    #[test]
    fn errors_are_codes() {
        assert_eq!(
            SpawnError::Start(io::ErrorKind::NotFound).code(),
            "start_failed"
        );
        assert_eq!(SpawnError::Hook("no_job").code(), "no_job");
        assert_eq!(
            SpawnError::Privileged.to_string(),
            "the companion couldn't start: privileged"
        );
    }

    #[cfg(unix)]
    #[test]
    fn privileged_means_root() {
        assert_eq!(privileged(), Ok(rustix::process::geteuid().is_root()));
    }
}
