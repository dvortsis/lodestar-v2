//! The key of the hybrid-swarm pair records (`swarm_pair_keys`,
//! [`crate::pairs`]).
//!
//! A pair record is stored keyed, under a key kept outside the store file:
//! the install's `seal.key`, from which [`PairKey::from_seal_key`] derives
//! it. For each pair `(v1, v2)` there are two rows, one per hash `h` with
//! partner `p`:
//!
//! - `k = HMAC-SHA256(key, "k" ‖ h)[..20]`: the row's lookup value;
//! - `sealed = p ⊕ HMAC-SHA256(key, "s" ‖ h)[..20]`: the partner, under a
//!   pad only `h` and the key give.
//!
//! So a hash's partners come back from the hash itself and the key
//! ([`pair_k`] and [`pair_open`] in SQL).
//!
//! **Every connection** the store opens has the two SQL functions
//! ([`register`], from [`crate::open::harden`]): the triggers on the hold
//! tables call them, and so do [`crate::pairs`]' queries. They're marked
//! deterministic and innocuous, which `trusted_schema = OFF` requires of a
//! function a trigger calls.
//!
//! **Which key:** a store's own ([`crate::StoreConfig::pair_key`]), else
//! the one the process installed for the data folder holding the file
//! ([`install`], from that folder's `seal.key` when the binary loads its
//! config), else a fixed public development key, for library callers and
//! tests that never install one. No build of the binary writes under the
//! development key: it calls [`require_install`] first, and from then on a
//! writable connection that would use it, or to a store whose records it
//! wrote, is refused. The store records a check value of
//! the key that wrote its records (`settings`, [`CHECK_SETTING`]); a
//! connection whose key doesn't match it can't read or write a pair:
//! a writable open is refused, and a read-only one's functions fail.
//! [`reset`] drops the records and records the current key, for a store
//! whose key is lost.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hmac::{Hmac, KeyInit, Mac};
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::{Connection, OptionalExtension};
use sha2::Sha256;

use crate::open::Access;
use crate::{Error, Result};

/// The `settings` row holding the check value of the key that wrote the
/// store's pair records.
pub const CHECK_SETTING: &str = "pairs.key_check";

/// What [`PairKey::from_seal_key`] derives with: its own label, so the
/// pair key is no other use's key.
const LABEL: &[u8] = b"lodestar swarm pairs v1";

/// The key of the pair records. Its `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct PairKey([u8; 32]);

impl std::fmt::Debug for PairKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairKey(***)")
    }
}

type HmacSha256 = Hmac<Sha256>;

fn mac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

impl PairKey {
    /// The pair key of an install whose seal key is `seal`.
    pub fn from_seal_key(seal: &[u8; 32]) -> PairKey {
        PairKey(mac(seal, &[LABEL]))
    }

    /// The fixed, public key a connection uses when no key was given or
    /// installed (see the module docs).
    pub fn development() -> PairKey {
        PairKey::from_seal_key(&[0; 32])
    }

    /// `h`'s lookup value.
    pub(crate) fn lookup(&self, h: &[u8]) -> [u8; 20] {
        first20(mac(&self.0, &[b"k", h]))
    }

    /// [`PairKey::lookup`] and [`PairKey::seal`] for many hashes: the key
    /// is worked in once.
    pub(crate) fn lookups(&self) -> Lookups {
        let with = |label: &[u8]| {
            let mut m = <HmacSha256 as KeyInit>::new_from_slice(&self.0).expect("any key length");
            m.update(label);
            m
        };
        Lookups {
            lookup: with(b"k"),
            pad: with(b"s"),
            check: self.check(),
        }
    }

    /// `p` sealed under `h`'s pad, or a sealed partner opened: the pad is
    /// XORed either way.
    pub(crate) fn seal(&self, h: &[u8], p: &[u8; 20]) -> [u8; 20] {
        let pad = mac(&self.0, &[b"s", h]);
        let mut out = *p;
        for (o, k) in out.iter_mut().zip(pad) {
            *o ^= k;
        }
        out
    }

