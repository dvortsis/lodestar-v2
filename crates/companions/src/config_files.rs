//! Companion config files written before a managed companion's first
//! start (plan `docs/plan/2026-11-06-v06-companions.md` CMP-3;
//! architecture §18.10): qBittorrent's `qBittorrent.conf` and Prowlarr's
//! `config.xml`, with the credential and a `127.0.0.1` bind address.
//!
//! - **Only our keys.** A writer sets only the keys listed here. An
//!   existing file keeps everything else byte for byte; a duplicate of one
//!   of our keys is dropped, so each appears exactly once.
//! - **Malformed files are refused**, never overwritten blindly: a file
//!   that isn't UTF-8, holds NUL, a lone CR, a line continuation, a
//!   percent-encoded key, an unterminated section header, a DOCTYPE, or
//!   isn't one well-formed `<Config>` element.
//! - **No injection.** Values are closed types (an IP literal, a checked
//!   username, base64, hex), and XML is written by `quick-xml`, never by
//!   string formatting.
//! - **Atomic and private.** A temporary file in the same folder, fsync,
//!   rename (and on Unix an fsync of the folder). Mode `0600` on Unix; on
//!   Windows the file inherits the companion folder's ACL. A symlink or
//!   other non-regular file at the path is refused.
//! - **One folder, held** ([`ConfigDir`]). On Unix the folders on the way
//!   are opened one at a time without following a link, and every read and
//!   write goes through the folder's handle.
//!
//! qBittorrent's `WebUI\Password_PBKDF2` is its own format:
//! `@ByteArray(<salt>:<hash>)`, both standard base64, PBKDF2-HMAC-SHA512
//! with 100,000 iterations over a 16-byte salt from the OS RNG.

use std::fmt;
use std::fs;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Component, Path};

use lodestar_integrations::secret::Secret;
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use sha2::Sha512;
use zeroize::{Zeroize, Zeroizing};

use crate::configure::InterfaceName;
use crate::credentials::{STANDARD, base64, hex, random_bytes, validate_api_key};
use crate::inputs::InputError;
use crate::login_ask::LoginAsk;

/// Where companions listen: loopback only (§18.10).
pub const BIND_ADDRESS: &str = "127.0.0.1";
/// qBittorrent's PBKDF2 iteration count.
pub const QBITTORRENT_ITERATIONS: u32 = 100_000;
/// The WebUI username Lodestar sets unless told otherwise.
pub const DEFAULT_USERNAME: &str = "lodestar";
/// An existing config file larger than this is refused.
const MAX_EXISTING: u64 = 1 << 20;

