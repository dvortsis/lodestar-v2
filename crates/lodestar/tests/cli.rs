//! The real binary's maintenance commands: backup, rollback, vacuum,
//! reindex, stats and rollup, each with its refusals.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use lodestar_store::{Store, StoreConfig};

mod ports;
use ports::test_port;

/// A data folder with a store, and the binary pointed at it.
struct Data {
    dir: tempfile::TempDir,
    port: u16,
}

impl Data {
    fn new() -> Data {
        let dir = tempfile::tempdir().unwrap();
        let data = Data {
            dir,
            // Nothing listens here, so "is a server up?" is always no. Not
            // a released `bind(0)` port: another test's server, binding
            // port 0, could be handed it, and the command would refuse.
            port: test_port(),
        };
        let store = data.open();
        set(&store, "marker", "first");
        drop(store);
        data
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn db(&self) -> PathBuf {
        self.path().join("lodestar.db")
    }

    fn open(&self) -> Store {
        Store::open(self.db(), StoreConfig::default()).unwrap()
    }

    /// Runs a command as the test runs: started as root (a CI container),
    /// it stays root, so these tests are about the commands themselves.
    /// `maintenance_runs_as_puid` covers the drop.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .env("PUID", "0")
            .env("PGID", "0")
            .env("LODESTAR_ALLOW_ROOT", "1")
            .output()
            .unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
        c.args(args)
            .env("LODESTAR_DATA_DIR", self.path())
            .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", self.port))
            .env("LODESTAR_LOG", "warn")
            .stdin(Stdio::null());
        c
    }

    fn journal(&self) {
        std::fs::create_dir_all(self.path().join("bin")).unwrap();
        std::fs::write(self.path().join("bin/rollback.json"), "{}").unwrap();
    }

    fn marker(&self) -> String {
        get(&self.db(), "marker")
    }
}

fn set(store: &Store, key: &str, value: &str) {
    store
        .connection()
        .execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )
        .unwrap();
}

fn get(db: &Path, key: &str) -> String {
    let conn = lodestar_store::rusqlite::Connection::open(db).unwrap();
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[track_caller]
fn status(o: &Output, code: i32) {
    assert_eq!(o.status.code(), Some(code), "{}", text(o));
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn backup_while_the_store_is_in_use() {
    let data = Data::new();
    std::fs::write(data.path().join("seal.key"), [7u8; 32]).unwrap();
    std::fs::write(data.path().join("config.toml"), "log = \"warn\"\n").unwrap();
    std::fs::create_dir_all(data.path().join("index/v1-t1")).unwrap();
    // The server's writer, mid-use: its latest commit is still in the WAL.
    let store = data.open();
    set(&store, "marker", "live");

    let out = data.run(&["backup"]);
    status(&out, 0);
    let says = text(&out);
    assert!(says.contains("search index isn't included"), "{says}");
    let backups = data.path().join("backups");
    let [folder] = entries(&backups).try_into().unwrap();
    assert!(folder.starts_with("lodestar-backup-"), "{folder}");
    let folder = backups.join(folder);
    assert_eq!(
        entries(&folder),
        ["README.txt", "config.toml", "lodestar.db", "seal.key"]
    );
    assert_eq!(get(&folder.join("lodestar.db"), "marker"), "live");
    // A restore's steps: rebuild the index, retire old sessions and keys.
    let readme = std::fs::read_to_string(folder.join("README.txt")).unwrap();
    assert!(readme.contains("lodestar reindex"), "{readme}");
    assert!(readme.contains("Sign out other sessions"), "{readme}");
    assert!(says.contains("lodestar reindex"), "{says}");
    assert_eq!(std::fs::read(folder.join("seal.key")).unwrap(), [7u8; 32]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("seal.key")), 0o600);
        assert_eq!(mode(&folder.join("lodestar.db")), 0o600);
    }
    // The store itself is untouched and still usable by its writer.
    set(&store, "marker", "after");
    drop(store);
    assert_eq!(data.marker(), "after");

    // --to puts it elsewhere, and auth.json comes along when it exists.
    std::fs::write(data.path().join("auth.json"), "{}").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let to = elsewhere.path().join("nested");
    status(&data.run(&["backup", "--to", to.to_str().unwrap()]), 0);
    let [folder] = entries(&to).try_into().unwrap();
    assert!(entries(&to.join(folder)).contains(&"auth.json".to_string()));
}

