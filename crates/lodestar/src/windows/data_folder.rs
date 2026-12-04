//! The data folder's access for a Windows run that isn't the service: the
//! portable build, or `lodestar.exe serve` started by hand. (The
//! service's folder has its own rules, set by the installer and checked
//! at every start: [`super::acl`].)
//!
//! At start the folder is made private when Lodestar can vouch for it,
//! as the Unix start makes its folder owner-only (`data_dir`, S8-01):
//! - **Private** means a protected DACL (nothing inherited from the folder
//!   above) whose allow entries name only `OWNER RIGHTS`, `SYSTEM`,
//!   `Administrators`, `CREATOR OWNER` or the account Lodestar runs as.
//! - **Made private** by giving the folder that DACL, inheritable
//!   (`(OI)(CI)` full control for `OWNER RIGHTS`, `SYSTEM` and
//!   `Administrators`, the entries `secrets.key` gets, and for the account
//!   Lodestar runs as, so that account keeps its access to whatever an
//!   elevated run made inside). Windows passes the inheritable entries on
//!   to everything inside that inherits, so files and folders made before
//!   the start get them too, and everything made later inherits them. An
//!   entry inside that doesn't inherit keeps its own permissions.
//! - **Only when Lodestar can vouch for the folder** ([`plan`]): a real
//!   folder (not a symbolic link or junction; a synced folder's
//!   placeholder counts as a folder), not a drive's root, plainly
//!   Lodestar's (empty, or holding one of its [`MARKERS`]), belonging to
//!   the account Lodestar runs as (or to `Administrators`), with no entry
//!   of its own that lets another account in. Anything else is left as it
//!   is, with one warning naming the [`Reason`]. Nothing is ever widened,
//!   and a failure to read or change the folder changes nothing more: the
//!   start carries on.
//! - **A folder whose DACL is protected already** is never changed. Who
//!   it names and who owns it are confirmed off the start path
//!   ([`Outcome::log`]): an account by SID other than the one Lodestar
//!   runs as, or an owner other than that account, `SYSTEM` or
//!   `Administrators`, gets the same warning.
//!
//! **Cost.** On the start path, a folder whose DACL is protected already
//! costs one `icacls /save` of its DACL (SDDL, which isn't localised), and
//! so does one left for a reason that needs no account or owner
//! ([`at_a_glance`]). `whoami` runs there only for a folder that may
//! change, and PowerShell (for the folder's owner) only for one that will
//! unless its owner says otherwise; otherwise both run on a thread of
//! their own.
//!
//! The parsing and the decision are plain code tested on every OS; the
//! system side runs the system's own tools by absolute path
//! ([`super::launch::system_command`]), as the workspace forbids
//! `unsafe`.

use std::path::Path;

use super::acl;

/// What Lodestar leaves in a data folder; one is enough to call the
/// folder Lodestar's. Compared as Windows compares names (any case).
pub const MARKERS: [&str; 7] = [
    "lodestar.db",
    "config.toml",
    "index",
    "secrets.key",
    "auth.json",
    "seal.key",
    "dht-state.bin",
];

/// `OWNER RIGHTS`, `SYSTEM`, `Administrators` and `CREATOR OWNER`,
/// spelled out: the accounts a private folder's DACL may name besides the
/// one Lodestar runs as.
const KEPT: [&str; 4] = ["S-1-3-4", "S-1-5-18", "S-1-5-32-544", "S-1-3-0"];

/// `Administrators`, spelled out.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// A folder's DACL as far as [`plan`] needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dacl {
    /// `P`: nothing is inherited from the folder above.
    pub protected: bool,
    /// `NO_ACCESS_CONTROL`: no DACL at all, so anyone may do anything.
    pub null: bool,
    /// The allow entries naming any account but the [`KEPT`] ones, spelled
    /// out, each with whether it was inherited (`ID`).
    pub others: Vec<(String, bool)>,
}

impl Dacl {
    /// Whether the folder is private when Lodestar runs as `own` (when
    /// it's known).
    pub fn private(&self, own: Option<&str>) -> bool {
        self.protected && !self.null && self.others.iter().all(|(sid, _)| Some(sid.as_str()) == own)
    }