/// Why a config file wasn't written. Carries no file content or secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io {
        op: &'static str,
        kind: io::ErrorKind,
    },
    /// The path is a symlink, folder or other non-regular file.
    NotAFile,
    /// The existing file is over 1 MiB.
    TooLarge,
    /// The existing file can't be safely updated. `line` is 1-based, when
    /// known.
    Malformed {
        reason: &'static str,
        line: Option<usize>,
    },
    /// A value we were given was refused.
    Rejected(InputError),
    /// The OS RNG failed.
    Random,
    /// qBittorrent left a `qBittorrent_new.conf` beside the file (an
    /// unclean exit). It loads that one first and renames it over ours, so
    /// nothing is written until it's dealt with.
    PendingRewrite,
    /// A folder on the way to the config file is a link or not a folder,
    /// or a name on the way isn't a single plain name.
    FolderLink,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io { op, kind } => write!(f, "couldn't {op} the config file: {kind}"),
            ConfigError::NotAFile => f.write_str("the config path isn't a regular file"),
            ConfigError::TooLarge => f.write_str("the existing config file is too large"),
            ConfigError::Malformed { reason, line } => {
                write!(f, "the existing config file is malformed: {reason}")?;
                match line {
                    Some(n) => write!(f, " (line {n})"),
                    None => Ok(()),
                }
            }
            ConfigError::Rejected(e) => write!(f, "a config value was refused: it is {e}"),
            ConfigError::Random => f.write_str("the system's random generator failed"),
            ConfigError::PendingRewrite => {
                f.write_str("qBittorrent left an unfinished settings file beside its config")
            }
            ConfigError::FolderLink => {
                f.write_str("a folder on the config file's path is a link or not a folder")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

fn malformed(reason: &'static str, line: Option<usize>) -> ConfigError {
    ConfigError::Malformed { reason, line }
}

/// A qBittorrent WebUI username: 1–64 of `A–Z a–z 0–9 . _ -`, so it needs
/// no escaping in `qBittorrent.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Username(String);

impl Username {
    pub fn parse(s: &str) -> Result<Username, InputError> {
        if s.is_empty() || s.len() > 64 {
            return Err(InputError::Length);
        }
        if !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return Err(InputError::Character);
        }
        Ok(Username(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Username {
    fn default() -> Username {
        Username(DEFAULT_USERNAME.to_owned())
    }
}

/// qBittorrent's stored form of a WebUI password.
pub struct PasswordHash {
    salt: [u8; 16],
    hash: [u8; 64],
}

impl PasswordHash {
    /// Hashes `password` with a fresh salt from the OS RNG.
    pub fn new(password: &Secret) -> Result<PasswordHash, ConfigError> {
        let salt = random_bytes::<16>().map_err(|_| ConfigError::Random)?;
        Ok(PasswordHash::derive(password, *salt))
    }

    /// The test-only seam: a fixed salt, so golden output is exact.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_salt(password: &Secret, salt: [u8; 16]) -> PasswordHash {
        PasswordHash::derive(password, salt)
    }

    fn derive(password: &Secret, salt: [u8; 16]) -> PasswordHash {
        let mut hash = [0u8; 64];
        pbkdf2::pbkdf2_hmac::<Sha512>(
            password.expose().as_bytes(),
            &salt,
            QBITTORRENT_ITERATIONS,
            &mut hash,
        );
        PasswordHash { salt, hash }
    }

    /// `@ByteArray(<salt b64>:<hash b64>)`.
    pub fn to_qbittorrent(&self) -> String {
        format!(
            "@ByteArray({}:{})",
            base64(&self.salt, STANDARD, true),
            base64(&self.hash, STANDARD, true)
        )
    }
}

impl Drop for PasswordHash {
    fn drop(&mut self) {
        self.salt.zeroize();
        self.hash.zeroize();
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash(…)")
    }
}

/// One key of `qBittorrent.conf`: the section Qt writes it under, and
/// its name inside that section. Its logical path is `section\name`.
#[derive(Debug, Clone, Copy)]
struct QtKey {
    section: &'static str,
    name: &'static str,
}

impl QtKey {
    const fn new(section: &'static str, name: &'static str) -> QtKey {
        QtKey { section, name }
    }

    fn logical(&self) -> String {
        format!("{}\\{}", self.section, self.name)
    }
}

/// qBittorrent's credential keys, in `[Preferences]` in Qt's sorted
/// order. Besides the bind address and the login, two keys that would let
/// a request skip the password: localhost bypass and the subnet whitelist
/// (runner, CMP-3 review).
const QBIT_KEYS: [QtKey; 5] = [
    QtKey::new("Preferences", "WebUI\\Address"),
    QtKey::new("Preferences", "WebUI\\AuthSubnetWhitelistEnabled"),
    QtKey::new("Preferences", "WebUI\\LocalHostAuth"),
    QtKey::new("Preferences", "WebUI\\Password_PBKDF2"),
    QtKey::new("Preferences", "WebUI\\Username"),
];

/// qBittorrent's network interface keys (X-vpn-companions), in
/// `[BitTorrent]`: the interface its torrent traffic is bound to, its
/// shown name, and the address on it (empty: any address of that
/// interface). Set before a start, so qBittorrent never starts unbound.
const QBIT_INTERFACE_KEYS: [QtKey; 3] = [
    QtKey::new("BitTorrent", "Session\\Interface"),
    QtKey::new("BitTorrent", "Session\\InterfaceAddress"),
    QtKey::new("BitTorrent", "Session\\InterfaceName"),
];

/// `qBittorrent.conf` with our credential keys set, from the existing
/// file's text if there is one (Qt's INI format: sections as key
/// prefixes, `[General]` for the root). Qt matches keys case-sensitively
/// on Unix and case-insensitively on Windows, so a key or section that
/// differs from ours only in case is refused: on either platform we'd
/// write the wrong one.
pub fn qbittorrent_conf(
    existing: Option<&str>,
    username: &Username,
    hash: &PasswordHash,
) -> Result<Secret, ConfigError> {
    let values = [
        BIND_ADDRESS.to_owned(),
        "false".to_owned(),
        "true".to_owned(),
        format!("\"{}\"", hash.to_qbittorrent()),
        username.as_str().to_owned(),
    ];
    qt_set(existing, &QBIT_KEYS, &values)
}

/// `qBittorrent.conf` with its torrent traffic bound to `interface`
/// (X-vpn-companions), every other key kept as [`qbittorrent_conf`] keeps
/// them. The name is a checked [`InterfaceName`] (`A–Z a–z 0–9 _ . : -`),
/// so it needs no quoting or escaping in Qt's INI format.
pub fn qbittorrent_interface_conf(
    existing: Option<&str>,
    interface: &InterfaceName,
) -> Result<Secret, ConfigError> {
    let name = interface.as_str().to_owned();
    let values = [name.clone(), String::new(), name];
    qt_set(existing, &QBIT_INTERFACE_KEYS, &values)
}

/// Sets `keys` to `values` in Qt INI `existing`, keeping everything else.
/// A key missing from the file goes after the last entry of the first
/// section named as its own, or into a new section of that name at the
/// end.
fn qt_set(
    existing: Option<&str>,
    keys: &[QtKey],
    values: &[String],
) -> Result<Secret, ConfigError> {
    debug_assert_eq!(keys.len(), values.len());
    let logical: Vec<String> = keys.iter().map(QtKey::logical).collect();
    let (bom, text) = split_bom(existing.unwrap_or(""));
    if text.contains('\0') {
        return Err(malformed("contains NUL", None));
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };

    // Lines of the existing file, which may hold other plaintext secrets
    // (`Network\Proxy\Password`): zeroed on drop.
    let mut out: Vec<Zeroizing<String>> = Vec::new();
    let mut written = vec![false; keys.len()];
    let mut section = String::new();
    // Where each of our sections' missing keys go: after the last entry
    // of the first section of that name. `current` is the one of ours
    // being read, while it's the first of its name.
    let mut sections: Vec<&'static str> = keys.iter().map(|k| k.section).collect();
    sections.dedup();
    let mut insert_at: Vec<Option<usize>> = vec![None; sections.len()];
    let mut seen = vec![false; sections.len()];
    let mut current: Option<usize> = None;

    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let line_no = Some(n + 1);
        let body = raw.strip_suffix('\n').unwrap_or(raw);
        let body = body.strip_suffix('\r').unwrap_or(body);
        if body.contains('\r') {
            return Err(malformed("a lone carriage return", line_no));
        }
        // Qt's writer escapes control characters, and Qt and Rust disagree
        // on which of them are whitespace (`\v`, `\f`), so one could move a
        // section boundary between what we see and what qBittorrent reads.
        if body.bytes().any(|c| (c < 0x20 && c != b'\t') || c == 0x7f) {
            return Err(malformed("a control character", line_no));
        }
        let t = ascii_trim(body);
        // Qt reads `\` and the character after it as a pair, so an odd
        // run of them at the end of a line joins it to the next one
        // (outside a `;` comment). `\\` at the end is an escaped
        // backslash, as in a Windows path.
        let trailing = body.bytes().rev().take_while(|&c| c == b'\\').count();
        if trailing % 2 == 1 && !t.starts_with(';') {
            return Err(malformed("a line continuation", line_no));
        }
        // A quoted value may run on past the newline; refuse any line with
        // an unbalanced unescaped `"` rather than track it.
        if !t.starts_with(';') && unescaped_quotes(body) % 2 == 1 {
            return Err(malformed("a quoted value spanning lines", line_no));
        }
        if let Some(rest) = t.strip_prefix('[') {
            let (name, after) = rest
                .split_once(']')
                .ok_or(malformed("an unterminated section header", line_no))?;
            let after = ascii_trim(after);
            if !after.is_empty() && !after.starts_with(';') {
                return Err(malformed("text after a section header", line_no));
            }
            let name = ascii_trim(name);
            // Qt cuts a line at an unquoted `;` (so `[Preferences ; x]` is
            // `Preferences` to it) and names `[]` `/`, not the root. Refuse
            // every name outside the characters Qt's writer leaves
            // unescaped, and the empty one.
            if name.is_empty() {
                return Err(malformed("an empty section name", line_no));
            }
            if name != "%General" && !name.bytes().all(name_byte) {
                return Err(malformed(
                    "a section name Qt would read differently",
                    line_no,
                ));
            }
            section = if name.eq_ignore_ascii_case("general") {
                String::new()
            } else {
                normalize(name)
            };
            if sections
                .iter()
                .any(|s| section != *s && section.eq_ignore_ascii_case(s))
            {
                return Err(malformed(
                    "a section differing from qBittorrent's in case",
                    line_no,
                ));
            }
            current = sections
                .iter()
                .position(|s| section == *s)
                .filter(|&i| !seen[i]);
            if let Some(i) = current {
                seen[i] = true;
            }
            out.push(Zeroizing::new(raw.to_owned()));
            if let Some(i) = current {
                insert_at[i] = Some(out.len());
            }
            continue;
        }
        if t.is_empty() || t.starts_with(';') || !t.contains('=') {
            out.push(Zeroizing::new(raw.to_owned()));
            continue;
        }
        let key_text = ascii_trim(body.split_once('=').map_or(body, |(k, _)| k));
        if !key_text.bytes().all(name_byte) {
            return Err(malformed("a key Qt would read differently", line_no));
        }
        let key_logical = if section.is_empty() {
            normalize(key_text)
        } else {
            format!("{section}\\{}", normalize(key_text))
        };
        if logical
            .iter()
            .any(|k| *k != key_logical && k.eq_ignore_ascii_case(&key_logical))
        {
            return Err(malformed(
                "a key differing from qBittorrent's in case",
                line_no,
            ));
        }
        match logical.iter().position(|k| *k == key_logical) {
            Some(i) if written[i] => {} // a duplicate: dropped
            Some(i) => {
                written[i] = true;
                out.push(Zeroizing::new(format!("{key_text}={}{eol}", values[i])));
            }
            None => out.push(Zeroizing::new(raw.to_owned())),
        }
        if let Some(i) = current {
            insert_at[i] = Some(out.len());
        }
    }

    let missing = |sec: &str| -> Vec<Zeroizing<String>> {
        (0..keys.len())
            .filter(|&i| !written[i] && keys[i].section == sec)
            .map(|i| Zeroizing::new(format!("{}={}{eol}", keys[i].name, values[i])))
            .collect()
    };
    if written.iter().any(|w| !w) {
        // The last line may lack its newline.
        if let Some(last) = out.last_mut()
            && !last.ends_with('\n')
        {
            // A fresh buffer rather than a regrowth, which would free the
            // old one unzeroed.
            let mut line = Zeroizing::new(String::with_capacity(last.len() + eol.len()));
            line.push_str(last);
            line.push_str(eol);
            *last = line;
        }
        // Later positions first, so earlier ones stay where they were.
        let mut at: Vec<(usize, Vec<Zeroizing<String>>)> = Vec::new();
        let mut appended: Vec<(&str, Vec<Zeroizing<String>>)> = Vec::new();
        for (i, sec) in sections.iter().enumerate() {
            let lines = missing(sec);
            if lines.is_empty() {
                continue;
            }
            match insert_at[i] {
                Some(pos) => at.push((pos, lines)),
                None => appended.push((sec, lines)),
            }
        }
        at.sort_by_key(|b| std::cmp::Reverse(b.0));
        for (pos, lines) in at {
            out.splice(pos..pos, lines);
        }
        for (sec, lines) in appended {
            if out.iter().any(|l| !ascii_trim(l).is_empty()) {
                out.push(Zeroizing::new(eol.to_owned()));
            }
            out.push(Zeroizing::new(format!("[{sec}]{eol}")));
            out.extend(lines);
        }
    }
    let mut text = String::with_capacity(bom.len() + out.iter().map(|l| l.len()).sum::<usize>());
    text.push_str(bom);
    for line in &out {
        text.push_str(line);
    }
    Ok(Secret::new(text))
}

/// The bytes Qt's INI writer leaves unescaped in section and key names
/// (it percent-encodes the rest), plus space and both separators.
fn name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b' ' | b'/' | b'\\')
}

