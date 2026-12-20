//! Making sure the service's default data folder is private (architecture
//! §11, §12). `%ProgramData%` lets every local user read and create
//! folders and files, and a new folder inherits that. Lodestar keeps its
//! session key (`auth.json`), its log (with the setup token) and its
//! database there, and the service reads `config.toml` from it, so before
//! anything is read or written the folder must be private:
//! - its owner is `SYSTEM`, `Administrators` or the service's own SID
//!   (`NT SERVICE\<name>`, which owns a folder it created): an owner can
//!   always rewrite the ACL;
//! - its DACL is protected (nothing inherited) and allows only those two
//!   and the service's own SID (`NT SERVICE\<name>`). A shared account
//!   such as LocalService isn't enough: many other services run as it;
//! - nothing directly inside it is owned by anyone else, and nothing
//!   anywhere inside it is a link, junction or other reparse point: such an
//!   entry could have been planted before the folder was private;
//! - everything directly inside it, and the files below that hold a
//!   secret (the logs and [`NAMED`]), lets in only those accounts, `OWNER RIGHTS` and
//!   `CREATOR OWNER`, with no deny entry ([`entry_dacl`]).
//!
//! These are the installer's rules too (`packaging/windows/
//! secure-datadir.ps1`, `docs/decisions/2026-10-22-P-release.md`); the two
//! must stay in step. A `.lodestar-secured` marker is written once the
//! folder passes, as a hint for the installer only: nothing trusts it.
//!
//! This is checked at every start. A missing folder is created with its
//! final ACL in one step. The service never repairs a folder: one that
//! isn't private is refused, and only the installer secures an existing
//! folder. (A user who created the folder can keep a handle that survives
//! any owner or ACL change made afterwards.)
//!
//! The policy and the SDDL parsing are plain code tested on every OS;
//! [`Windows`] is the system side. The workspace forbids `unsafe`, so it
//! reads ACLs with PowerShell's `Get-Acl` (SDDL isn't localised) and
//! creates the folder through .NET, both by absolute path.

use crate::text::default_ignorable;
use std::io;
use std::path::Path;

/// Written once the folder passes; a hint for the installer, trusted by
/// nothing.
pub const MARKER: &str = ".lodestar-secured";

/// One security descriptor in SDDL, as far as the check needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    /// `O:`, as SDDL writes it (`BA`, `SY`, `S-1-5-80-…`).
    pub owner: String,
    /// `D:`, as SDDL writes it.
    pub dacl: String,
}

/// Splits SDDL (`O:BAG:SYD:PAI(A;OICI;FA;;;SY)…`) into owner and DACL.
pub fn parse_sddl(sddl: &str) -> Result<Descriptor, String> {
    let sddl = sddl.trim();
    let rest = sddl
        .strip_prefix("O:")
        .ok_or("no owner in its security descriptor")?;
    // SIDs and aliases never contain ':', so the owner ends where the next
    // component's letter-and-colon starts.
    let end = rest
        .find(':')
        .map(|i| i.saturating_sub(1))
        .unwrap_or(rest.len());
    let owner = rest[..end].to_string();
    let after = &rest[end..];
    let dacl = after
        .strip_prefix("D:")
        .or_else(|| {
            // `G:<group>` sits between the owner and the DACL.
            let g = after.strip_prefix("G:")?;
            let i = g.find("D:")?;
            Some(&g[i + 2..])
        })
        .ok_or("no DACL in its security descriptor")?;
    if owner.is_empty() {
        return Err("no owner in its security descriptor".into());
    }
    Ok(Descriptor {
        owner,
        dacl: dacl.to_string(),
    })
}

/// `SYSTEM`, `Administrators` or the service's own SID.
pub fn trusted(sid: &str, own_sid: Option<&str>) -> bool {
    matches!(sid, "SY" | "BA" | "S-1-5-18" | "S-1-5-32-544") || Some(sid) == own_sid
}

/// Checks a DACL in SDDL (the part after `D:`), strictly: flags only `P`
/// (required), `AI` and `AR`; entries only allow (`A`) for a [trusted]
/// SID and deny (`D`); nothing after the last entry but a SACL. A NULL
/// DACL (`NO_ACCESS_CONTROL`), object or conditional entries, and
/// anything unparsed are refused.
pub fn check_dacl(dacl: &str, own_sid: Option<&str>) -> Result<(), String> {
    check_entries(dacl, true, true, &|sid| trusted(sid, own_sid))
}

/// The accounts a DACL lets in beyond [trusted] ones, when that is all
/// that's wrong with it: otherwise [`check_dacl`]'s rules hold (protected,
/// known flags, allow and deny entries only). `None` when the DACL passes
/// [`check_dacl`] as it is, fails it for any other reason, or holds a deny
/// entry. Explorer's
/// **Continue** on the folder's permission prompt adds exactly one such
/// entry, for the administrator who clicked it (owner §2.52).
pub fn extra_accounts(dacl: &str, own_sid: Option<&str>) -> Option<Vec<String>> {
    let extra = std::cell::RefCell::new(Vec::<String>::new());
    let allowed = |sid: &str| {
        if !trusted(sid, own_sid) {
            let mut extra = extra.borrow_mut();
            if !extra.iter().any(|s| s == sid) {
                extra.push(sid.to_string());
            }
        }
        true
    };
    check_entries(dacl, true, true, &allowed).ok()?;
    // A deny entry is someone's deliberate change: not Explorer's, so not
    // the one case Repair re-secures.
    if dacl.contains("(D;") {
        return None;
    }
    let extra = extra.into_inner();
    (!extra.is_empty()).then_some(extra)
}

/// [`check_dacl`]'s rules, with `allowed` deciding who an allow entry may
/// name, `protected` whether the DACL must not inherit, and `deny` whether
/// a deny entry may stand.
fn check_entries(
    dacl: &str,
    protected: bool,
    deny: bool,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let mut rest = dacl;
    let mut is_protected = false;
    while !rest.is_empty() && !rest.starts_with('(') && !rest.starts_with("S:") {
        if rest.starts_with("NO_ACCESS_CONTROL") {
            return Err("it has no access control at all (a NULL DACL)".into());
        } else if let Some(r) = rest.strip_prefix("AI").or_else(|| rest.strip_prefix("AR")) {
            rest = r;
        } else if let Some(r) = rest.strip_prefix('P') {
            is_protected = true;
            rest = r;
        } else {
            return Err("its permissions have flags Lodestar doesn't know".into());
        }
    }
    if protected && !is_protected {
        return Err("it inherits permissions from its parent folder".into());
    }
    while let Some(body) = rest.strip_prefix('(') {
        let end = body.find(')').ok_or("a malformed entry")?;
        let fields: Vec<&str> = body[..end].split(';').collect();
        let [kind, _, _, _, _, sid] = fields[..] else {
            return Err("an entry Lodestar doesn't know".into());
        };
        match kind {
            "A" if allowed(sid) => {}
            "A" => return Err(format!("it grants access to {sid}")),
            "D" if deny => {}
            _ => return Err(format!("it has an entry of type {kind}")),
        }
        rest = &body[end + 1..];
    }
    if rest.is_empty() || rest.starts_with("S:") {
        Ok(())
    } else {
        Err("a malformed entry".into())
    }
}

/// Whether a logs folder is private (B-log1b), from its security
/// descriptor: its owner and its DACL decide, never a flag in its
/// `index.json` that anyone who can write there could plant.
///
/// - Its owner is `SYSTEM`, `Administrators`, or `own`, the account
///   Lodestar runs as (a user's SID, or the service's `NT SERVICE\…`).
/// - Its DACL, inherited entries included, allows only those, `OWNER
///   RIGHTS` (`OW`, how `restrict_dir_acl` grants the owner) and `CREATOR
///   OWNER` (`CO`, which only ever names whoever made an entry inside, and
///   only those who may write there can). Deny entries are fine.
/// - Unlike the data folder's, the DACL may inherit: the service's logs
///   folder inherits the private data folder's (`windows::logfile`).
pub fn log_folder_private(sddl: &str, own: Option<&str>) -> Result<(), String> {
    let d = parse_sddl(sddl)?;
    let owner = full_sid(&d.owner, own);
    if !matches!(owner.as_str(), "S-1-5-18" | "S-1-5-32-544") && Some(owner.as_str()) != own {
        return Err(format!("it belongs to {}", d.owner));
    }
    check_entries(&d.dacl, false, true, &|sid| private_sid(sid, own))
}

/// Who a private item's allow entries may name: `SYSTEM`,
/// `Administrators`, `own`, `OWNER RIGHTS` and `CREATOR OWNER`.
fn private_sid(sid: &str, own: Option<&str>) -> bool {
    let sid = full_sid(sid, own);
    matches!(
        sid.as_str(),
        "S-1-5-18" | "S-1-5-32-544" | "S-1-3-4" | "S-1-3-0"
    ) || Some(sid.as_str()) == own
}

/// Checks the DACL of an item inside the data folder: the installer's rule
/// for everything inside it. Allow entries only for [`log_folder_private`]'s
/// accounts (and `also`), inherited or not; no deny entry.
pub fn entry_dacl(dacl: &str, own: Option<&str>, also: &[String]) -> Result<(), String> {
    check_entries(dacl, false, false, &|sid| {
        private_sid(sid, own) || also.iter().any(|a| a == sid)
    })
}