    /// Accounts other than `own` let in by entries of the folder's own,
    /// not inherited: someone's deliberate choice, never revoked here.
    pub fn granted_by_hand(&self, own: &str) -> Vec<&str> {
        self.others
            .iter()
            .filter(|(sid, inherited)| !inherited && sid != own)
            .map(|(sid, _)| sid.as_str())
            .collect()
    }
}

/// Reads a DACL in SDDL (`D:PAI(A;OICI;FA;;;SY)…`, with or without its
/// `D:`). `own` spells out machine-relative aliases ([`acl::full_sid`]).
/// Anything it doesn't follow is an error, which [`plan`]'s callers treat
/// as "can't vouch for it".
pub fn parse_dacl(sddl: &str, own: Option<&str>) -> Result<Dacl, String> {
    let mut rest = sddl.trim();
    rest = rest.strip_prefix("D:").unwrap_or(rest);
    let mut dacl = Dacl {
        protected: false,
        null: false,
        others: Vec::new(),
    };
    while !rest.is_empty() && !rest.starts_with('(') && !rest.starts_with("S:") {
        if let Some(r) = rest.strip_prefix("NO_ACCESS_CONTROL") {
            dacl.null = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("AI").or_else(|| rest.strip_prefix("AR")) {
            rest = r;
        } else if let Some(r) = rest.strip_prefix('P') {
            dacl.protected = true;
            rest = r;
        } else {
            return Err("its permissions have flags Lodestar doesn't know".into());
        }
    }
    while let Some(body) = rest.strip_prefix('(') {
        let end = body.find(')').ok_or("a malformed entry")?;
        let fields: Vec<&str> = body[..end].split(';').collect();
        let [kind, flags, _, _, _, sid] = fields[..] else {
            return Err("an entry Lodestar doesn't know".into());
        };
        match kind {
            "A" => {
                let sid = acl::full_sid(sid, own);
                if !KEPT.contains(&sid.as_str()) {
                    dacl.others.push((sid, flag_set(flags, "ID")));
                }
            }
            // A deny entry never lets anyone in.
            "D" => {}
            _ => return Err(format!("it has an entry of type {kind}")),
        }
        rest = &body[end + 1..];
    }
    if rest.is_empty() || rest.starts_with("S:") {
        Ok(dacl)
    } else {
        Err("a malformed entry".into())
    }
}

/// Whether an entry's flags (`OICIID`, two letters each) include `flag`.
fn flag_set(flags: &str, flag: &str) -> bool {
    flags.as_bytes().chunks(2).any(|c| c == flag.as_bytes())
}

/// Why a folder was left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A symbolic link or junction.
    Link,
    /// A drive's root.
    DriveRoot,
    /// Neither empty nor holding one of the [`MARKERS`].
    NotLodestars,
    /// It belongs to an account Lodestar can't vouch for.
    OtherOwner,
    /// An entry of its own lets another account in.
    HandMadeEntry,
    /// Reading or changing its permissions failed.
    ToolFailed,
}

impl Reason {
    /// The reason as the log names it.
    pub fn code(self) -> &'static str {
        match self {
            Reason::Link => "link",
            Reason::DriveRoot => "drive_root",
            Reason::NotLodestars => "not_lodestars",
            Reason::OtherOwner => "other_owner",
            Reason::HandMadeEntry => "hand_made_entry",
            Reason::ToolFailed => "tool_failed",
        }
    }
}

/// What [`plan`] knows about the folder.
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    /// A symbolic link or junction.
    pub link: bool,
    /// A drive's root (`C:\`).
    pub drive_root: bool,
    /// Empty, or holding one of the [`MARKERS`].
    pub plainly_lodestars: bool,
    /// The folder's owner, spelled out.
    pub owner: &'a str,
    /// The account Lodestar runs as.
    pub own: &'a str,
    pub dacl: &'a Dacl,
}

/// What to do with the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Private already.
    Keep,
    /// Make it private ([`tighten_args`]).
    Tighten,
    /// Lodestar can't vouch for it: leave it as it is, with a warning.
    Leave(Reason),
}