#[test]
fn backup_refusals() {
    let data = Data::new();
    let empty = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .args(["backup"])
        .env("LODESTAR_DATA_DIR", empty.path())
        .output()
        .unwrap();
    status(&out, 1);
    assert!(text(&out).contains("no store"), "{}", text(&out));
    assert!(entries(empty.path()).is_empty(), "nothing is created");

    data.journal();
    let out = data.run(&["backup"]);
    status(&out, 3);
    assert!(text(&out).contains("rollback.json"), "{}", text(&out));
    assert!(!data.path().join("backups").exists());
}

/// A snapshot as a migration takes it, then a change after it.
fn with_snapshot(data: &Data) -> PathBuf {
    let snapshot = data.path().join("lodestar.pre-v99.db");
    let store = data.open();
    store
        .connection()
        .execute("VACUUM INTO ?1", [snapshot.to_str().unwrap()])
        .unwrap();
    set(&store, "marker", "second");
    drop(store);
    snapshot
}

#[test]
fn rollback_lists_and_restores_keeping_a_copy() {
    let data = Data::new();
    let out = data.run(&["rollback"]);
    status(&out, 0);
    assert!(
        text(&out).contains("No migration snapshots"),
        "{}",
        text(&out)
    );

    let snapshot = with_snapshot(&data);
    std::fs::create_dir_all(data.path().join("index/v1-t1")).unwrap();
    let out = data.run(&["rollback"]);
    status(&out, 0);
    assert!(text(&out).contains("lodestar.pre-v99.db"), "{}", text(&out));
    assert_eq!(data.marker(), "second", "listing changes nothing");

    let out = data.run(&["rollback", "v99", "--yes"]);
    status(&out, 0);
    assert_eq!(data.marker(), "first");
    assert!(snapshot.exists(), "the snapshot is kept");
    let names = entries(data.path());
    let kept = names
        .iter()
        .find(|n| n.starts_with("lodestar.before-rollback-"))
        .unwrap_or_else(|| panic!("{names:?}"));
    assert_eq!(get(&data.path().join(kept), "marker"), "second");
    assert!(!data.path().join("index").exists());
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("index.before-rollback-")),
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n.ends_with(".tmp")), "{names:?}");
    // The restored store opens and upgrades as usual.
    let store = data.open();
    set(&store, "marker", "third");
}

#[test]
fn rollback_refusals_change_nothing() {
    let data = Data::new();
    with_snapshot(&data);
    std::fs::write(data.path().join("lodestar.pre-v98.db"), b"not a database").unwrap();

    // No terminal and no --yes.
    let out = data.run(&["rollback", "v99"]);
    status(&out, 3);
    assert!(text(&out).contains("--yes"), "{}", text(&out));
    // The store is open (the server is running).
    let store = data.open();
    let out = data.run(&["rollback", "v99", "--yes"]);
    status(&out, 3);
    assert!(
        text(&out).contains("open in another process"),
        "{}",
        text(&out)
    );
    drop(store);
    // Not a snapshot of ours: names only, never paths.
    let outside = data.path().join("x").join("lodestar.pre-v99.db");
    status(
        &data.run(&["rollback", outside.to_str().unwrap(), "--yes"]),
        1,
    );
    status(&data.run(&["rollback", "v7", "--yes"]), 1);
    // A damaged snapshot.
    let out = data.run(&["rollback", "lodestar.pre-v98.db", "--yes"]);
    status(&out, 1);
    assert!(text(&out).contains("fails its check"), "{}", text(&out));
    // B-update's journal.
    data.journal();
    status(&data.run(&["rollback", "v99", "--yes"]), 3);
    status(&data.run(&["rollback"]), 3);

    assert_eq!(data.marker(), "second");
    assert!(
        !entries(data.path())
            .iter()
            .any(|n| n.contains("before-rollback") || n.ends_with(".tmp")),
        "{:?}",
        entries(data.path())
    );
}

