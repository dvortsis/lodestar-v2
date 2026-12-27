//! Verifying an overlay before each start (§12.2): its manifest and
//! signature, then the binary's SHA-256 and size, from the built-in
//! recovery key alone (`lodestar_update::overlay`). No expiry check, so an
//! installed version keeps starting offline after it migrated the store.
//!
//! On Linux the binary is copied into a sealed memfd (no writes, no
//! growing or shrinking, no further seals), the copy is what's hashed, and
//! the copy is what runs (`/proc/self/fd/<n>`): no write to `<data>/bin`
//! between the check and the start can change what starts. Where a memfd
//! isn't available (an old kernel, a seccomp policy) the descriptor opened
//! with `O_NOFOLLOW` is hashed and run instead, which a writer holding the
//! same file open could still change; the supervisor says so. Elsewhere
//! the path runs. Either residual needs write access to `<data>`, which is
//! control of the install already (see the decisions file).
//!
//! A definitive failure (missing, tampered, not a regular file) is a
//! [`Refusal::Bad`]; an I/O error that may pass is [`Refusal::Unavailable`]
//! and leaves the overlay in place. A manifest whose signature verifies
//! but whose format is newer than this build reads is [`Refusal::Newer`]:
//! the overlay is fine, this build is too old to run it, and it stays.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use lodestar_update::semver::Version;
use lodestar_update::{Overlay, Sha256, SignedStatement};
use sha2::Digest as _;

use super::layout::{self, Bin};

pub const BINARY: &str = "lodestar";
pub const MANIFEST: &str = "manifest.json";
pub const SIGNATURE: &str = "manifest.json.minisig";

/// A verified overlay, ready to run.
#[derive(Debug)]
pub struct Verified {
    pub overlay: Overlay,
    /// Holds the verified binary (the sealed copy) open until the child
    /// has started.
    pub file: File,
    /// What to run: the descriptor on Linux, else the path.
    pub program: PathBuf,
    /// Why no sealed copy was made, when it wasn't (Linux only).
    pub unsealed: Option<String>,
}

/// Why an overlay can't run.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Its key is revoked by this build's own statements.
    Revoked,
    /// Definitive: missing, tampered, the wrong kind of file.
    Bad(String),
    /// An I/O error that may pass: the overlay stays for the next start.
    Unavailable(String),
    /// A manifest whose signature verifies, in a format newer than this
    /// build reads: it needs a newer build, and it stays.
    Newer,
}

/// A definitive refusal for what can't change by itself, else a
/// transient one.
fn io_refusal(what: &str, e: &std::io::Error) -> Refusal {
    use std::io::ErrorKind::*;
    let definitive = matches!(e.kind(), NotFound | InvalidData | InvalidInput)
        || e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error());
    let why = format!("{what}: {e}");
    if definitive {
        Refusal::Bad(why)
    } else {
        Refusal::Unavailable(why)
    }
}

/// Verifies `<bin>/<version>/` for this build's target.
pub fn verify(bin: &Bin, version: &Version) -> Result<Verified, Refusal> {
    let dir = bin.overlay(version);
    let bad = |what: &str, e: &dyn std::fmt::Display| Refusal::Bad(format!("{what}: {e}"));
    if super::testing::fault_set("overlay:io") {
        return Err(Refusal::Unavailable("test fault".into()));
    }
    let manifest = read_capped(
        &dir.join(MANIFEST),
        lodestar_update::doc::MAX_MANIFEST as u64,
    )
    .map_err(|e| io_refusal("reading its manifest", &e))?;
    let minisig = read_capped(&dir.join(SIGNATURE), 1024)
        .map_err(|e| io_refusal("reading its signature", &e))?;
    let minisig = String::from_utf8(minisig).map_err(|e| bad("its signature", &e))?;
    let path = dir.join(BINARY);
    let src = layout::open_nofollow(&path).map_err(|e| io_refusal("opening its binary", &e))?;
    if !is_executable(&src) {
        return Err(Refusal::Bad("its binary isn't executable".into()));
    }
    let (mut file, unsealed) = sealed_copy(src)?;
    let (sha256, len) = hash(&mut file).map_err(|e| io_refusal("reading its binary", &e))?;
    if len > max_binary() {
        return Err(Refusal::Bad("its binary is too large".into()));
    }
    let target = super::testing::target()
        .or_else(|| lodestar_update::Target::from_triple(env!("LODESTAR_BUILD_TARGET")))
        // This build's problems, not the overlay's: it's kept.
        .ok_or_else(|| {
            Refusal::Unavailable(format!(
                "this build's target ({}) isn't shipped",
                env!("LODESTAR_BUILD_TARGET")
            ))
        })?;
    let embedded =
        super::trust_root().map_err(|e| Refusal::Unavailable(format!("the built-in keys: {e}")))?;
    let overlay =
        lodestar_update::overlay(&manifest, &minisig, sha256, len, version, target, &embedded)
            .map_err(|e| match e {
                lodestar_update::Error::RevokedKey => Refusal::Revoked,
                // Raised only once the manifest's signature has verified,
                // so an unsigned file can't claim it.
                lodestar_update::Error::NewerFormat => Refusal::Newer,
                e => bad("verification", &e),
            })?;
    let program = program(&file, path);
    Ok(Verified {
        overlay,
        file,
        program,
        unsealed,
    })
}

