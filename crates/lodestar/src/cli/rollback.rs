//! `lodestar rollback [SNAPSHOT] [--yes]`: lists the snapshots taken
//! before each schema migration (`lodestar.pre-v<N>.db`, architecture
//! §12) and restores one, while the server is stopped.
//!
//! The order keeps every step undoable:
//! 1. refuse while B-update's journal (`bin/rollback.json`) exists, since
//!    the supervisor's own rollback is then in progress (§12.2);
//! 2. lock the store, refusing if any process has it open;
//! 3. check the snapshot, then confirm (unless `--yes`);
//! 4. copy the current store to `lodestar.before-rollback-<time>.db`;
//! 5. move the search index aside (`index.before-rollback-<time>`): its
//!    documents and watermarks follow the current store, and ids reused
//!    after the restore would show other torrents' data. Opening the
//!    index at the next start deletes that folder;
//! 6. copy the snapshot beside the store, apply the store's deletion
//!    journal and holds to the copy (BB-1: a rollback never brings back a
//!    deleted torrent), carry those holds into it (so it goes on refusing
//!    what they hold), and rename it into place.
//!
//! The snapshot itself is kept, so the same restore can be done again. A
//! crash before the rename leaves the store as it was; the staged copy it
//! leaves is deleted by the next rollback or purge tick.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use super::lock::StoreLock;
use super::util::{
    Failure, Outcome, failed, file_len, file_stamp, format_bytes, format_count, format_time,
    modified_secs, open_read_only, quick_check, refuse_during_update_rollback, remove_if_present,
    schema_version, sync_dir, sync_file, torrent_count, unix_now, vacuum_into,
};
use crate::config::Config;
use lodestar_store::rusqlite::OptionalExtension;
use lodestar_store::rusqlite::types::Value;
use lodestar_store::snapshots::{self, RETAIN_DAYS};

/// One snapshot of the store: a `<stem>.pre-v<N>[.<k>].db` file, or the
/// `<stem>.before-rollback-<time>.db` copy an earlier rollback kept
/// (`lodestar_store::snapshots`, which also purges and expires them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    pub name: String,
    /// Taken before migrating to this version, so it holds `version - 1`;
    /// `None` for a copy a rollback kept.
    pub version: Option<i64>,
    /// The `k` of a repeat snapshot of the same migration (0 for the first).
    pub repeat: u32,
    pub bytes: u64,
    pub modified: Option<i64>,
}

/// The snapshots of the store at `db`: pre-migration ones oldest
/// migration first, then the copies rollbacks kept, oldest first.
pub fn snapshots(db: &Path) -> Outcome<Vec<Snapshot>> {
    let all = snapshots::list(db).map_err(failed(format!(
        "listing the snapshots beside {}",
        db.display()
    )))?;
    Ok(all
        .into_iter()
        .map(|s| {
            let (version, repeat) = match s.kind {
                snapshots::Kind::PreMigration { version, repeat } => (Some(version), repeat),
                snapshots::Kind::BeforeRollback | snapshots::Kind::Backup => (None, 0),
            };
            Snapshot {
                bytes: file_len(&s.path),
                modified: modified_secs(&s.path),
                path: s.path,
                name: s.name,
                version,
                repeat,
            }
        })
        .collect())
}

/// Which snapshot `wanted` names: its file name, or `v<N>` when exactly
/// one snapshot was taken before migration N. Never a path, so a restore
/// can only come from the store's own folder.
fn pick<'a>(all: &'a [Snapshot], wanted: &str) -> Outcome<&'a Snapshot> {
    if let Some(s) = all.iter().find(|s| s.name == wanted) {
        return Ok(s);
    }
    let by_version: Vec<_> = wanted
        .strip_prefix('v')
        .and_then(|n| n.parse::<i64>().ok())
        .map(|n| all.iter().filter(|s| s.version == Some(n)).collect())
        .unwrap_or_default();
    match by_version.as_slice() {
        [one] => Ok(one),
        [] => Err(Failure::Failed(format!(
            "no snapshot {wanted:?}; run `lodestar rollback` to list them"
        ))),
        _ => Err(Failure::Failed(format!(
            "more than one snapshot for {wanted}; name the file instead"
        ))),
    }
}

/// Rollback's options.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub snapshot: Option<&'a str>,
    pub yes: bool,
    /// `--update`: roll a self-installed update back (§12.2).
    pub update: bool,
}