#[test]
fn vacuum_compacts_offline_only() {
    let data = Data::new();
    let store = data.open();
    let blob = vec![0x5au8; 64 << 10];
    for i in 0..64 {
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)",
                (format!("junk{i}"), &blob),
            )
            .unwrap();
    }
    store
        .connection()
        .execute("DELETE FROM settings WHERE key LIKE 'junk%'", [])
        .unwrap();

    let out = data.run(&["vacuum"]);
    status(&out, 3);
    assert!(
        text(&out).contains("open in another process"),
        "{}",
        text(&out)
    );
    drop(store);

    let before = std::fs::metadata(data.db()).unwrap().len();
    let out = data.run(&["vacuum"]);
    status(&out, 0);
    assert!(text(&out).contains("freed"), "{}", text(&out));
    let after = std::fs::metadata(data.db()).unwrap().len();
    assert!(after < before / 2, "{before} -> {after}");
    assert_eq!(data.marker(), "first");
    assert!(!data.path().join("lodestar.db.vacuum.tmp").exists());
    // Settings that only a fresh file can change carry over.
    let store = data.open();
    let pragma = |p: &str| -> i64 {
        store
            .connection()
            .query_row(&format!("PRAGMA {p}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(pragma("page_size"), 16384);
    assert_eq!(pragma("auto_vacuum"), 2, "incremental");
    drop(store);

    data.journal();
    status(&data.run(&["vacuum"]), 3);
}

#[test]
fn rollup_repair_recounts_offline_only() {
    let data = Data::new();
    let store = data.open();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    // Two torrents stored an hour ago whose rollups a crash lost.
    store
        .connection()
        .execute_batch(&format!(
            "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count, file_count,
                 info_size, flags, discovered_at, metadata_at, last_seen_at, first_source)
             VALUES (1, randomblob(20), 'a', 0, 0, 0, 0, 0, 0, {t}, {t}, {t}, 0),
                    (2, randomblob(20), 'b', 0, 0, 0, 0, 0, 0, {t}, {t}, {t}, 0);",
            t = now - 3600
        ))
        .unwrap();
    let out = data.run(&["rollup", "--repair"]);
    status(&out, 3);
    assert!(
        text(&out).contains("open in another process"),
        "{}",
        text(&out)
    );
    drop(store);

    let out = data.run(&["rollup", "--repair"]);
    status(&out, 0);
    assert!(
        text(&out).contains("stored counts raised"),
        "{}",
        text(&out)
    );
    let stored = || -> i64 {
        Store::open_reader(data.db(), StoreConfig::default())
            .unwrap()
            .connection()
            .query_row(
                "SELECT coalesce(sum(count), 0) FROM cohort_hour WHERE stage = 4",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(stored(), 2);
    // Again: nothing to raise.
    let out = data.run(&["rollup", "--repair", "--since", "400d"]);
    status(&out, 0);
    assert!(text(&out).contains("nothing changed"), "{}", text(&out));
    assert_eq!(stored(), 2);
    assert_eq!(data.marker(), "first");

    status(&data.run(&["rollup"]), 2);
    status(&data.run(&["rollup", "--repair", "--since", "90"]), 2);
    data.journal();
    status(&data.run(&["rollup", "--repair"]), 3);
}

#[test]
fn reindex_marks_the_index_offline() {
    let data = Data::new();
    let out = data.run(&["stats", "--json"]);
    status(&out, 0);
    let stats: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let version = stats["index"]["version"].as_str().unwrap().to_string();
    let index = data.path().join("index");
    std::fs::create_dir_all(index.join(&version)).unwrap();
    std::fs::write(index.join(&version).join("seg"), b"x").unwrap();

    let store = data.open();
    let out = data.run(&["reindex"]);
    status(&out, 3);
    assert!(index.join(&version).exists());
    drop(store);

    let out = data.run(&["reindex"]);
    status(&out, 0);
    assert!(text(&out).contains("marked for rebuild"), "{}", text(&out));
    assert!(!index.join(&version).exists());
    assert!(index.join(format!("{version}.trash")).exists());
    let out = data.run(&["reindex"]);
    status(&out, 0);
    assert!(text(&out).contains("no search index yet"), "{}", text(&out));

    data.journal();
    status(&data.run(&["reindex"]), 3);
    let empty = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lodestar"))
        .args(["reindex"])
        .env("LODESTAR_DATA_DIR", empty.path())
        .output()
        .unwrap();
    status(&out, 1);
}

#[test]
fn stats_read_while_running() {
    let data = Data::new();
    let store = data.open();
    let out = data.run(&["stats", "--json"]);
    status(&out, 0);
    let stats: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stats["store"]["torrents"], 0);
    assert!(stats["store"]["schema"].as_i64().unwrap() > 0);
    assert_eq!(stats["index"]["state"], "missing");
    assert_eq!(stats["server_running"], false);
    assert!(stats["filesystem"]["kind"].is_string());
    let out = data.run(&["stats"]);
    status(&out, 0);
    assert!(text(&out).contains("Torrents    0"), "{}", text(&out));
    set(&store, "marker", "still writable");
    drop(store);

    data.journal();
    status(&data.run(&["stats"]), 3);
}

#[test]
fn bad_arguments_exit_2() {
    let data = Data::new();
    status(&data.run(&["frobnicate"]), 2);
    status(&data.run(&["vacuum", "--yes"]), 2);
    let out = data.run(&["--help"]);
    status(&out, 0);
    for command in [
        "serve", "backup", "rollback", "vacuum", "reindex", "stats", "rollup",
    ] {
        assert!(text(&out).contains(command), "{}", text(&out));
    }
}

/// Started as root, the maintenance commands drop to PUID/PGID first, so
/// nothing they write in the data folder is root's.
#[cfg(target_os = "linux")]
#[test]
fn maintenance_runs_as_puid() {
    use std::os::unix::fs::MetadataExt;
    if !rustix::process::geteuid().is_root() {
        eprintln!("skipping: the PUID/PGID drop only happens when started as root");
        return;
    }
    let data = Data::new();
    with_snapshot(&data);
    let as_puid = |args: &[&str]| {
        data.command(args)
            .env("PUID", "4242")
            .env("PGID", "4343")
            .output()
            .unwrap()
    };
    status(&as_puid(&["backup"]), 0);
    status(&as_puid(&["rollback", "v99", "--yes"]), 0);
    status(&as_puid(&["vacuum"]), 0);
    status(&as_puid(&["stats"]), 0);
    let mut stack = vec![data.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let m = std::fs::symlink_metadata(e.path()).unwrap();
            assert_eq!((m.uid(), m.gid()), (4242, 4343), "{}", e.path().display());
            if m.is_dir() {
                stack.push(e.path());
            }
        }
    }
    assert_eq!(data.marker(), "first");
}

/// While B-update's journal exists, nothing opens the store: `serve
/// --child`, `import-bitmagnet` and every maintenance command refuse
/// (exit 3), and the supervisor (`serve` on Unix) finishes it before it
/// runs anything; one it can't read stops it.
#[test]
fn store_openers_refuse_during_an_update_rollback() {
    let data = Data::new();
    data.journal();
    // The store opener is `serve --child` on Unix, plain `serve` on
    // Windows (where `--child` is refused as a bad argument).
    let serve: &[&str] = if cfg!(unix) {
        &["serve", "--child"]
    } else {
        &["serve"]
    };
    for args in [
        serve,
        &["import-bitmagnet", "--host", "localhost"],
        &["stats"],
        &["reindex"],
        &["vacuum"],
        &["rollup", "--repair"],
        &["backup"],
        &["rollback"],
    ] {
        let out = data.run(args);
        status(&out, 3);
        assert!(text(&out).contains("rollback"), "{args:?}: {}", text(&out));
    }
    #[cfg(unix)]
    {
        let out = data.run(&["serve"]);
        status(&out, 1);
        assert!(text(&out).contains("rollback journal"), "{}", text(&out));
    }
    #[cfg(not(unix))]
    status(&data.run(&["serve", "--child"]), 2);
    assert_eq!(data.marker(), "first");
}

/// Starts a program that may be a copy just written. Another test's child,
/// forked while the copy was being written, holds it open for writing until
/// it starts its own program, and Linux refuses to start it meanwhile
/// (`ETXTBSY`): only that is tried again, for up to 20 s.
#[cfg(unix)]
fn spawn_fresh(c: &mut Command) -> std::io::Result<std::process::Child> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match c.spawn() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            started => return started,
        }
    }
}

