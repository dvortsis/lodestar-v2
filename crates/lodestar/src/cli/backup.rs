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
use lodestar_store::snapshots::backups;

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
    /// Written outside the default folder (`--to`): Lodestar's purge and
    /// expiry never reach it.
    pub outside: bool,
}

/// Backs up into a new folder `lodestar-backup-<UTC time>` under `to`
/// (default: `<data>/backups`).
pub fn run(config: &Config, config_file: Option<&Path>, to: Option<&Path>) -> Outcome {
    let report = backup(config, config_file, to, unix_now())?;
    let _ = write_warnings(&report, &mut std::io::stderr().lock());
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

/// The warnings a backup's summary starts with, one a line.
fn write_warnings(report: &Report, out: &mut impl std::io::Write) -> std::io::Result<()> {
    if report.pairs_without_key {
        writeln!(
            out,
            "warning: the store holds hybrid-torrent pair records but the data folder has no \
             seal.key, so this backup can't be written to once restored. Restore the original \
             seal.key, or run `lodestar reset-pair-records` after the restore."
        )?;
    }
    if report.outside {
        writeln!(out, "{OUTSIDE_WARNING}")?;
    }
    Ok(())
}

/// Said when a backup is written outside the default folder.
pub const OUTSIDE_WARNING: &str = "warning: this backup is outside Lodestar's data folder, so \
     Lodestar never purges or deletes it. It keeps everything the store held when it was made, \
     including torrents and data deleted after that, and it holds seal.key and auth.json. Keep it \
     private, and delete it once you're done with it.";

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
    // The default folder, which the hourly purge keeps in step with the
    // store (`lodestar_store::snapshots::backups`).
    let default = data.join(backups::DIR);
    let parent = match to {
        Some(p) => p.to_path_buf(),
        None => default.clone(),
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
    let outside = !is_default_folder(&parent, &default);
    let name = format!("{}{}", backups::PREFIX, file_stamp(now));
    let finished = parent.join(&name);
    if std::fs::symlink_metadata(&finished).is_ok() {
        return Err(Failure::Refused(format!(
            "{} exists already",
            finished.display()
        )));
    }
    // Written under a `.partial` name, renamed once complete: the hourly
    // purge takes only finished backups, and never one a backup holds.
    let partial = format!("{name}{}", backups::PARTIAL);
    let dir = parent.join(&partial);
    // A new folder every time: an existing one is never written into.
    // Held until the rename below.
    let server = if outside { None } else { server_account(data) };
    let held =
        create_private_dir(&parent, &partial, server.as_deref()).map_err(|e| match e.kind() {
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
    // `auth.json` first: an answer to the first crawl's question that lands
    // while this runs saves its interface in the store before itself in
    // `auth.json`. So the copies can hold the interface without the answer,
    // and a restore asks again, but never the answer without the interface.
    let auth_bytes = Some(data.join(auth_name))
        .filter(|p| p.is_file())
        .map(|p| {
            copy_new_private(&p, &dir.join(auth_name))
                .map_err(failed(format!("copying {}", p.display())))
        })
        .transpose()?;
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
    ];
    for (name, source) in extra {
        let Some(source) = source.filter(|p| p.is_file()) else {
            continue;
        };
        let n = copy_new_private(&source, &dir.join(name))
            .map_err(failed(format!("copying {}", source.display())))?;
        files.push((name.to_string(), n));
    }
    files.extend(auth_bytes.map(|n| (auth_name.to_string(), n)));
    write_readme(&dir, &files, now)?;
    sync_dir(&dir);
    held.finish(&partial, &name).map_err(|e| {
        Failure::Failed(format!(
            "renaming {} to {}: {}",
            dir.display(),
            finished.display(),
            super::util::explain_denied(&e)
        ))
    })?;
    sync_dir(&parent);
    Ok(Report {
        dir: finished,
        files,
        schema,
        torrents,
        pairs_without_key,
        outside,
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

/// The account the server runs as, when it isn't this process's: on
/// Windows, the service's (`NT SERVICE\Lodestar`), for the service's own
/// data folder. Its hourly purge keeps the default folder's backups in
/// step with the store, so it must be able to open and delete them.
fn server_account(data: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        use crate::windows::{acl, service};
        let service_dir = super::Install::here().service_dir?;
        let same = |p: &Path| std::fs::canonicalize(p).ok();
        if same(data)? != same(&service_dir)? {
            return None;
        }
        acl::service_sid(service::NAME).ok()
    }
    #[cfg(not(windows))]
    {
        let _ = data;
        None
    }
}

/// Whether `parent` (canonical) is the default backup folder `default`:
/// the same folder, and a real one, not a link to somewhere else.
fn is_default_folder(parent: &Path, default: &Path) -> bool {
    if !std::fs::symlink_metadata(default).is_ok_and(|m| m.is_dir() && !is_link(&m)) {
        return false;
    }
    let Ok(default) = std::fs::canonicalize(default) else {
        return false;
    };
    #[cfg(windows)]
    let default = without_verbatim(&default);
    default == parent
}

/// A link, or on Windows any reparse point: what the hourly purge never
/// lists as the default folder.
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Kept for as long as the backup writes into its folder, until it's
/// renamed to its final name ([`Held::finish`]): the folder and the one
/// it's in, both open. On Windows the folder's handle has delete access
/// but doesn't share it, so nothing else can rename, replace or delete it
/// meanwhile, and the rename goes by that handle
/// ([`lodestar_winfs::rename`]). On Unix the folder is opened without
/// following a link, checked ([`hold_own`]) and locked (`flock`), and
/// renamed within the open parent (`renameat`).
#[derive(Debug)]
struct Held {
    #[cfg(unix)]
    _dir: std::fs::File,
    #[cfg(windows)]
    dir: lodestar_winfs::Deletable,
    #[cfg(any(unix, windows))]
    parent: std::fs::File,
    #[cfg(not(any(unix, windows)))]
    parent: PathBuf,
}

impl Held {
    /// Renames the folder `from` to `to`, inside the folder it's in, never
    /// over an existing entry; then lets it go.
    #[cfg(unix)]
    fn finish(self, from: &str, to: &str) -> std::io::Result<()> {
        use rustix::io::Errno;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        match rustix::fs::renameat_with(
            &self.parent,
            from,
            &self.parent,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok(()),
            // Filesystems without the flag: checked by name below.
            Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {}
            Err(e) => return Err(e.into()),
        }
        match rustix::fs::statat(&self.parent, to, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(std::io::ErrorKind::AlreadyExists.into()),
            Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
        }
        rustix::fs::renameat(&self.parent, from, &self.parent, to).map_err(Into::into)
    }

    #[cfg(windows)]
    fn finish(self, _from: &str, to: &str) -> std::io::Result<()> {
        let how = lodestar_winfs::Beneath::dir();
        match lodestar_winfs::open(&self.parent, to, &how) {
            Ok(_) => return Err(std::io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // A scanner can hold a file just written for a moment, which
        // refuses the rename: tried again, held throughout, for a few seconds.
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut wait = std::time::Duration::from_millis(50);
        loop {
            match lodestar_winfs::rename(&self.dir, &self.parent, to) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) && std::time::Instant::now() + wait < deadline =>
                {
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(std::time::Duration::from_secs(1));
                }
                r => return r,
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn finish(self, from: &str, to: &str) -> std::io::Result<()> {
        std::fs::rename(self.parent.join(from), self.parent.join(to))
    }
}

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
/// control for its owner, `SYSTEM`, `Administrators` and `server` (the
/// account the server runs as, for a backup in the default folder, which
/// the server keeps in step with the store) alone, inherited by every file
/// made in it, in one call; it's then held open, and must read back as
/// private and empty. Otherwise the backup fails, and an empty folder is
/// removed.
fn create_private_dir(parent: &Path, name: &str, server: Option<&str>) -> std::io::Result<Held> {
    let dir = parent.join(name);
    #[cfg(unix)]
    {
        let _ = server;
        let make = || {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&dir)?;
            hold_own(parent, &dir).inspect_err(|_| {
                // Only an empty folder goes; anything in it stays to be
                // looked at.
                let _ = std::fs::remove_dir(&dir);
            })
        };
        // The server's hourly pass may take a `.partial` folder in the
        // moment before it's locked, as one a backup left: made once more.
        match make() {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::WouldBlock
                ) =>
            {
                make()
            }
            r => r,
        }
    }
    #[cfg(windows)]
    {
        if std::fs::symlink_metadata(&dir).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let made = crate::windows::acl::create_backup_folder(&dir, server).and_then(|()| {
            hold_private(parent, name, server).inspect_err(|_| {
                // Only an empty folder goes; anything in it stays to be
                // looked at.
                let _ = std::fs::remove_dir(&dir);
            })
        });
        made.map_err(|e| std::io::Error::new(e.kind(), format!("{e}. {NTFS_STEP}")))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (name, server);
        std::fs::create_dir(&dir)?;
        Ok(Held {
            parent: parent.to_path_buf(),
        })
    }
}

/// Opens a folder, never through a link.
#[cfg(unix)]
fn open_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)
}

/// Opens the folder just made, never through a link, locks it and checks
/// that it's this account's, 0700, empty, and the one its name
/// gives.
#[cfg(unix)]
fn hold_own(parent: &Path, dir: &Path) -> std::io::Result<Held> {
    use std::io::Error;
    use std::os::unix::fs::MetadataExt;
    let parent = open_dir(parent)?;
    let held = open_dir(dir)?;
    match held.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(Error::new(
                std::io::ErrorKind::WouldBlock,
                "another process holds the new folder",
            ));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let meta = held.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(Error::other(format!(
            "the new folder isn't private to this account (mode {:o}; a default ACL on the \
             folder above can add access)",
            meta.mode() & 0o7777
        )));
    }
    let named = std::fs::symlink_metadata(dir)?;
    if (named.dev(), named.ino()) != (meta.dev(), meta.ino()) {
        return Err(Error::new(
            std::io::ErrorKind::NotFound,
            "the new folder was replaced",
        ));
    }
    if std::fs::read_dir(dir)?.next().is_some() {
        return Err(Error::other("something appeared in the new folder"));
    }
    Ok(Held { _dir: held, parent })
}

/// What to do when a private backup folder can't be made on Windows.
#[cfg(windows)]
const NTFS_STEP: &str = "Choose a folder on an NTFS drive with --to (not a FAT32 or exFAT \
     drive, or a share without NTFS permissions). If it is one, PowerShell may be restricted \
     on this PC: run the backup in PowerShell opened with Run as administrator";

/// Opens the folder `name` in `parent` by the parent's handle, with delete
/// access but without sharing it ([`lodestar_winfs::open_deletable`]),
/// then checks that it's a real folder that reads back as private for this
/// account and is empty.
#[cfg(windows)]
fn hold_private(parent: &Path, name: &str, server: Option<&str>) -> std::io::Result<Held> {
    use std::io::{Error, ErrorKind};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const REPARSE_POINT: u32 = 0x400;
    let dir = parent.join(name);
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(parent)?;
    let meta = parent.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(Error::other(
            "the backup folder's parent isn't a real folder",
        ));
    }
    // Reading and writing are shared, delete never: nothing else can
    // rename, replace or delete it while it's held.
    let how = lodestar_winfs::Beneath {
        share_write: true,
        ..lodestar_winfs::Beneath::dir()
    };
    let held = lodestar_winfs::open_deletable(&parent, name, &how)?;
    let meta = held.file().metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(Error::other("the new folder isn't a real folder"));
    }
    crate::windows::acl::backup_folder(&dir, server).map_err(|why| {
        Error::new(
            ErrorKind::PermissionDenied,
            format!("the new folder isn't private: {why}"),
        )
    })?;
    if std::fs::read_dir(&dir)?.next().is_some() {
        return Err(Error::other("something appeared in the new folder"));
    }
    Ok(Held { dir: held, parent })
}

