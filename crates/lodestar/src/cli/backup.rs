//! `lodestar backup [--to PATH]`: a consistent copy of everything that
//! can't be rebuilt, safe while the server runs (architecture §11).
//!
//! The store is copied with `VACUUM INTO` on a read-only connection: one
//! read transaction, so the copy is the store as of one moment, whatever
//! the writer does meanwhile, and compacted on the way. Beside it go
//! `config.toml`, `seal.key` (without it the sealed quarantine names can't
//! be read) and `auth.json` (the admin password hash, sessions and API
//! keys). The search index isn't copied: it's rebuilt from the store.
//!
//! The update trust state (`bin/trust.json`) is left out on purpose: §12.2
//! keeps it out of every snapshot and backup, so restoring one can never
//! undo a key revocation.

use std::path::{Path, PathBuf};

use super::util::{
    Failure, Outcome, copy_new_private, create_new_private, failed, file_stamp, format_bytes,
    format_count, open_read_only, quick_check, refuse_during_update_rollback, schema_version,
    sync_dir, torrent_count, unix_now, vacuum_into,
};
use crate::config::Config;

/// The files a backup holds, beside the README. The Legal Notice (section
/// 5) names them; `tests/legal_facts.rs` checks the two agree. `secrets.key`
/// is deliberately absent.
pub const BACKUP_FILES: [&str; 4] = ["lodestar.db", "config.toml", "seal.key", "auth.json"];

/// What a backup wrote, for the summary.
#[derive(Debug)]
pub struct Report {
    pub dir: PathBuf,
    pub files: Vec<(String, u64)>,
    pub schema: i64,
    pub torrents: Option<u64>,
    /// The store holds hybrid-torrent pair records and the data folder has
    /// no `seal.key`: the copy can't be written to as it is.
    pub pairs_without_key: bool,
}

/// Backs up into a new folder `lodestar-backup-<UTC time>` under `to`
/// (default: `<data>/backups`).
pub fn run(config: &Config, config_file: Option<&Path>, to: Option<&Path>) -> Outcome {
    let report = backup(config, config_file, to, unix_now())?;
    if report.pairs_without_key {
        eprintln!(
            "warning: the store holds hybrid-torrent pair records but the data folder has no \
             seal.key, so this backup can't be written to once restored. Restore the original \
             seal.key, or run `lodestar reset-pair-records` after the restore."
        );
    }
    println!("Backup written to {}", report.dir.display());
    for (name, bytes) in &report.files {
        println!("  {name:<14} {}", format_bytes(*bytes));
    }
    let torrents = report.torrents.map_or_else(|| "no".into(), format_count);
    println!(
        "The store holds {torrents} torrents (schema v{}).",
        report.schema
    );
    println!(
        "The search index isn't included. After a restore, rebuild it with `lodestar reindex`."
    );
    println!(
        "The folder holds secrets (seal.key, auth.json): keep it private. Its README.txt has the \
         restore steps."
    );
    Ok(())
}