/// `/` as `\`: Qt reads both as the group separator.
fn normalize(s: &str) -> String {
    ascii_trim(s).replace('/', "\\")
}

/// `"` not escaped by a `\` (Qt reads `\` and the next character as a
/// pair).
fn unescaped_quotes(s: &str) -> usize {
    let mut n = 0;
    let mut bytes = s.bytes();
    while let Some(c) = bytes.next() {
        match c {
            b'\\' => {
                bytes.next();
            }
            b'"' => n += 1,
            _ => {}
        }
    }
    n
}

/// Qt trims only ASCII whitespace around sections, keys and values.
fn ascii_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

fn split_bom(s: &str) -> (&'static str, &str) {
    match s.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", s),
    }
}

/// Writes `qBittorrent.conf`, named `name`, in `dir`: an existing file is
/// updated, a missing one created.
pub fn write_qbittorrent(
    dir: &ConfigDir,
    name: &str,
    username: &Username,
    password: &Secret,
) -> Result<(), ConfigError> {
    refuse_pending_rewrite(dir, name)?;
    let existing = read_existing(dir, name)?;
    let text = qbittorrent_conf(
        existing.as_deref().map(String::as_str),
        username,
        &PasswordHash::new(password)?,
    )?;
    write_atomic(dir, name, text.expose().as_bytes())
}