    /// The value [`CHECK_SETTING`] records: hex of 8 bytes that say
    /// nothing about the key.
    pub fn check(&self) -> String {
        mac(&self.0, &[b"c"])[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// See [`PairKey::lookups`].
pub(crate) struct Lookups {
    lookup: HmacSha256,
    pad: HmacSha256,
    /// The key's [`PairKey::check`].
    pub(crate) check: String,
}

impl Lookups {
    /// `h`'s lookup value.
    pub(crate) fn of(&self, h: &[u8; 20]) -> [u8; 20] {
        let mut m = self.lookup.clone();
        m.update(h);
        first20(m.finalize().into_bytes().into())
    }

    /// `p` sealed under `h`'s pad, or a sealed partner opened.
    pub(crate) fn seal(&self, h: &[u8; 20], p: &[u8; 20]) -> [u8; 20] {
        let mut m = self.pad.clone();
        m.update(h);
        let mut out = first20(m.finalize().into_bytes().into());
        for (o, p) in out.iter_mut().zip(p) {
            *o ^= p;
        }
        out
    }
}

/// The [`Lookups`] of `conn`'s store, whose own key is `own` if it has
/// one: `None` when its functions are under no key or another, or another
/// key wrote its records.
pub(crate) fn lookups_of(
    conn: &Connection,
    own: Option<&PairKey>,
) -> rusqlite::Result<Option<Lookups>> {
    let Some(key) = resolve(own, db_path(conn).as_deref()) else {
        return Ok(None);
    };
    let lookups = key.lookups();
    Ok(wrote(conn, &lookups)?.then_some(lookups))
}

/// Whether `lookups`' key is the one `conn`'s functions use, and the one
/// that wrote its records, if that's recorded.
pub(crate) fn wrote(conn: &Connection, lookups: &Lookups) -> rusqlite::Result<bool> {
    let check = &lookups.check;
    let registered: Option<String> = conn
        .query_row("SELECT pair_check()", [], |r| r.get(0))
        .unwrap_or(None);
    if registered.as_ref() != Some(check) {
        return Ok(false);
    }
    let by: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [CHECK_SETTING],
            |r| r.get(0),
        )
        .optional()?;
    Ok(by.is_none_or(|by| by == *check))
}

fn first20(b: [u8; 32]) -> [u8; 20] {
    let mut out = [0; 20];
    out.copy_from_slice(&b[..20]);
    out
}

/// The keys installed in this process, each for its data folder, named
/// by [`folder_key`].
static INSTALLED: Mutex<Vec<(PathBuf, PairKey)>> = Mutex::new(Vec::new());

/// Whether this process has warned that a connection fell back to the
/// development key.
static WARNED: AtomicBool = AtomicBool::new(false);

/// Set by the binary first thing ([`require_install`]): no connection
/// falls back to the development key.
static REQUIRED: AtomicBool = AtomicBool::new(false);

/// For the binary, first thing in `main` (and the Windows service's
/// entry): from then on a connection to a file under no installed folder,
/// with no key of its own, gets functions that refuse every call and a
/// writable open is refused, never the development key; and a store
/// whose records the development key wrote is refused.
pub fn require_install() {
    REQUIRED.store(true, Ordering::SeqCst);
}

/// Whether [`require_install`] ran in this process.
pub fn install_required() -> bool {
    REQUIRED.load(Ordering::SeqCst)
}

fn installed_keys() -> std::sync::MutexGuard<'static, Vec<(PathBuf, PairKey)>> {
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why [`install`] installed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallError {
    /// Another key is installed for that folder.
    AlreadyInstalled,
    /// The path names no folder ([`folder_key`]): it goes through a `..`
    /// after a folder that doesn't exist yet, or it can't be made
    /// absolute (an empty path).
    NoFolder,
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InstallError::AlreadyInstalled => "another pair key is installed for this data folder",
            InstallError::NoFolder => {
                "the data folder's path names no folder (it is empty, or goes through `..` \
                 after a folder that doesn't exist); name the data folder by a non-empty path \
                 without `..`"
            }
        })
    }
}

impl std::error::Error for InstallError {}