pub fn backup(
    config: &Config,
    config_file: Option<&Path>,
    to: Option<&Path>,
    now: i64,
) -> Outcome<Report> {
    let data = &config.data_dir;
    refuse_during_update_rollback(data)?;
    let db = config.db_path();
    // Opened before anything is created, so a missing store fails cleanly.
    let conn = open_read_only(&db)?;
    let parent = match to {
        Some(p) => p.to_path_buf(),
        None => data.join("backups"),
    };
    std::fs::create_dir_all(&parent).map_err(|e| {
        Failure::Failed(format!(
            "creating {}: {}",
            parent.display(),
            super::util::explain_denied(&e)
        ))
    })?;
    let parent = std::fs::canonicalize(&parent)
        .map_err(failed(format!("resolving {}", parent.display())))?;
    // Windows' own tools that set and read the folder's permissions take
    // the path as Windows writes it.
    #[cfg(windows)]
    let parent = without_verbatim(&parent);
    #[cfg(unix)]
    refuse_movable(&parent)?;
    let dir = parent.join(format!("lodestar-backup-{}", file_stamp(now)));
    // A new folder every time: an existing one is never written into.
    // Held until the last write and sync below.
    let held = create_private_dir(&dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => {
            Failure::Refused(format!("{} exists already", dir.display()))
        }
        _ => Failure::Failed(format!(
            "creating {}: {}",
            dir.display(),
            super::util::explain_denied(&e)
        )),
    })?;

    let mut files = Vec::new();
    let [db_name, config_name, seal_name, auth_name] = BACKUP_FILES;
    let copy = dir.join(db_name);
    vacuum_into(&conn, &copy)?;
    drop(conn);
    let check = open_read_only(&copy)?;
    quick_check(&check).map_err(|e| {
        Failure::Failed(format!("the copy {} fails its check: {e}", copy.display()))
    })?;
    let schema = schema_version(&check).map_err(failed("reading the copy's schema"))?;
    let torrents = torrent_count(&check).map_err(failed("counting the copy's torrents"))?;
    let pairs_without_key = !data.join("seal.key").is_file()
        && check
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema
                                WHERE type = 'table' AND name = 'swarm_pair_keys')",
                [],
                |r| r.get::<_, bool>(0),
            )
            .map_err(failed("reading the copy's schema"))?
        && check
            .query_row("SELECT EXISTS (SELECT 1 FROM swarm_pair_keys)", [], |r| {
                r.get::<_, bool>(0)
            })
            .map_err(failed("reading the copy's pair records"))?;
    drop(check);
    files.push((db_name.to_string(), super::util::file_len(&copy)));

    let extra = [
        (config_name, config_file.map(Path::to_path_buf)),
        (seal_name, Some(data.join(seal_name))),
        (auth_name, Some(data.join(auth_name))),
    ];
    for (name, source) in extra {
        let Some(source) = source.filter(|p| p.is_file()) else {
            continue;
        };
        let n = copy_new_private(&source, &dir.join(name))
            .map_err(failed(format!("copying {}", source.display())))?;
        files.push((name.to_string(), n));
    }
    write_readme(&dir, &files, now)?;
    sync_dir(&dir);
    sync_dir(&parent);
    drop(held);
    Ok(Report {
        dir,
        files,
        schema,
        torrents,
        pairs_without_key,
    })
}

/// `\\?\C:\…` as `C:\…` and `\\?\UNC\server\…` as `\\server\…`; any other
/// path as it is.
#[cfg_attr(not(windows), allow(dead_code))]
fn without_verbatim(p: &Path) -> PathBuf {
    let Some(s) = p.to_str() else {
        return p.to_path_buf();
    };
    match s.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(unc) => PathBuf::from(format!(r"\\{unc}")),
            None if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
            None => p.to_path_buf(),
        },
        None => p.to_path_buf(),
    }
}

/// Kept for as long as the backup writes into its folder: on Windows a
/// handle to it that doesn't share delete, so it can't be renamed away or
/// replaced meanwhile; on Unix the folder itself, opened without following
/// a link and checked ([`hold_own`]).
type Held = Option<std::fs::File>;

/// Refuses a backup into `parent` (canonical) when an account other than
/// this one and root could rename or replace the backup folder, or a
/// folder on its path, while the backup writes into it: one of them is
/// owned by another account, or its group or others can write to it
/// without the sticky bit.
#[cfg(unix)]
fn refuse_movable(parent: &Path) -> Outcome {
    use std::os::unix::fs::MetadataExt;
    let euid = rustix::process::geteuid().as_raw();
    for folder in parent.ancestors() {
        let meta = std::fs::symlink_metadata(folder)
            .map_err(failed(format!("reading {}", folder.display())))?;
        if movable(meta.uid(), meta.mode(), euid) {
            return Err(Failure::Refused(format!(
                "other accounts can change {} (owner uid {}, permissions {:o}). Choose a folder \
                 that only your account or root can change (for example the default, inside the \
                 data folder), or remove the others' write access to it.",
                folder.display(),
                meta.uid(),
                meta.mode() & 0o7777
            )));
        }
    }
    Ok(())
}

/// Whether accounts other than `euid` and root can rename what a folder
/// owned by `owner`, with mode `mode`, holds.
#[cfg(unix)]
fn movable(owner: u32, mode: u32, euid: u32) -> bool {
    let trusted = owner == euid || owner == 0;
    let open = mode & 0o022 != 0 && mode & 0o1000 == 0;
    !trusted || open
}

/// Creates the backup folder, private to this account before anything is
/// written into it: 0700 on Unix. On Windows it's created with full
/// control for its owner, `SYSTEM` and `Administrators` alone, inherited by
/// every file made in it, in one call; it's then held open, and must read
/// back as private and empty. Otherwise the backup fails, and an empty
/// folder is removed.
fn create_private_dir(dir: &Path) -> std::io::Result<Held> {
    #[cfg(unix)]
    {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;
        hold_own(dir).map(Some).inspect_err(|_| {
            // Only an empty folder goes; anything in it stays to be
            // looked at.
            let _ = std::fs::remove_dir(dir);
        })
    }
    #[cfg(windows)]
    {
        if std::fs::symlink_metadata(dir).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let made = crate::windows::acl::create_owner_only(dir).and_then(|()| {
            hold_private(dir).inspect_err(|_| {
                // Only an empty folder goes; anything in it stays to be
                // looked at.
                let _ = std::fs::remove_dir(dir);
            })
        });
        made.map(Some)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{e}. {NTFS_STEP}")))
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::create_dir(dir)?;
        Ok(None)
    }
}