/// The key statements in the manifest of the overlay `version`, unchecked:
/// [`Loaded::raised_by`](super::trust_file::Loaded::raised_by) takes only
/// what the recovery key signed. None when the manifest can't be read.
pub fn carried(bin: &Bin, version: &Version) -> Vec<SignedStatement> {
    let path = bin.overlay(version).join(MANIFEST);
    read_capped(&path, lodestar_update::doc::MAX_MANIFEST as u64)
        .map(|m| lodestar_update::doc::carried_statements(&m))
        .unwrap_or_default()
}

/// Whether `overlay`'s signer is revoked: by a statement after this
/// build's embedded ones (its own), or by the trust state as
/// [`trust_file::load`](super::trust_file::load) reads it (raised to
/// the embedded and overlay statements). Reading it never writes it.
pub fn signer_revoked(bin: &Bin, overlay: &Overlay) -> bool {
    match super::trust_root() {
        Ok(embedded) => signer_revoked_with(bin, overlay, &embedded),
        Err(_) => overlay.revoked_later,
    }
}

/// [`signer_revoked`] from `embedded`.
pub fn signer_revoked_with(
    bin: &Bin,
    overlay: &Overlay,
    embedded: &lodestar_update::Embedded,
) -> bool {
    if overlay.revoked_later {
        return true;
    }
    let loaded = super::trust_file::load(bin.dir(), embedded, std::slice::from_ref(&overlay.mark));
    let state = loaded.state();
    match state.chain(embedded) {
        Ok(chain) => state.revokes_in(&chain, &overlay.signer),
        // A state whose chain can't be rebuilt (`load` returns one that
        // can): its list alone, which can only refuse more.
        Err(_) => state.revokes(&overlay.signer),
    }
}

/// Whether the store at `db` is at a schema an image opening up to
/// `image_schema` opens: no store, or one whose schema reads at or below
/// it. Unknown (`None`) or unreadable is `false`.
pub fn store_fits(db: &Path, image_schema: Option<i64>) -> bool {
    let Some(image) = image_schema else {
        return false;
    };
    match super::journal::store_schema(db) {
        Ok(None) => true,
        Ok(Some(schema)) => schema <= image,
        Err(_) => false,
    }
}

/// The version updates are compared from ([`super::policy::baseline`]):
/// `running`, unless it's an overlay whose signer is revoked and the store
/// fits the image (opening up to `image_schema`); then the image.
pub fn compared_from(
    db: &Path,
    running: &Version,
    image: &Version,
    revoked: bool,
    image_schema: Option<i64>,
) -> Version {
    let revoked = revoked && running != image;
    super::policy::baseline(
        running,
        revoked,
        image,
        revoked && store_fits(db, image_schema),
    )
}

/// The largest binary read: anything past a release artifact's limit is
/// refused before it's hashed or copied (smaller under the debug-only
/// `max_binary` override).
fn max_binary() -> u64 {
    super::testing::max_binary().unwrap_or(lodestar_update::doc::MAX_ARTIFACT_SIZE)
}