/// Runs `lodestar <args>` in `cwd` with no data folder variable but those
/// in `env`, and waits for it to exit, failing past a deadline (a `serve`
/// that wasn't refused keeps serving). `unprivileged`: as an account of
/// its own when the test runs as root, from a copy of the binary that
/// account can run; `None` when this system can't start one (a rootless
/// container), with a note. Otherwise as the test runs, staying root.
#[cfg(unix)]
fn exits(cwd: &Path, args: &[&str], env: &[(&str, &Path)], unprivileged: bool) -> Option<Output> {
    use std::os::unix::process::CommandExt;
    let root = rustix::process::geteuid().is_root();
    let program = match unprivileged && root {
        true => {
            let copy = cwd.join("lodestar-under-test");
            std::fs::copy(env!("CARGO_BIN_EXE_lodestar"), &copy).unwrap();
            copy
        }
        false => PathBuf::from(env!("CARGO_BIN_EXE_lodestar")),
    };
    let mut c = Command::new(&program);
    c.args(args)
        .current_dir(cwd)
        .env_remove("LODESTAR_DATA_DIR")
        .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{}", test_port()))
        .env("LODESTAR_LOG", "warn")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match unprivileged {
        true => {
            c.env_remove("PUID").env_remove("PGID");
            if root {
                c.uid(65532).gid(65532);
            }
        }
        false => {
            c.env("PUID", "0")
                .env("PGID", "0")
                .env("LODESTAR_ALLOW_ROOT", "1");
        }
    }
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = match spawn_fresh(&mut c) {
        Ok(child) => child,
        Err(e) if unprivileged && matches!(e.raw_os_error(), Some(1 | 13 | 22)) => {
            eprintln!("skipping: can't start an unprivileged process here ({e})");
            return None;
        }
        Err(e) => panic!("starting {args:?}: {e}"),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("{args:?} didn't exit within 20 s: {}", text(&out));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Some(child.wait_with_output().unwrap())
}

/// `serve` refuses a data folder other accounts can write to that it
/// can't make owner-only, whether it's named or the implicit `data`.
#[cfg(unix)]
#[test]
fn serve_refuses_a_data_folder_others_can_write() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    let open = |dir: &Path| {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "not Lodestar's").unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    };
    let named = base.path().join("named");
    open(&named);
    let out = exits(
        base.path(),
        &["serve"],
        &[("LODESTAR_DATA_DIR", &named)],
        false,
    )
    .unwrap();
    status(&out, 3);
    assert!(
        text(&out).contains("lodestar serve: other accounts can change the data folder"),
        "{}",
        text(&out)
    );
    let implicit = base.path().join("data");
    open(&implicit);
    let out = exits(base.path(), &["serve"], &[], false).unwrap();
    status(&out, 3);
    assert!(
        text(&out).contains("lodestar serve: other accounts can change the data folder data"),
        "{}",
        text(&out)
    );
    for dir in [&named, &implicit] {
        let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o777, "left as it is");
    }
}