/// A SID as SDDL writes it, spelled out. SDDL abbreviates well-known
/// SIDs (`SY`, `LS`), and a machine's own accounts by their RID (`LA`, the
/// built-in Administrator, which a CI runner may run as), while `whoami`
/// gives the full SID. The machine-relative ones take `own`'s machine
/// prefix, when `own` is a local account. An alias not listed stays as it
/// is, so it matches nothing: fail closed.
pub fn full_sid(sid: &str, own: Option<&str>) -> String {
    let well_known = match sid {
        "SY" => Some("S-1-5-18"),
        "BA" => Some("S-1-5-32-544"),
        "BU" => Some("S-1-5-32-545"),
        "OW" => Some("S-1-3-4"),
        "CO" => Some("S-1-3-0"),
        "LS" => Some("S-1-5-19"),
        "NS" => Some("S-1-5-20"),
        "WD" => Some("S-1-1-0"),
        "AU" => Some("S-1-5-11"),
        _ => None,
    };
    if let Some(full) = well_known {
        return full.to_string();
    }
    let rid = match sid {
        "LA" => Some("500"),
        "LG" => Some("501"),
        _ => None,
    };
    let prefix = own
        .filter(|o| o.starts_with("S-1-5-21-"))
        .and_then(|o| o.rsplit_once('-'))
        .map(|(prefix, _)| prefix);
    match (rid, prefix) {
        (Some(rid), Some(prefix)) => format!("{prefix}-{rid}"),
        _ => sid.to_string(),
    }
}

/// The SID in `whoami /user /fo csv /nh` output (`"host\\user","S-1-5-…"`).
pub fn parse_whoami_sid(text: &str) -> Option<String> {
    text.split(',')
        .map(|f| f.trim().trim_matches('"'))
        .find(|f| {
            f.strip_prefix("S-1-")
                .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-'))
        })
        .map(String::from)
}

/// What [`Ops::inspect`] reports: the folder and each entry directly in
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub folder: Item,
    pub entries: Vec<Item>,
    /// Reparse points anywhere beneath the folder, by full path.
    pub links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    /// A reparse point: a symbolic link, junction or mount point.
    pub link: bool,
    /// Its security descriptor; empty for a link (not read).
    pub sddl: String,
}

/// Parses the inspection script's output: one tab-separated line per item,
/// `F` for the folder, `E` per entry directly in it, `N` per file in
/// [`LOGS`] or [`NAMED`] file that exists (judged as an entry), `L` per reparse point anywhere
/// beneath it, each `kind, attributes, SDDL, name`.
pub fn parse_inspection(text: &str) -> Result<Inspection, String> {
    let mut folder = None;
    let mut entries = Vec::new();
    let mut links = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut f = line.splitn(4, '\t');
        let (Some(kind), Some(attrs), Some(sddl), Some(name)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(format!("unexpected inspection line {line:?}"));
        };
        let item = Item {
            name: name.trim_end().to_string(),
            link: attrs.contains("ReparsePoint"),
            sddl: sddl.to_string(),
        };
        match kind {
            "F" if folder.is_none() => folder = Some(item),
            "E" => entries.push(item),
            "N" if named(&item.name) => entries.push(item),
            "L" => links.push(item.name),
            _ => return Err(format!("unexpected inspection line {line:?}")),
        }
    }
    Ok(Inspection {
        folder: folder.ok_or("the inspection didn't report the folder")?,
        entries,
        links,
    })
}

/// Why an inspected folder isn't private, or `Ok` when it is.
pub fn verdict(seen: &Inspection, own_sid: Option<&str>) -> Result<(), String> {
    if seen.folder.link {
        return Err("it's a link or junction; Lodestar only uses a real folder".into());
    }
    if let Some(link) = seen.links.first() {
        return Err(format!("{link} is a link or junction inside it"));
    }
    for e in &seen.entries {
        if e.link {
            return Err(format!("{} in it is a link or junction", e.name));
        }
        let d = parse_sddl(&e.sddl).map_err(|why| format!("{}: {why}", e.name))?;
        if !trusted(&d.owner, own_sid) {
            return Err(format!(
                "{} in it belongs to {}, so another user could have put it there",
                e.name, d.owner
            ));
        }
        entry_dacl(&d.dacl, own_sid, &[]).map_err(|why| format!("{} in it: {why}", e.name))?;
    }
    let d = parse_sddl(&seen.folder.sddl)?;
    if !trusted(&d.owner, own_sid) {
        return Err(format!("it belongs to {}", d.owner));
    }
    check_dacl(&d.dacl, own_sid)
}

/// The system side of [`secure_dir`].
pub trait Ops {
    /// `None` when the folder doesn't exist.
    fn inspect(&self, dir: &Path) -> io::Result<Option<Inspection>>;
    /// Creates the folder with its final ACL in one step.
    fn create(&self, dir: &Path) -> io::Result<()>;
    /// An account for a refusal's message, when it can be looked up: its
    /// SID spelled out (an SDDL alias such as `LA`, the built-in
    /// Administrator, names a machine-specific SID) and its name
    /// (`DESKTOP-1\\alex`), if it has one.
    fn account(&self, _sid: &str) -> Option<Account> {
        None
    }
}

/// An account as [`Ops::account`] looks it up: the SID spelled out and
/// the account's name.
pub type Account = (String, Option<String>);

/// What a refusal tells the administrator to do when someone else may
/// have had the folder: the installer's Repair secures an existing folder
/// only when it's empty, or when its one problem is the installing
/// administrator's own entry (owner §2.52), so the contents go first.
pub const MOVE_AWAY: &str = "Someone else may have put files in it. As an administrator, move \
                             everything in it to a safe place and check it, delete the folder, \
                             then run the Lodestar installer's Repair, which creates it again. \
                             See \"Fix Windows service error 3\" in the user guide";

/// A name or SID as it may go into a message: [`plain`], short, no quotes
/// (it's pasted into a command line).
fn printable(text: &str) -> String {
    plain(text)
        .chars()
        .filter(|c| *c != '"')
        .take(256)
        .collect()
}

/// `text` without control characters, format characters (Unicode general
/// category Cf: bidirectional marks and overrides, zero-width characters,
/// the byte order mark) or line and paragraph separators (Zl, Zp), which
/// could make a message read differently from what it says (item names in
/// a refusal are whoever could write the folder's choice).
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !format_or_separator(*c))
        .collect()
}

/// Characters that render as nothing or reorder text: the
/// [`format_or_separator`] ones and every [`default_ignorable`] one. What
/// the temp log's [`quoted`] paths escape (X-win-path-ignorables).
pub(super) fn invisible(c: char) -> bool {
    format_or_separator(c) || default_ignorable(c)
}

/// Unicode's Cf, Zl and Zp characters (Unicode 15): format and separator
/// characters that render as nothing or reorder text. What [`plain`] and
/// the service's Event Log note (`service::one_line`) drop. Narrower than
/// [`invisible`] on purpose: [`plain`] builds a pasteable `icacls` command,
/// which must name the folder as it is, so it drops no more than these.
pub(super) fn format_or_separator(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// A path (or a setting's value) as the temp log shows it: in plain
/// quotes, as Windows users read and paste it (`"C:\ProgramData\Lodestar"`,
/// not `Debug`'s doubled backslashes). A value can come from a config file,
/// so a control or [`invisible`] character (bidirectional controls,
/// zero-width characters, separators, variation selectors) and a `"`
/// are never written raw: each is `\u{…}`. Not `Debug`'s `\t` or `\n`, which, among single
/// backslashes, would read as path text: a TOML `"D:\temp"` holds a TAB,
/// and must not show as the full path `D:\temp`. The Event Log shows the
/// same path without quotes, flattened by `service::one_line` instead, as
/// its one-line message needs. Used by the service's refusals and by
/// [`secure_dir`]'s own errors.
pub(super) fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    escape_into(&mut out, text, |c| c == '"');
    out.push('"');
    out
}

/// Text from elsewhere (the system's own error, which on Windows is
/// PowerShell's stderr and can echo a path or entry name over several
/// lines) on one line, unquoted: every control character, CR and LF
/// included, and every [`invisible`] one as `\u{…}`, as [`quoted`] writes
/// them. A `"` stays as it is, since nothing quotes this text.
pub(super) fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_into(&mut out, text, |_| false);
    out
}

