//! `<data>/bin/trust.json` (§12.2): the trust state the checks advance.
//!
//! - **Written** forward-only (`TrustState::merge`: the sequence and the
//!   marks never go down), by temporary file, fsync, rename and a folder
//!   fsync ([`super::layout`], on Unix and on Windows, where it's opened
//!   without following a reparse point). An unchanged state isn't
//!   rewritten.
//! - **Missing:** rebuilt from the floor (the embedded statements and
//!   those of every verified overlay), with high-water marks from the
//!   newest verified overlay of each channel: the floor's
//!   statements still count.
//! - **Installed versions' manifests** give their key statements too, each
//!   checked against the recovery key, and no mark ([`Loaded::raised_by`]).
//! - **Found:** raised to that floor too (statements and marks), and written
//!   again when that changed it.
//! - **Not saved** (a full disk): the state is kept in memory and counts in
//!   every check until one saves it ([`Unsaved`]); nothing installs before
//!   that (`trust_not_saved`).
//! - **Damaged** (unreadable, or not verifying against the embedded keys):
//!   it blocks installs (`trust_damaged`) and is never overwritten; the
//!   check still runs from the rebuilt floor so notices and releases show
//!   and an overlay's revocations hold.

use std::io::{self, Read};
use std::path::Path;
use std::sync::Mutex;

use lodestar_update::trust::{MAX_TRUST, OverlayMark};
use lodestar_update::{Embedded, SignedStatement, TrustState};

use super::layout::Bin;

pub const FILE: &str = "trust.json";

/// What reading `trust.json` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// Read and verified.
    Found(TrustState),
    /// Read and verified, then raised above what the file holds: the next
    /// save writes it even when nothing else changes.
    Raised(TrustState),
    /// It didn't exist: rebuilt from the floor and the overlays.
    Rebuilt(TrustState),
    /// It exists and doesn't verify: installs stay blocked, and this
    /// floor-only state is used for the check alone.
    Damaged(TrustState),
}

impl Loaded {
    pub fn state(&self) -> &TrustState {
        match self {
            Loaded::Found(s) | Loaded::Raised(s) | Loaded::Rebuilt(s) | Loaded::Damaged(s) => s,
        }
    }

    pub fn damaged(&self) -> bool {
        matches!(self, Loaded::Damaged(_))
    }

    /// The state raised by the key statements in `carried`, as far as the
    /// recovery key signed them and their time has come
    /// ([`lodestar_update::Chain::extend_signed`]): a list that doesn't fit
    /// changes nothing. They give no mark. A damaged state stays damaged.
    // Windows has no overlays.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn raised_by(self, embedded: &Embedded, carried: &[SignedStatement], now: u64) -> Loaded {
        let Ok(mut chain) = self.state().chain(embedded) else {
            return self;
        };
        if chain.extend_signed(carried, now) == 0 {
            return self;
        }
        let state = self.state().advance(&chain);
        match self {
            Loaded::Damaged(_) => Loaded::Damaged(state),
            Loaded::Rebuilt(_) => Loaded::Rebuilt(state),
            Loaded::Found(_) | Loaded::Raised(_) => Loaded::Raised(state),
        }
    }

    /// Whether `channel` has had a manifest: it has a high-water mark.
    pub fn had_manifest(&self, channel: lodestar_update::Channel) -> bool {
        self.state().marks(channel).hwm_ts > 0
    }
}

/// Reads `<dir>/trust.json`, raised to the floor (§12.2): the embedded
/// statements and those of every installed overlay count whether or not
/// the file exists, so a stale `trust.json` (restored from a backup) can't
/// forget a revocation an overlay carries. Each statement is checked
/// against the recovery key as it's added, so an overlay's statements need
/// no trust in the overlay. `overlays` also gives a missing file its
/// high-water marks.
pub fn load(dir: &Path, embedded: &Embedded, overlays: &[OverlayMark]) -> Loaded {
    loaded_from(read_capped(&dir.join(FILE)), embedded, overlays)
}

/// [`load`] from the folder `bin` holds: on Windows `trust.json` is
/// opened beneath its pinned handle ([`Bin::open_file`]), so no path to
/// it is resolved.
pub fn load_in(bin: &Bin, embedded: &Embedded, overlays: &[OverlayMark]) -> Loaded {
    let read = match bin.open_file(FILE) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(file) => capped(file).map(Some),
    };
    loaded_from(read, embedded, overlays)
}