/// Binds qBittorrent's torrent traffic to `interface` in its
/// `qBittorrent.conf`, named `name` in `dir`, ahead of its start
/// (X-vpn-companions). The rest of the file is kept, and a file that isn't
/// there yet is made.
pub fn write_qbittorrent_interface(
    dir: &ConfigDir,
    name: &str,
    interface: &InterfaceName,
) -> Result<(), ConfigError> {
    refuse_pending_rewrite(dir, name)?;
    let existing = read_existing(dir, name)?;
    let text = qbittorrent_interface_conf(existing.as_deref().map(String::as_str), interface)?;
    write_atomic(dir, name, text.expose().as_bytes())
}

/// qBittorrent's `SettingsStorage` loads `<stem>_new.<ext>` first when it
/// has any keys, then deletes the config and renames that file over it. An
/// unclean exit leaves one behind, which would undo our write.
fn refuse_pending_rewrite(dir: &ConfigDir, name: &str) -> Result<(), ConfigError> {
    let path = Path::new(name);
    let stem = path.file_stem().ok_or(ConfigError::NotAFile)?;
    let mut pending = stem.to_os_string();
    pending.push("_new");
    if let Some(ext) = path.extension() {
        pending.push(".");
        pending.push(ext);
    }
    let pending = pending.to_str().ok_or(ConfigError::NotAFile)?;
    match dir.exists(pending) {
        Ok(true) => Err(ConfigError::PendingRewrite),
        Ok(false) => Ok(()),
        Err(e) => Err(io_err("inspect")(e)),
    }
}

/// Prowlarr's elements, children of `<Config>`, in the order they're
/// added when missing.
const PROWLARR_KEYS: [&str; 6] = [
    "BindAddress",
    "ApiKey",
    "AuthenticationMethod",
    "AuthenticationRequired",
    // Its older switch, which overrides the method while it's on.
    "AuthenticationEnabled",
    // Read only as it starts, unlike the login above.
    "AllowedHosts",
];

/// What Lodestar sets as the hosts Prowlarr answers for, where it has to
/// name some: this computer's own names, which it answers for anyway.
const LOCAL_HOSTS: &str = "127.0.0.1,localhost";

/// Whether a host list names none, as Prowlarr reads it: it passes over the
/// addresses that mean "every address", and with nothing left it answers
/// for any host.
pub(crate) fn names_no_host(list: &str) -> bool {
    (list.split([',', ';'])).all(|h| matches!(h.trim(), "" | "0.0.0.0" | "[::]" | "::"))
}