/// `text` into `out`, with control and [`invisible`] characters, and any
/// `also` picks, as `\u{…}`.
fn escape_into(out: &mut String, text: &str, also: impl Fn(char) -> bool) {
    for c in text.chars() {
        if c.is_control() || invisible(c) || also(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
}

/// A SID [`full_sid`] spells out, if it's one `icacls` can take as `*SID`.
fn icacls_sid(sid: &str) -> Option<String> {
    let full = full_sid(sid, None);
    full.strip_prefix("S-1-")
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-'))
        .then_some(full)
}

/// Whether `sid` (spelled out) is a local or domain user account's, the
/// only kind Repair takes (`secure-datadir.ps1`): `S-1-5-21-` and four
/// numbers, and not one of a domain's own groups (RIDs 512 to 527). Never
/// a well-known or built-in SID such as Users.
fn user_account(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-5-21-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && parts[3]
            .parse::<u64>()
            .is_ok_and(|rid| !(512..=527).contains(&rid))
}

/// Why `seen` isn't private and the exact fix, for a refusal. When its only
/// problem is one extra user account, that's the administrator's own entry
/// from Explorer's **Continue** or someone else's: name the account, the
/// `icacls` command that removes it everywhere in the folder, and the
/// installer's Repair (which re-secures exactly that case, owner §2.52).
/// Anything else may have let another user in: [`MOVE_AWAY`].
pub fn refusal(
    dir: &Path,
    seen: &Inspection,
    own_sid: Option<&str>,
    why: &str,
    account: &dyn Fn(&str) -> Option<Account>,
) -> String {
    let dir = printable(&dir.display().to_string());
    let folder = parse_sddl(&seen.folder.sddl)
        .ok()
        .filter(|d| !seen.folder.link && seen.links.is_empty() && trusted(&d.owner, own_sid));
    let extra = folder.and_then(|d| extra_accounts(&d.dacl, own_sid));
    // What's inside may let in the folder's extra accounts too (the
    // folder's entries are inherited), and nothing else.
    let also = extra.clone().unwrap_or_default();
    let clean = seen.entries.iter().all(|e| {
        !e.link
            && parse_sddl(&e.sddl).is_ok_and(|d| {
                trusted(&d.owner, own_sid) && entry_dacl(&d.dacl, own_sid, &also).is_ok()
            })
    });
    let extra = extra.filter(|_| clean);
    // The one extra account, spelled out: a SID as written, or the
    // built-in Administrator or Guest (`LA`, `LG`) as Windows expands it.
    let one = match extra.as_deref() {
        Some([sid]) => match icacls_sid(sid) {
            Some(full) => Some((full.clone(), account(&full).and_then(|a| a.1))),
            None if matches!(sid.as_str(), "LA" | "LG") => {
                account(sid).and_then(|(full, name)| icacls_sid(&full).map(|f| (f, name)))
            }
            None => None,
        },
        _ => None,
    };
    match one.filter(|(full, _)| user_account(full)) {
        Some((full, name)) => {
            let who = match name {
                Some(n) => format!("{} ({full})", printable(&n)),
                None => full.clone(),
            };
            format!(
                "{dir} isn't private: it grants access to {who}. If that is your own administrator \
                 account (Windows Explorer adds it when you click Continue on the folder), run the \
                 Lodestar installer's Repair, or remove it as an administrator with: icacls \"{dir}\" \
                 /remove:g *{full} /T /C. If it's anyone else: {MOVE_AWAY}."
            )
        }
        None => format!("{dir} isn't private: {}. {MOVE_AWAY}.", plain(why)),
    }
}

/// Makes sure `dir` is private for the service with `own_sid`, creating
/// it if needed. It never changes an existing folder. An error says why
/// the service won't use it.
pub fn secure_dir(dir: &Path, own_sid: Option<&str>, ops: &impl Ops) -> Result<(), String> {
    // The folder as the temp log shows every path, quoted, and the
    // system's own error on one line: nothing unprintable raw in either.
    let shown = quoted(&dir.display().to_string());
    let inspect = || {
        ops.inspect(dir)
            .map_err(|e| format!("reading {shown}'s permissions: {}", escaped(&e.to_string())))
    };
    let seen = match inspect()? {
        Some(seen) => seen,
        None => {
            ops.create(dir)
                .map_err(|e| format!("creating {shown}: {}", escaped(&e.to_string())))?;
            inspect()?.ok_or_else(|| format!("{shown} vanished after it was created"))?
        }
    };
    verdict(&seen, own_sid)
        .map_err(|why| refusal(dir, &seen, own_sid, &why, &|sid| ops.account(sid)))?;
    let marker = dir.join(MARKER);
    if !marker.exists() {
        let _ = std::fs::write(marker, "Lodestar checked this folder's permissions.\r\n");
    }
    Ok(())
}

/// The private DACL, for creating the folder.
pub fn private_sddl(own_sid: Option<&str>) -> String {
    let mut s = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_string();
    if let Some(sid) = own_sid {
        s.push_str(&format!("(A;OICI;FA;;;{sid})"));
    }
    s
}

/// The service SID in `sc showsid` output (its labels are translated; the
/// SID isn't).
pub fn parse_service_sid(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|w| {
            w.strip_prefix("S-1-5-80-")
                .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '-'))
        })
        .map(String::from)
}

/// The files below the folder's top level that hold a secret, relative to
/// it, checked as entries are: every file directly in [`LOGS`] (the logs
/// hold the first-run setup token; their number is bounded by rotation)
/// and these, a worker's credentials. Other files deeper down aren't
/// checked at start; the installer checks everything inside.
pub const NAMED: [&str; 1] = [r"cluster\credentials"];

/// The logs folder, relative to the data folder.
pub const LOGS: &str = "logs";

/// Whether `name` is one the inspection may list as below the top level:
/// a [`NAMED`] file or one directly in [`LOGS`].
fn named(name: &str) -> bool {
    NAMED.contains(&name)
        || name
            .strip_prefix(LOGS)
            .and_then(|r| r.strip_prefix('\\'))
            .is_some_and(|f| !f.is_empty() && !f.contains('\\'))
}

/// Lists the folder, what's directly in it, the files directly in [`LOGS`]
/// and the [`NAMED`] files for
/// [`parse_inspection`].
/// The path arrives in an environment variable, so it's never parsed as
/// script. Only cmdlets and property reads, which Constrained Language
/// Mode allows.
pub const INSPECT_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$p = $env:LODESTAR_ACL_PATH
$f = Get-Item -LiteralPath $p -Force
$s = if (\"$($f.Attributes)\" -match 'ReparsePoint') { '' } else { (Get-Acl -LiteralPath $p).Sddl }
\"F`t$($f.Attributes)`t$s`t$($f.Name)\"
if (\"$($f.Attributes)\" -match 'ReparsePoint') { exit 0 }
foreach ($c in Get-ChildItem -LiteralPath $p -Force) {
  $s = if (\"$($c.Attributes)\" -match 'ReparsePoint') { '' } else { (Get-Acl -LiteralPath $c.FullName).Sddl }
  \"E`t$($c.Attributes)`t$s`t$($c.Name)\"
}
$named = @('cluster\\credentials')
$g = Join-Path $p 'logs'
if (Test-Path -LiteralPath $g -PathType Container) {
  foreach ($c in Get-ChildItem -LiteralPath $g -Force -File) { $named += \"logs\\$($c.Name)\" }
}
foreach ($r in $named) {
  $q = Join-Path $p $r
  # A file gone since it was listed (a log rotated, say) is skipped.
  try {
    $c = Get-Item -LiteralPath $q -Force
    $s = if (\"$($c.Attributes)\" -match 'ReparsePoint') { '' } else { (Get-Acl -LiteralPath $q).Sddl }
  } catch { if (Test-Path -LiteralPath $q) { throw }; continue }
  \"N`t$($c.Attributes)`t$s`t$r\"
}
foreach ($l in Get-ChildItem -LiteralPath $p -Force -Recurse -Attributes ReparsePoint) {
  \"L`t$($l.Attributes)`t`t$($l.FullName)\"
}";

/// Creates the folder with its ACL in one call (no window with the
/// inherited one). Needs Full Language Mode. On a path that exists by
/// then (a race), it changes nothing, and the inspection that follows
/// judges what's there.
pub const CREATE_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$s = New-Object System.Security.AccessControl.DirectorySecurity
$s.SetSecurityDescriptorSddlForm($env:LODESTAR_ACL_SDDL)
$null = [System.IO.Directory]::CreateDirectory($env:LODESTAR_ACL_PATH, $s)";

/// [`Ops`] on Windows, for the service with `own_sid`.
#[cfg(windows)]
#[derive(Debug)]
pub struct Windows<'a> {
    pub own_sid: Option<&'a str>,
}

#[cfg(windows)]
impl Windows<'_> {
    fn powershell(&self, script: &str, dir: &Path) -> io::Result<String> {
        self.powershell_with(script, dir, &private_sddl(self.own_sid))
    }

    fn powershell_with(&self, script: &str, dir: &Path, sddl: &str) -> io::Result<String> {
        let mut cmd = super::powershell_command()
            .ok_or_else(|| io::Error::other("the Windows folder can't be found"))?;
        let out = cmd
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .env("LODESTAR_ACL_PATH", dir)
            .env("LODESTAR_ACL_SDDL", sddl)
            .output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ))
        }
    }
}

#[cfg(windows)]
impl Ops for Windows<'_> {
    fn inspect(&self, dir: &Path) -> io::Result<Option<Inspection>> {
        match std::fs::symlink_metadata(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let text = self.powershell(INSPECT_SCRIPT, dir)?;
        parse_inspection(&text).map(Some).map_err(io::Error::other)
    }

    fn create(&self, dir: &Path) -> io::Result<()> {
        // Under Constrained Language Mode this call isn't allowed; the
        // service then refuses, and the installer has to create the folder.
        self.powershell(CREATE_SCRIPT, dir).map(drop)
    }

    /// At most [`NAME_WAIT`]: on a domain member with no domain
    /// controller in reach, a lookup can take long enough to hold up the
    /// refusal past the SCM's patience. Then the message gives the SID
    /// alone.
    fn account(&self, sid: &str) -> Option<Account> {
        use std::io::Read;
        let mut child = super::powershell_command()?
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                NAME_SCRIPT,
            ])
            .env("LODESTAR_ACL_SID", sid)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let deadline = std::time::Instant::now() + NAME_WAIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        let mut out = String::new();
        child.stdout.take()?.read_to_string(&mut out).ok()?;
        if !status.success() {
            return None;
        }
        let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
        let full = lines.next()?.to_string();
        Some((full, lines.next().map(str::to_string)))
    }
}