pub fn run(config: &Config, options: Options<'_>) -> Outcome {
    if options.update {
        // The supervisor's own journal, offline: it finishes one in
        // progress rather than refusing.
        #[cfg(unix)]
        return crate::update::supervisor::rollback_offline(config, |summary| {
            println!("{summary}");
            if options.yes {
                return Ok(true);
            }
            let stdin = std::io::stdin();
            if !stdin.is_terminal() {
                return Err(Failure::Refused(
                    "no terminal to confirm on; add --yes to roll back without asking".into(),
                ));
            }
            Ok(confirm_from(&mut stdin.lock(), &mut std::io::stdout()))
        });
        #[cfg(windows)]
        return windows_update_rollback(config, options.yes);
        #[cfg(not(any(unix, windows)))]
        return Err(Failure::Failed(
            "rolling an update back this way isn't available here".into(),
        ));
    }
    refuse_during_update_rollback(&config.data_dir)?;
    let db = config.db_path();
    let all = snapshots(&db)?;
    let Some(wanted) = options.snapshot else {
        list(&all, unix_now());
        return Ok(());
    };
    let snapshot = pick(&all, wanted)?.clone();
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let confirm = |summary: &str| -> Outcome<bool> {
        println!("{summary}");
        if options.yes {
            return Ok(true);
        }
        if !interactive {
            return Err(Failure::Refused(
                "no terminal to confirm on; add --yes to restore without asking".into(),
            ));
        }
        Ok(confirm_from(&mut stdin.lock(), &mut std::io::stdout()))
    };
    let restored = restore(config, &snapshot, unix_now(), confirm)?;
    match restored {
        None => println!("Nothing was changed."),
        Some(r) => {
            println!(
                "Restored {}. The store before the rollback is kept as {} for {RETAIN_DAYS} days.",
                snapshot.name,
                r.kept.display()
            );
            if let Some(index) = r.index_aside {
                println!(
                    "The search index was moved to {}; it's rebuilt from the store at the next \
                     start, which also deletes that folder.",
                    index.display()
                );
            }
            if snapshot.version.is_some() {
                println!(
                    "Now start the Lodestar version that used schema v{} (the release before \
                     the upgrade). This version would upgrade the store again at its next \
                     start.",
                    r.schema
                );
            } else {
                println!(
                    "This undid an earlier rollback. Now start the Lodestar version that used \
                     schema v{} (the one you ran before that rollback).",
                    r.schema
                );
            }
        }
    }
    Ok(())
}

fn list(all: &[Snapshot], now: i64) {
    if all.is_empty() {
        println!("No migration snapshots. Lodestar takes one before each upgrade of the store.");
        return;
    }
    if all.iter().any(|s| s.version.is_none()) {
        println!(
            "Snapshots taken before each upgrade of the store, and copies of the store earlier \
             rollbacks kept:"
        );
    } else {
        println!("Snapshots taken before each upgrade of the store:");
    }
    for s in all {
        let what = s.version.map_or_else(
            || "kept by a rollback".to_string(),
            |v| format!("before v{v}"),
        );
        println!(
            "  {:<28} {what}, {}, {}",
            s.name,
            format_bytes(s.bytes),
            age(s.modified, now)
        );
    }
    println!(
        "Stop Lodestar, then run `lodestar rollback <name>` to restore one. The current store \
         is kept as a copy."
    );
    println!(
        "Lodestar deletes each snapshot, and each copy a rollback kept, {RETAIN_DAYS} days \
         after it was taken, and removes expired quarantine and deleted torrents from them as \
         it does from the store."
    );
}

/// When a snapshot was taken, its age and when it's deleted.
fn age(taken: Option<i64>, now: i64) -> String {
    let Some(taken) = taken else {
        return "unknown time".into();
    };
    let days = now.saturating_sub(taken).max(0) / 86_400;
    let ago = match days {
        0 => "today".to_string(),
        1 => "1 day ago".to_string(),
        n => format!("{n} days ago"),
    };
    let expires = snapshots::expires_at(taken);
    let until = if now >= expires {
        format!("past the {RETAIN_DAYS}-day window, deleted once Lodestar runs")
    } else {
        format!("deleted after {}", format_time(expires))
    };
    format!("taken {} ({ago}), {until}", format_time(taken))
}

/// `--update` on Windows, the MSI service's (X-win-upd-manual-rollback-2):
/// what Roll back in Settings → Updates does. The update helper runs it,
/// from what it keeps in its staging folder; this only asks for it.
#[cfg(windows)]
fn windows_update_rollback(config: &Config, yes: bool) -> Outcome {
    use crate::config::UpdateChannel;
    use lodestar_update::Channel;
    let running = lodestar_update::semver::Version::parse(env!("LODESTAR_BUILD_VERSION"))
        .map_err(|_| Failure::Failed("this build's version is unknown".into()))?;
    let channel = match config.updates.channel {
        UpdateChannel::Stable => Channel::Stable,
        UpdateChannel::Beta => Channel::Beta,
    };
    let stdin = std::io::stdin();
    let asked = crate::update::windows::check::rollback_offline(
        &config.data_dir,
        &config.db_path(),
        &running,
        channel,
        crate::update::built_root().ok().as_ref(),
        |summary| {
            println!("{summary}");
            if yes {
                return Ok(true);
            }
            if !stdin.is_terminal() {
                return Err(
                    "no terminal to confirm on; add --yes to roll back without asking".into(),
                );
            }
            Ok(confirm_from(&mut stdin.lock(), &mut std::io::stdout()))
        },
        crate::update::windows::msi::start_task,
    )
    .map_err(Failure::Refused)?;
    if let Some(told) = asked {
        println!("{told}");
    }
    Ok(())
}