/// The list to set in place of `list` for a login asked as `ask` says, if
/// any: asking fewer people, it has to name some. A list of yours is kept,
/// and Lodestar's own goes with that choice.
pub(crate) fn hosts_instead(list: &str, ask: LoginAsk) -> Option<&'static str> {
    match ask {
        LoginAsk::NotLocal if names_no_host(list) => Some(LOCAL_HOSTS),
        LoginAsk::Always if list == LOCAL_HOSTS => Some(""),
        _ => None,
    }
}

/// The login setting of a `config.xml` that Lodestar replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacedLogin {
    /// No login set.
    None,
    /// `External`.
    External,
    /// `DisabledForLocalAddresses`.
    Local,
}

impl ReplacedLogin {
    /// Whether that's what `ask` chose.
    pub fn chosen(self, ask: LoginAsk) -> bool {
        self == ReplacedLogin::Local && ask == LoginAsk::NotLocal
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ReplacedLogin::None => "none",
            ReplacedLogin::External => "external",
            ReplacedLogin::Local => "local",
        }
    }

    pub fn parse(s: &str) -> Option<ReplacedLogin> {
        [
            ReplacedLogin::None,
            ReplacedLogin::External,
            ReplacedLogin::Local,
        ]
        .into_iter()
        .find(|o| o.as_str() == s)
    }
}

/// The login settings of an existing file, as Prowlarr reads them: an
/// element anywhere under the root, its default unless there's exactly
/// one, names in any case, and numbers for names (`Enum.Parse`).
struct LoginWas {
    basic: bool,
    open: Option<ReplacedLogin>,
    hosts: String,
}

fn login_was(text: &str) -> Result<LoginWas, ConfigError> {
    let mut reader = Reader::from_str(text);
    let mut found: [Vec<String>; 4] = Default::default();
    let mut inside: Option<usize> = None;
    let slot = |e: &BytesStart<'_>| {
        PROWLARR_KEYS[2..]
            .iter()
            .position(|k| e.name().into_inner() == *k)
    };
    loop {
        match reader
            .read_event()
            .map_err(|_| malformed("not well-formed XML", None))?
        {
            Event::Eof => break,
            Event::Start(e) => {
                inside = slot(&e);
                if let Some(i) = inside {
                    found[i].push(String::new());
                }
            }
            Event::Empty(e) => {
                if let Some(i) = slot(&e) {
                    found[i].push(String::new());
                }
            }
            Event::End(_) => inside = None,
            Event::Text(t) => {
                if let Some(v) = inside.and_then(|i| found[i].last_mut()) {
                    v.push_str(&t);
                }
            }
            Event::CData(t) => {
                if let Some(v) = inside.and_then(|i| found[i].last_mut()) {
                    v.push_str(&t);
                }
            }
            _ => {}
        }
    }
    let [method, required, enabled, hosts] = found.map(|v| match v.as_slice() {
        [one] => one.trim().to_owned(),
        _ => String::new(),
    });
    let [method, required, enabled] = [method, required, enabled].map(|v| v.to_ascii_lowercase());
    let basic = enabled == "true" || matches!(method.as_str(), "basic" | "1");
    let open = match method.as_str() {
        _ if basic => None,
        "forms" | "2" => None,
        "external" | "3" => Some(ReplacedLogin::External),
        _ => Some(ReplacedLogin::None),
    };
    let local = matches!(required.as_str(), "disabledforlocaladdresses" | "1");
    Ok(LoginWas {
        basic,
        open: open.or(local.then_some(ReplacedLogin::Local)),
        hosts,
    })
}

