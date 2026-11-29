//! The portable build's update steps in the real binary on Windows
//! (PK-win-portable-upd): a copy of `lodestar.exe` in a folder laid out as
//! the zip unpacks it (`Start Lodestar.cmd` beside it, data in `data`).
//!
//! - A rollback left half done is finished at the next start, **before
//!   anything opens the store**: the store the failed version migrated is
//!   replaced by the snapshot the journal records, the version is marked
//!   `failed`, and the journal goes. Both the store and the snapshot are
//!   unreadable, so the run stops at the store's open: had it opened the
//!   store first, the snapshot wouldn't be in place.
//! - With nothing recorded, the start chooses the snapshot, scrubs it
//!   against the store and restores it; a snapshot that can't be scrubbed
//!   is never restored, and neither version starts.
//! - A start with no `<data>\bin` creates it with a protected DACL.
//!
//! The runs end by themselves (the store can't be opened, or the start is
//! refused), or once the rollback is done, when the test stops it; no
//! test waits a fixed time. The test binary's version is the crate's (`LODESTAR_VERSION`
//! unset in tests).
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::Digest;

/// The portable folder: `app\lodestar.exe`, the launcher, `app\data`.
fn portable() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(app.join("data")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_lodestar"), app.join("lodestar.exe")).unwrap();
    std::fs::write(app.join("Start Lodestar.cmd"), "@echo off\r\n").unwrap();
    (tmp, app)
}

/// `lodestar.exe serve` as the launcher starts it, until it exits.
fn serve(app: &Path) -> (std::process::ExitStatus, String) {
    let out = Command::new(app.join("lodestar.exe"))
        .arg("serve")
        .env("LODESTAR_DATA_DIR", app.join("data"))
        .env_remove("LODESTAR_RELAUNCH_TOKEN")
        .env_remove("LODESTAR_PORTABLE_WINDOW")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (
        out.status,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn sha256(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap();
    sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `lodestar.exe serve` as [`serve`] starts it, left running, its stderr
/// in `serve.stderr` beside the program.
fn spawn_serve(app: &Path) -> std::process::Child {
    Command::new(app.join("lodestar.exe"))
        .arg("serve")
        .env("LODESTAR_DATA_DIR", app.join("data"))
        .env_remove("LODESTAR_RELAUNCH_TOKEN")
        .env_remove("LODESTAR_PORTABLE_WINDOW")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(app.join("serve.stderr")).unwrap())
        .spawn()
        .unwrap()
}

/// A real store at `path` whose `label` setting names it, with no WAL.
fn write_store(path: &Path, label: &str) {
    let store = lodestar_store::Store::open(path, lodestar_store::StoreConfig::default()).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO settings (key, value) VALUES ('label', ?1)",
            [label],
        )
        .unwrap();
    store
        .connection()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(store);
    for side in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(side);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// The store's label, read the way the next start opens it. The test
/// kills `serve` once the rollback is done, which can land inside the
/// restored store's first write and leave a hot journal; a read-only
/// connection can't roll that back and fails with `SQLITE_READONLY`
/// instead, so this opens read-write and lets SQLite recover it.
fn label(path: &Path) -> String {
    let conn = lodestar_store::rusqlite::Connection::open(path).unwrap();
    conn.query_row("SELECT value FROM settings WHERE key = 'label'", [], |r| {
        r.get(0)
    })
    .unwrap()
}

/// The old version's start, with the failed version's program in
/// `bin\failed.exe` and the journal at `rolling_back`. `restore` is what
/// the journal records of the store's step, if anything.
fn rolled_back_to_me(app: &Path, restore: Option<serde_json::Value>) -> serde_json::Value {
    let bin = app.join("data").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("failed.exe"), b"the failed program").unwrap();
    let mut journal = serde_json::json!({
        "format": 1,
        "from": env!("CARGO_PKG_VERSION"),
        "to": "99.0.0",
        "old_sha256": sha256(&app.join("lodestar.exe")),
        "new_sha256": sha256(&bin.join("failed.exe")),
        "snapshots_before": [],
        "attempts": 1,
        "state": "rolling_back",
    });
    if let Some(r) = restore {
        journal["restore"] = r;
    }
    std::fs::write(bin.join("portable.json"), journal.to_string()).unwrap();
    journal
}

/// The rollback's end, as the old version leaves it.
fn assert_finished(app: &Path, journal: &serde_json::Value, stderr: &str) {
    let (data, bin) = (app.join("data"), app.join("data").join("bin"));
    assert!(!data.join("lodestar.pre-v999.db").exists(), "{stderr}");
    assert!(!bin.join("portable.json").exists(), "{stderr}");
    assert!(!bin.join("failed.exe").exists());
    let skipped = std::fs::read_to_string(bin.join("skipped")).unwrap();
    assert!(
        skipped.contains("\"99.0.0\"") && skipped.contains("\"failed\""),
        "{skipped}"
    );
    // The program in place is the old one, untouched.
    assert_eq!(
        sha256(&app.join("lodestar.exe")),
        journal["old_sha256"].as_str().unwrap()
    );
}

#[test]
fn the_old_version_finishes_a_rollback_before_it_opens_the_store() {
    let (_tmp, app) = portable();
    let data = app.join("data");
    // The failed version migrated: its snapshot, and the store it left.
    // It chose the snapshot (scrubbed) and recorded it with its SHA-256
    // before it put this version back.
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("lodestar.db"), b"the failed version's store").unwrap();
    std::fs::write(data.join("lodestar.pre-v999.db"), b"the snapshot").unwrap();
    let recorded = serde_json::json!({ "snapshot": {
        "name": "lodestar.pre-v999.db",
        "sha256": sha256(&data.join("lodestar.pre-v999.db")),
    }});
    let journal = rolled_back_to_me(&app, Some(recorded));

    let (status, stderr) = serve(&app);
    assert!(
        !status.success(),
        "an unreadable store can't serve: {stderr}"
    );
    assert_eq!(
        std::fs::read(data.join("lodestar.db")).unwrap(),
        b"the snapshot",
        "{stderr}"
    );
    assert_finished(&app, &journal, &stderr);
}

