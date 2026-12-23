//! Which key signed an installed version, on Windows: a record beside the
//! installed files, so Settings → Updates can say when that key was
//! rotated out later (architecture §12.2).
//!
//! - **The MSI:** once an install is done, the update helper records the
//!   signer of the list it was installed from in staging ([`record`]), for
//!   the MSIs it keeps. It copies the entries where the service can read
//!   them ([`publish`]).
//! - **The portable build** has no helper: it records its own updates in
//!   `<data>\bin` ([`with`]).
//! - **A notice only.** Nothing decides an install or a rollback from the
//!   published copy or the portable build's record. A damaged file is read
//!   as none.
//! - **A file of its own:** the helper's other files refuse fields they
//!   don't know, and an older helper reads them after a rollback.

use std::path::Path;

use lodestar_update::doc::{ArtifactKind, MAX_ENVELOPE, Target};
use lodestar_update::semver::Version;
use lodestar_update::{Chain, Embedded, PublicKey, Release, Role, TrustState};
use serde::{Deserialize, Serialize};

use super::helper::{self, Context};
use super::msi::{ENVELOPE, PINS, Pins, UPDATES};
use crate::update::layout::{self, parse_version};
use crate::update::trust_file;

/// The record in staging, its copy in `<data>\updates\`, and the portable
/// build's in `<data>\bin`.
pub const SIGNERS: &str = "signers.json";
const FORMAT: u32 = 1;
/// The most entries read; three are written.
const MAX_ENTRIES: usize = 8;

/// Who signed the list a version was installed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signer {
    pub version: String,
    /// SHA-256 of the installed file (the MSI or the portable zip).
    pub sha256: String,
    /// The signing key's id.
    pub key: String,
}

/// [`SIGNERS`]. Unknown fields are accepted: after a rollback the older
/// version reads what the newer one wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signers {
    format: u32,
    entries: Vec<Signer>,
}

impl Signers {
    fn new(entries: Vec<Signer>) -> Signers {
        Signers {
            format: FORMAT,
            entries,
        }
    }

    /// `self`, unless it isn't what this build writes.
    fn valid(self) -> Option<Signers> {
        let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
        let ok = self.format == FORMAT
            && self.entries.len() <= MAX_ENTRIES
            && self.entries.iter().all(|e| {
                parse_version(&e.version).is_some() && hex(&e.sha256, 64) && hex(&e.key, 16)
            });
        ok.then_some(self)
    }

    /// The entry for `version`.
    pub fn of(&self, version: &Version) -> Option<&Signer> {
        self.entries
            .iter()
            .find(|e| parse_version(&e.version).as_ref() == Some(version))
    }
}

/// The record at `path`; `None` when it's missing, damaged or too large.
pub fn read(path: &Path) -> Option<Signers> {
    layout::read_json::<Signers>(path).ok().flatten()?.valid()
}

/// The helper's published copy, for the service.
pub fn published(data_dir: &Path) -> Option<Signers> {
    read(&data_dir.join(UPDATES).join(SIGNERS))
}

/// Whether `releases` name exactly `entry`'s file for this installation.
fn names(releases: &[Release], entry: &Signer, target: Target, kind: ArtifactKind) -> bool {
    releases
        .iter()
        .filter(|r| parse_version(&entry.version).as_ref() == Some(&r.version))
        .flat_map(|r| &r.artifacts)
        .any(|a| a.target == target && a.kind == kind && a.sha256.to_hex() == entry.sha256)
}