/// Opens the folder just made, never through a link, and checks that it's
/// this account's, 0700 and empty.
#[cfg(unix)]
fn hold_own(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::io::Error;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let held = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)?;
    let meta = held.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(Error::other(format!(
            "the new folder isn't private to this account (mode {:o}; a default ACL on the \
             folder above can add access)",
            meta.mode() & 0o7777
        )));
    }
    if std::fs::read_dir(dir)?.next().is_some() {
        return Err(Error::other("something appeared in the new folder"));
    }
    Ok(held)
}

/// What to do when a private backup folder can't be made on Windows.
#[cfg(windows)]
const NTFS_STEP: &str = "Choose a folder on an NTFS drive with --to (not a FAT32 or exFAT \
     drive, or a share without NTFS permissions). If it is one, PowerShell may be restricted \
     on this PC: run the backup in PowerShell opened with Run as administrator";

/// Opens `dir` without sharing delete, then checks that it's a real folder
/// that reads back as private for this account and is empty.
#[cfg(windows)]
fn hold_private(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::io::{Error, ErrorKind};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // FILE_SHARE_READ | FILE_SHARE_WRITE, never FILE_SHARE_DELETE.
    const SHARE: u32 = 0x1 | 0x2;
    const REPARSE_POINT: u32 = 0x400;
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)?;
    let meta = held.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(Error::other("the new folder isn't a real folder"));
    }
    crate::windows::acl::log_folder(dir).map_err(|why| {
        Error::new(
            ErrorKind::PermissionDenied,
            format!("the new folder isn't private: {why}"),
        )
    })?;
    if std::fs::read_dir(dir)?.next().is_some() {
        return Err(Error::other("something appeared in the new folder"));
    }
    Ok(held)
}