fn loaded_from(
    read: io::Result<Option<Vec<u8>>>,
    embedded: &Embedded,
    overlays: &[OverlayMark],
) -> Loaded {
    // A damaged file still takes the overlays' statements and marks, so a
    // revocation or a newer manifest an overlay carries isn't lost; only
    // when they disagree with the chain is it the embedded floor alone.
    let damaged = || {
        Loaded::Damaged(
            TrustState::rebuild(embedded, overlays)
                .or_else(|_| TrustState::rebuild(embedded, &[]))
                .unwrap_or_default(),
        )
    };
    match read {
        // A rebuild that fails (an overlay's statements disagree with
        // the chain) is damage: nothing is written that could lower a
        // mark.
        Ok(None) => match TrustState::rebuild(embedded, overlays) {
            Ok(state) => Loaded::Rebuilt(state),
            Err(_) => damaged(),
        },
        Ok(Some(bytes)) => match TrustState::load(&bytes, embedded) {
            Ok(file) => match raised(file.clone(), embedded, overlays) {
                Some(state) if state == file => Loaded::Found(state),
                Some(state) => Loaded::Raised(state),
                None => damaged(),
            },
            Err(_) => damaged(),
        },
        // Unreadable now is damaged for now: nothing is written over it.
        Err(_) => damaged(),
    }
}

/// `state` with the embedded and overlay statements it doesn't have yet,
/// and each channel's high-water mark at least its newest overlay's whose
/// signer the raised state doesn't revoke (as a rebuild has), so a file
/// restored from a backup can't re-accept an older manifest; `None` when
/// the statements disagree with it.
fn raised(state: TrustState, embedded: &Embedded, overlays: &[OverlayMark]) -> Option<TrustState> {
    let mut chain = state.chain(embedded).ok()?;
    chain.extend(&embedded.statements, None).ok()?;
    for o in overlays {
        chain.extend(&o.statements, None).ok()?;
    }
    let mut next = state.advance(&chain);
    next.take_marks(&chain, overlays);
    Some(next)
}

/// Writes `next` merged over `loaded` (never over a damaged file).
/// Returns the state now on disk, or `None` when nothing was written
/// because it was damaged or unchanged.
pub fn save(dir: &Path, loaded: &Loaded, next: TrustState) -> io::Result<Option<TrustState>> {
    let merged = match loaded {
        Loaded::Damaged(_) => return Ok(None),
        Loaded::Found(old) => {
            let merged = TrustState::merge(old, next);
            if merged == *old {
                return Ok(None);
            }
            merged
        }
        // Nothing on disk yet: the rebuilt state is the floor to merge on.
        // The same for a file below its floor.
        Loaded::Raised(base) | Loaded::Rebuilt(base) => TrustState::merge(base, next),
    };
    let bytes = merged.to_bytes().map_err(|e| io::Error::other(e.code()))?;
    write_atomic(dir, FILE, &bytes)?;
    Ok(Some(merged))
}

/// The trust state a check reached that isn't on disk, kept until it is.
#[derive(Debug, Default)]
pub struct Unsaved(Mutex<Option<TrustState>>);

impl Unsaved {
    fn kept(&self) -> std::sync::MutexGuard<'_, Option<TrustState>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a state waits to be saved.
    pub fn any(&self) -> bool {
        self.kept().is_some()
    }

    /// `loaded` with the kept state merged in.
    pub fn raise(&self, loaded: Loaded) -> Loaded {
        let kept = self.kept();
        let Some(kept) = kept.as_ref() else {
            return loaded;
        };
        let state = loaded.state();
        // `merge` takes the later sequence as the new state.
        let merged = if kept.seq >= state.seq {
            TrustState::merge(state, kept.clone())
        } else {
            TrustState::merge(kept, state.clone())
        };
        match loaded {
            Loaded::Damaged(_) => Loaded::Damaged(merged),
            Loaded::Found(s) if s == merged => Loaded::Found(s),
            _ => Loaded::Raised(merged),
        }
    }

    /// [`save`] of `next`, reached from `loaded` (as [`Self::raise`] gave
    /// it); `next` is kept when it couldn't be written, or the file is
    /// damaged.
    pub fn save(&self, dir: &Path, loaded: &Loaded, next: &TrustState) -> io::Result<()> {
        let saved = save(dir, loaded, next.clone());
        let on_disk = saved.is_ok() && !loaded.damaged();
        *self.kept() = (!on_disk).then(|| next.clone());
        saved.map(|_| ())
    }
}

/// At most [`MAX_TRUST`] + 1 bytes (a larger file fails to load);
/// `None` when it doesn't exist.
fn read_capped(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match super::layout::open_nofollow(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(file) => capped(file).map(Some),
    }
}