/// Records the signer of the version just installed (`to`; `pins` while the
/// journal still has them, else `current\`'s) and of the MSIs the helper
/// keeps: from the copy of the signed list in staging, when that list names
/// the file. A kept MSI's own entry goes before it. A signer whose key is
/// already rotated out is recorded too. Every other entry goes. Best
/// effort: called once the journal is written, it never changes how the
/// install ends, and an install a later run picks up is recorded by that
/// run.
pub(super) fn record(ctx: &Context, to: &str, pins: Option<&Pins>) {
    let staging = &ctx.staging;
    let Some(target) = ctx.target else { return };
    let known = read(&staging.dir.join(SIGNERS)).map_or_else(Vec::new, |s| s.entries);
    let kept: Vec<Pins> = [staging.current(), staging.previous()]
        .iter()
        .filter_map(|dir| layout::read_json::<Pins>(&dir.join(PINS)).ok().flatten())
        .collect();
    let trust = trust_file::load(&staging.dir, &ctx.embedded, &[]);
    let listed = helper::read_capped(&staging.incoming().join(ENVELOPE), MAX_ENVELOPE as u64)
        .ok()
        .flatten()
        .and_then(|e| lodestar_update::listed(&e, &ctx.embedded, trust.state()).ok());
    let from_list = |p: &Pins| {
        let list = listed.as_ref()?;
        let entry = Signer {
            version: p.version.clone(),
            sha256: p.sha256.clone(),
            key: list.signer.id(),
        };
        names(&list.releases, &entry, target, ArtifactKind::Msi).then_some(entry)
    };
    let of = |p: &Pins| {
        let same = |e: &&Signer| e.version == p.version && e.sha256 == p.sha256;
        known.iter().find(same).cloned()
    };
    // For the version just installed, this install's own list goes before
    // an entry from an earlier one. With its pins gone, the entry an
    // earlier run of this install wrote stays.
    let new = match pins.or_else(|| kept.iter().find(|p| p.version == to)) {
        Some(p) => from_list(p).or_else(|| of(p)),
        None => known.iter().find(|e| e.version == to).cloned(),
    };
    let mut entries: Vec<Signer> = new.into_iter().collect();
    for p in &kept {
        if entries.iter().all(|n| n.version != p.version) {
            entries.extend(of(p).or_else(|| from_list(p)));
        }
    }
    let written = serde_json::to_vec_pretty(&Signers::new(entries))
        .map_err(std::io::Error::other)
        .and_then(|b| layout::write_atomic(&staging.dir, SIGNERS, &b));
    if let Err(e) = written {
        eprintln!("lodestar update-helper: {SIGNERS}: {e}");
    }
}

/// Copies the record to `<data>\updates\`, beneath the pinned folder's
/// handle, for the service; removes the copy when there are no entries.
/// Display only: the helper never reads it back. Best effort.
pub(super) fn publish(ctx: &Context, updates: &layout::Pin) {
    let written = read(&ctx.staging.dir.join(SIGNERS))
        .filter(|s| !s.entries.is_empty())
        .and_then(|s| serde_json::to_vec_pretty(&s).ok())
        .is_some_and(|b| updates.write_atomic(SIGNERS, &b).is_ok());
    if !written {
        let _ = updates.remove(SIGNERS);
    }
}

/// The portable build's record with `new` in it, keeping only `running`'s
/// entry beside it.
pub fn with(known: Option<Signers>, running: &Version, new: Signer) -> Signers {
    let kept = known.and_then(|k| k.of(running).cloned());
    let entries = kept.into_iter().filter(|k| k.version != new.version);
    Signers::new(entries.chain([new.clone()]).collect())
}

/// The trust state a signer is judged by: `trust.json` in `<data>\bin`,
/// raised to the embedded statements.
#[derive(Debug)]
pub struct Trust {
    state: TrustState,
    chain: Chain,
}

impl Trust {
    pub fn load(bin: &Path, embedded: &Embedded) -> Option<Trust> {
        let state = trust_file::load(bin, embedded, &[]).state().clone();
        let chain = state.chain(embedded).ok()?;
        Some(Trust { state, chain })
    }

    /// Whether the key with this id was rotated out, by the test overlays
    /// are judged by on Unix ([`TrustState::revokes_in`]).
    pub fn revokes(&self, key: &str) -> bool {
        let listed = self.state.revoked.iter();
        Role::ALL
            .into_iter()
            .flat_map(|r| self.chain.keys(r))
            .chain(listed.filter_map(|k| PublicKey::from_base64(k).ok()))
            .find(|k| k.id().eq_ignore_ascii_case(key))
            .is_some_and(|k| self.state.revokes_in(&self.chain, &k))
    }