/// The decision, as the module's header gives it.
pub fn plan(f: &Facts<'_>) -> Plan {
    if f.dacl.private(Some(f.own)) {
        return Plan::Keep;
    }
    if let Some(why) = at_a_glance(f.link, f.drive_root, f.plainly_lodestars) {
        return Plan::Leave(why);
    }
    if !f.dacl.granted_by_hand(f.own).is_empty() {
        return Plan::Leave(Reason::HandMadeEntry);
    }
    if f.owner != f.own && f.owner != ADMINISTRATORS {
        return Plan::Leave(Reason::OtherOwner);
    }
    Plan::Tighten
}

/// [`plan`]'s reasons that need no account and no owner, checked first so
/// a folder that's left anyway costs no slow tool.
pub fn at_a_glance(link: bool, drive_root: bool, plainly_lodestars: bool) -> Option<Reason> {
    if link {
        Some(Reason::Link)
    } else if drive_root {
        Some(Reason::DriveRoot)
    } else if !plainly_lodestars {
        Some(Reason::NotLodestars)
    } else {
        None
    }
}

/// Whether a private folder's owner is one Lodestar can vouch for: the
/// account it runs as, `SYSTEM` or `Administrators` (spelled out).
pub fn trusted_owner(owner: &str, own: &str) -> bool {
    owner == own || owner == ADMINISTRATORS || owner == "S-1-5-18"
}

/// Whether a folder holding `names` is plainly Lodestar's: empty, or
/// holding one of the [`MARKERS`].
pub fn plainly_lodestars<S: AsRef<str>>(names: &[S]) -> bool {
    names.is_empty()
        || names
            .iter()
            .any(|n| MARKERS.iter().any(|m| m.eq_ignore_ascii_case(n.as_ref())))
}

/// The `icacls` arguments that make `dir` private, after the path: the
/// inherited entries go, and the kept accounts and `own`, the account
/// Lodestar runs as, get inheritable full control. `/L` acts on a link
/// itself, never on what it points to.
pub fn tighten_args(own: &str) -> Vec<String> {
    let mut args = vec!["/inheritance:r".to_string(), "/grant:r".to_string()];
    for sid in ["S-1-3-4", "S-1-5-18", ADMINISTRATORS, own] {
        args.push(format!("*{sid}:(OI)(CI)F"));
    }
    args.extend(["/L".to_string(), "/Q".to_string()]);
    args
}

/// The SDDL `icacls <dir> /save <file>` wrote for `name`, the folder's
/// own name: the line after the one naming it. The file is UTF-16LE
/// (with or without a byte order mark); UTF-8 is read too.
pub fn saved_dacl(bytes: &[u8], name: &str) -> Result<String, String> {
    let utf16 = bytes.len().is_multiple_of(2).then(|| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    });
    // UTF-16 when it decodes to SDDL lines: a name of any script is read.
    let text = match utf16 {
        Some(t)
            if bytes.starts_with(&[0xFF, 0xFE])
                || t.lines().any(|l| l.trim().starts_with("D:")) =>
        {
            t
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    while let Some(line) = lines.next() {
        if line.eq_ignore_ascii_case(name) {
            return match lines.next() {
                Some(sddl) if sddl.starts_with("D:") => Ok(sddl.to_string()),
                _ => Err("icacls saved no DACL for the folder".into()),
            };
        }
    }
    Err("icacls saved nothing for the folder".into())
}

/// How [`secure`] left the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Private already.
    Private,
    /// Made private now.
    Tightened,
    /// Not looked at: the service's folder, which has its own rules.
    Kept,
    /// Lodestar can't vouch for it, or reading or changing it failed. It
    /// was never widened; a change that failed part way may have narrowed
    /// it.
    Left(Reason),
}

impl Outcome {
    /// One warning when the folder was left as it is. Called once logging
    /// is up ([`secure`] runs before, so its own files can't make the
    /// folder look like someone else's). For a folder whose DACL was
    /// protected already, who it names and who owns it are confirmed on a
    /// thread of their own (`whoami` and PowerShell are slow to start),
    /// with the same warning unless both are ones Lodestar can vouch for
    /// ([`Dacl::private`], [`trusted_owner`]).
    pub fn log(&self, dir: &Path) {
        match self {
            Outcome::Left(why) => warn(dir, *why),
            #[cfg(windows)]
            Outcome::Private => {
                let dir = dir.to_path_buf();
                let _ = std::thread::Builder::new()
                    .name("data-folder-owner".into())
                    .spawn(move || {
                        if let Err(why) = system::confirm_private(&dir) {
                            warn(&dir, why);
                        }
                    });
            }
            _ => {}
        }
    }
}