/// Makes `key` the key of every store file under `data_dir` that this
/// process opens without a key of its own (the binary, from the folder's
/// `seal.key`). The same key twice is fine; another for the same folder
/// is refused ([`InstallError::AlreadyInstalled`]), never swapped in. A
/// path through a `..` after a folder that doesn't exist yet names no
/// folder ([`folder_key`]) and is refused too ([`InstallError::NoFolder`]):
/// nothing is installed, and the caller stops rather than going on
/// without a key.
pub fn install(data_dir: &Path, key: PairKey) -> std::result::Result<(), InstallError> {
    let dir = folder_key(data_dir).ok_or(InstallError::NoFolder)?;
    let mut keys = installed_keys();
    match keys.iter().find(|(d, _)| *d == dir) {
        Some((_, k)) if *k == key => Ok(()),
        Some(_) => Err(InstallError::AlreadyInstalled),
        None => {
            keys.push((dir, key));
            Ok(())
        }
    }
}

/// Whether any key is installed in this process.
pub fn installed() -> bool {
    !installed_keys().is_empty()
}

/// Whether a key is installed for the folder holding `db`: without one,
/// once [`require_install`] ran, no writable connection to it opens.
pub fn key_installed_for(db: &Path) -> bool {
    installed_for(db).is_some()
}

/// How a folder is named in the registry, the same way when installing
/// and when looking up, and the same before and after the folder exists:
/// the canonical path of its deepest ancestor that resolves, with the
/// rest of the path (folders not made yet) after it. So a folder named
/// through a link (macOS's `/var`, a link to `/private/var`) has one name
/// whether its key was installed before the folder was made, as the
/// fixture's is, or after.
///
/// `None` when that rest holds a `..`: such a path names no folder yet,
/// and taking it as written could reach a folder outside the one it
/// appears to be under, so it matches nothing. When no ancestor resolves
/// at all, the absolute path as given (with no `..`), as before.
fn folder_key(dir: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(dir).ok()?;
    let found = abs
        .ancestors()
        .find_map(|a| std::fs::canonicalize(a).ok().map(|c| (a, c)));
    let (base, rest) = match found {
        Some((a, c)) => (c, abs.strip_prefix(a).ok()?),
        None => (PathBuf::new(), abs.as_path()),
    };
    let mut key = base;
    for part in rest.components() {
        match part {
            std::path::Component::ParentDir => return None,
            std::path::Component::CurDir => {}
            other => key.push(other),
        }
    }
    Some(key)
}

/// The key installed for the folder holding `db`, the deepest one if
/// folders nest.
fn installed_for(db: &Path) -> Option<PairKey> {
    let dir = folder_key(db.parent()?)?;
    installed_keys()
        .iter()
        .filter(|(d, _)| dir.starts_with(d))
        .max_by_key(|(d, _)| d.components().count())
        .map(|(_, k)| k.clone())
}

/// The key a connection to the file `db` uses: `own`, else the one
/// installed for its folder, else the development key. A connection with
/// no file (an in-memory database, which keeps nothing) takes it quietly;
/// one to a file warns once a process, or, once [`require_install`] ran,
/// gets no key at all (`None`: its functions refuse every call).
pub(crate) fn resolve(own: Option<&PairKey>, db: Option<&Path>) -> Option<PairKey> {
    if let Some(k) = own.cloned().or_else(|| db.and_then(installed_for)) {
        return Some(k);
    }
    if db.is_some() {
        if install_required() {
            return None;
        }
        if !WARNED.swap(true, Ordering::Relaxed) {
            eprintln!("warning: pair records are using the development key");
        }
    }
    Some(PairKey::development())
}