/// `config.xml` with `BindAddress` and `ApiKey` set and a login asked for as
/// `ask` says, naming its hosts where that takes it ([`hosts_instead`]),
/// from the existing file's text if there is one, and the login
/// setting that replaces. The text holds the key, so it's a
/// [`Secret`].
pub fn prowlarr_config(
    existing: Option<&str>,
    api_key: &Secret,
    ask: LoginAsk,
) -> Result<(Secret, Option<ReplacedLogin>), ConfigError> {
    validate_api_key(api_key.expose()).map_err(ConfigError::Rejected)?;
    let was = existing.map(login_was).transpose()?;
    // A browser's own login prompt asks everyone too, so it's kept.
    let method = match &was {
        Some(w) if w.basic => "Basic",
        _ => "Forms",
    };
    let required = match ask {
        LoginAsk::Always => "Enabled",
        LoginAsk::NotLocal => "DisabledForLocalAddresses",
    };
    let hosts = was.as_ref().map_or("", |w| w.hosts.as_str());
    let hosts = hosts_instead(hosts, ask).unwrap_or(hosts);
    let key = api_key.expose();
    let values = [BIND_ADDRESS, key, method, required, "False", hosts];
    // A new file is an empty `<Config>` with our elements added.
    let (bom, text) = split_bom(existing.unwrap_or("<Config>\n</Config>\n"));
    let mut reader = Reader::from_str(text);
    reader.config_mut().check_comments = true;
    let mut w = Writer::new(Vec::with_capacity(text.len() + 160));
    xml(w.get_mut().write_all(bom.as_bytes()))?;

    let mut depth = 0usize;
    let mut root_done = false;
    let mut written = [false; PROWLARR_KEYS.len()];
    // Inside one of our elements: its contents are replaced.
    let mut skipping = false;
    let mut ends_in_newline = true;
    loop {
        let event = reader
            .read_event()
            .map_err(|_| malformed("not well-formed XML", None))?;
        if skipping {
            match event {
                Event::End(_) => {
                    skipping = false;
                    depth -= 1;
                    continue;
                }
                Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) | Event::Comment(_) => {
                    continue;
                }
                Event::Eof => return Err(malformed("an unclosed element", None)),
                _ => return Err(malformed("markup inside one of our elements", None)),
            }
        }
        match event {
            Event::Eof => break,
            Event::DocType(_) => return Err(malformed("a DOCTYPE", None)),
            Event::Start(_) | Event::Empty(_) if depth == 0 && root_done => {
                return Err(malformed("more than one root element", None));
            }
            Event::Start(e) if depth == 0 => {
                check_root(&e)?;
                xml(w.write_event(Event::Start(e)))?;
                depth = 1;
                ends_in_newline = false;
            }
            Event::Empty(e) if depth == 0 => {
                // `<Config/>`: expanded, with our elements inside.
                check_root(&e)?;
                xml(w.write_event(Event::Start(e)))?;
                close_root(&mut w, &written, &values, false)?;
                root_done = true;
            }
            Event::Start(e) if depth == 1 && our_key(&e).is_some() => {
                replace(&mut w, &e, &mut written, &values)?;
                depth += 1;
                skipping = true;
            }
            Event::Empty(e) if depth == 1 && our_key(&e).is_some() => {
                replace(&mut w, &e, &mut written, &values)?;
            }
            Event::Start(e) | Event::Empty(e) if is_ours_or_root(&e) => {
                // Prowlarr reads each key from `Descendants(key)` and resets
                // it unless there's exactly one, so ours may appear only as
                // children of the root.
                return Err(malformed("a nested Config or one of our elements", None));
            }
            Event::Start(e) => {
                depth += 1;
                xml(w.write_event(Event::Start(e)))?;
            }
            Event::End(e) => {
                depth -= 1;
                if depth == 0 {
                    close_root(&mut w, &written, &values, ends_in_newline)?;
                    root_done = true;
                    continue;
                }
                xml(w.write_event(Event::End(e)))?;
                ends_in_newline = false;
            }
            Event::Text(t) => {
                if depth == 0 && !t.chars().all(|c| c.is_ascii_whitespace()) {
                    return Err(malformed("text outside <Config>", None));
                }
                if depth == 1 {
                    ends_in_newline = t.ends_with('\n');
                }
                xml(w.write_event(Event::Text(t)))?;
            }
            Event::GeneralRef(_) | Event::CData(_) if depth == 0 => {
                return Err(malformed("text outside <Config>", None));
            }
            other => {
                if depth == 1 {
                    ends_in_newline = false;
                }
                xml(w.write_event(other))?;
            }
        }
    }
    if !root_done || depth != 0 {
        return Err(malformed("no complete <Config> element", None));
    }
    let text = into_secret(Zeroizing::new(w.into_inner()))?;
    Ok((
        text,
        was.as_ref().and_then(|w| w.open).filter(|o| !o.chosen(ask)),
    ))
}

fn is_ours_or_root(e: &BytesStart<'_>) -> bool {
    our_key(e).is_some() || e.name().into_inner() == "Config"
}

/// A root with attributes (a namespace above all) isn't one Prowlarr finds.
fn check_root(e: &BytesStart<'_>) -> Result<(), ConfigError> {
    if e.name().into_inner() == "Config" && e.attributes().next().is_none() {
        Ok(())
    } else {
        Err(malformed("the root element isn't <Config>", None))
    }
}

type XmlWriter = Writer<Vec<u8>>;

fn our_key(e: &BytesStart<'_>) -> Option<usize> {
    PROWLARR_KEYS
        .iter()
        .position(|k| e.name().into_inner() == *k)
}

/// Our element in place of the existing one; a duplicate is dropped.
fn replace(
    w: &mut XmlWriter,
    e: &BytesStart<'_>,
    written: &mut [bool; PROWLARR_KEYS.len()],
    values: &[&str; PROWLARR_KEYS.len()],
) -> Result<(), ConfigError> {
    if let Some(i) = our_key(e)
        && !written[i]
    {
        written[i] = true;
        element(w, PROWLARR_KEYS[i], values[i])?;
    }
    Ok(())
}

/// Adds whichever of our elements are missing, then `</Config>`.
fn close_root(
    w: &mut XmlWriter,
    written: &[bool; PROWLARR_KEYS.len()],
    values: &[&str; PROWLARR_KEYS.len()],
    ends_in_newline: bool,
) -> Result<(), ConfigError> {
    let mut first = true;
    for i in (0..PROWLARR_KEYS.len()).filter(|&i| !written[i]) {
        let lead = if first && ends_in_newline {
            "  "
        } else {
            "\n  "
        };
        first = false;
        xml(w.write_event(Event::Text(BytesText::from_escaped(lead))))?;
        element(w, PROWLARR_KEYS[i], values[i])?;
    }
    if !first {
        xml(w.write_event(Event::Text(BytesText::from_escaped("\n"))))?;
    }
    xml(w.write_event(Event::End(BytesEnd::new("Config"))))
}