/// How long a refusal waits for an account's name.
pub const NAME_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A SID or SDDL alias spelled out, then the account's name when it has
/// one. The SID arrives in an environment variable, so it's never parsed
/// as script.
pub const NAME_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$s = New-Object System.Security.Principal.SecurityIdentifier($env:LODESTAR_ACL_SID)
$s.Value
try { $s.Translate([System.Security.Principal.NTAccount]).Value } catch { }";

/// The folder's own SDDL, or nothing for a link or junction. The path
/// arrives in an environment variable, as [`INSPECT_SCRIPT`]'s does.
pub const FOLDER_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$p = $env:LODESTAR_ACL_PATH
$f = Get-Item -LiteralPath $p -Force
if (\"$($f.Attributes)\" -match 'ReparsePoint') { exit 0 }
(Get-Acl -LiteralPath $p).Sddl";

/// [`FOLDER_SCRIPT`], refusing only a symbolic link or a junction: other
/// reparse points, such as a synced folder's placeholder, are read as
/// folders.
pub const FOLDER_UNLESS_LINK_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$p = $env:LODESTAR_ACL_PATH
$f = Get-Item -LiteralPath $p -Force
if ($f.LinkType -eq 'SymbolicLink' -or $f.LinkType -eq 'Junction') { exit 0 }
(Get-Acl -LiteralPath $p).Sddl";

/// A backup folder's DACL: full control for its owner (`OWNER RIGHTS`),
/// `SYSTEM` and `Administrators`, inherited by everything made in it.
pub const OWNER_ONLY_SDDL: &str = "D:PAI(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// A backup folder's DACL ([`OWNER_ONLY_SDDL`]), with full control for
/// `server` too when given: the account the server runs as, for a backup
/// in the data folder's default backup folder, which the server's hourly
/// purge keeps in step with the store and deletes when it expires.
pub fn backup_sddl(server: Option<&str>) -> String {
    let mut s = OWNER_ONLY_SDDL.to_string();
    if let Some(sid) = server {
        s.push_str(&format!("(A;OICI;FA;;;{sid})"));
    }
    s
}

/// [`log_folder_private`] for a backup folder: its allow entries may also
/// name `server` ([`backup_sddl`]).
pub fn backup_folder_private(
    sddl: &str,
    own: Option<&str>,
    server: Option<&str>,
) -> Result<(), String> {
    let d = parse_sddl(sddl)?;
    let owner = full_sid(&d.owner, own);
    if !matches!(owner.as_str(), "S-1-5-18" | "S-1-5-32-544") && Some(owner.as_str()) != own {
        return Err(format!("it belongs to {}", d.owner));
    }
    check_entries(&d.dacl, false, true, &|sid| {
        private_sid(sid, own) || server.is_some_and(|s| full_sid(sid, own) == s)
    })
}

/// Creates `dir` with [`backup_sddl`] for `server` in one call
/// ([`CREATE_SCRIPT`]), so it is never open to anyone else. Needs Full
/// Language Mode. On a path that exists by then, it changes nothing: the
/// caller checks what's there.
#[cfg(windows)]
pub fn create_backup_folder(dir: &Path, server: Option<&str>) -> io::Result<()> {
    let ops = Windows {
        own_sid: process_sid(),
    };
    ops.powershell_with(CREATE_SCRIPT, dir, &backup_sddl(server))
        .map(drop)
}

/// Why the backup folder `dir` isn't private ([`backup_folder_private`]
/// for the account this process runs as and `server`), or `Ok` when it is.
/// A folder whose descriptor can't be read isn't private: fail closed.
#[cfg(windows)]
pub fn backup_folder(dir: &Path, server: Option<&str>) -> Result<(), String> {
    backup_folder_private(&folder_sddl(dir)?, process_sid(), server)
}

/// The account this process runs as, from `whoami` (the workspace forbids
/// `unsafe`, so no token call): read once.
#[cfg(windows)]
pub fn process_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(|| {
        let out = super::system32_command("whoami.exe")?
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .ok()?;
        parse_whoami_sid(&String::from_utf8_lossy(&out.stdout))
    })
    .as_deref()
}

/// Why the logs folder `dir` isn't private, or `Ok` when it is
/// ([`log_folder_private`] for the account this process runs as). A
/// folder whose descriptor can't be read isn't private: fail closed.
#[cfg(windows)]
pub fn log_folder(dir: &Path) -> Result<(), String> {
    log_folder_private(&folder_sddl(dir)?, process_sid())
}

/// The folder's own security descriptor in SDDL ([`FOLDER_SCRIPT`]). A
/// reparse point, or one that can't be read, is an error.
#[cfg(windows)]
pub fn folder_sddl(dir: &Path) -> Result<String, String> {
    folder_sddl_by(FOLDER_SCRIPT, dir)
}

/// [`folder_sddl`] ([`FOLDER_UNLESS_LINK_SCRIPT`]): only a symbolic link
/// or a junction is an error, so a synced folder's placeholder is read.
#[cfg(windows)]
pub fn folder_sddl_unless_link(dir: &Path) -> Result<String, String> {
    folder_sddl_by(FOLDER_UNLESS_LINK_SCRIPT, dir)
}

#[cfg(windows)]
fn folder_sddl_by(script: &str, dir: &Path) -> Result<String, String> {
    let ops = Windows {
        own_sid: process_sid(),
    };
    let sddl = ops
        .powershell(script, dir)
        .map_err(|e| format!("its permissions couldn't be read ({e})"))?;
    let sddl = sddl.trim();
    if sddl.is_empty() {
        return Err("it's a link or junction".into());
    }
    Ok(sddl.to_string())
}