/// The file a connection has open, if it's a file.
pub(crate) fn db_path(conn: &Connection) -> Option<PathBuf> {
    conn.path().filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Why a connection's functions refuse every call.
pub(crate) const POISONED: &str = "this store's pair records were written with another key \
                        (the data folder's seal.key)";

/// Why the binary refuses a writable connection to a file under no
/// installed data folder.
pub(crate) const NO_KEY: &str = "no pair key is installed for this store's data folder \
                                 (its seal.key)";

/// Why the binary refuses a store whose records use the development key.
pub(crate) const DEVELOPMENT: &str = "this store's pair records use the development key, not this \
                           install's (the data folder's seal.key)";

/// Registers `pair_k(h)` and `pair_open(h, sealed)` on `conn` under `key`,
/// or, with `None`, functions that fail every call. A value that isn't
/// a 20-byte blob gives `NULL`, which matches no row.
pub(crate) fn register(conn: &Connection, key: Option<PairKey>) -> Result<()> {
    // The claims' triggers need theirs on every connection too.
    crate::claim_sigs::register(conn)?;
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    let check = key.as_ref().map(PairKey::check);
    let key = key.map(Arc::new);
    let k = key.clone();
    conn.create_scalar_function("pair_k", 1, flags, move |ctx: &Context<'_>| {
        let Some(key) = &k else {
            return Err(rusqlite::Error::UserFunctionError(POISONED.into()));
        };
        Ok(hash_arg(ctx, 0)?.map(|h| key.lookup(&h).to_vec()))
    })?;
    conn.create_scalar_function("pair_open", 2, flags, move |ctx: &Context<'_>| {
        let Some(key) = &key else {
            return Err(rusqlite::Error::UserFunctionError(POISONED.into()));
        };
        let (Some(h), Some(s)) = (hash_arg(ctx, 0)?, hash_arg(ctx, 1)?) else {
            return Ok(None);
        };
        Ok(Some(key.seal(&h, &s).to_vec()))
    })?;
    conn.create_scalar_function("pair_check", 0, flags, move |_: &Context<'_>| {
        check
            .clone()
            .ok_or_else(|| rusqlite::Error::UserFunctionError(POISONED.into()))
    })?;
    Ok(())
}

/// Argument `i` as a 20-byte hash, or `None` for anything else.
fn hash_arg(ctx: &Context<'_>, i: usize) -> rusqlite::Result<Option<[u8; 20]>> {
    Ok(match ctx.get_raw(i) {
        rusqlite::types::ValueRef::Blob(b) => <[u8; 20]>::try_from(b).ok(),
        _ => None,
    })
}

/// Registers the functions under the resolved key ([`resolve`]) unless
/// `conn` has them: for a connection that may not have come
/// through [`crate::open`] (a migration's, a schema check's own), which
/// V26's statements need.
/// Functions that refuse (a key mismatch's) stay as they are.
pub(crate) fn ensure_registered(conn: &Connection) -> Result<()> {
    match conn.query_row("SELECT pair_k(NULL)", [], |_| Ok(())) {
        Err(e) if e.to_string().contains("no such function") => {
            register(conn, resolve(None, db_path(conn).as_deref()))
        }
        _ => Ok(()),
    }
}

/// Whether `e` is one of the refusals [`verify`] gives a writable
/// connection: the store's records are another key's, the development
/// key's, or there's no key for the file. The one thing
/// `lodestar reset-pair-records` mends.
pub fn is_key_refusal(e: &Error) -> bool {
    matches!(e, Error::Invalid(m) if [POISONED, DEVELOPMENT, NO_KEY].contains(m))
}

/// Whether the store has the pair-record format (schema with
/// `swarm_pair_keys`).
fn keyed(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema
                        WHERE type = 'table' AND name = 'swarm_pair_keys')",
        [],
        |r| r.get(0),
    )
}