fn capped(file: std::fs::File) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    file.take(MAX_TRUST as u64 + 1).read_to_end(&mut out)?;
    Ok(out)
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    super::layout::write_atomic(dir, name, bytes)
}

#[cfg(test)]
mod tests {
    use lodestar_update::testing::{TestKey, TestTrust, bytes, envelope, manifest, statement};
    use lodestar_update::{Channel, Error, Role, Sha256, check};

    use super::*;

    fn trust() -> (TestTrust, Embedded) {
        let t = TestTrust::default();
        let e = t.embedded(vec![]);
        (t, e)
    }

    /// A channel with a mark has had a manifest; one without hasn't.
    #[test]
    fn a_channel_with_a_mark_has_had_a_manifest() {
        let mut state = TrustState::default();
        let had = |s: &TrustState, c| Loaded::Found(s.clone()).had_manifest(c);
        assert!(!had(&state, Channel::Stable));
        state.channels.entry(Channel::Stable).or_default().hwm_ts = 100;
        assert!(had(&state, Channel::Stable));
        assert!(!had(&state, Channel::Beta));
    }

    #[test]
    fn a_missing_file_is_rebuilt_and_a_damaged_one_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (_t, e) = trust();
        let loaded = load(dir.path(), &e, &[]);
        assert!(matches!(loaded, Loaded::Rebuilt(_)));
        // The first write creates it.
        let mut next = loaded.state().clone();
        next.channels.entry(Channel::Stable).or_default().hwm_ts = 100;
        assert!(save(dir.path(), &loaded, next).unwrap().is_some());
        let found = load(dir.path(), &e, &[]);
        assert!(matches!(found, Loaded::Found(_)));
        assert_eq!(found.state().channels[&Channel::Stable].hwm_ts, 100);