/// The data folder's warning on Windows, with its reason.
fn warn(dir: &Path, why: Reason) {
    use crate::logging::events;
    use lodestar_log::{Path as LogPath, log_event};
    log_event!(
        events::SYSTEM_DATA_DIR_NOT_PRIVATE,
        path = LogPath::new(dir),
        reason = why.code()
    );
}

/// Creates `dir` if it's missing and makes it private when Lodestar can
/// vouch for it (the module's header). Never fails the start: a problem
/// is an [`Outcome::Left`], which [`Outcome::log`] warns about.
#[cfg(windows)]
pub fn secure(dir: &Path) -> Outcome {
    if crate::data_dir::ensure(dir).is_err() {
        // The start reports the folder it can't create.
        return Outcome::Left(Reason::ToolFailed);
    }
    system::secure(dir).unwrap_or(Outcome::Left(Reason::ToolFailed))
}

#[cfg(windows)]
mod system {
    use std::io::Read;
    use std::path::Path;

    use super::{Facts, Outcome, Plan, Reason, acl};

    /// A tool's failure, for the caller's [`Reason::ToolFailed`].
    type Failed = String;

    pub(super) fn secure(dir: &Path) -> Result<Outcome, Failed> {
        // `icacls` runs in System32, so it's given the full path.
        let dir = &std::path::absolute(dir).map_err(|e| e.to_string())?;
        let name = name(dir);
        // A symbolic link or junction is never vouched for, whatever its
        // own DACL. Other reparse points (a synced folder's placeholder)
        // are folders like any other.
        let link = std::fs::symlink_metadata(dir)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink();
        if link {
            return Ok(Outcome::Left(Reason::Link));
        }
        let sddl = saved(dir, &name)?;
        let dacl = super::parse_dacl(&sddl, None)?;
        // Protected already: never changed here, and confirmed off the
        // start path (`Outcome::log`).
        if dacl.protected && !dacl.null {
            return Ok(Outcome::Private);
        }
        // What needs no slow tool first: a folder left anyway stops here.
        let drive_root = std::fs::canonicalize(dir)
            .map_err(|e| e.to_string())?
            .parent()
            .is_none();
        let names: Vec<String> = std::fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let plainly_lodestars = super::plainly_lodestars(&names);
        if let Some(why) = super::at_a_glance(link, drive_root, plainly_lodestars) {
            return Ok(Outcome::Left(why));
        }
        let own = acl::process_sid().ok_or("the account Lodestar runs as is unknown")?;
        // Spelled out again, now that `own` is known.
        let dacl = super::parse_dacl(&sddl, Some(own))?;
        if !dacl.granted_by_hand(own).is_empty() {
            return Ok(Outcome::Left(Reason::HandMadeEntry));
        }
        let owner = owner(dir, own)?;
        let facts = Facts {
            link,
            drive_root,
            plainly_lodestars,
            owner: &owner,
            own,
            dacl: &dacl,
        };
        match super::plan(&facts) {
            Plan::Keep => Ok(Outcome::Private),
            Plan::Leave(why) => Ok(Outcome::Left(why)),
            Plan::Tighten => {
                icacls(dir, &super::tighten_args(own))?;
                let after = super::parse_dacl(&saved(dir, &name)?, Some(own))?;
                if !after.private(Some(own)) {
                    return Err("its permissions didn't change".into());
                }
                // Still the folder that was vouched for.
                if !super::trusted_owner(&self::owner(dir, own)?, own) {
                    return Ok(Outcome::Left(Reason::OtherOwner));
                }
                Ok(Outcome::Tightened)
            }
        }
    }

    /// The folder's own name, as `icacls /save` writes it.
    fn name(dir: &Path) -> String {
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The folder's owner, spelled out (PowerShell's `Get-Acl`).
    fn owner(dir: &Path, own: &str) -> Result<String, Failed> {
        let sddl = acl::folder_sddl_unless_link(dir)?;
        Ok(acl::full_sid(&acl::parse_sddl(&sddl)?.owner, Some(own)))
    }