/// Holds `conn` to `key`: on a store whose records another key wrote, a
/// writable connection is refused and a read-only one's functions fail
/// every call. The check is written with the first record
/// ([`crate::pairs::record`], or V26's conversion): a store with none yet
/// takes whichever key first writes one. Records with no check can't be
/// told apart from another key's, so they're held as a mismatch (fail
/// closed); [`reset`] mends both.
///
/// With no key (`None`, see [`resolve`]) a writable connection is refused
/// whatever the store holds, and a read-only one keeps the functions that
/// refuse.
pub(crate) fn verify(conn: &Connection, access: Access, key: Option<&PairKey>) -> Result<()> {
    let Some(key) = key else {
        return match access {
            Access::ReadWrite => Err(Error::Invalid(NO_KEY)),
            Access::ReadOnly => Ok(()),
        };
    };
    if !keyed(conn)? {
        return Ok(());
    }
    let recorded: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [CHECK_SETTING],
            |r| r.get(0),
        )
        .optional()?;
    // The binary never writes pair records to a file under the
    // development key, nor takes a store keyed with it. An in-memory
    // database (a settings check's scratch store) keeps nothing.
    let development = *key == PairKey::development();
    if access == Access::ReadWrite && install_required() && db_path(conn).is_some() {
        let recorded_dev = recorded.as_deref() == Some(PairKey::development().check().as_str());
        if development || recorded_dev {
            return Err(Error::Invalid(DEVELOPMENT));
        }
    }
    match recorded {
        Some(c) if c == key.check() => Ok(()),
        Some(_) => match access {
            Access::ReadWrite => Err(Error::Invalid(POISONED)),
            Access::ReadOnly => register(conn, None),
        },
        None => {
            let records: bool =
                conn.query_row("SELECT EXISTS (SELECT 1 FROM swarm_pair_keys)", [], |r| {
                    r.get(0)
                })?;
            match (records, access) {
                (false, _) => Ok(()),
                (true, Access::ReadWrite) => Err(Error::Invalid(POISONED)),
                (true, Access::ReadOnly) => register(conn, None),
            }
        }
    }
}