/// The SID of service `name` (`NT SERVICE\<name>`), from `sc showsid`.
#[cfg(windows)]
pub fn service_sid(name: &str) -> io::Result<String> {
    let out = super::system32_command("sc.exe")
        .ok_or_else(|| io::Error::other("the Windows folder can't be found"))?
        .args(["showsid", name])
        .output()?;
    parse_service_sid(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| io::Error::other(format!("no service SID for {name}")))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// The service's own SID (`NT SERVICE\Lodestar`).
    const OWN: &str = "S-1-5-80-1-2-3-4-5";
    const PRIVATE: &str =
        "O:BAG:SYD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-80-1-2-3-4-5)";
    const INHERITED: &str = "O:S-1-5-21-9-9-9-1001G:S-1-5-21-9-9-9-513D:AI(A;OICIID;FA;;;SY)\
                             (A;OICIID;FA;;;BA)(A;OICIID;0x1200a9;;;BU)";

    fn check(dacl: &str) -> Result<(), String> {
        check_dacl(dacl, Some(OWN))
    }

    #[test]
    fn splits_owner_and_dacl() {
        let d = parse_sddl(PRIVATE).unwrap();
        assert_eq!(d.owner, "BA");
        assert!(d.dacl.starts_with("PAI(A;OICI;FA;;;SY)"));
        let d = parse_sddl("O:S-1-5-80-1-2-3-4-5D:P(A;;FA;;;SY)").unwrap();
        assert_eq!(d.owner, OWN);
        assert_eq!(d.dacl, "P(A;;FA;;;SY)");
        assert_eq!(parse_sddl(INHERITED).unwrap().owner, "S-1-5-21-9-9-9-1001");
        assert!(parse_sddl("D:P(A;;FA;;;SY)").is_err());
        assert!(parse_sddl("O:BAG:SY").is_err());
        assert!(parse_sddl("").is_err());
    }

    #[test]
    fn judges_a_logs_folder_by_owner_and_dacl() {
        const USER: &str = "S-1-5-21-1-2-3-1001";
        // Made by `restrict_dir_acl` as a user, or as the service.
        let made = "O:S-1-5-21-1-2-3-1001G:S-1-5-21-1-2-3-513D:PAI(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
        assert_eq!(log_folder_private(made, Some(USER)), Ok(()));
        assert_eq!(
            log_folder_private(&made.replace(USER, OWN), Some(OWN)),
            Ok(())
        );
        // The service's logs folder: inherited from the private data folder.
        let inherited = "O:S-1-5-80-1-2-3-4-5D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;S-1-5-80-1-2-3-4-5)";
        assert_eq!(log_folder_private(inherited, Some(OWN)), Ok(()));
        // Another account's folder, or Lodestar's run as someone else.
        assert!(
            log_folder_private(made, Some(OWN))
                .unwrap_err()
                .contains("belongs to")
        );
        // A folder anyone may read: Users, Everyone, Authenticated Users.
        for who in ["BU", "WD", "AU", "S-1-5-32-545", "S-1-5-21-1-2-3-1002"] {
            let shared = format!("{made}(A;OICI;0x1200a9;;;{who})");
            assert!(log_folder_private(&shared, Some(USER)).is_err(), "{who}");
        }
        // A NULL DACL, an unknown entry, a malformed descriptor.
        assert!(log_folder_private("O:BAD:NO_ACCESS_CONTROL", None).is_err());
        assert!(log_folder_private("O:BAD:P(OA;;FA;;;SY)", None).is_err());
        assert!(log_folder_private("garbage", None).is_err());
        // The built-in Administrator (a CI runner's account) is written
        // `LA`, and LocalService `LS`: spelled out against `whoami`'s SID.
        const ADMIN: &str = "S-1-5-21-1-2-3-500";
        let la =
            "O:LAG:S-1-5-21-1-2-3-513D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;LA)";
        assert_eq!(log_folder_private(la, Some(ADMIN)), Ok(()));
        assert!(
            log_folder_private(la, Some(USER)).is_err(),
            "another machine account's"
        );
        assert!(
            log_folder_private(la, Some(OWN)).is_err(),
            "a service SID has no machine prefix"
        );
        assert_eq!(
            log_folder_private("O:LSD:P(A;;FA;;;LS)(A;;FA;;;SY)", Some("S-1-5-19")),
            Ok(())
        );
        assert!(
            log_folder_private("O:BAD:P(A;;FA;;;XX)", None).is_err(),
            "an unknown alias"
        );
        assert_eq!(full_sid("LA", Some(ADMIN)), ADMIN);
        assert_eq!(full_sid("LA", None), "LA");
        // Deny entries and CREATOR OWNER are fine.
        assert_eq!(
            log_folder_private("O:BAD:P(D;;FA;;;WD)(A;OICIIO;GA;;;CO)(A;;FA;;;SY)", None),
            Ok(())
        );
    }

    #[test]
    fn reads_whoami() {
        assert_eq!(
            parse_whoami_sid("\"host\\user\",\"S-1-5-21-1-2-3-1001\"\r\n").as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        assert_eq!(
            parse_whoami_sid("\"nt service\\lodestar\",\"S-1-5-80-9-8\"").as_deref(),
            Some("S-1-5-80-9-8")
        );
        assert_eq!(parse_whoami_sid("ERROR: no"), None);
    }

    #[test]
    fn checks_the_dacl_strictly() {
        assert_eq!(
            check("PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-80-1-2-3-4-5)"),
            Ok(())
        );
        assert_eq!(check("PARAI(A;;FA;;;S-1-5-18)(D;;FA;;;BU)"), Ok(()));
        assert_eq!(check("P(A;;FA;;;SY)S:(AU;SAFA;FA;;;WD)"), Ok(()));
        assert_eq!(check("P"), Ok(()));
        assert!(
            check("AI(A;OICIID;FA;;;SY)")
                .unwrap_err()
                .contains("inherits")
        );
        // A NULL DACL contains a P but allows everyone.
        assert!(check("PNO_ACCESS_CONTROL").unwrap_err().contains("NULL"));
        assert!(check("NO_ACCESS_CONTROL").is_err());
        assert!(check("PX(A;;FA;;;SY)").is_err());
        // Object and conditional allow entries are refused, whatever SID.
        assert!(check("P(OA;;FA;;;SY)").is_err());
        assert!(check("P(OA;;FA;bf967aba-0de6-11d0-a285-00aa003049e2;;BU)").is_err());
        assert!(check("P(XA;;FA;;;SY;(x))").is_err());
        assert!(check("P(AU;;FA;;;SY)").is_err());
        // Shared service accounts and other services' SIDs aren't enough.
        for sid in [
            "BU",
            "WD",
            "AU",
            "LS",
            "NS",
            "S-1-5-19",
            "S-1-5-80-9-9-9-9-9",
            "S-1-5-21-1-2-3-1001",
        ] {
            assert!(
                check(&format!("P(A;;FA;;;SY)(A;;FA;;;{sid})")).is_err(),
                "{sid}"
            );
        }
        // Without its own SID, the service's entry isn't trusted.
        assert!(check_dacl("P(A;;FA;;;S-1-5-80-1-2-3-4-5)", None).is_err());
        // Malformed.
        assert!(check("P(A;;FA;;SY)").is_err());
        assert!(check("P(A;;FA;;;SY").is_err());
        assert!(check("P(A;;FA;;;SY)junk").is_err());
    }

    fn item(name: &str, sddl: &str) -> Item {
        Item {
            name: name.into(),
            link: false,
            sddl: sddl.into(),
        }
    }

    fn seen(folder: &str, entries: &[Item]) -> Inspection {
        Inspection {
            folder: item("Lodestar", folder),
            entries: entries.to_vec(),
            links: Vec::new(),
        }
    }

    #[test]
    fn judges_the_folder_and_what_is_in_it() {
        let own_file = item("auth.json", "O:S-1-5-80-1-2-3-4-5D:AI(A;ID;FA;;;SY)");
        let admin_file = item("config.toml", "O:BAD:AI(A;ID;FA;;;SY)");
        let user_file = item("config.toml", "O:S-1-5-21-9-9-9-1001D:AI(A;ID;FA;;;SY)");
        let v = |s: &Inspection| verdict(s, Some(OWN));
        let refused = |s: &Inspection, why: &str| {
            let err = v(s).unwrap_err();
            assert!(err.contains(why), "{err}");
        };
        assert_eq!(v(&seen(PRIVATE, &[])), Ok(()));
        assert_eq!(v(&seen(PRIVATE, &[own_file.clone(), admin_file])), Ok(()));
        // The service owns a folder it created itself.
        let service_owned =
            format!("O:{OWN}D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{OWN})");
        assert_eq!(v(&seen(&service_owned, &[])), Ok(()));
        // A planted entry is refused, even in a private folder.
        refused(
            &seen(PRIVATE, std::slice::from_ref(&user_file)),
            "belongs to S-1-5-21",
        );
        let link = Item {
            link: true,
            sddl: String::new(),
            ..item("logs", "")
        };
        refused(&seen(PRIVATE, &[link]), "logs in it is a link");
        // A folder that isn't private is refused, empty or not: the
        // service never repairs one.
        refused(&seen(INHERITED, &[]), "belongs to S-1-5-21");
        let admin_open = "O:BAD:AI(A;OICIID;FA;;;SY)(A;OICIID;0x1200a9;;;BU)";
        refused(&seen(admin_open, &[]), "inherits");
        refused(&seen(admin_open, &[own_file]), "inherits");
        // A user-owned folder with a private-looking DACL isn't private.
        refused(
            &seen(
                "O:S-1-5-21-9-9-9-1001D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
                &[],
            ),
            "belongs to S-1-5-21",
        );
        // Another service's SID owns nothing here.
        refused(
            &seen("O:S-1-5-80-9-9-9-9-9D:PAI(A;OICI;FA;;;SY)", &[]),
            "belongs to S-1-5-80-9",
        );
        // A link anywhere beneath it is refused.
        let mut deep = seen(PRIVATE, &[]);
        deep.links.push(r"C:\ProgramData\Lodestar\index\v4".into());
        refused(&deep, r"index\v4 is a link");
        // A linked folder is refused outright.
        let mut linked = seen(PRIVATE, &[]);
        linked.folder.link = true;
        refused(&linked, "link or junction");
    }

    /// Everything inside the folder passes the installer's rule: allow
    /// entries, inherited or its own, only for the trusted accounts, `OWNER
    /// RIGHTS` and `CREATOR OWNER`, and no deny entry.
    #[test]
    fn every_entry_passes_the_installers_rule() {
        let v = |s: &Inspection| verdict(s, Some(OWN));
        let ok = [
            "O:BAD:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)",
            &format!("O:{OWN}D:AI(A;ID;FA;;;{OWN})(A;ID;FA;;;S-1-5-32-544)"),
            "O:SYD:PAI(A;;FA;;;OW)(A;;FA;;;S-1-5-18)(A;OICIIO;FA;;;CO)",
            "O:BAD:AI",
        ];
        for sddl in ok {
            assert_eq!(
                v(&seen(PRIVATE, &[item("auth.json", sddl)])),
                Ok(()),
                "{sddl}"
            );
        }
        for other in ["BU", "WD", "AU", "S-1-5-32-545", "S-1-5-80-9-9-9-9-9", ALEX] {
            for ace in [
                format!("(A;;0x1200a9;;;{other})"),
                format!("(A;ID;FA;;;{other})"),
            ] {
                let sddl = format!("O:BAD:AI(A;ID;FA;;;SY){ace}");
                for name in ["lodestar.db", NAMED[0], r"logs\lodestar.jsonl"] {
                    let err = v(&seen(PRIVATE, &[item(name, &sddl)])).unwrap_err();
                    assert!(err.contains(name), "{err}");
                    assert!(err.contains(&format!("grants access to {other}")), "{err}");
                }
            }
        }
        for bad in [
            "O:BAD:AI(A;ID;FA;;;SY)(D;;FA;;;BG)",
            "O:BAD:NO_ACCESS_CONTROL",
            "O:BAD:AI(OA;;FA;;;SY)",
        ] {
            assert!(
                v(&seen(PRIVATE, &[item("seal.key", bad)])).is_err(),
                "{bad}"
            );
        }
        // The logs folder's own check still takes a deny entry.
        assert_eq!(
            log_folder_private("O:BAD:AI(A;ID;FA;;;SY)(D;;FA;;;BG)", Some(OWN)),
            Ok(())
        );
    }

    /// The inspection lists each named file, which is then judged as an
    /// entry, and the script names exactly those.
    #[test]
    fn named_files_are_listed_and_judged() {
        for name in NAMED.iter().chain(&[LOGS]) {
            let line = format!("'{name}'");
            assert!(INSPECT_SCRIPT.contains(&line), "{name} not in the script");
        }
        let text = format!(
            "F\tDirectory\t{PRIVATE}\tLodestar\r\n\
             N\tArchive\tO:BAD:AI(A;ID;FA;;;SY)(A;;FR;;;BU)\t{}\r\n",
            NAMED[0]
        );
        let s = parse_inspection(&text).unwrap();
        assert_eq!(s.entries.len(), 1);
        let err = verdict(&s, Some(OWN)).unwrap_err();
        assert!(err.contains(NAMED[0]) && err.contains("BU"), "{err}");
        // Only those names, and files directly in the logs folder.
        for name in [r"logs\lodestar.jsonl", r"logs\lodestar-1.jsonl.gz"] {
            let line = format!("F\tDirectory\t{PRIVATE}\tLodestar\nN\tArchive\tO:BAD:AI\t{name}\n");
            assert_eq!(parse_inspection(&line).unwrap().entries.len(), 1, "{name}");
        }
        for name in ["other", r"logs\", r"logs\a\b", r"cluster\other", "logsx"] {
            let line = format!("F\tDirectory\t{PRIVATE}\tLodestar\nN\tArchive\tO:BAD:AI\t{name}\n");
            assert!(parse_inspection(&line).is_err(), "{name}");
        }
    }

    #[test]
    fn parses_the_inspection() {
        let text = format!(
            "F\tDirectory\t{PRIVATE}\tLodestar\r\n\
             E\tArchive\tO:BAD:AI(A;ID;FA;;;SY)\tconfig.toml\r\n\
             E\tDirectory, ReparsePoint\t\tlogs\r\n\
             E\tArchive\tO:SYD:AI\tname\twith tab\r\n\
             L\tDirectory, ReparsePoint\t\tC:\\pd\\Lodestar\\logs\r\n"
        );
        let s = parse_inspection(&text).unwrap();
        assert_eq!(s.folder.sddl, PRIVATE);
        assert!(!s.folder.link);
        assert_eq!(s.entries.len(), 3);
        assert_eq!(s.entries[0].name, "config.toml");
        assert!(s.entries[1].link);
        assert_eq!(s.entries[2].name, "name\twith tab");
        assert_eq!(s.links, [r"C:\pd\Lodestar\logs"]);
        assert!(parse_inspection("").is_err());
        assert!(parse_inspection("E\tArchive\tO:BAD:\tx\n").is_err());
        assert!(parse_inspection("F\ta\tb\n").is_err());
        assert!(parse_inspection("F\ta\tb\tc\nF\ta\tb\tc\n").is_err());
    }

    /// `invisible` is exactly Cf, Zl, Zp and Default_Ignorable_Code_Point,
    /// over all of `char`, and `quoted` escapes each; ordinary text,
    /// combining marks included, is left as it is (X-win-path-ignorables).
    #[test]
    fn quoted_escapes_every_default_ignorable() {
        let escaped = |c: char| format!("\"{}\"", c.escape_unicode());
        // Default_Ignorable_Code_Point as the Default_Ignorable_Code_Point
        // section of DerivedCoreProperties.txt lists it (Unicode 15; 16's is
        // the same), written out here on its own.
        let dicp = |c: char| {
            matches!(
                c as u32,
                0x00AD
                    | 0x034F
                    | 0x061C
                    | 0x115F..=0x1160
                    | 0x17B4..=0x17B5
                    | 0x180B..=0x180F
                    | 0x200B..=0x200F
                    | 0x202A..=0x202E
                    | 0x2060..=0x206F
                    | 0x3164
                    | 0xFE00..=0xFE0F
                    | 0xFEFF
                    | 0xFFA0
                    | 0xFFF0..=0xFFF8
                    | 0x1BCA0..=0x1BCA3
                    | 0x1D173..=0x1D17A
                    | 0xE0000..=0xE0FFF
            )
        };
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            // Exactly: every Cf (visible format marks included), the line
            // and paragraph separators, and every default-ignorable.
            let want = lodestar_metainfo::format_char(c)
                || matches!(c, '\u{2028}' | '\u{2029}')
                || dicp(c);
            assert_eq!(invisible(c), want, "U+{:04X}", c as u32);
            if want {
                assert_eq!(quoted(&c.to_string()), escaped(c), "U+{:04X}", c as u32);
            }
        }
        // The brief's examples, each on its own.
        for c in [
            '\u{fe0f}',
            '\u{e0100}',
            '\u{034f}',
            '\u{115f}',
            '\u{1160}',
            '\u{3164}',
            '\u{ffa0}',
            '\u{17b4}',
            '\u{17b5}',
            '\u{180b}',
            '\u{180f}',
        ] {
            assert_eq!(quoted(&c.to_string()), escaped(c), "U+{:04X}", c as u32);
        }
        for c in [
            'a', 'Z', '0', 'é', 'ß', '中', '\u{0301}', '\u{05b0}', '😀', ' ', '\\',
        ] {
            assert_eq!(
                quoted(&c.to_string()),
                format!("\"{c}\""),
                "U+{:04X}",
                c as u32
            );
        }
    }

    /// [`plain`] drops only Cf, Zl and Zp, not the wider set: the `icacls`
    /// command it builds must name a folder such as `D:\Music ❤️` (U+FE0F)
    /// or one holding a Hangul filler as it is.
    #[test]
    fn plain_keeps_what_only_the_temp_log_escapes() {
        for name in [
            "D:\\Music \u{2764}\u{fe0f}",
            "D:\\a\u{3164}b",
            "D:\\a\u{034f}b",
        ] {
            assert_eq!(plain(name), name, "{name:?}");
        }
        assert_eq!(plain("D:\\a\u{202e}b\u{2028}c"), "D:\\abc");
    }

    /// [`secure_dir`]'s own errors name the folder as the temp log shows
    /// every path: quoted, backslashes as written, nothing unprintable raw.
    #[test]
    fn secure_dir_errors_quote_the_folder() {
        struct Failing(bool);
        impl Ops for Failing {
            fn inspect(&self, _: &Path) -> io::Result<Option<Inspection>> {
                match self.0 {
                    true => Err(io::Error::other("denied")),
                    false => Ok(None),
                }
            }
            fn create(&self, _: &Path) -> io::Result<()> {
                Err(io::Error::other("disk\nfull"))
            }
        }
        let dir = Path::new("D:\\Lode\u{202e}star\\data");
        let shown = r#""D:\Lode\u{202e}star\data""#;
        assert_eq!(
            secure_dir(dir, Some(OWN), &Failing(true)).unwrap_err(),
            format!("reading {shown}'s permissions: denied")
        );
        assert_eq!(
            secure_dir(dir, Some(OWN), &Failing(false)).unwrap_err(),
            format!(r"creating {shown}: disk\u{{a}}full")
        );
        // Created, then gone.
        let fake = Fake::new(vec![None, None]);
        assert_eq!(
            secure_dir(dir, Some(OWN), &fake).unwrap_err(),
            format!("{shown} vanished after it was created")
        );
    }

    /// The system's own error in [`secure_dir`]'s messages, PowerShell's
    /// stderr on Windows, which echoes paths and entry names over several
    /// lines, comes out as one line with nothing unprintable raw: a name
    /// someone planted in the folder can't forge a line or reorder text.
    #[test]
    fn secure_dir_errors_escape_the_systems_own_text() {
        struct Failing;
        impl Ops for Failing {
            fn inspect(&self, _: &Path) -> io::Result<Option<Inspection>> {
                Err(io::Error::other(
                    "Get-Acl : Access denied to D:\\data\\x\u{202e}gpj.exe\r\nAt line:1\nok",
                ))
            }
            fn create(&self, _: &Path) -> io::Result<()> {
                Ok(())
            }
        }
        let why = secure_dir(Path::new(r"D:\data"), Some(OWN), &Failing).unwrap_err();
        assert_eq!(
            why,
            r#"reading "D:\data"'s permissions: Get-Acl : Access denied to D:\data\x\u{202e}gpj.exe\u{d}\u{a}At line:1\u{a}ok"#
        );
        assert!(
            !why.chars().any(|c| c.is_control() || invisible(c)),
            "{why}"
        );
        // Plain text, and a `"` inside it, stay as they are: no quotes.
        assert_eq!(escaped(r#"say "hi" to C:\x"#), r#"say "hi" to C:\x"#);
    }

    /// Fake [`Ops`]: a folder whose inspections are scripted in order.
    struct Fake {
        inspections: RefCell<Vec<Option<Inspection>>>,
        calls: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn new(inspections: Vec<Option<Inspection>>) -> Fake {
            Fake {
                inspections: RefCell::new(inspections),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Ops for Fake {
        fn inspect(&self, _: &Path) -> io::Result<Option<Inspection>> {
            self.calls.borrow_mut().push("inspect");
            Ok(self.inspections.borrow_mut().remove(0))
        }
        fn create(&self, _: &Path) -> io::Result<()> {
            self.calls.borrow_mut().push("create");
            Ok(())
        }
    }

    fn secure(fake: &Fake) -> Result<(), String> {
        secure_dir(Path::new("Lodestar"), Some(OWN), fake)
    }

    #[test]
    fn creates_a_missing_folder_and_checks_it() {
        let fake = Fake::new(vec![None, Some(seen(PRIVATE, &[]))]);
        assert_eq!(secure(&fake), Ok(()));
        assert_eq!(*fake.calls.borrow(), ["inspect", "create", "inspect"]);
        // What's there after the create is judged like any folder.
        let fake = Fake::new(vec![None, Some(seen(INHERITED, &[]))]);
        assert!(secure(&fake).unwrap_err().contains("isn't private"));
    }

    #[test]
    fn a_private_folder_is_used_untouched() {
        let fake = Fake::new(vec![Some(seen(PRIVATE, &[item("auth.json", "O:SYD:AI")]))]);
        assert_eq!(secure(&fake), Ok(()));
        assert_eq!(*fake.calls.borrow(), ["inspect"]);
    }

    #[test]
    fn a_folder_that_isnt_private_is_refused_untouched() {
        // Foreign-owned and empty, then SYSTEM- or Administrators-owned
        // but open: both refused, nothing changed, the repair named.
        let admin_open = "O:SYD:AI(A;OICIID;FA;;;SY)(A;OICIID;0x1200a9;;;BU)";
        for folder in [INHERITED, admin_open] {
            let fake = Fake::new(vec![Some(seen(folder, &[]))]);
            let err = secure(&fake).unwrap_err();
            assert!(
                err.contains("isn't private") && err.contains("Repair"),
                "{err}"
            );
            assert_eq!(*fake.calls.borrow(), ["inspect"]);
        }
    }

    /// Explorer's Continue: the folder as the installer made it, plus one
    /// explicit entry for the administrator who clicked it.
    const ALEX: &str = "S-1-5-21-9-9-9-1001";
    fn with_alex() -> String {
        format!("{PRIVATE}(A;OICI;FA;;;{ALEX})")
    }

    /// The administrator's entry that Explorer adds is inherited by
    /// everything inside: that alone still gets Repair's message.
    #[test]
    fn an_admins_inherited_entry_inside_still_names_repair() {
        let dir = Path::new(r"C:\ProgramData\Lodestar");
        let inside = format!("O:BAD:AI(A;ID;FA;;;SY)(A;OICIID;FA;;;{ALEX})");
        let seen = seen(&with_alex(), &[item("auth.json", &inside)]);
        let why = verdict(&seen, Some(OWN)).unwrap_err();
        let msg = refusal(dir, &seen, Some(OWN), &why, &|_| None);
        assert!(msg.contains("when you click Continue"), "{msg}");
        assert!(
            msg.contains("/remove:g *S-1-5-21-9-9-9-1001 /T /C"),
            "{msg}"
        );
        // Anyone else inside as well, and it's not that case.
        let more = format!("{inside}(A;;FR;;;BU)");
        let seen = self::seen(&with_alex(), &[item("auth.json", &more)]);
        let why = verdict(&seen, Some(OWN)).unwrap_err();
        let msg = refusal(dir, &seen, Some(OWN), &why, &|_| None);
        assert!(msg.ends_with(&format!("{why}. {MOVE_AWAY}.")), "{msg}");
    }

    #[test]
    fn finds_the_extra_accounts_only_when_theyre_the_only_problem() {
        let dacl = |sddl: &str| parse_sddl(sddl).unwrap().dacl;
        let x = |sddl: &str| extra_accounts(&dacl(sddl), Some(OWN));
        assert_eq!(x(PRIVATE), None, "nothing extra");
        assert_eq!(x(&with_alex()), Some(vec![ALEX.to_string()]));
        // The same account twice is one account; two accounts are two.
        let twice = format!("{}(A;;0x1200a9;;;{ALEX})", with_alex());
        assert_eq!(x(&twice), Some(vec![ALEX.to_string()]));
        let two = format!("{}(A;OICI;FA;;;BU)", with_alex());
        assert_eq!(x(&two), Some(vec![ALEX.to_string(), "BU".to_string()]));
        // Any other problem as well, and it isn't just extra accounts.
        let inherits = with_alex().replace("D:PAI", "D:AI");
        assert_eq!(x(&inherits), None, "inherits");
        let denied = format!("{}(D;;FA;;;BG)", with_alex());
        assert_eq!(x(&denied), None, "a deny entry");
        let unknown = format!("{}(OA;;FA;;;{ALEX})", with_alex());
        assert_eq!(x(&unknown), None, "an object entry");
    }

    #[test]
    fn an_admins_own_extra_entry_names_the_account_the_fix_and_repair() {
        let dir = Path::new(r"C:\ProgramData\Lodestar");
        let seen = seen(&with_alex(), &[item("auth.json", "O:BAD:AI")]);
        let why = verdict(&seen, Some(OWN)).unwrap_err();
        let named = |sid: &str| {
            (sid == ALEX).then(|| (ALEX.to_string(), Some(r"DESKTOP-1\alex".to_string())))
        };
        let msg = refusal(dir, &seen, Some(OWN), &why, &named);
        for part in [
            r"C:\ProgramData\Lodestar isn't private",
            r"DESKTOP-1\alex (S-1-5-21-9-9-9-1001)",
            "Windows Explorer adds it when you click Continue",
            "installer's Repair",
            r#"icacls "C:\ProgramData\Lodestar" /remove:g *S-1-5-21-9-9-9-1001 /T /C"#,
            MOVE_AWAY,
        ] {
            assert!(msg.contains(part), "{part:?} missing from {msg}");
        }
        // Without a name it gives the SID alone.
        let msg = refusal(dir, &seen, Some(OWN), &why, &|_| None);
        assert!(
            msg.contains("grants access to S-1-5-21-9-9-9-1001."),
            "{msg}"
        );
        // A name that would break the command line is cleaned.
        let odd = |_: &str| Some((ALEX.to_string(), Some("a\"b\n\u{202e}".to_string())));
        let msg = refusal(dir, &seen, Some(OWN), &why, &odd);
        assert!(msg.contains("grants access to ab (S-1-5-21"), "{msg}");
        // A group or well-known account is never offered as your own:
        // Repair refuses it.
        for other in ["BU", "S-1-5-32-545", "S-1-5-21-9-9-9-513", "S-1-1-0"] {
            let group = self::seen(&format!("{PRIVATE}(A;OICI;FA;;;{other})"), &[]);
            let why = verdict(&group, Some(OWN)).unwrap_err();
            let msg = refusal(dir, &group, Some(OWN), &why, &|_| None);
            assert!(!msg.contains("Repair, or remove"), "{other}: {msg}");
            assert!(msg.contains(MOVE_AWAY), "{other}: {msg}");
        }
    }

    /// An item name someone else chose can't make the message read
    /// differently: bidirectional marks and control characters go.
    #[test]
    fn a_refusal_drops_marks_from_planted_names() {
        let dir = Path::new(r"C:\ProgramData\Lodestar");
        let seen = Inspection {
            links: vec![
                "e\u{202e}v\u{200f}i\u{200b}l\u{2028}t\u{feff}x\u{2060}t\u{061c}.\u{2029}exe\n — ok…".into(),
            ],
            ..seen(PRIVATE, &[])
        };
        let why = verdict(&seen, Some(OWN)).unwrap_err();
        let msg = refusal(dir, &seen, Some(OWN), &why, &|_| None);
        // The marks and separators go; dashes and ellipses stay.
        assert!(msg.contains("eviltxt.exe — ok… is a link"), "{msg}");
        for c in [
            '\u{202e}', '\u{200f}', '\u{200b}', '\u{2028}', '\u{2029}', '\u{feff}', '\u{2060}',
            '\u{061c}', '\n',
        ] {
            assert!(!msg.contains(c), "{c:?} in {msg}");
        }
    }

    /// SDDL writes the built-in Administrator as `LA`, whose SID depends on
    /// the machine: Windows spells it out, and then it's handled like any
    /// other administrator account.
    #[test]
    fn the_built_in_administrator_is_spelled_out() {
        let dir = Path::new(r"C:\ProgramData\Lodestar");
        let seen = seen(&format!("{PRIVATE}(A;OICI;FA;;;LA)"), &[]);
        let why = verdict(&seen, Some(OWN)).unwrap_err();
        let admin = "S-1-5-21-9-9-9-500";
        let expand = |sid: &str| {
            (sid == "LA").then(|| (admin.to_string(), Some(r"DESKTOP-1\Administrator".into())))
        };
        let msg = refusal(dir, &seen, Some(OWN), &why, &expand);
        assert!(
            msg.contains(r"grants access to DESKTOP-1\Administrator (S-1-5-21-9-9-9-500)"),
            "{msg}"
        );
        assert!(msg.contains("/remove:g *S-1-5-21-9-9-9-500 /T /C"), "{msg}");
        // Not expanded, or expanded to something that isn't a user account:
        // the general advice.
        for lookup in [None, Some(("S-1-5-32-544".to_string(), None))] {
            let msg = refusal(dir, &seen, Some(OWN), &why, &|_| lookup.clone());
            assert!(msg.ends_with(&format!("{why}. {MOVE_AWAY}.")), "{msg}");
        }
    }

    #[test]
    fn an_admins_entry_plus_any_other_problem_moves_the_contents_away() {
        let dir = Path::new(r"C:\ProgramData\Lodestar");
        let alex = with_alex();
        let user_file = item("config.toml", &format!("O:{ALEX}D:AI"));
        let link = Item {
            link: true,
            sddl: String::new(),
            ..item("logs", "")
        };
        let cases = [
            seen(&alex.replace("D:PAI", "D:AI"), &[]),
            seen(&format!("{alex}(D;;FA;;;BG)"), &[]),
            seen(&format!("{alex}(A;OICI;FA;;;BU)"), &[]),
            seen(&alex.replace("O:BA", &format!("O:{ALEX}")), &[]),
            seen(&alex, &[user_file]),
            seen(&alex, &[link]),
            Inspection {
                links: vec![r"C:\ProgramData\Lodestar\logs\x".into()],
                ..seen(&alex, &[])
            },
            // Not an admin entry at all: the folder still inherits.
            seen(INHERITED, &[]),
        ];
        for case in cases {
            let Err(why) = verdict(&case, Some(OWN)) else {
                // A deny entry alone passes the service's check; with
                // the admin's entry it's refused, but never as Repair's case.
                panic!("{case:?} passed");
            };
            let msg = refusal(dir, &case, Some(OWN), &why, &|_| {
                Some((ALEX.into(), Some("x".into())))
            });
            assert!(msg.ends_with(&format!("{why}. {MOVE_AWAY}.")), "{msg}");
            assert!(!msg.contains("icacls"), "{msg}");
            assert!(!msg.contains("Continue"), "{msg}");
        }
    }

    #[test]
    fn reads_the_service_sid() {
        let en = "\r\nNAME: Lodestar\r\nSERVICE SID: S-1-5-80-3961433548-1406390012-1291474617-2826939337-1520367402\r\nSTATUS: Active\r\n";
        assert_eq!(
            parse_service_sid(en).as_deref(),
            Some("S-1-5-80-3961433548-1406390012-1291474617-2826939337-1520367402")
        );
        let de = "NAME: Lodestar\nDIENST-SID: S-1-5-80-1-2-3-4-5\nSTATUS: Inaktiv\n";
        assert_eq!(parse_service_sid(de).as_deref(), Some(OWN));
        assert_eq!(parse_service_sid("S-1-5-80-"), None);
        assert_eq!(parse_service_sid("S-1-5-18 S-1-5-80-x"), None);
        assert_eq!(parse_service_sid(""), None);
    }

    /// Needs an administrator (CI's runner is one), like the service test.
    #[cfg(windows)]
    fn admin() -> bool {
        std::env::var_os("CI").is_some() || std::env::var_os("LODESTAR_SERVICE_TEST").is_some()
    }

    #[cfg(windows)]
    fn run(program: &str, args: &[&std::ffi::OsStr]) -> String {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[cfg(windows)]
    #[test]
    fn creates_and_refuses_for_real() {
        if !admin() {
            return;
        }
        // A service every Windows has stands in for Lodestar's, so icacls
        // can name it.
        let sid = service_sid("EventLog").unwrap();
        assert!(sid.starts_with("S-1-5-80-"), "{sid}");
        let ops = Windows {
            own_sid: Some(&sid),
        };
        let tmp = tempfile::tempdir().unwrap();
        let sddl_of = |p: &Path| ops.inspect(p).unwrap().unwrap().folder.sddl;

        // Created with its final ACL.
        let dir = tmp.path().join("created");
        secure_dir(&dir, Some(&sid), &ops).unwrap();
        let seen = ops.inspect(&dir).unwrap().unwrap();
        assert_eq!(verdict(&seen, Some(&sid)), Ok(()), "{seen:?}");
        assert!(seen.folder.sddl.contains(&sid), "{seen:?}");
        std::fs::write(dir.join("auth.json"), "{}").unwrap();
        let acl = run("icacls.exe", &[dir.join("auth.json").as_os_str()]);
        assert!(!acl.contains("BUILTIN\\Users"), "{acl}");
        assert!(acl.contains("NT SERVICE\\EventLog"), "{acl}");
        secure_dir(&dir, Some(&sid), &ops).unwrap();
        // Another service's SID isn't this one's.
        let other = service_sid("LodestarOther").unwrap();
        let other_ops = Windows {
            own_sid: Some(&other),
        };
        assert!(secure_dir(&dir, Some(&other), &other_ops).is_err());

        // Every entry's own ACL passes the installer's rule, and so does
        // each named file below: one that lets anyone else in is refused.
        let logs = dir.join("logs");
        std::fs::create_dir(&logs).unwrap();
        for file in [dir.join("config.toml"), logs.join("lodestar.log")] {
            std::fs::write(&file, "").unwrap();
            secure_dir(&dir, Some(&sid), &ops).unwrap();
            run(
                "icacls.exe",
                &[
                    file.as_os_str(),
                    "/grant".as_ref(),
                    "*S-1-5-32-545:R".as_ref(),
                ],
            );
            let err = secure_dir(&dir, Some(&sid), &ops).unwrap_err();
            assert!(err.contains("grants access to BU"), "{err}");
            std::fs::remove_file(&file).unwrap();
        }
        secure_dir(&dir, Some(&sid), &ops).unwrap();

        // An inherited, empty folder is refused, and left as it was.
        let open = tmp.path().join("open");
        std::fs::create_dir(&open).unwrap();
        let before = sddl_of(&open);
        let err = secure_dir(&open, Some(&sid), &ops).unwrap_err();
        assert!(err.contains("inherits"), "{err}");
        assert_eq!(sddl_of(&open), before);

        // So is a folder owned by someone else (Users here) with a
        // private-looking ACL, empty or not.
        let foreign = tmp.path().join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        let args = |a: &[&str]| -> Vec<std::ffi::OsString> {
            std::iter::once(foreign.clone().into_os_string())
                .chain(a.iter().map(|s| s.into()))
                .collect()
        };
        let icacls = |a: Vec<std::ffi::OsString>| {
            let refs: Vec<&std::ffi::OsStr> = a.iter().map(|s| s.as_os_str()).collect();
            run("icacls.exe", &refs);
        };
        icacls(args(&[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
        ]));
        icacls(args(&["/setowner", "*S-1-5-32-545"]));
        let before = sddl_of(&foreign);
        let err = secure_dir(&foreign, Some(&sid), &ops).unwrap_err();
        assert!(err.contains("belongs to BU"), "{err}");
        assert_eq!(sddl_of(&foreign), before);
        std::fs::write(foreign.join("config.toml"), "").unwrap();
        assert!(secure_dir(&foreign, Some(&sid), &ops).is_err());

        // And a private folder holding an entry someone else owns.
        let planted = tmp.path().join("planted");
        secure_dir(&planted, Some(&sid), &ops).unwrap();
        std::fs::write(planted.join("config.toml"), "").unwrap();
        run(
            "icacls.exe",
            &[
                planted.join("config.toml").as_os_str(),
                "/setowner".as_ref(),
                "*S-1-5-32-545".as_ref(),
            ],
        );
        let err = secure_dir(&planted, Some(&sid), &ops).unwrap_err();
        assert!(err.contains("belongs to"), "{err}");
    }

    /// Creating over a path that became a junction (a race) changes
    /// nothing behind it, and the inspection then refuses the link.
    #[cfg(windows)]
    #[test]
    fn a_create_never_reaches_through_a_junction() {
        if !admin() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let junction = tmp.path().join("Lodestar");
        run(
            "cmd",
            &[
                "/C".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                junction.as_os_str(),
                target.as_os_str(),
            ],
        );
        let ops = Windows { own_sid: None };
        let before = ops.inspect(&target).unwrap().unwrap().folder.sddl;
        let _ = ops.create(&junction);
        assert_eq!(ops.inspect(&target).unwrap().unwrap().folder.sddl, before);
        assert!(
            secure_dir(&junction, None, &ops)
                .unwrap_err()
                .contains("link or junction")
        );
    }

    #[cfg(windows)]
    #[test]
    fn links_are_refused_for_real() {
        if !admin() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let ops = Windows { own_sid: None };
        // The folder itself.
        let junction = tmp.path().join("Lodestar");
        run(
            "cmd",
            &[
                "/C".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                junction.as_os_str(),
                target.as_os_str(),
            ],
        );
        let err = secure_dir(&junction, None, &ops).unwrap_err();
        assert!(err.contains("link or junction"), "{err}");
        // A junction inside a private folder.
        let dir = tmp.path().join("private");
        secure_dir(&dir, None, &ops).unwrap();
        run(
            "cmd",
            &[
                "/C".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                dir.join("logs").as_os_str(),
                target.as_os_str(),
            ],
        );
        let err = secure_dir(&dir, None, &ops).unwrap_err();
        assert!(err.contains("is a link or junction inside it"), "{err}");
    }
}