/// A data folder `serve` can't create fails the start, naming the folder;
/// it isn't a refusal.
#[cfg(unix)]
#[test]
fn a_data_folder_serve_cant_create_fails_the_start() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::write(base.path().join("file"), "in the way").unwrap();
    let data = base.path().join("file").join("data");
    let Some(out) = exits(
        base.path(),
        &["serve"],
        &[("LODESTAR_DATA_DIR", &data)],
        true,
    ) else {
        return;
    };
    status(&out, 1);
    assert!(
        text(&out).contains(&format!("creating {}", data.display())),
        "{}",
        text(&out)
    );
}

/// With no `--config`, the folder the data folder's own `config.toml` is
/// read from is judged ahead of that read: one Lodestar can't make
/// owner-only refuses `serve` and the offline commands, whatever the file
/// says.
#[cfg(unix)]
#[test]
fn the_implicit_config_folder_is_judged_ahead_of_its_read() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    let b = base.path();
    std::fs::set_permissions(b, std::fs::Permissions::from_mode(0o777)).unwrap();
    // Reached through a link, which Lodestar never makes owner-only.
    let open = b.join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    let elsewhere = b.join("elsewhere");
    std::fs::write(
        open.join("config.toml"),
        format!("data_dir = {:?}\n", elsewhere.to_str().unwrap()),
    )
    .unwrap();
    std::os::unix::fs::symlink(&open, b.join("data")).unwrap();
    for args in [&["serve"][..], &["vacuum"][..]] {
        let Some(out) = exits(b, args, &[], true) else {
            return;
        };
        status(&out, 3);
        assert!(
            text(&out).contains("other accounts can change the data folder"),
            "{args:?}: {}",
            text(&out)
        );
        assert!(!elsewhere.exists(), "{args:?}");
    }
}