/// For a store whose key is lost: drops every pair record and records
/// `key` as the key of the store's records, in one transaction on `conn`.
/// A hold under one hash of a dropped pair reaches the other once that
/// pair is recorded from a fetched info dict. Returns how many records it
/// dropped (two a pair).
///
/// `conn` must be writable; the key check refuses a writable open of such
/// a store, so the caller opens it with the replacing open a rollback uses
/// ([`crate::open::open_to_replace`]).
pub fn reset(conn: &Connection, key: &PairKey) -> Result<usize> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !keyed(&tx)? {
        return Ok(0);
    }
    let dropped = tx.execute("DELETE FROM swarm_pair_keys", [])?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [CHECK_SETTING, &key.check()],
    )?;
    tx.commit()?;
    register(conn, Some(key.clone()))?;
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// RFC 4231's test cases 1 and 2: the HMAC is HMAC-SHA256.
    #[test]
    fn the_mac_is_hmac_sha256() {
        assert_eq!(
            mac(&[0x0b; 20], &[b"Hi There"]).to_vec(),
            hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
        assert_eq!(
            mac(b"Jefe", &[b"what do ya want ", b"for nothing?"]).to_vec(),
            hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
    }

    #[test]
    fn a_sealed_partner_opens_only_with_its_own_hash() {
        let key = PairKey::from_seal_key(&[9; 32]);
        let (h, p) = ([1u8; 20], [2u8; 20]);
        let sealed = key.seal(&h, &p);
        assert_ne!(sealed, p);
        assert_eq!(key.seal(&h, &sealed), p);
        assert_ne!(key.seal(&[3; 20], &sealed), p);
        // Another install's key gives other values throughout.
        let other = PairKey::from_seal_key(&[8; 32]);
        assert_ne!(other.lookup(&h), key.lookup(&h));
        assert_ne!(other.seal(&h, &sealed), p);
        assert_ne!(other.check(), key.check());
        assert_ne!(key.lookup(&h), key.lookup(&p));
        assert_eq!(key.lookups().of(&h), key.lookup(&h));
        assert_eq!(key.lookups().of(&p), key.lookup(&p));
    }

    #[test]
    fn the_key_never_prints() {
        let key = PairKey::from_seal_key(&[9; 32]);
        assert_eq!(format!("{key:?}"), "PairKey(***)");
        assert_eq!(key.check().len(), 16);
    }

    /// X-pair-key-folder: a key installed through a linked folder before
    /// the folder exists (as `serve --fixture` installs its own) keys a
    /// store opened later in a subfolder that didn't exist either, through
    /// the link or not. macOS's temporary folders are under `/var`, a link
    /// to `/private/var`, which is where this first failed.
    #[cfg(unix)]
    #[test]
    fn a_key_installed_through_a_link_keys_a_folder_made_later() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let dir = link.join("fx");
        let before = folder_key(&dir).unwrap();
        let key = PairKey::from_seal_key(&[0x61; 32]);
        install(&dir, key.clone()).unwrap();

        // Made after the install; the store goes in a subfolder of it
        // that didn't exist then either.
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let db = dir.join("sub").join("lodestar.db");
        assert_eq!(resolve(None, Some(&db)), Some(key.clone()));
        let s = crate::Store::open(&db, crate::StoreConfig::default()).unwrap();
        let check: String = s
            .connection()
            .query_row("SELECT pair_check()", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, key.check());
        drop(s);
        // Its name is the one it had before it was made.
        assert_eq!(folder_key(&dir).unwrap(), before);
        // The same folder, named without the link.
        assert!(key_installed_for(
            &real.join("fx").join("sub").join("other.db")
        ));
        // The same key again for the folder, now made, is the same entry;
        // another is refused.
        install(&dir, key.clone()).unwrap();
        assert!(install(&real.join("fx"), PairKey::from_seal_key(&[0x62; 32])).is_err());
    }

    /// The name a missing folder gets never reaches past it: a key's
    /// folder matches only whole components, and on Unix a `..` after a
    /// folder that doesn't exist matches nothing. (Windows itself reads a
    /// `..` by the text alone, as `std::path::absolute` does there.)
    #[test]
    fn a_folder_not_made_yet_matches_only_itself() {
        let root = tempfile::tempdir().unwrap();
        let base = folder_key(root.path()).unwrap();
        assert_eq!(
            folder_key(&root.path().join("a").join(".").join("b")).unwrap(),
            base.join("a").join("b")
        );

        // Installed for `a` before it's made.
        let key = PairKey::from_seal_key(&[0x63; 32]);
        install(&root.path().join("a"), key.clone()).unwrap();
        for d in ["a", "ab", "b"] {
            std::fs::create_dir(root.path().join(d)).unwrap();
        }
        assert!(key_installed_for(
            &root.path().join("a").join("lodestar.db")
        ));
        assert!(!key_installed_for(
            &root.path().join("ab").join("lodestar.db")
        ));
        // `a/missing/../../b` is `b`, outside `a`.
        let escape = root
            .path()
            .join("a")
            .join("missing")
            .join("..")
            .join("..")
            .join("b")
            .join("lodestar.db");
        assert!(!key_installed_for(&escape));

        #[cfg(unix)]
        {
            assert_eq!(folder_key(escape.parent().unwrap()), None);
            assert_eq!(
                folder_key(&root.path().join("x").join("..").join("b")),
                None
            );
            // Through a `..` after a missing folder: refused, and nothing
            // installed.
            assert_eq!(
                install(&root.path().join("x").join("..").join("c"), key),
                Err(InstallError::NoFolder)
            );
            std::fs::create_dir(root.path().join("c")).unwrap();
            assert!(!key_installed_for(
                &root.path().join("c").join("lodestar.db")
            ));
        }
    }

    #[test]
    fn the_functions_return_null_for_anything_but_a_hash() {
        let conn = Connection::open_in_memory().unwrap();
        let key = PairKey::development();
        register(&conn, Some(key.clone())).unwrap();
        let k: Option<Vec<u8>> = conn
            .query_row("SELECT pair_k(?1)", [&[7u8; 20][..]], |r| r.get(0))
            .unwrap();
        assert_eq!(k.unwrap(), key.lookup(&[7; 20]).to_vec());
        for bad in [
            "SELECT pair_k(x'01')",
            "SELECT pair_k('text')",
            "SELECT pair_k(NULL)",
        ] {
            let v: Option<Vec<u8>> = conn.query_row(bad, [], |r| r.get(0)).unwrap();
            assert!(v.is_none(), "{bad}");
        }
        register(&conn, None).unwrap();
        assert!(
            conn.query_row("SELECT pair_k(?1)", [&[7u8; 20][..]], |r| r
                .get::<_, Vec<u8>>(0))
                .is_err()
        );
    }
}