    /// Whether `entry`'s key was rotated out, and `list` doesn't vouch for
    /// the installed file. A list does when a key in force signed it, as
    /// this trust state has it, and it names exactly that file and hasn't
    /// withdrawn it.
    pub fn distrusts(
        &self,
        entry: &Signer,
        list: Option<&lodestar_update::Manifest>,
        target: Option<Target>,
        kind: ArtifactKind,
    ) -> bool {
        let vouched = || {
            let (Some(list), Some(target)) = (list, target) else {
                return false;
            };
            let offered: Vec<Release> = list
                .releases
                .iter()
                .filter(|r| !r.withdrawn)
                .cloned()
                .collect();
            !self.revokes(&list.signer.id()) && names(&offered, entry, target, kind)
        };
        self.revokes(&entry.key) && !vouched()
    }
}

#[cfg(test)]
mod tests {
    use lodestar_update::testing::{TestKey, TestTrust, statement};

    use super::*;

    fn entry(version: &str, key: &str) -> Signer {
        Signer {
            version: version.into(),
            sha256: "ab".repeat(32),
            key: key.into(),
        }
    }

    /// Missing, damaged, oversized, or in another shape: no record. One a
    /// newer build wrote with more fields is read.
    #[test]
    fn only_a_whole_record_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SIGNERS);
        assert_eq!(read(&path), None);
        let good = Signers::new(vec![entry("0.6.0", "0123456789ABCDEF")]);
        let text = serde_json::to_string(&good).unwrap();
        std::fs::write(&path, &text).unwrap();
        assert_eq!(read(&path), Some(good.clone()));
        let newer = text.replacen('{', r#"{"later":1,"#, 1);
        std::fs::write(&path, newer).unwrap();
        assert_eq!(read(&path), Some(good.clone()));
        for bad in [
            text[..text.len() / 2].to_owned(),
            text.replace("\"format\":1", "\"format\":2"),
            text.replace("0.6.0", "../x"),
            text.replace("0123456789ABCDEF", "not a key"),
            text.replace("abab", "zz"),
            text + &" ".repeat(2 << 20),
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(read(&path), None);
        }
        let many = Signers::new(vec![entry("0.6.0", "0123456789ABCDEF"); MAX_ENTRIES + 1]);
        assert_eq!(many.valid(), None);
    }

    /// The portable build's record keeps the running version's entry
    /// beside the new one, and nothing older.
    #[test]
    fn the_portable_record_keeps_the_running_version() {
        let running = Version::new(0, 6, 1);
        let key = "0123456789ABCDEF";
        let one = with(None, &running, entry("0.6.1", key));
        let two = with(Some(one), &running, entry("0.6.2", key));
        assert!(two.of(&running).is_some() && two.of(&Version::new(0, 6, 2)).is_some());
        let three = with(Some(two), &Version::new(0, 6, 2), entry("0.6.3", key));
        assert_eq!(three.entries.len(), 2);
        assert!(three.of(&running).is_none());
    }

    /// A key is judged rotated out by the statements the trust state
    /// holds: the old one is, its successor and an unknown one aren't.
    #[test]
    fn a_key_is_judged_by_the_trust_state() {
        let dir = tempfile::tempdir().unwrap();
        let t = TestTrust::default();
        let k5 = TestKey::new(5);
        let old = t.release.public().id();
        let load = |s| Trust::load(dir.path(), &t.embedded(s)).unwrap();
        assert!(!load(vec![]).revokes(&old));
        let rot = statement(&t.recovery, 1, Role::Release, &k5.public(), 1);
        let rotated = load(vec![rot]);
        assert!(rotated.revokes(&old));
        assert!(!rotated.revokes(&k5.public().id()));
        assert!(!rotated.revokes("0123456789ABCDEF"));
    }
}