fn write_readme(dir: &Path, files: &[(String, u64)], now: i64) -> Outcome {
    use std::io::Write;
    let path = dir.join("README.txt");
    let mut text = format!(
        "Lodestar backup, taken {} by lodestar {}.\n\n",
        super::util::format_time(now),
        env!("LODESTAR_BUILD_VERSION")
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

    /// The hourly purge deletes a backup folder by the names it knows:
    /// every file a backup writes is one of them, the copy of the store
    /// first.
    /// A default-folder backup also lets in the account the server runs
    /// as; a `--to` one only its owner, `SYSTEM` and `Administrators`.
    #[test]
    fn a_default_folder_backup_lets_the_server_in() {
        use crate::windows::acl::{OWNER_ONLY_SDDL, backup_folder_private, backup_sddl};
        const SERVER: &str = "S-1-5-80-1111-2222-3333-4444-5555";
        const OTHER: &str = "S-1-5-21-1-2-3-1001";
        assert_eq!(backup_sddl(None), OWNER_ONLY_SDDL);
        let dacl = backup_sddl(Some(SERVER));
        assert_eq!(dacl, format!("{OWNER_ONLY_SDDL}(A;OICI;FA;;;{SERVER})"));
        let sddl = |dacl: &str| format!("O:BAG:SY{dacl}");
        assert_eq!(
            backup_folder_private(&sddl(&dacl), Some(OTHER), Some(SERVER)),
            Ok(())
        );
        assert!(backup_folder_private(&sddl(&dacl), Some(OTHER), None).is_err());
        let foreign = format!("{OWNER_ONLY_SDDL}(A;OICI;FA;;;S-1-5-21-9-9-9-1002)");
        assert!(backup_folder_private(&sddl(&foreign), Some(OTHER), Some(SERVER)).is_err());
    }

    #[test]
    fn every_backup_file_is_one_the_purge_knows() {
        assert_eq!(BACKUP_FILES[0], backups::DB);
        for name in BACKUP_FILES.iter().chain(&["README.txt"]) {
            assert!(backups::FILES.contains(name), "{name}");
        }
    }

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

    /// A default-folder backup's folder, and every file made in it, also
    /// lets in the server's account, so its hourly purge can open and
    /// delete it.
    #[test]
    fn a_default_folder_backup_grants_the_servers_account() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = without_verbatim(&std::fs::canonicalize(tmp.path()).unwrap());
        let server = crate::windows::acl::service_sid("EventLog").unwrap();
        let held = create_private_dir(&parent, "lodestar-backup-server", Some(&server)).unwrap();
        let dir = parent.join("lodestar-backup-server");
        let source = tmp.path().join("seal.key");
        std::fs::write(&source, "k").unwrap();
        copy_new_private(&source, &dir.join("seal.key")).unwrap();
        for path in [dir.clone(), dir.join("seal.key")] {
            let sddl = crate::windows::acl::folder_sddl(&path).unwrap();
            assert!(
                sddl.contains(&format!(";;;{server})")),
                "{} {sddl}",
                path.display()
            );
            assert_eq!(
                crate::windows::acl::backup_folder_private(
                    &sddl,
                    crate::windows::acl::process_sid(),
                    Some(&server)
                ),
                Ok(()),
                "{} {sddl}",
                path.display()
            );
        }
        drop(held);
    }

    /// A backup folder written with `--to`, and every file made in it, lets
    /// in only its owner, `SYSTEM` and `Administrators`, whatever its parent
    /// folder allows.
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
        let held = create_private_dir(&parent, "lodestar-backup-test", None).unwrap();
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
        // Renamed by its own handle, while held.
        held.finish("lodestar-backup-test", "lodestar-backup-done")
            .unwrap();
        assert!(!dir.exists() && parent.join("lodestar-backup-done").is_dir());
        std::fs::create_dir(&dir).unwrap();
        // A new folder every time: an existing one is refused.
        assert_eq!(
            create_private_dir(&parent, "lodestar-backup-test", None)
                .unwrap_err()
                .kind(),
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

    /// A backup holds nothing an earlier build saved of whom a companion's
    /// login is asked of, so restoring one brings none of it back.
    #[test]
    fn a_backup_holds_no_companions_login_choice() {
        use lodestar_companions::login_ask::{LOGIN_FILE, saved};
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let home = data.path().join("companions").join("prowlarr");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(LOGIN_FILE), r#"{"format":1,"ask":"not_local"}"#).unwrap();
        assert!(saved(&home));
        let to = tempfile::tempdir().unwrap();
        let r = backup(&config, None, Some(to.path()), 1_800_000_000).unwrap();
        for entry in std::fs::read_dir(&r.dir).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file(), "{entry:?}");
            assert_ne!(entry.file_name(), LOGIN_FILE);
            let bytes = std::fs::read(entry.path()).unwrap();
            assert!(!bytes.windows(9).any(|w| w == b"not_local"), "{entry:?}");
        }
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

    const STAMPED: &str = "lodestar-backup-20270115-080000";

    #[test]
    fn a_default_backup_is_written_whole_under_its_final_name() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let r = backup(&config, None, None, 1_800_000_000).unwrap();
        let folder = std::fs::canonicalize(data.path().join(backups::DIR)).unwrap();
        assert_eq!(r.dir, folder.join(STAMPED));
        assert!(!r.outside);
        let names: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [STAMPED], "nothing left under a .partial name");
        let listed = backups::list(&config.db_path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].path,
            data.path()
                .join(backups::DIR)
                .join(STAMPED)
                .join(backups::DB)
        );
        // A second in the same second is refused, never written into it.
        match backup(&config, None, None, 1_800_000_000) {
            Err(Failure::Refused(m)) => assert!(m.contains("exists already"), "{m}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_backup_outside_the_default_folder_says_so() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let to = tempfile::tempdir().unwrap();
        let r = backup(&config, None, Some(to.path()), 1_800_000_000).unwrap();
        assert!(r.outside);
        let mut said = Vec::new();
        write_warnings(&r, &mut said).unwrap();
        assert_eq!(
            String::from_utf8(said).unwrap(),
            "warning: this backup is outside Lodestar's data folder, so Lodestar never purges or \
             deletes it. It keeps everything the store held when it was made, including torrents \
             and data deleted after that, and it holds seal.key and auth.json. Keep it private, \
             and delete it once you're done with it.\n"
        );
        // The default folder, however it's spelled, is the default.
        let spelled = data.path().join(".").join(backups::DIR);
        std::fs::create_dir(&spelled).unwrap();
        let r = backup(&config, None, Some(&spelled), 1_800_000_000).unwrap();
        assert!(!r.outside);
        let mut said = Vec::new();
        write_warnings(&r, &mut said).unwrap();
        assert!(said.is_empty());
    }

    #[test]
    fn a_link_to_the_default_folder_is_the_default() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        std::fs::create_dir(data.path().join(backups::DIR)).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = elsewhere.path().join("to-backups");
        std::os::unix::fs::symlink(data.path().join(backups::DIR), &link).unwrap();
        let r = backup(&config, None, Some(&link), 1_800_000_000).unwrap();
        assert!(!r.outside);
        assert_eq!(backups::list(&config.db_path()).unwrap().len(), 1);
    }

    #[test]
    fn a_linked_default_folder_is_outside() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data.path().join(backups::DIR)).unwrap();
        let r = backup(&config, None, None, 1_800_000_000).unwrap();
        assert!(r.outside);
        assert!(backups::list(&config.db_path()).unwrap().is_empty());
    }

    #[test]
    fn the_purge_never_touches_a_backup_while_it_is_written() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let parent = data.path().join(backups::DIR);
        std::fs::create_dir(&parent).unwrap();
        let partial = format!("{STAMPED}{}", backups::PARTIAL);
        let held = create_private_dir(&parent, &partial, None).unwrap();
        std::fs::write(parent.join(&partial).join("seal.key"), "k").unwrap();
        let mut store =
            lodestar_store::Store::open(config.db_path(), lodestar_store::StoreConfig::default())
                .unwrap();
        store.purge_snapshots(1_800_000_000, 0);
        assert!(parent.join(&partial).join("seal.key").exists());
        held.finish(&partial, STAMPED).unwrap();
        assert!(!parent.join(&partial).exists());
        assert!(parent.join(STAMPED).join("seal.key").exists());
    }

    #[test]
    fn a_backup_left_part_way_is_deleted_by_the_purge() {
        let data = tempfile::tempdir().unwrap();
        let config = config(data.path());
        let parent = data.path().join(backups::DIR);
        std::fs::create_dir(&parent).unwrap();
        let partial = format!("{STAMPED}{}", backups::PARTIAL);
        let held = create_private_dir(&parent, &partial, None).unwrap();
        std::fs::write(parent.join(&partial).join("seal.key"), "k").unwrap();
        drop(held);
        let mut store =
            lodestar_store::Store::open(config.db_path(), lodestar_store::StoreConfig::default())
                .unwrap();
        store.purge_snapshots(1_800_000_000, 0);
        assert!(!parent.join(&partial).exists());
    }

    #[test]
    fn a_finished_backup_never_replaces_a_folder() {
        let parent = tempfile::tempdir().unwrap();
        let held = create_private_dir(parent.path(), "a.partial", None).unwrap();
        std::fs::create_dir(parent.path().join("a")).unwrap();
        let e = held.finish("a.partial", "a").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(parent.path().join("a.partial").is_dir());
    }
}