fn element(w: &mut XmlWriter, name: &str, value: &str) -> Result<(), ConfigError> {
    xml(w.write_event(Event::Start(BytesStart::new(name))))?;
    xml(w.write_event(Event::Text(BytesText::new(value))))?;
    xml(w.write_event(Event::End(BytesEnd::new(name))))
}

fn xml(r: io::Result<()>) -> Result<(), ConfigError> {
    r.map_err(|e| ConfigError::Io {
        op: "encode",
        kind: e.kind(),
    })
}

fn into_secret(mut bytes: Zeroizing<Vec<u8>>) -> Result<Secret, ConfigError> {
    let taken = std::mem::take(&mut *bytes);
    match String::from_utf8(taken) {
        Ok(s) => Ok(Secret::new(s)),
        Err(e) => {
            e.into_bytes().zeroize();
            Err(malformed("not UTF-8", None))
        }
    }
}

/// Writes Prowlarr's `config.xml`, named `name`, in `dir`: an existing
/// file is updated, a missing one created. A login is asked for as `ask`
/// says.
/// The login setting that replaces, if it does, goes to `replaced` before
/// anything is written; an error from it writes nothing.
pub fn write_prowlarr(
    dir: &ConfigDir,
    name: &str,
    api_key: &Secret,
    ask: LoginAsk,
    replaced: impl FnOnce(ReplacedLogin) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    let existing = read_existing(dir, name)?;
    let (text, was) = prowlarr_config(existing.as_deref().map(String::as_str), api_key, ask)?;
    was.map(replaced).transpose()?;
    write_atomic(dir, name, text.expose().as_bytes())
}

/// Whether [`write_prowlarr`] could read the file there is, if there's one.
/// Writes nothing.
pub fn check_prowlarr(dir: &ConfigDir, name: &str) -> Result<(), ConfigError> {
    let existing = read_existing(dir, name)?;
    let any_key = Secret::new("0".repeat(32));
    let text = existing.as_deref().map(String::as_str);
    prowlarr_config(text, &any_key, LoginAsk::Always).map(drop)
}

fn io_err(op: &'static str) -> impl Fn(io::Error) -> ConfigError {
    move |e| ConfigError::Io { op, kind: e.kind() }
}

/// A companion's config folder, opened once. On Unix it is a held
/// directory handle: the folders on the way are opened one at a time
/// without following a link, and every read, temporary file and rename
/// below goes through the handle, so whatever happens to the path once
/// it's open, a write lands in the folder that was opened and nowhere
/// else. Windows keeps the path.
#[derive(Debug)]
pub struct ConfigDir {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    #[cfg(not(unix))]
    path: std::path::PathBuf,
}

/// Whether `name` is one plain file or folder name: not empty, `.`, `..`,
/// and without a separator.
fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(n)) if n == name)
        && parts.next().is_none()
        && !name.contains('/')
        && !name.contains('\\')
}

impl ConfigDir {
    /// Opens `root/<below…>`. `root` is opened as given, a link included
    /// (it's the operator's folder). Each folder below it is created
    /// (`0700` on Unix) when it's missing, and opened without following a
    /// link: a link or anything but a folder at any of them is
    /// [`ConfigError::FolderLink`], as is a name that isn't one plain name.
    pub fn open(root: &Path, below: &[&str]) -> Result<ConfigDir, ConfigError> {
        if !below.iter().all(|n| plain_name(n)) {
            return Err(ConfigError::FolderLink);
        }
        Self::open_checked(root, below)
    }

    #[cfg(unix)]
    fn open_checked(root: &Path, below: &[&str]) -> Result<ConfigDir, ConfigError> {
        use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
        use rustix::io::Errno;
        let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut fd = open(root, dir_flags, Mode::empty()).map_err(|e| io_err("open")(e.into()))?;
        for name in below {
            match mkdirat(&fd, *name, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(io_err("create")(e.into())),
            }
            fd =
                openat(&fd, *name, dir_flags | OFlags::NOFOLLOW, Mode::empty()).map_err(
                    |e| match e {
                        Errno::LOOP | Errno::NOTDIR => ConfigError::FolderLink,
                        e => io_err("open")(e.into()),
                    },
                )?;
        }
        Ok(ConfigDir { fd })
    }