fn write_readme(dir: &Path, files: &[(String, u64)], now: i64) -> Outcome {
    use std::io::Write;
    let path = dir.join("README.txt");
    let mut text = format!(
        "Lodestar backup, taken {} by lodestar {}.\n\n",
        super::util::format_time(now),
        env!("CARGO_PKG_VERSION")
    );
    for (name, _) in files {
        text.push_str(&format!("  {name}\n"));
    }
    text.push_str(
        "\nThe search index isn't included: it's rebuilt from lodestar.db.\n\
         The update trust state (bin/trust.json) isn't included either, so a restore can\n\
         never undo a signing-key revocation.\n\n\
         To restore:\n\
         1. Stop Lodestar.\n\
         2. In the data folder, delete lodestar.db-wal and lodestar.db-shm if they exist.\n\
         3. Copy these files into the data folder, replacing the ones there.\n\
         4. Run `lodestar reindex`. The old search index doesn't match the restored store\n\
            and would show the wrong torrents; this rebuilds it at the next start.\n\
         5. Start Lodestar.\n\
         6. In the web UI, open Settings, then Security. Select \"Sign out other sessions\",\n\
            then replace your API keys: revoke every key listed, including any you had\n\
            revoked before, then create new ones. auth.json brings back the sessions and\n\
            keys that existed when this backup was taken, revoked ones included.\n\n\
         seal.key and auth.json are secrets: keep this folder private.\n",
    );
    let mut f = create_new_private(&path).map_err(failed(format!("writing {}", path.display())))?;
    f.write_all(text.as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(failed(format!("writing {}", path.display())))
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_verbatim_path_is_written_plainly() {
        for (from, to) in [
            (r"\\?\C:\Backups", r"C:\Backups"),
            (r"\\?\UNC\nas\share\b", r"\\nas\share\b"),
            (r"C:\Backups", r"C:\Backups"),
            (r"\\?\Volume{1}\b", r"\\?\Volume{1}\b"),
            ("/var/backups", "/var/backups"),
        ] {
            assert_eq!(
                without_verbatim(Path::new(from)),
                PathBuf::from(to),
                "{from}"
            );
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn icacls(path: &Path, args: &[&str]) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let out = std::process::Command::new(Path::new(&root).join("System32").join("icacls.exe"))
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// A backup folder, and every file made in it, lets in only its owner,
    /// `SYSTEM` and `Administrators`, whatever its parent folder allows.
    #[test]
    fn a_backup_folder_grants_only_the_trusted_accounts() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("shared");
        std::fs::create_dir(&parent).unwrap();
        icacls(
            &parent,
            &["/grant", "*S-1-5-32-545:(OI)(CI)M", "*S-1-1-0:(OI)(CI)RX"],
        );
        // As the backup names it: canonical, then written plainly.
        let parent = without_verbatim(&std::fs::canonicalize(&parent).unwrap());
        let dir = parent.join("lodestar-backup-test");
        let held = create_private_dir(&dir).unwrap();
        assert!(held.is_some());
        // Held: it can't be renamed away while the backup writes.
        assert!(std::fs::rename(&dir, parent.join("moved")).is_err());
        let source = tmp.path().join("seal.key");
        std::fs::write(&source, "k").unwrap();
        copy_new_private(&source, &dir.join("seal.key")).unwrap();
        drop(create_new_private(&dir.join("README.txt")).unwrap());
        let own = crate::windows::acl::process_sid();
        for path in [dir.clone(), dir.join("seal.key"), dir.join("README.txt")] {
            let sddl = crate::windows::acl::folder_sddl(&path).unwrap();
            assert_eq!(
                crate::windows::acl::log_folder_private(&sddl, own),
                Ok(()),
                "{} {sddl}",
                path.display()
            );
            for open in [";BU)", ";WD)", ";AU)", ";S-1-5-32-545)", ";S-1-1-0)"] {
                assert!(!sddl.contains(open), "{} {sddl}", path.display());
            }
        }
        drop(held);
        // A new folder every time: an existing one is refused.
        assert_eq!(
            create_private_dir(&dir).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn config(dir: &Path) -> Config {
        let config = Config {
            data_dir: dir.to_path_buf(),
            ..Config::default()
        };
        let store =
            lodestar_store::Store::open(config.db_path(), lodestar_store::StoreConfig::default())
                .unwrap();
        drop(store);
        config
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn every_backup_file_is_owner_only() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        std::fs::write(data.path().join("seal.key"), "k").unwrap();
        let to = tempfile::tempdir().unwrap();
        let r = backup(&config, None, Some(to.path()), 1_800_000_000).unwrap();
        assert_eq!(mode(&r.dir), 0o700);
        for (name, _) in &r.files {
            assert_eq!(mode(&r.dir.join(name)), 0o600, "{name}");
        }
    }

    /// Pair records with no seal.key to read them: the backup says so.
    #[test]
    fn a_backup_of_pair_records_without_the_key_warns() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let store =
            lodestar_store::Store::open(config.db_path(), lodestar_store::StoreConfig::default())
                .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO swarm_pair_keys (k, sealed)
                 VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                [&[1u8; 20][..], &[2u8; 20][..]],
            )
            .unwrap();
        drop(store);
        let to = tempfile::tempdir().unwrap();
        let r = backup(&config, None, Some(to.path()), 1_800_000_000).unwrap();
        assert!(r.pairs_without_key);
        assert!(!data.path().join("seal.key").exists(), "never made");
        std::fs::write(data.path().join("seal.key"), [7u8; 32]).unwrap();
        let r = backup(&config, None, Some(to.path()), 1_800_000_001).unwrap();
        assert!(!r.pairs_without_key);
    }

    #[test]
    fn only_folders_no_other_account_can_change_are_trusted() {
        // Owned by this account or root, and closed to others' writes or
        // sticky: trusted.
        for (owner, mode) in [(7, 0o700), (7, 0o755), (0, 0o755), (0, 0o1777), (7, 0o1770)] {
            assert!(!movable(owner, mode, 7), "{owner} {mode:o}");
        }
        // Another account's, or open to writes without the sticky bit.
        for (owner, mode) in [(8, 0o700), (8, 0o1777), (7, 0o775), (0, 0o777), (0, 0o757)] {
            assert!(movable(owner, mode, 7), "{owner} {mode:o}");
        }
    }

    #[test]
    fn a_backup_goes_only_where_no_other_account_can_change_its_path() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let base = tempfile::tempdir().unwrap();
        let open = base.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let inner = open.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        for to in [&open, &inner] {
            match backup(&config, None, Some(to), 1_800_000_000) {
                Err(Failure::Refused(m)) => assert!(m.contains("other accounts can change"), "{m}"),
                other => panic!("expected a refusal, got {other:?}"),
            }
        }
        assert_eq!(std::fs::read_dir(&inner).unwrap().count(), 0);
        // With the sticky bit, others can't move what this account made.
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1777)).unwrap();
        backup(&config, None, Some(&inner), 1_800_000_000).unwrap();
    }
}