    /// `Ok` when a folder whose DACL is protected names only accounts and
    /// has an owner Lodestar can vouch for.
    pub(super) fn confirm_private(dir: &Path) -> Result<(), Reason> {
        let failed = |_| Reason::ToolFailed;
        let dir = &std::path::absolute(dir).map_err(|_| Reason::ToolFailed)?;
        let own = acl::process_sid().ok_or(Reason::ToolFailed)?;
        let dacl = super::parse_dacl(&saved(dir, &name(dir)).map_err(failed)?, Some(own))
            .map_err(failed)?;
        if !dacl.private(Some(own)) {
            return Err(Reason::HandMadeEntry);
        }
        if !super::trusted_owner(&owner(dir, own).map_err(failed)?, own) {
            return Err(Reason::OtherOwner);
        }
        Ok(())
    }

    /// The folder's DACL in SDDL, from `icacls <dir> /save`.
    fn saved(dir: &Path, name: &str) -> Result<String, Failed> {
        let file = SaveFile::new()?;
        icacls(
            dir,
            &[
                "/save".to_string(),
                file.0.to_string_lossy().into_owned(),
                "/L".to_string(),
                "/Q".to_string(),
            ],
        )?;
        let mut bytes = Vec::new();
        std::fs::File::open(&file.0)
            .and_then(|f| f.take(64 * 1024).read_to_end(&mut bytes))
            .map_err(|e| format!("icacls's output couldn't be read ({e})"))?;
        super::saved_dacl(&bytes, name)
    }