/// The binary copied into a sealed memfd, rewound; or, where that isn't
/// available, the file itself and why.
#[cfg(target_os = "linux")]
fn sealed_copy(src: File) -> Result<(File, Option<String>), Refusal> {
    use rustix::fs::{MemfdFlags, SealFlags};
    use std::io::{Seek, SeekFrom};
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    // MFD_EXEC (Linux 6.3+) keeps it executable under `vm.memfd_noexec`;
    // older kernels refuse the flag.
    let fd = match rustix::fs::memfd_create("lodestar", flags | MemfdFlags::EXEC) {
        Err(rustix::io::Errno::INVAL) => rustix::fs::memfd_create("lodestar", flags),
        other => other,
    };
    let fd = match fd {
        Ok(fd) => fd,
        Err(e) => return Ok((src, Some(format!("no memfd: {e}")))),
    };
    let mut copy = File::from(fd);
    let copied = std::io::copy(&mut src.take(max_binary() + 1), &mut copy)
        .map_err(|e| io_refusal("copying its binary", &e))?;
    if copied > max_binary() {
        return Err(Refusal::Bad("its binary is too large".into()));
    }
    let seals = SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE;
    rustix::fs::fcntl_add_seals(&copy, seals)
        .map_err(|e| Refusal::Unavailable(format!("sealing its copy: {e}")))?;
    copy.seek(SeekFrom::Start(0))
        .map_err(|e| io_refusal("rewinding its copy", &e))?;
    Ok((copy, None))
}

#[cfg(not(target_os = "linux"))]
fn sealed_copy(src: File) -> Result<(File, Option<String>), Refusal> {
    Ok((src, None))
}

fn read_capped(path: &std::path::Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let f = layout::open_nofollow(path)?;
    let mut out = Vec::new();
    f.take(cap + 1).read_to_end(&mut out)?;
    if out.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "too large",
        ));
    }
    Ok(out)
}

/// The SHA-256 and length of at most [`max_binary`] + 1 bytes (so the
/// size check refuses a larger file).
fn hash(file: &mut File) -> std::io::Result<(Sha256, u64)> {
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut len = 0u64;
    let mut capped = file.take(max_binary() + 1);
    loop {
        let n = capped.read(&mut buf)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        h.update(&buf[..n]);
    }
    Ok((Sha256(h.finalize().into()), len))
}

/// The SHA-256 of the file this process runs from: the one it was started
/// with, whatever is at its path now. `None` when it can't be read.
pub fn running_sha256() -> Option<Sha256> {
    exe_sha256("self")
}

/// [`running_sha256`] of the process `pid` (`self` for this one).
pub(super) fn exe_sha256(pid: &str) -> Option<Sha256> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let exe = format!("/proc/{pid}/exe");
    let mut exe = layout::options().read(true).open(exe).ok()?;
    let (sha256, len) = hash(&mut exe).ok()?;
    (len <= max_binary()).then_some(sha256)
}

fn is_executable(file: &File) -> bool {
    use std::os::unix::fs::PermissionsExt;
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0)
}