/// With nothing recorded, the start chooses and scrubs the snapshot
/// against the store, then restores it, before it opens the store. The
/// run then serves; it's stopped once the rollback is done.
#[test]
fn a_start_with_nothing_recorded_scrubs_and_restores_the_snapshot() {
    let (_tmp, app) = portable();
    let data = app.join("data");
    write_store(&data.join("lodestar.db"), "the failed version's store");
    write_store(&data.join("lodestar.pre-v999.db"), "the snapshot");
    let journal = rolled_back_to_me(&app, None);

    let mut child = spawn_serve(&app);
    let journal_file = data.join("bin").join("portable.json");
    let deadline = Instant::now() + Duration::from_secs(60);
    while journal_file.exists() && child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the rollback didn't finish within 60 s"
        );
        // Paces the look only; the condition is what's waited on.
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let stderr = std::fs::read_to_string(app.join("serve.stderr")).unwrap_or_default();
    assert_eq!(label(&data.join("lodestar.db")), "the snapshot", "{stderr}");
    assert_finished(&app, &journal, &stderr);
}

/// A snapshot that can't be scrubbed against the store is never
/// restored: the start is refused, and the store, the snapshot and the
/// journal stay.
#[test]
fn a_snapshot_that_cant_be_scrubbed_is_never_restored() {
    let (_tmp, app) = portable();
    let data = app.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("lodestar.db"), b"the failed version's store").unwrap();
    std::fs::write(data.join("lodestar.pre-v999.db"), b"the snapshot").unwrap();
    rolled_back_to_me(&app, None);

    let (status, stderr) = serve(&app);
    assert!(!status.success(), "{stderr}");
    assert_eq!(
        std::fs::read(data.join("lodestar.db")).unwrap(),
        b"the failed version's store",
        "{stderr}"
    );
    assert_eq!(
        std::fs::read(data.join("lodestar.pre-v999.db")).unwrap(),
        b"the snapshot"
    );
    assert!(data.join("bin").join("portable.json").exists(), "{stderr}");
    assert!(stderr.contains("couldn't restore the store"), "{stderr}");
}

#[test]
fn a_new_update_folder_is_created_private() {
    let (_tmp, app) = portable();
    let data = app.join("data");
    std::fs::write(data.join("lodestar.db"), b"not a store").unwrap();
    let (_, stderr) = serve(&app);
    let bin = data.join("bin");
    assert!(bin.is_dir(), "{stderr}");
    let root = std::env::var_os("SystemRoot").unwrap();
    let out =
        Command::new(Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .env_remove("PSModulePath")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-Acl -LiteralPath $env:P).Sddl",
            ])
            .env("P", &bin)
            .output()
            .unwrap();
    let sddl = String::from_utf8_lossy(&out.stdout);
    // Protected (nothing inherited), and no Users, Authenticated Users or
    // Everyone.
    assert!(sddl.contains("D:P"), "{sddl}");
    for shared in [";BU)", ";AU)", ";WD)", "S-1-5-32-545", "S-1-5-11)"] {
        assert!(!sddl.contains(shared), "{shared} in {sddl}");
    }
}

/// What the update relies on: Windows lets the running program be
/// renamed aside into `data\bin`, and a new file take its name, while it
/// runs. The copy here waits for a relaunch token on stdin, so it stays
/// up until the pipe closes; nothing waits on a timer.
#[test]
fn the_running_program_can_be_renamed_aside_and_back() {
    let (_tmp, app) = portable();
    let bin = app.join("data").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = app.join("lodestar.exe");
    let mut child = Command::new(&program)
        .arg("serve")
        .env("LODESTAR_DATA_DIR", app.join("data"))
        .env("LODESTAR_RELAUNCH_TOKEN", "test-token")
        .env_remove("LODESTAR_PORTABLE_WINDOW")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Still running (waiting for the token) when the renames happen.
    assert!(child.try_wait().unwrap().is_none());
    std::fs::rename(&program, bin.join("previous.exe")).unwrap();
    std::fs::write(&program, b"the new program").unwrap();
    assert!(child.try_wait().unwrap().is_none());
    // And back, as a rollback does.
    std::fs::rename(&program, bin.join("failed.exe")).unwrap();
    std::fs::rename(bin.join("previous.exe"), &program).unwrap();
    // Closing the pipe without the token ends it.
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(program.is_file());
}