/// `true` only for an explicit "yes".
fn confirm_from(input: &mut impl BufRead, output: &mut impl Write) -> bool {
    let _ = write!(output, "Type yes to restore: ");
    let _ = output.flush();
    let mut line = String::new();
    input.read_line(&mut line).is_ok() && line.trim().eq_ignore_ascii_case("yes")
}

/// What [`restore`] did.
#[derive(Debug)]
pub struct Restored {
    /// The copy of the store as it was.
    pub kept: PathBuf,
    /// Where the search index went, if there was one.
    pub index_aside: Option<PathBuf>,
    /// The restored store's schema version.
    pub schema: i64,
}

/// The newest schema of a release from before the VPN interface setting:
/// v0.5.1's. 0.6.0 is the first with the setting.
const NO_INTERFACE_SCHEMA: i64 = 12;

/// Whether the crawl is limited to a VPN interface: the setting saved in
/// the store, else `config.toml`'s. A saved value that isn't readable
/// counts, as it does at a start.
fn interface_set(config: &Config, conn: &lodestar_store::rusqlite::Connection) -> Outcome<bool> {
    let saved = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'settings.crawler.interface'",
            [],
            |r| r.get::<_, Value>(0),
        )
        .optional()
        .map_err(failed("reading the VPN interface setting"))?;
    Ok(match saved {
        Some(saved) => saved != Value::Text("\"\"".into()),
        None => config
            .dht
            .interface
            .as_deref()
            .is_some_and(|i| !i.is_empty()),
    })
}

/// Restores `snapshot` over the store, once `confirm` (given a summary)
/// agrees; `None` when it doesn't.
pub fn restore(
    config: &Config,
    snapshot: &Snapshot,
    now: i64,
    confirm: impl FnOnce(&str) -> Outcome<bool>,
) -> Outcome<Option<Restored>> {
    let db = config.db_path();
    let lock = StoreLock::acquire_to_replace(&db)?;
    if let Some((path, e)) = snapshots::remove_stale_stages(&db).into_iter().next() {
        lock.release()?;
        return Err(Failure::Failed(format!(
            "deleting {}, left by an interrupted rollback: {e}",
            path.display()
        )));
    }
    if let Some((path, e)) = super::util::remove_stale_copies(&db).into_iter().next() {
        lock.release()?;
        return Err(Failure::Failed(format!(
            "deleting {}, left by an interrupted command or update: {e}",
            path.display()
        )));
    }
    let (snap_schema, snap_torrents) = {
        // A WAL left by an interrupted snapshot purge is folded in first,
        // so the check and the copy below see the purged file.
        snapshots::settle(&snapshot.path).map_err(|e| {
            Failure::Failed(format!("{} fails its check: {e}", snapshot.path.display()))
        })?;
        let conn = open_read_only(&snapshot.path)?;
        quick_check(&conn).map_err(|e| {
            Failure::Failed(format!("{} fails its check: {e}", snapshot.path.display()))
        })?;
        (
            schema_version(&conn).map_err(failed("reading the snapshot's schema"))?,
            torrent_count(&conn).map_err(failed("counting the snapshot's torrents"))?,
        )
    };
    if !snapshots::can_purge(snap_schema) {
        lock.release()?;
        return Err(Failure::Failed(format!(
            "{} holds schema v{snap_schema}, and this version can't remove the torrents deleted \
             since from it; restore it with the Lodestar version that uses that schema",
            snapshot.name
        )));
    }
    let cur_schema = schema_version(lock.conn()).map_err(failed("reading the store's schema"))?;
    let cur_torrents = torrent_count(lock.conn()).map_err(failed("counting the torrents"))?;
    let count = |n: Option<u64>| n.map_or_else(|| "no".into(), format_count);
    let dir = db.parent().unwrap_or(Path::new(".")).to_path_buf();
    let stem = db
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lodestar");
    let stamp = file_stamp(now);
    let kept = dir.join(format!("{stem}.before-rollback-{stamp}.db"));
    let index_root = config
        .index_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.data_dir.join("index"));
    let index_aside = index_root.with_file_name(format!(
        "{}.before-rollback-{stamp}",
        index_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("index")
    ));
    use crate::update::restore_scrub::{KILL_SWITCH, NEWER_SETTINGS};
    let summary = format!(
        "Restore {} (schema v{snap_schema}, {} torrents, {})\n\
         over the current store (schema v{cur_schema}, {} torrents).\n\
         Torrents stored since the snapshot won't be in the restored store, and torrents \
         deleted since stay deleted. {}{} The current store is kept as {}, and the search index is rebuilt.",
        snapshot.name,
        count(snap_torrents),
        snapshot
            .modified
            .map_or_else(|| "unknown time".into(), format_time),
        count(cur_torrents),
        crate::update::restore_scrub::SETTINGS,
        match snap_schema <= NO_INTERFACE_SCHEMA {
            true if interface_set(config, lock.conn())? => format!(
                " The version that uses this snapshot can't limit crawling to a VPN interface: \
                 it uses any route. {KILL_SWITCH} It also {NEWER_SETTINGS}"
            ),
            true => format!(" The version that uses this snapshot {NEWER_SETTINGS}"),
            false => String::new(),
        },
        kept.display(),
    );
    if !confirm(&summary)? {
        lock.release()?;
        return Ok(None);
    }

    // 4. The current store, kept.
    vacuum_into(lock.conn(), &kept)?;
    // 5. The index, moved aside (a rename: no copy, no space).
    let index_aside = if index_root.exists() {
        std::fs::rename(&index_root, &index_aside).map_err(failed(format!(
            "moving the search index {} aside (nothing was restored)",
            index_root.display()
        )))?;
        sync_dir(&dir);
        Some(index_aside)
    } else {
        None
    };
    // From here a failure leaves the store as it was, but the index has
    // moved: say where, and that the next start rebuilds it.
    let index_note = |e: Failure| match (&index_aside, e) {
        (Some(aside), Failure::Failed(m)) => Failure::Failed(format!(
            "{m}. The store wasn't restored. The search index was moved to {} and is rebuilt \
             from the store at the next start; delete that folder once search works again.",
            aside.display()
        )),
        (_, e) => e,
    };
    // 6. The snapshot, copied beside the store, purged and renamed into
    //    place. Only the rename makes it the store, so a crash before it
    //    never restores an unpurged copy.
    let staged = dir.join(format!("{stem}.rollback-{stamp}.tmp"));
    remove_if_present(&staged)
        .map_err(failed(format!("removing {}", staged.display())))
        .map_err(index_note)?;
    let copied = std::fs::copy(&snapshot.path, &staged)
        .map_err(failed(format!("copying {}", snapshot.path.display())))
        .and_then(|_| mark_hot_stale(&staged))
        .and_then(|()| purge_staged(lock.conn(), &staged, now));
    if let Err(e) = copied {
        remove_stage(&staged);
        lock.release()?;
        return Err(index_note(e));
    }
    if let Err(e) = lock.replace_with(&staged) {
        remove_stage(&staged);
        return Err(index_note(e));
    }
    Ok(Some(Restored {
        kept,
        index_aside,
        schema: snap_schema,
    }))
}