    #[cfg(not(unix))]
    fn open_checked(root: &Path, below: &[&str]) -> Result<ConfigDir, ConfigError> {
        let mut path = root.to_path_buf();
        for name in below {
            path.push(name);
            match fs::create_dir(&path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    return Err(io_err("create")(e));
                }
                _ => {}
            }
            let ft = fs::symlink_metadata(&path)
                .map_err(io_err("inspect"))?
                .file_type();
            if !ft.is_dir() || ft.is_symlink() {
                return Err(ConfigError::FolderLink);
            }
        }
        Ok(ConfigDir { path })
    }

    /// Whether anything, a link included, is at `name` in the folder.
    fn exists(&self, name: &str) -> io::Result<bool> {
        #[cfg(unix)]
        let found = rustix::fs::statat(&self.fd, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
            .map(|_| ())
            .map_err(io::Error::from);
        #[cfg(not(unix))]
        let found = fs::symlink_metadata(self.path.join(name)).map(|_| ());
        match found {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// The existing file's text, `None` when there's none. It may hold an old
/// credential, so the buffer is zeroed on drop.
fn read_existing(dir: &ConfigDir, name: &str) -> Result<Option<Zeroizing<String>>, ConfigError> {
    if !plain_name(name) {
        return Err(ConfigError::NotAFile);
    }
    let Some(file) = open_existing(dir, name)? else {
        return Ok(None);
    };
    let meta = file.metadata().map_err(io_err("inspect"))?;
    if !meta.file_type().is_file() {
        return Err(ConfigError::NotAFile);
    }
    if meta.len() > MAX_EXISTING {
        return Err(ConfigError::TooLarge);
    }
    // Sized up front: a regrowth during the read would free the old buffer
    // unzeroed.
    let mut buf = Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
    file.take(MAX_EXISTING + 1)
        .read_to_end(&mut buf)
        .map_err(io_err("read"))?;
    if buf.len() as u64 > MAX_EXISTING {
        return Err(ConfigError::TooLarge);
    }
    match String::from_utf8(std::mem::take(&mut *buf)) {
        Ok(s) => Ok(Some(Zeroizing::new(s))),
        Err(e) => {
            e.into_bytes().zeroize();
            Err(malformed("not UTF-8", None))
        }
    }
}

/// Opens the existing file in the folder through the handle, without
/// following a link and without blocking on a FIFO; the caller checks the
/// open handle is a regular file.
#[cfg(unix)]
fn open_existing(dir: &ConfigDir, name: &str) -> Result<Option<fs::File>, ConfigError> {
    use rustix::fs::{Mode, OFlags, openat};
    use rustix::io::Errno;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(&dir.fd, name, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(fs::File::from(fd))),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::LOOP) => Err(ConfigError::NotAFile),
        Err(e) => Err(io_err("open")(e.into())),
    }
}

/// Windows: the path is checked, then opened as a reparse point itself
/// (`FILE_FLAG_OPEN_REPARSE_POINT`), and the handle compared with what was
/// checked.
#[cfg(not(unix))]
fn open_existing(dir: &ConfigDir, name: &str) -> Result<Option<fs::File>, ConfigError> {
    let path = dir.path.join(name);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("inspect")(e)),
    };
    if !meta.file_type().is_file() {
        return Err(ConfigError::NotAFile);
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(&path).map_err(io_err("open"))?;
    let opened = file.metadata().map_err(io_err("inspect"))?;
    // Size and modification time, as std exposes no file id on stable.
    if !opened.file_type().is_file()
        || opened.len() != meta.len()
        || opened.modified().ok() != meta.modified().ok()
    {
        return Err(ConfigError::NotAFile);
    }
    Ok(Some(file))
}

/// Temp file in the same folder, fsync, rename; private permissions. On
/// Unix every step goes through the folder's handle, and the folder is
/// fsynced after the rename.
fn write_atomic(dir: &ConfigDir, name: &str, bytes: &[u8]) -> Result<(), ConfigError> {
    if !plain_name(name) {
        return Err(ConfigError::NotAFile);
    }
    let suffix = random_bytes::<8>().map_err(|_| ConfigError::Random)?;
    let tmp = format!(".{name}.{}.tmp", hex(&*suffix));
    let mut file = create_new(dir, &tmp)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(io_err("write"))
        .and_then(|()| {
            drop(file);
            rename_in(dir, &tmp, name).map_err(io_err("replace"))
        });
    if result.is_err() {
        remove(dir, &tmp);
    }
    result?;
    // Best effort, like the key file's: the rename has happened, so the
    // file is in place and an error here would wrongly say it isn't.
    #[cfg(unix)]
    let _ = rustix::fs::fsync(&dir.fd);
    Ok(())
}

#[cfg(unix)]
fn create_new(dir: &ConfigDir, name: &str) -> Result<fs::File, ConfigError> {
    use rustix::fs::{Mode, OFlags, openat};
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(&dir.fd, name, flags, Mode::from_raw_mode(0o600))
        .map(fs::File::from)
        .map_err(|e| io_err("create")(e.into()))
}

#[cfg(not(unix))]
fn create_new(dir: &ConfigDir, name: &str) -> Result<fs::File, ConfigError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.path.join(name))
        .map_err(io_err("create"))
}

#[cfg(unix)]
fn rename_in(dir: &ConfigDir, from: &str, to: &str) -> io::Result<()> {
    rustix::fs::renameat(&dir.fd, from, &dir.fd, to).map_err(io::Error::from)
}

#[cfg(not(unix))]
fn rename_in(dir: &ConfigDir, from: &str, to: &str) -> io::Result<()> {
    fs::rename(dir.path.join(from), dir.path.join(to))
}

#[cfg(unix)]
fn remove(dir: &ConfigDir, name: &str) {
    let _ = rustix::fs::unlinkat(&dir.fd, name, rustix::fs::AtFlags::empty());
}

#[cfg(not(unix))]
fn remove(dir: &ConfigDir, name: &str) {
    let _ = fs::remove_file(dir.path.join(name));
}