#[cfg(target_os = "linux")]
fn program(file: &File, _path: PathBuf) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Elsewhere the path is run (see the module's residuals).
#[cfg(not(target_os = "linux"))]
fn program(_file: &File, path: PathBuf) -> PathBuf {
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    use lodestar_update::testing::{TestKey, TestTrust, statement};
    use lodestar_update::trust::OverlayMark;
    use lodestar_update::{Channel, Role, TrustState};

    fn overlay_by(key: &TestKey, version: &str) -> Overlay {
        Overlay {
            version: Version::parse(version).unwrap(),
            channel: Channel::Stable,
            signer: key.public(),
            revoked_later: false,
            withdrawn: false,
            migrates: false,
            mark: OverlayMark {
                channel: Channel::Stable,
                timestamp: 1,
                sha256: Sha256::of(b"manifest"),
                statements: vec![],
                signer: key.public(),
            },
        }
    }

    /// Where a rotation of the release key is known from.
    #[derive(Debug, Clone, Copy)]
    enum Source {
        /// This build's embedded statements.
        Embedded,
        /// The overlay's own manifest statements.
        Own,
        /// `trust.json`.
        TrustFile,
    }

    /// Whichever source carries a rotation away from the key that signed
    /// the running overlay, that signer counts as revoked, and the key it
    /// rotated to doesn't. A stored list naming the current key revokes
    /// nothing, and reading the trust state never writes it.
    #[test]
    fn a_rotated_signer_is_revoked_whichever_source_carries_it() {
        let t = TestTrust::default();
        let k5 = TestKey::new(5);
        let rot = statement(&t.recovery, 1, Role::Release, &k5.public(), 1);
        for source in [Source::Embedded, Source::Own, Source::TrustFile] {
            let dir = tempfile::tempdir().unwrap();
            let bin = Bin::open(dir.path()).unwrap();
            let file = bin.dir().join(super::super::trust_file::FILE);
            let emb = match source {
                Source::Embedded => t.embedded(vec![rot.clone()]),
                _ => t.embedded(vec![]),
            };
            let mut old = overlay_by(&t.release, "0.9.0");
            let mut new = overlay_by(&k5, "0.9.1");
            match source {
                Source::Own => {
                    old.mark.statements = vec![rot.clone()];
                    new.mark.statements = vec![rot.clone()];
                }
                Source::TrustFile => {
                    let state = TrustState::rebuild(&t.embedded(vec![rot.clone()]), &[]).unwrap();
                    std::fs::write(&file, state.to_bytes().unwrap()).unwrap();
                }
                Source::Embedded => {}
            }
            let before = std::fs::read(&file).ok();
            assert!(signer_revoked_with(&bin, &old, &emb), "{source:?}");
            assert!(!signer_revoked_with(&bin, &new, &emb), "{source:?}");
            assert_eq!(std::fs::read(&file).ok(), before, "{source:?}");
        }

        // The overlay's own later revocation counts as well.
        let dir = tempfile::tempdir().unwrap();
        let bin = Bin::open(dir.path()).unwrap();
        let emb = t.embedded(vec![]);
        let later = Overlay {
            revoked_later: true,
            ..overlay_by(&k5, "0.9.1")
        };
        assert!(signer_revoked_with(&bin, &later, &emb));

        // A stored list naming the current key revokes nothing.
        let listed = TrustState {
            revoked: vec![t.release.public().to_base64()],
            ..TrustState::default()
        };
        std::fs::write(
            bin.dir().join(super::super::trust_file::FILE),
            listed.to_bytes().unwrap(),
        )
        .unwrap();
        assert!(!signer_revoked_with(
            &bin,
            &overlay_by(&t.release, "0.9.0"),
            &emb
        ));
    }

    /// Updates are compared from the running version unless its signer is
    /// revoked and the store is at a schema the image opens; a store
    /// newer than that, one that can't be read, or an image that doesn't
    /// say what it opens keeps the running version.
    #[test]
    fn a_revoked_overlay_is_compared_from_the_image_only_when_the_store_fits() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let v = |s: &str| Version::parse(s).unwrap();
        let (running, image) = (v("0.9.0"), v("0.5.0"));
        // No store yet: it fits.
        assert_eq!(compared_from(&db, &running, &image, true, Some(1)), image);
        drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
        let latest = lodestar_store::latest_schema_version();
        assert_eq!(
            compared_from(&db, &running, &image, false, Some(latest)),
            running
        );
        assert_eq!(
            compared_from(&db, &running, &image, true, Some(latest)),
            image
        );
        assert_eq!(
            compared_from(&db, &running, &image, true, Some(latest - 1)),
            running
        );
        assert_eq!(compared_from(&db, &running, &image, true, None), running);
        assert_eq!(
            compared_from(&db, &image, &image, true, Some(latest)),
            image
        );
        std::fs::write(&db, b"not a store").unwrap();
        assert_eq!(
            compared_from(&db, &running, &image, true, Some(latest)),
            running
        );
    }

    /// What can't change by itself sets the overlay aside; what may pass
    /// keeps it.
    #[test]
    fn only_definitive_errors_are_bad() {
        let bad = |e: Error| matches!(io_refusal("x", &e), Refusal::Bad(_));
        assert!(bad(Error::from(ErrorKind::NotFound)));
        assert!(bad(Error::new(ErrorKind::InvalidData, "too large")));
        assert!(bad(Error::from_raw_os_error(
            rustix::io::Errno::LOOP.raw_os_error()
        )));
        for transient in [
            Error::from(ErrorKind::PermissionDenied),
            Error::from_raw_os_error(rustix::io::Errno::IO.raw_os_error()),
            Error::from_raw_os_error(rustix::io::Errno::MFILE.raw_os_error()),
        ] {
            assert!(!bad(transient));
        }
    }
}