/// Marks the staged copy's hot-column snapshot stale: the copy brings
/// back the stamp it was taken with, and the purge then changes its
/// torrents, so a hot folder that stamp still matches (no clean shutdown
/// since) would load columns the restored store disagrees with. The next
/// start rebuilds them (X-import-hot-stamp). Before the purge, which folds
/// in and checks for any WAL this write leaves.
fn mark_hot_stale(staged: &Path) -> Outcome {
    use lodestar_store::open::{Access, open_file};
    // Never creates: the copy was just made, and a missing one is an error.
    let conn = open_file(staged, Access::ReadWrite, std::time::Duration::ZERO)
        .map_err(|e| Failure::Failed(format!("opening {}: {e}", staged.display())))?;
    lodestar_pipeline::invalidate_hot(&conn)
        .map_err(failed("marking the hot-column snapshot stale"))?;
    conn.close()
        .map_err(|(_, e)| Failure::Failed(format!("closing {}: {e}", staged.display())))
}

/// Applies the store's deletions and holds to the staged copy (see
/// [`snapshots::purge_for_restore`]) and syncs it.
fn purge_staged(live: &lodestar_store::rusqlite::Connection, staged: &Path, now: i64) -> Outcome {
    println!(
        "Checking the copy against its torrents. This can take a few minutes on a large library."
    );
    let purged = snapshots::purge_for_restore(live, staged, now).map_err(|e| {
        Failure::Failed(format!(
            "removing deleted torrents from the copy {}: {e}",
            staged.display()
        ))
    })?;
    if purged.is_none() {
        return Err(Failure::Failed(format!(
            "this version can't remove deleted torrents from {}",
            staged.display()
        )));
    }
    crate::update::restore_scrub::log_unreadable_choices(live);
    sync_file(staged).map_err(failed(format!("syncing {}", staged.display())))
}