    /// `icacls <dir> <args>`, by absolute path, with no window.
    fn icacls(dir: &Path, args: &[String]) -> Result<(), String> {
        let status = crate::windows::launch::system_command("icacls.exe")
            .map_err(|e| e.to_string())?
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|e| format!("icacls couldn't start ({e})"))?;
        if status.success() {
            Ok(())
        } else {
            Err(match status.code() {
                Some(code) => format!("icacls exited with {code}"),
                None => "icacls failed".into(),
            })
        }
    }

    /// A new, empty file in the user's temporary folder (the account's
    /// own) for `icacls /save`, under a random name, created new so
    /// nothing already there is used; removed when dropped.
    struct SaveFile(std::path::PathBuf);

    impl SaveFile {
        fn new() -> Result<SaveFile, String> {
            use std::hash::{BuildHasher, Hasher};
            let random = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            let path = std::env::temp_dir().join(format!(
                "lodestar-acl-{}-{random:016x}.txt",
                std::process::id()
            ));
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| format!("a temporary file couldn't be made ({e})"))?;
            Ok(SaveFile(path))
        }
    }

    impl Drop for SaveFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "S-1-5-21-1-2-3-1001";
    const OTHER: &str = "S-1-5-21-1-2-3-1002";

    /// A DACL of inherited entries only, broad groups among them.
    const INHERITED: &str = "D:AI(A;OICIID;FA;;;BA)(A;OICIID;FA;;;SY)(A;OICIIOID;SDGXGWGR;;;AU)\
                             (A;ID;0x1301bf;;;AU)(A;OICIID;0x1200a9;;;BU)";
    /// What [`tighten_args`] leaves.
    const TIGHTENED: &str = "D:PAI(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

    fn facts<'a>(dacl: &'a Dacl, owner: &'a str) -> Facts<'a> {
        Facts {
            link: false,
            drive_root: false,
            plainly_lodestars: true,
            owner,
            own: USER,
            dacl,
        }
    }

    #[test]
    fn a_private_dacl_is_protected_and_names_only_the_kept_accounts() {
        let d = parse_dacl(TIGHTENED, None).unwrap();
        assert!(d.private(None));
        // With the account Lodestar runs as, and a deny entry.
        let with_own = format!("{TIGHTENED}(A;OICI;FA;;;{USER})(D;;FA;;;WD)");
        let d = parse_dacl(&with_own, None).unwrap();
        assert!(!d.private(None), "an account by SID needs `own`");
        assert!(d.private(Some(USER)));
        assert!(!d.private(Some(OTHER)));
        // Inherited, unprotected, another account, or no DACL at all.
        for dacl in [
            INHERITED.to_string(),
            "D:AI(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)".to_string(),
            format!("{TIGHTENED}(A;OICI;0x1200a9;;;BU)"),
            format!("{TIGHTENED}(A;;FA;;;{OTHER})"),
            "D:NO_ACCESS_CONTROL".to_string(),
        ] {
            assert!(
                !parse_dacl(&dacl, None).unwrap().private(Some(USER)),
                "{dacl}"
            );
        }
        // A SACL after the DACL is fine; anything unknown is an error.
        assert!(
            parse_dacl(&format!("{TIGHTENED}S:AI"), None)
                .unwrap()
                .private(None)
        );
        for bad in [
            "D:XY(A;;FA;;;SY)",
            "D:P(A;;FA;;SY)",
            "D:P(OA;;FA;;;SY)",
            "D:P(A;;FA;;;SY",
            "D:P(A;;FA;;;SY)junk",
        ] {
            assert!(parse_dacl(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn inherited_and_hand_made_entries_are_told_apart() {
        let d = parse_dacl(&format!("{INHERITED}(A;OICI;FA;;;{OTHER})"), None).unwrap();
        assert_eq!(
            d.others,
            [
                ("S-1-5-11".to_string(), true),
                ("S-1-5-11".to_string(), true),
                ("S-1-5-32-545".to_string(), true),
                (OTHER.to_string(), false),
            ]
        );
        assert_eq!(d.granted_by_hand(USER), [OTHER]);
        let d = parse_dacl(&format!("{INHERITED}(A;OICI;FA;;;{USER})"), None).unwrap();
        assert!(d.granted_by_hand(USER).is_empty());
    }

    #[test]
    fn only_a_folder_lodestar_can_vouch_for_is_tightened() {
        let open = parse_dacl(INHERITED, None).unwrap();
        let private = parse_dacl(TIGHTENED, None).unwrap();
        // Its own, or made by an elevated run (owned by Administrators).
        assert_eq!(plan(&facts(&open, USER)), Plan::Tighten);
        assert_eq!(plan(&facts(&open, ADMINISTRATORS)), Plan::Tighten);
        // Private already: kept, whatever else holds.
        let kept = Facts {
            link: true,
            drive_root: true,
            plainly_lodestars: false,
            ..facts(&private, OTHER)
        };
        assert_eq!(plan(&kept), Plan::Keep);
        // Anything Lodestar can't vouch for is left, with its reason.
        let leave = |f: Facts<'_>, why: Reason| assert_eq!(plan(&f), Plan::Leave(why), "{f:?}");
        leave(
            Facts {
                link: true,
                ..facts(&open, USER)
            },
            Reason::Link,
        );
        leave(
            Facts {
                drive_root: true,
                ..facts(&open, USER)
            },
            Reason::DriveRoot,
        );
        leave(
            Facts {
                plainly_lodestars: false,
                ..facts(&open, USER)
            },
            Reason::NotLodestars,
        );
        leave(facts(&open, OTHER), Reason::OtherOwner);
        leave(facts(&open, "S-1-5-18"), Reason::OtherOwner);
        let by_hand = parse_dacl(&format!("{INHERITED}(A;OICI;FA;;;{OTHER})"), None).unwrap();
        leave(facts(&by_hand, USER), Reason::HandMadeEntry);
    }

    #[test]
    fn the_reasons_that_need_no_slow_tool_agree_with_the_plan() {
        assert_eq!(at_a_glance(false, false, true), None);
        assert_eq!(at_a_glance(true, true, false), Some(Reason::Link));
        assert_eq!(at_a_glance(false, true, false), Some(Reason::DriveRoot));
        assert_eq!(at_a_glance(false, false, false), Some(Reason::NotLodestars));
        let codes: Vec<&str> = [
            Reason::Link,
            Reason::DriveRoot,
            Reason::NotLodestars,
            Reason::OtherOwner,
            Reason::HandMadeEntry,
            Reason::ToolFailed,
        ]
        .into_iter()
        .map(Reason::code)
        .collect();
        for (i, c) in codes.iter().enumerate() {
            assert!(!codes[..i].contains(c), "{c} twice");
            assert!(
                c.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_'),
                "{c}"
            );
        }
    }

    #[test]
    fn a_folder_is_plainly_lodestars_when_empty_or_marked() {
        assert!(plainly_lodestars::<&str>(&[]));
        assert!(plainly_lodestars(&["logs", "LODESTAR.DB"]));
        assert!(plainly_lodestars(&["config.toml"]));
        assert!(!plainly_lodestars(&["logs"]));
        assert!(!plainly_lodestars(&["Documents", "Pictures"]));
    }

    #[test]
    fn tightening_grants_only_the_kept_accounts_and_the_running_one_inheritably() {
        let args = tighten_args(USER);
        assert_eq!(args[..2], ["/inheritance:r", "/grant:r"]);
        let grants: Vec<&String> = args.iter().filter(|a| a.starts_with('*')).collect();
        assert_eq!(
            grants,
            [
                "*S-1-3-4:(OI)(CI)F",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
                &format!("*{USER}:(OI)(CI)F"),
            ]
        );
        assert!(args.contains(&"/L".to_string()));
        // What it leaves is private for the running account.
        let left = format!("{TIGHTENED}(A;OICI;FA;;;{USER})");
        assert!(parse_dacl(&left, None).unwrap().private(Some(USER)));
        // Nothing names a broad group.
        for a in &args {
            for broad in ["S-1-1-0", "S-1-5-11", "S-1-5-32-545", "S-1-5-4"] {
                assert!(!a.contains(&format!("*{broad}:")), "{a}");
            }
        }
    }

    #[test]
    fn a_private_folders_owner_must_be_one_lodestar_can_vouch_for() {
        assert!(trusted_owner(USER, USER));
        assert!(trusted_owner(ADMINISTRATORS, USER));
        assert!(trusted_owner("S-1-5-18", USER));
        assert!(!trusted_owner(OTHER, USER));
        assert!(!trusted_owner("S-1-5-32-545", USER));
    }

    #[test]
    fn reads_the_folders_line_from_icacls_saved_output() {
        let text = format!("data\r\n{TIGHTENED}\r\n");
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut bom = vec![0xFF, 0xFE];
        bom.extend(&utf16);
        for bytes in [utf16.clone(), bom, text.clone().into_bytes()] {
            assert_eq!(saved_dacl(&bytes, "DATA").unwrap(), TIGHTENED);
        }
        // A name in any script, in UTF-16 with no byte order mark.
        let named: Vec<u8> = format!("数据\r\n{TIGHTENED}\r\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(saved_dacl(&named, "数据").unwrap(), TIGHTENED);
        assert!(saved_dacl(b"other\r\nD:P\r\n", "data").is_err());
        assert!(saved_dacl(b"data\r\nnot sddl\r\n", "data").is_err());
        assert!(saved_dacl(b"", "data").is_err());
    }
}

/// On Windows, against real folders: a folder is made private once, and
/// a second start finds it private without changing it.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn a_new_folder_is_made_private_and_a_second_check_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        assert_eq!(secure(&dir), Outcome::Tightened);
        std::fs::write(dir.join("lodestar.db"), b"").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(secure(&dir), Outcome::Private);
        let took = started.elapsed();
        // Shown in CI's log (libtest captures only print!/eprint!).
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "::notice title=data folder check::an already private data folder took {} ms to check",
            took.as_millis()
        );
        // The owner keeps its access to what's made inside.
        std::fs::write(dir.join("lodestar.db"), b"x").unwrap();
        assert_eq!(std::fs::read(dir.join("lodestar.db")).unwrap(), b"x");
    }

    #[test]
    fn a_folder_that_isnt_plainly_lodestars_is_left_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("someone");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), b"").unwrap();
        assert_eq!(secure(&dir), Outcome::Left(Reason::NotLodestars));
    }

    /// `icacls <path>`'s listing, to compare a folder's permissions
    /// before and after.
    fn listing(path: &Path) -> String {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let out = std::process::Command::new(Path::new(&root).join(r"System32\icacls.exe"))
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn a_junction_is_left_and_its_target_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let junction = tmp.path().join("data");
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let made = std::process::Command::new(Path::new(&root).join(r"System32\cmd.exe"))
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let before = listing(&target);
        assert_eq!(secure(&junction), Outcome::Left(Reason::Link));
        assert_eq!(listing(&target), before);
    }
}