        std::fs::write(dir.path().join(FILE), b"{ not trust").unwrap();
        let damaged = load(dir.path(), &e, &[]);
        assert!(damaged.damaged());
        let mut next = damaged.state().clone();
        next.channels.entry(Channel::Stable).or_default().hwm_ts = 200;
        assert_eq!(save(dir.path(), &damaged, next).unwrap(), None);
        assert_eq!(
            std::fs::read(dir.path().join(FILE)).unwrap(),
            b"{ not trust",
            "never overwritten"
        );
    }

    /// A file raised by an overlay is written by the next save, though the
    /// check adds nothing; then it's found as it is.
    #[test]
    fn a_raised_file_is_written_by_the_next_save() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let first = load(dir.path(), &e, &[]);
        save(dir.path(), &first, first.state().clone()).unwrap();
        let k5 = TestKey::new(5).public();
        let mark = OverlayMark {
            channel: Channel::Stable,
            timestamp: 500,
            sha256: Sha256::of(b"list"),
            statements: vec![statement(&t.recovery, 1, Role::Release, &k5, 1)],
            signer: k5,
        };
        let overlays = std::slice::from_ref(&mark);
        let raised = load(dir.path(), &e, overlays);
        assert!(matches!(raised, Loaded::Raised(_)));
        let written = save(dir.path(), &raised, raised.state().clone()).unwrap();
        assert_eq!(written.as_ref(), Some(raised.state()));
        let found = load(dir.path(), &e, &[]);
        assert!(matches!(found, Loaded::Found(_)));
        assert_eq!(found.state(), raised.state());
        let again = load(dir.path(), &e, overlays);
        assert_eq!(
            save(dir.path(), &again, again.state().clone()).unwrap(),
            None
        );
    }

    /// Key statements raise the state as far as the recovery key signed
    /// them, whichever way it was loaded, and give no mark. Others change
    /// nothing.
    #[test]
    fn statements_signed_by_the_recovery_key_raise_the_state() {
        const NOW: u64 = 1_000;
        let (t, e) = trust();
        let k5 = TestKey::new(5);
        let signed = statement(&t.recovery, 1, Role::Release, &k5.public(), 1);
        let other = statement(&k5, 2, Role::Release, &TestKey::new(6).public(), 1);
        let state = TrustState::rebuild(&e, &[]).unwrap();
        for wrap in [
            Loaded::Found,
            Loaded::Raised,
            Loaded::Rebuilt,
            Loaded::Damaged,
        ] {
            let from = wrap(state.clone());
            let damaged = from.damaged();
            let raised = from.raised_by(&e, &[signed.clone(), other.clone()], NOW);
            assert_eq!(raised.damaged(), damaged);
            assert_eq!(raised.state().seq, 1);
            let kept: Vec<_> = raised.state().statements.iter().map(|s| &s.body).collect();
            assert_eq!(kept, [&signed.body]);
            assert_eq!(raised.state().marks(Channel::Stable).hwm_ts, 1);
            // Again, and with nothing it can take: as it was.
            let again = raised.state().clone();
            let ahead = NOW + lodestar_update::MAX_AHEAD + 1;
            let next = TestKey::new(7).public();
            let ahead = statement(&t.recovery, 2, Role::Release, &next, ahead);
            let mut raised = raised;
            for none in [
                vec![],
                vec![signed.clone()],
                vec![other.clone()],
                vec![ahead],
            ] {
                raised = raised.raised_by(&e, &none, NOW);
                assert_eq!(raised.state(), &again);
            }
        }
        let found = Loaded::Found(state.clone()).raised_by(&e, &[signed], NOW);
        assert!(matches!(found, Loaded::Raised(_)));
        let found = Loaded::Found(state).raised_by(&e, &[other], NOW);
        assert!(matches!(found, Loaded::Found(_)));
    }

    /// A kept state behind the file still gives its marks, and changes
    /// nothing else.
    #[test]
    fn a_kept_state_behind_the_file_only_raises_its_marks() {
        let (t, e) = trust();
        let k5 = TestKey::new(5).public();
        let ahead = t.embedded(vec![statement(&t.recovery, 1, Role::Release, &k5, 1)]);
        let file = TrustState::rebuild(&ahead, &[]).unwrap();
        assert_eq!(file.seq, 1);
        let mut behind = TrustState::rebuild(&e, &[]).unwrap();
        let mark = behind.channels.entry(Channel::Stable).or_default();
        mark.fresh_ts = 700;
        let kept = Unsaved(Mutex::new(Some(behind)));
        let raised = kept.raise(Loaded::Found(file.clone()));
        assert!(matches!(raised, Loaded::Raised(_)));
        let state = raised.state();
        assert_eq!((state.seq, &state.revoked), (1, &file.revoked));
        assert_eq!(state.statements, file.statements);
        assert_eq!(state.marks(Channel::Stable).fresh_ts, 700);
    }

    #[test]
    fn marks_only_go_forward_and_an_unchanged_state_isnt_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let (_t, e) = trust();
        let first = load(dir.path(), &e, &[]);
        let mut at = first.state().clone();
        at.channels.entry(Channel::Stable).or_default().hwm_ts = 500;
        save(dir.path(), &first, at.clone()).unwrap();
        let found = load(dir.path(), &e, &[]);
        let mut lower = found.state().clone();
        lower.channels.entry(Channel::Stable).or_default().hwm_ts = 400;
        assert_eq!(save(dir.path(), &found, lower).unwrap(), None);
        assert_eq!(
            load(dir.path(), &e, &[]).state().channels[&Channel::Stable].hwm_ts,
            500
        );
    }

    /// A stale `trust.json` (restored from a backup) still honours a
    /// rotation an installed overlay carries.
    #[test]
    fn a_stale_file_is_raised_to_the_overlays() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let first = load(dir.path(), &e, &[]);
        save(dir.path(), &first, first.state().clone()).unwrap();
        let mut stale = first.state().clone();
        stale.channels.entry(Channel::Stable).or_default().hwm_ts = 50;
        std::fs::write(dir.path().join(FILE), stale.to_bytes().unwrap()).unwrap();
        let rotation = statement(&t.recovery, 1, Role::Release, &TestKey::new(9).public(), 1);
        let overlay = OverlayMark {
            channel: Channel::Stable,
            timestamp: 1_000,
            sha256: lodestar_update::Sha256::of(b"body"),
            statements: vec![rotation],
            signer: TestKey::new(9).public(),
        };
        let found = load(dir.path(), &e, std::slice::from_ref(&overlay));
        assert!(matches!(found, Loaded::Raised(_)));
        assert_eq!(found.state().seq, 1, "the overlay's rotation counts");
        // A forged statement (not the recovery key's) makes it damaged,
        // not silently ignored.
        let forged = statement(
            &TestKey::new(7),
            1,
            Role::Release,
            &TestKey::new(9).public(),
            1,
        );
        let bad = OverlayMark {
            statements: vec![forged],
            ..overlay
        };
        assert!(load(dir.path(), &e, std::slice::from_ref(&bad)).damaged());
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        assert!(
            load(dir.path(), &e, &[bad]).damaged(),
            "a failed rebuild is damage"
        );
    }

    /// Deleting `trust.json` doesn't forget a revocation an overlay
    /// carries: the rebuild takes the overlays' statements.
    #[test]
    fn a_rebuild_keeps_what_the_overlays_carry() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let rotation = statement(&t.recovery, 1, Role::Release, &TestKey::new(9).public(), 1);
        let overlay = OverlayMark {
            channel: Channel::Stable,
            timestamp: 1_000,
            sha256: lodestar_update::Sha256::of(b"body"),
            statements: vec![rotation],
            signer: TestKey::new(9).public(),
        };
        let rebuilt = load(dir.path(), &e, std::slice::from_ref(&overlay));
        assert_eq!(rebuilt.state().seq, 1);
        assert!(rebuilt.state().channels[&Channel::Stable].hwm_ts >= 1_000);
    }

    const T: u64 = 1_800_000_000;

    /// An envelope with a stable manifest at `ts`, signed by `key`.
    fn signed_at(key: &TestKey, ts: u64) -> Vec<u8> {
        let body = bytes(&manifest(Channel::Stable, ts, "0.5.4", b"binary"));
        envelope(&key.signed(&body), None)
    }

    /// A damaged `trust.json` still honours a revocation an installed
    /// overlay carries: the old release key's manifest is refused.
    #[test]
    fn a_damaged_file_keeps_the_overlays_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let rotation = statement(&t.recovery, 1, Role::Release, &TestKey::new(9).public(), T);
        let overlay = OverlayMark {
            channel: Channel::Stable,
            timestamp: T + 10,
            sha256: Sha256::of(b"body"),
            statements: vec![rotation],
            signer: TestKey::new(9).public(),
        };
        std::fs::write(dir.path().join(FILE), b"{ not trust").unwrap();
        let damaged = load(dir.path(), &e, std::slice::from_ref(&overlay));
        assert!(damaged.damaged());
        assert_eq!(damaged.state().seq, 1);
        assert_eq!(
            check(
                &signed_at(&t.release, T + 100),
                Channel::Stable,
                T + 200,
                &e,
                damaged.state()
            )
            .unwrap_err(),
            Error::RevokedKey
        );
    }

    /// A `trust.json` restored from a backup, with marks older than an
    /// installed overlay's, refuses a manifest older than the overlay's.
    #[test]
    fn a_stale_file_is_raised_to_the_overlays_marks() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let first = load(dir.path(), &e, &[]);
        let mut stale = first.state().clone();
        stale.channels.entry(Channel::Stable).or_default().hwm_ts = T;
        std::fs::write(dir.path().join(FILE), stale.to_bytes().unwrap()).unwrap();
        let overlay = OverlayMark {
            channel: Channel::Stable,
            timestamp: T + 500,
            sha256: Sha256::of(b"body"),
            statements: vec![],
            signer: t.release.public(),
        };
        let found = load(dir.path(), &e, std::slice::from_ref(&overlay));
        assert!(matches!(found, Loaded::Raised(_)));
        assert_eq!(found.state().channels[&Channel::Stable].hwm_ts, T + 500);
        let older = signed_at(&t.release, T + 100);
        assert_eq!(
            check(&older, Channel::Stable, T + 600, &e, found.state()).unwrap_err(),
            Error::Older
        );
        // Without the overlay, the stale mark alone lets it through.
        let alone = load(dir.path(), &e, &[]);
        assert!(check(&older, Channel::Stable, T + 600, &e, alone.state()).is_ok());
    }

    /// A found `trust.json` whose statements revoke an overlay's signer
    /// takes no mark from that overlay; the current key's overlay gives one.
    #[test]
    fn a_found_file_takes_no_mark_from_a_revoked_signer() {
        let dir = tempfile::tempdir().unwrap();
        let (t, e) = trust();
        let k9 = TestKey::new(9);
        let rotation = statement(&t.recovery, 1, Role::Release, &k9.public(), T);
        let rotated = TrustState::rebuild(&t.embedded(vec![rotation]), &[]).unwrap();
        std::fs::write(dir.path().join(FILE), rotated.to_bytes().unwrap()).unwrap();
        let by = |key: &TestKey, ts| OverlayMark {
            channel: Channel::Stable,
            timestamp: ts,
            sha256: Sha256::of(b"body"),
            statements: vec![],
            signer: key.public(),
        };
        let found = load(dir.path(), &e, &[by(&t.release, T + 900)]);
        assert!(matches!(found, Loaded::Found(_)));
        assert!(found.state().revokes(&t.release.public()));
        assert_eq!(found.state().channels[&Channel::Stable].hwm_ts, T);
        let found = load(dir.path(), &e, &[by(&k9, T + 900)]);
        assert_eq!(found.state().channels[&Channel::Stable].hwm_ts, T + 900);
    }
}