/// Deletes a staged copy and SQLite's side files beside it.
fn remove_stage(staged: &Path) {
    let _ = std::fs::remove_file(staged);
    for side in super::util::side_files(staged) {
        let _ = std::fs::remove_file(side);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(name: &str, version: i64, repeat: u32) -> Snapshot {
        Snapshot {
            path: PathBuf::from(name),
            name: name.into(),
            version: Some(version),
            repeat,
            bytes: 0,
            modified: None,
        }
    }

    #[test]
    fn picks_by_name_or_unique_version_only() {
        let all = [
            snap("lodestar.pre-v3.db", 3, 0),
            snap("lodestar.pre-v4.db", 4, 0),
            snap("lodestar.pre-v4.1.db", 4, 1),
        ];
        assert_eq!(pick(&all, "lodestar.pre-v4.1.db").unwrap().repeat, 1);
        assert_eq!(pick(&all, "v3").unwrap().name, "lodestar.pre-v3.db");
        assert!(pick(&all, "v4").is_err());
        assert!(pick(&all, "v9").is_err());
        assert!(pick(&all, "../lodestar.pre-v3.db").is_err());
        assert!(pick(&all, "/tmp/lodestar.pre-v3.db").is_err());
    }

    #[test]
    fn only_yes_confirms() {
        let ask = |input: &str| confirm_from(&mut input.as_bytes(), &mut Vec::new());
        assert!(ask("yes\n"));
        assert!(ask(" YES \n"));
        assert!(!ask("y\n"));
        assert!(!ask("no\n"));
        assert!(!ask(""));
    }

    #[test]
    fn lists_age_and_expiry() {
        let t = 1_800_000_000;
        let day = 86_400;
        assert_eq!(age(None, t), "unknown time");
        assert_eq!(
            age(Some(t), t + 3 * day + 5),
            format!(
                "taken {} (3 days ago), deleted after {}",
                format_time(t),
                format_time(t + 90 * day)
            )
        );
        assert!(age(Some(t), t + 1).contains("(today)"));
        assert!(age(Some(t), t + day).contains("(1 day ago)"));
        assert!(
            age(Some(t), t + 90 * day)
                .ends_with("past the 90-day window, deleted once Lodestar runs")
        );
    }

    fn insert_torrent(conn: &lodestar_store::rusqlite::Connection, id: i64, hash: [u8; 20]) {
        conn.execute(
            "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (?1, ?2, 'deleted torrent', 0, 0, 0, 0, 0, 0, 0, 0, 0)",
            lodestar_store::rusqlite::params![id, &hash[..]],
        )
        .unwrap();
    }

    fn hashes(path: &Path, table: &str) -> Vec<Vec<u8>> {
        let conn = open_read_only(path).unwrap();
        let col = if table == "torrents" {
            "info_hash"
        } else {
            "hash"
        };
        let mut stmt = conn
            .prepare(&format!("SELECT {col} FROM {table} ORDER BY 1"))
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// A store with torrents 1 and 2, a snapshot of it, then torrent 1
    /// deleted with no snapshot purge since: what a rollback must not
    /// bring back.
    fn deleted_after_snapshot(dir: &Path) -> (Config, Snapshot) {
        use lodestar_store::{Store, StoreConfig};
        let config = Config {
            data_dir: dir.to_path_buf(),
            ..Config::default()
        };
        let db = config.db_path();
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        insert_torrent(store.connection(), 1, [1; 20]);
        insert_torrent(store.connection(), 2, [2; 20]);
        let path = dir.join("lodestar.pre-v13.db");
        store
            .connection()
            .execute("VACUUM INTO ?1", [path.to_string_lossy()])
            .unwrap();
        store
            .connection()
            .execute("DELETE FROM torrents WHERE id = 1", [])
            .unwrap();
        drop(store);
        let snap = snapshots(&db).unwrap().remove(0);
        assert_eq!(snap.path, path);
        (config, snap)
    }

    /// BB-1: a torrent deleted after the snapshot was taken stays
    /// deleted, though the snapshot purge never ran, and the restored
    /// store keeps the deletion in its own journal.
    #[test]
    fn a_rollback_never_brings_back_a_deleted_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        assert_eq!(hashes(&snap.path, "torrents"), [vec![1; 20], vec![2; 20]]);
        let r = restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();
        let db = config.db_path();
        assert_eq!(hashes(&db, "torrents"), [vec![2; 20]]);
        assert_eq!(hashes(&db, "snapshot_deletions"), [vec![1; 20]]);
        // The undo copy is the store as it was.
        assert_eq!(hashes(&r.kept, "torrents"), [vec![2; 20]]);
    }

    /// The summary says which settings stay, and warns when the VPN
    /// interface that's set won't be followed by the snapshot's version.
    #[test]
    fn the_summary_says_what_stays_as_it_is_now() {
        const STAY: &str = crate::update::restore_scrub::SETTINGS;
        const WARNS: &str = "can't limit crawling to a VPN interface";
        let summary = |config: &Config, snap: &Snapshot| {
            let mut text = String::new();
            let r = restore(config, snap, unix_now(), |s| {
                text = s.to_owned();
                Ok(false)
            });
            assert!(r.unwrap().is_none());
            text
        };
        let set = |config: &Config, value: Option<&str>| {
            const KEY: &str = "settings.crawler.interface";
            let mut s = lodestar_store::Store::open(
                config.db_path(),
                lodestar_store::StoreConfig::default(),
            )
            .unwrap();
            match value {
                Some(value) => s.set_settings_text(&[(KEY, value)]).unwrap(),
                None => s.update_settings_text(&[], &[KEY]).unwrap(),
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let (mut config, snap) = deleted_after_snapshot(dir.path());
        set(&config, Some("\"wg0\""));
        let text = summary(&config, &snap);
        assert!(text.contains(STAY) && !text.contains(WARNS), "{text}");
        assert!(!text.contains("newer settings"), "{text}");

        // A snapshot of v0.5.1's schema.
        let old = dir.path().join("lodestar.pre-v13.1.db");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v051/data/lodestar.db.gz");
        std::io::copy(
            &mut flate2::read::GzDecoder::new(std::fs::File::open(fixture).unwrap()),
            &mut std::fs::File::create(&old).unwrap(),
        )
        .unwrap();
        let conn = open_read_only(&old).unwrap();
        assert_eq!(schema_version(&conn).unwrap(), NO_INTERFACE_SCHEMA);
        drop(conn);
        let old = snapshots(&config.db_path())
            .unwrap()
            .into_iter()
            .find(|s| s.path == old)
            .unwrap();
        for (saved, file, warns) in [
            (Some("\"wg0\""), None, true),
            (Some("not json"), None, true),
            (Some("\"\""), Some("wg0"), false),
            (Some("\"\""), None, false),
            // Nothing saved: `config.toml` decides.
            (None, Some("wg0"), true),
            (None, Some(""), false),
            (None, None, false),
        ] {
            set(&config, saved);
            config.dht.interface = file.map(str::to_owned);
            let text = summary(&config, &old);
            assert!(text.contains(STAY), "{text}");
            assert_eq!(text.contains(WARNS), warns, "{saved:?} {file:?}: {text}");
            assert_eq!(text.contains("kill switch"), warns, "{text}");
            assert!(text.contains("doesn't know some newer settings"), "{text}");
        }
    }

    /// A restore, then its undo with the copy it kept: the settings stay
    /// as they are set at each.
    #[test]
    fn a_restore_and_its_undo_keep_the_settings_set_now() {
        const KEYS: [&str; 3] = [
            "settings.crawler.interface",
            "webhooks.sonarr.token_sha256",
            "sources.egress.bitmagnet",
        ];
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let db = config.db_path();
        let set = |value: &str| {
            let mut s =
                lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap();
            s.set_settings_text(&KEYS.map(|k| (k, value))).unwrap();
        };
        let check = |value: &str| {
            let conn = open_read_only(&db).unwrap();
            for key in KEYS {
                let got: String = conn
                    .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(got, value, "{key}");
            }
        };
        set("first");
        let r = restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();
        check("first");
        set("second");
        let kept = snapshots(&db)
            .unwrap()
            .into_iter()
            .find(|s| s.path == r.kept)
            .unwrap();
        restore(&config, &kept, unix_now() + 1, |_| Ok(true))
            .unwrap()
            .unwrap();
        check("second");
    }

    /// While another connection holds the store open (the server's), no
    /// vacuum or rollback runs, so neither is writing a copy then; a
    /// rollback removes the copies a command or migration cut short left.
    #[test]
    fn rollback_removes_stale_copies_and_runs_only_with_the_store_to_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let db = config.db_path();
        let held =
            lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap();
        assert!(matches!(
            super::super::vacuum::vacuum(&config),
            Err(Failure::Refused(_))
        ));
        assert!(matches!(
            restore(&config, &snap, unix_now(), |_| Ok(true)),
            Err(Failure::Refused(_))
        ));
        drop(held);
        let stale = [
            dir.path().join("lodestar.db.vacuum.tmp"),
            dir.path().join("lodestar.pre-v14.db.tmp"),
        ];
        for path in &stale {
            std::fs::write(path, b"copy").unwrap();
        }
        restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();
        for path in &stale {
            assert!(!path.exists(), "{}", path.display());
        }
    }

    /// A live store whose schema this build doesn't define: every other
    /// offline command refuses it, and a rollback still restores over it.
    #[test]
    fn only_a_rollback_replaces_a_store_it_cannot_check() {
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let db = config.db_path();
        lodestar_store::rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE VIEW extra_view AS SELECT 1")
            .unwrap();
        assert!(matches!(
            super::super::vacuum::vacuum(&config),
            Err(Failure::Failed(_))
        ));
        assert!(super::super::reindex::reindex(&config, || false).is_err());
        assert!(matches!(
            super::super::rollup::repair(&config, None),
            Err(Failure::Failed(_))
        ));
        assert!(matches!(StoreLock::acquire(&db), Err(Failure::Failed(_))));

        restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();
        drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
        assert_eq!(hashes(&db, "torrents"), [vec![2; 20]]);
    }

    /// Whether a sibling file declares `path`'s module only under
    /// `#[cfg(test)]`.
    fn test_only_module(path: &Path) -> bool {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            return false;
        };
        let decl = format!("mod {stem};");
        let Ok(entries) = std::fs::read_dir(path.parent().unwrap()) else {
            return false;
        };
        entries.flatten().any(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            let lines: Vec<&str> = text.lines().map(str::trim).collect();
            lines.iter().enumerate().any(|(i, l)| {
                (*l == decl || *l == format!("pub(crate) {decl}"))
                    && i > 0
                    && lines[i - 1] == "#[cfg(test)]"
            })
        })
    }

    /// A module declared only under `#[cfg(test)]` is skipped; a
    /// production one, and an inline test module's file, are not.
    #[test]
    fn only_test_only_module_files_are_skipped() {
        let store = Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/src");
        assert!(test_only_module(&store.join("pair_tests.rs")));
        for production in ["pairs.rs", "pair_key.rs", "open.rs"] {
            assert!(!test_only_module(&store.join(production)), "{production}");
        }
        let cli = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cli");
        assert!(!test_only_module(&cli.join("pair_records.rs")));
    }

    /// Only a rollback's restore, and the pair-record reset for a store
    /// or snapshot the key check refuses, open a store to replace it: no
    /// other non-test code in the workspace calls either replace-only open.
    #[test]
    fn only_restore_opens_a_store_to_replace_it() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = Vec::new();
        let mut stack = vec![crates.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if !matches!(name.as_str(), "tests" | "benches" | "target" | "fuzz") {
                        stack.push(path);
                    }
                    continue;
                }
                let rel = path
                    .strip_prefix(&crates)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if !rel.contains("/src/") || !name.ends_with(".rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                // A module file its parent declares only under
                // `#[cfg(test)]` (`mod pair_tests;`) is test code.
                if test_only_module(&path) {
                    continue;
                }
                let mut function = String::new();
                for line in text.lines() {
                    let item = line.trim_start();
                    if item == "mod tests {" {
                        break;
                    }
                    if let Some(at) = item.find("fn ")
                        && matches!(item[..at].trim(), "" | "pub")
                    {
                        function = item[at + 3..].split('(').next().unwrap_or("").to_owned();
                    }
                    let calls = ["acquire_to_replace(", "open_to_replace("]
                        .iter()
                        .any(|call| item.contains(call));
                    if calls && !item.starts_with("//") && !item.contains("fn ") {
                        found.push(format!("{rel} {function}"));
                    }
                }
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                "lodestar/src/cli/lock.rs acquire_with",
                "lodestar/src/cli/pair_records.rs reset",
                "lodestar/src/cli/pair_records.rs reset_snapshot",
                "lodestar/src/cli/rollback.rs restore",
            ]
        );
    }

    /// X-import-hot-stamp: the snapshot brings back the hot-column stamp
    /// it was taken with, which the hot folder still matches when no clean
    /// shutdown ran since. The restore marks it stale, so the next start
    /// rebuilds the columns rather than load the deleted torrent's.
    #[test]
    fn a_rollback_makes_the_next_start_rebuild_the_hot_columns() {
        use lodestar_store::{Col, HotColumns, NEVER, Store, StoreConfig};
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let db = config.db_path();
        let hot_dir = dir.path().join("hot");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        insert_torrent(store.connection(), 1, [1; 20]);
        insert_torrent(store.connection(), 2, [2; 20]);
        // A clean shutdown's snapshot, then a pre-migration copy holding
        // its stamp.
        let hot = HotColumns::new();
        store.load_hot(&hot).unwrap();
        lodestar_pipeline::save_hot(&mut store, &hot, &hot_dir).unwrap();
        let path = dir.path().join("lodestar.pre-v13.db");
        store
            .connection()
            .execute("VACUUM INTO ?1", [path.to_string_lossy()])
            .unwrap();
        store
            .connection()
            .execute("DELETE FROM torrents WHERE id = 1", [])
            .unwrap();
        drop(store);
        let snap = snapshots(&db).unwrap().remove(0);
        restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();

        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let (hot, from_snapshot) = lodestar_pipeline::open_hot(&mut store, &hot_dir).unwrap();
        assert!(
            !from_snapshot,
            "the restored stamp must not load the snapshot"
        );
        assert_eq!(
            hot.get(Col::LastSeen, 1),
            NEVER,
            "deleted since the snapshot"
        );
        assert_eq!(hot.get(Col::LastSeen, 2), 0);
    }

    /// Holds recorded after the snapshot survive the rollback: the
    /// restored store's filter state, which intake refuses from at start
    /// (the CS-1 list in the engine, tombstones and quarantine in its held
    /// set), still holds them, and the held torrent is gone.
    #[test]
    fn a_rollback_keeps_the_holds_recorded_since() {
        use lodestar_filter::Origin;
        use lodestar_store::{Held, Store, StoreConfig};
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let db = config.db_path();
        {
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            store.add_cs_hashes(&[[7; 20]], 1, unix_now()).unwrap();
            let c = store.connection();
            c.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-3', ?2)",
                lodestar_store::rusqlite::params![&[2u8; 20][..], unix_now()],
            )
            .unwrap();
            c.execute(
                "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (?1, 'CS-2a', x'00', ?2, ?3)",
                lodestar_store::rusqlite::params![&[9u8; 20][..], unix_now(), unix_now() + 86_400],
            )
            .unwrap();
        }
        restore(&config, &snap, unix_now(), |_| Ok(true))
            .unwrap()
            .unwrap();
        assert!(hashes(&db, "torrents").is_empty(), "the held torrent goes");

        let state = Store::open(&db, StoreConfig::default())
            .unwrap()
            .filter_state()
            .unwrap();
        let mut held = state.held.clone();
        held.sort();
        assert_eq!(
            held,
            [([2; 20], Held::Tombstone), ([9; 20], Held::Quarantine)]
        );
        let engine = lodestar_pipeline::default_filter();
        assert!(engine.current().blocked_hash(&[[7; 20]]).is_none());
        engine.update(|core| {
            for (h, origin) in &state.cs_hashes {
                core.cs.add_hash(*h, Origin::from_code(*origin).unwrap());
            }
        });
        assert!(engine.current().blocked_hash(&[[7; 20]]).is_some());
    }

    /// A crash after the copy, before the rename (or the purge), leaves
    /// the store as it was; the unpurged copy it left goes at the next
    /// rollback, even one that's declined.
    #[test]
    fn an_interrupted_rollback_leaves_the_store_and_its_copy_goes() {
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let stage = dir.path().join("lodestar.rollback-20261030-120000.tmp");
        std::fs::copy(&snap.path, &stage).unwrap();
        let side = dir
            .path()
            .join("lodestar.rollback-20261030-120000.tmp-journal");
        std::fs::write(&side, b"partial").unwrap();
        let other = dir.path().join("lodestar.rollback-notes.tmp");
        std::fs::write(&other, b"not a stage").unwrap();
        assert_eq!(hashes(&config.db_path(), "torrents"), [vec![2; 20]]);

        assert!(
            restore(&config, &snap, unix_now(), |_| Ok(false))
                .unwrap()
                .is_none()
        );
        assert!(!stage.exists() && !side.exists());
        assert!(other.exists());
        assert_eq!(hashes(&config.db_path(), "torrents"), [vec![2; 20]]);
    }

    /// An interrupted rollback leaves a source its route and its key, and
    /// so does the next one, which finishes.
    #[test]
    fn a_rollback_keeps_a_sources_route_and_key() {
        use lodestar_store::{Store, StoreConfig};
        const ROUTE: &str = "sources.egress.prowlarr";
        const KEY: &str = "sources.secret.prowlarr/api_key";
        let dir = tempfile::tempdir().unwrap();
        let (config, snap) = deleted_after_snapshot(dir.path());
        let db = config.db_path();
        for (path, route, key) in [
            (&snap.path, "direct", "then"),
            (&db, "socks5 10.8.0.1 1080 auto", "now"),
        ] {
            let mut s = Store::open(path, StoreConfig::default()).unwrap();
            s.set_settings_text(&[(ROUTE, route), (KEY, key)]).unwrap();
        }
        let saved = || {
            let s = Store::open(&db, StoreConfig::default()).unwrap();
            [ROUTE, KEY].map(|k| s.setting_text(k).unwrap())
        };
        let route = Some("socks5 10.8.0.1 1080 auto".to_owned());
        let stage = dir.path().join("lodestar.rollback-20261030-120000.tmp");
        std::fs::copy(&snap.path, &stage).unwrap();
        assert_eq!(saved(), [route.clone(), Some("now".into())]);
        let done = restore(&config, &snap, unix_now(), |_| Ok(true)).unwrap();
        assert!(done.is_some() && !stage.exists());
        assert_eq!(saved(), [route, Some("now".into())]);
    }

    /// A source that signs in with an account is on, with its key, or off,
    /// without one, as it is now.
    #[test]
    fn a_rollback_keeps_an_account_source_on_or_off() {
        use crate::update::restore_scrub::fixture::{assert_account_source, save_account_source};
        for on in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (config, snap) = deleted_after_snapshot(dir.path());
            let db = config.db_path();
            save_account_source(&snap.path, !on);
            save_account_source(&db, on);
            let done = restore(&config, &snap, unix_now(), |_| Ok(true)).unwrap();
            assert!(done.is_some());
            assert_account_source(&db, on);
        }
    }

    /// The snapshot purge runs only on an open store, and a rollback
    /// holds the store lock from before it reads the snapshot until the
    /// restored file is in place: the server can't open the store
    /// meanwhile, so it can't delete or rewrite the snapshot in use.
    #[test]
    fn a_rollback_in_progress_keeps_its_snapshot() {
        use lodestar_store::{Store, StoreConfig};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let snap = dir.path().join("lodestar.pre-v10.db");
        store
            .connection()
            .execute("VACUUM INTO ?1", [snap.to_string_lossy()])
            .unwrap();
        drop(store);
        let taken = snapshots::list(&db).unwrap()[0].taken_at.unwrap();
        let expired = taken + snapshots::RETAIN_SECS;

        let lock = StoreLock::acquire(&db).unwrap();
        assert!(Store::open(&db, StoreConfig::default()).is_err());
        assert!(snap.exists());
        lock.release().unwrap();

        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let gone = store.purge_snapshots(expired, 0).expired;
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].path, snap);
        assert!(!snap.exists());
    }
}
