//! PUID/PGID on the real binary (src/privdrop.rs). These need root, as in
//! the container; run as anyone else they skip and say so.
#![cfg(target_os = "linux")]

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn root() -> bool {
    if rustix::process::geteuid().is_root() {
        true
    } else {
        eprintln!(
            "skipping: the PUID/PGID drop only happens when started as root; \
             run `sudo -E cargo test -p lodestar --test privdrop` to cover it"
        );
        false
    }
}

mod common;

fn lodestar(data: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lodestar"));
    c.env_clear()
        .env("LODESTAR_DATA_DIR", data)
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_PORT", "0")
        .env("LODESTAR_LOG", "info");
    c
}

fn owner(p: &Path) -> (u32, u32) {
    let m = std::fs::symlink_metadata(p).unwrap();
    (m.uid(), m.gid())
}

fn field<'a>(status: &'a str, key: &str) -> &'a str {
    status
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .unwrap_or_else(|| panic!("no {key} in {status}"))
        .trim()
}

/// Runs a command that should fail before serving; one that starts
/// serving instead is killed, so the test fails rather than hangs.
fn refused(mut c: Command) -> String {
    let mut child = c
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let log = std::thread::spawn(move || std::io::read_to_string(stderr).unwrap_or_default());
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "expected a refusal, but it kept running: {}",
                log.join().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    log.join().unwrap()
}

#[test]
fn drops_to_puid_and_pgid_before_anything_runs() {
    if !root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(data.join("index")).unwrap();
    std::fs::write(data.join("index/old"), b"").unwrap();
    let outside = tmp.path().join("outside");
    std::fs::write(&outside, b"").unwrap();
    symlink(&outside, data.join("link")).unwrap();
    // The data directory sits under the tempdir, which must be traversable.
    std::fs::set_permissions(tmp.path(), PermissionsExt::from_mode(0o755)).unwrap();

    let mut child = lodestar(&data)
        .env("PUID", "4242")
        .env("PGID", "4343")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let stderr = child.stderr.take().unwrap();
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let log = std::thread::spawn(move || {
        use std::io::BufRead;
        let mut all = String::new();
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(port) = common::serving_port(&line) {
                let _ = port_tx.send(port);
            }
            all.push_str(&line);
            all.push('\n');
        }
        all
    });

    let start = Instant::now();
    let mut port = 0;
    while port == 0 || std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        if port == 0 {
            port = port_rx.try_recv().unwrap_or(0);
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "server didn't come up"
        );
        assert!(child.try_wait().unwrap().is_none(), "lodestar exited");
        std::thread::sleep(Duration::from_millis(100));
    }

    // Every thread, the runtime's included, runs as 4242:4343 with no
    // groups or capabilities, so setuid(0) can't succeed: the
    // supervisor's (one thread) and its child's, which does the work
    // (B-update, §12.2).
    let threads = |pid: &str| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(format!("/proc/{pid}/task"))
            .map(|r| r.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    };
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
    let child_pid = children
        .split_whitespace()
        .next()
        .expect("the supervisor's child");
    let mut tasks = threads(&pid.to_string());
    let child_tasks = threads(child_pid);
    assert!(
        child_tasks.len() > 1,
        "expected the child's runtime threads"
    );
    tasks.extend(child_tasks);
    for task in &tasks {
        let status = std::fs::read_to_string(task.join("status")).unwrap();
        assert_eq!(field(&status, "Uid"), "4242\t4242\t4242\t4242", "{task:?}");
        assert_eq!(field(&status, "Gid"), "4343\t4343\t4343\t4343", "{task:?}");
        assert_eq!(field(&status, "Groups"), "", "{task:?}");
        assert_eq!(field(&status, "NoNewPrivs"), "1", "{task:?}");
        for cap in ["CapPrm", "CapEff", "CapAmb"] {
            assert!(
                field(&status, cap).bytes().all(|b| b == b'0'),
                "{task:?} {cap}"
            );
        }
    }

    // The data directory and what was in it are the new account's; the
    // file behind the symlink isn't.
    for p in ["", "index", "index/old", "link", "lodestar.db"] {
        assert_eq!(owner(&data.join(p)), (4242, 4343), "{p}");
    }
    assert_eq!(owner(&outside), (0, 0));

    // The health check drops too, and doesn't need to write anything.
    let check = lodestar(&data)
        .env("LODESTAR_HTTP_BIND", format!("127.0.0.1:{port}"))
        .env("PUID", "4242")
        .env("PGID", "4343")
        .arg("healthcheck")
        .status()
        .unwrap();
    assert!(check.success());

    assert!(
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    let status = child.wait().unwrap();
    let log = log.join().unwrap();
    assert!(status.success(), "{log}");
    assert!(
        log.contains("dropped root: running as the target account"),
        "{log}"
    );
    assert!(log.contains("uid=4242 gid=4343"), "{log}");
    assert!(
        log.contains("was owned by another account") && log.contains("from_uid=0 from_gid=0"),
        "{log}"
    );
}

#[test]
fn bad_ids_and_symlinked_data_dirs_stop_start_up() {
    if !root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    for (puid, pgid, says) in [
        ("0", "100", "LODESTAR_ALLOW_ROOT=1"),
        ("99", "0", "LODESTAR_ALLOW_ROOT=1"),
        ("nobody", "100", "not a number"),
        ("-1", "100", "not a number"),
        ("4294967295", "100", "reserved"),
    ] {
        let mut c = lodestar(&data);
        c.env("PUID", puid).env("PGID", pgid);
        let e = refused(c);
        assert!(e.contains(says), "{puid}:{pgid}: {e}");
        // Nothing was created or changed before the refusal.
        assert!(!data.exists());
    }

    // A folder of someone else's that isn't Lodestar's is left alone.
    let foreign = tmp.path().join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("keep"), b"").unwrap();
    let e = refused(lodestar(&foreign));
    assert!(e.contains("doesn't look like Lodestar's"), "{e}");
    assert_eq!(owner(&foreign.join("keep")), (0, 0));

    // The new account can't get through a 0700 root-owned parent.
    let locked = tmp.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o700)).unwrap();
    let e = refused(lodestar(&locked.join("data")));
    assert!(e.contains("a parent folder doesn't let it in"), "{e}");

    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    symlink(&real, &data).unwrap();
    let e = refused(lodestar(&data));
    assert!(e.contains("symlink"), "{e}");
    assert_eq!(owner(&real), (0, 0));
}

/// The server on `data` as 1500:100 from the start (`docker run --user`).
fn as_user(data: &Path) -> Command {
    user(&lodestar(data))
}

/// `plain`, as 1500:100 from the start.
fn user(plain: &Command) -> Command {
    let mut c = Command::new("setpriv");
    c.args(["--reuid=1500", "--regid=100", "--clear-groups"])
        .arg(plain.get_program())
        .args(plain.get_args());
    envs(&mut c, plain);
    c
}

/// Gives `c` the environment of `plain` alone, in a container's words.
fn envs(c: &mut Command, plain: &Command) {
    c.env_clear().env("LODESTAR_DEPLOYMENT", "docker");
    for (k, v) in plain.get_envs() {
        if let Some(v) = v {
            c.env(k, v);
        }
    }
}

fn has_setpriv() -> bool {
    let has = Command::new("setpriv").arg("--version").output().is_ok();
    if !has {
        eprintln!("skipping: needs setpriv (util-linux)");
    }
    has
}

/// A folder `name` in `tmp` of `owner`, with mode `mode`.
fn folder(tmp: &Path, name: &str, owner: (u32, u32), mode: u32) -> std::path::PathBuf {
    let dir = tmp.join(name);
    std::fs::create_dir(&dir).unwrap();
    std::os::unix::fs::chown(&dir, Some(owner.0), Some(owner.1)).unwrap();
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(mode)).unwrap();
    dir
}

/// A file in `dir`, made if it's missing, that has another name in `tmp`.
fn hard_link_in(tmp: &Path, dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let elsewhere = tmp.join("elsewhere");
    std::fs::write(&elsewhere, b"").unwrap();
    std::fs::hard_link(&elsewhere, dir.join("a")).unwrap();
}

/// A temporary folder any user can enter.
fn open_tmp() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), PermissionsExt::from_mode(0o755)).unwrap();
    tmp
}

/// Wherever the data folder's owner stops a start, the message says whose
/// it is, who needs it and what to run, and no owner is changed.
#[test]
fn a_wrong_owner_is_named_with_the_command_that_fixes_it() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let t = tmp.path();
    let theirs = folder(t, "theirs", (4242, 4343), 0o755);
    let closed = folder(t, "closed", (4242, 4343), 0o700);
    let roots = folder(t, "roots", (0, 0), 0o755);
    for (dir, found, chown) in [
        (&theirs, "4242:4343", "chown -R"),
        (&roots, "0:0", "chown -R"),
        (&t.join("missing"), "0:0", "chown"),
    ] {
        let e = refused(as_user(dir));
        assert!(
            e.contains(&format!("belongs to another user ({found})")),
            "{e}"
        );
        for part in [
            dir.to_str().unwrap(),
            "1500:100",
            "PUID to 1500 and PGID to 100",
            &format!("{chown} 1500:100 /path/to/data"),
            &format!("{chown} 1500:100 /mnt/cache/appdata/lodestar"),
            "not on appdata or a whole share",
        ] {
            assert!(e.contains(part), "{part}: {e}");
        }
    }
    assert_eq!(owner(&theirs), (4242, 4343));
    assert_eq!(owner(&roots), (0, 0));
    // What the closed one holds can't be read, and a file with another name
    // elsewhere is seen: the reason and what to look at, and no command.
    std::fs::write(closed.join("theirs"), b"").unwrap();
    let linked = folder(t, "linked", (0, 0), 0o755);
    hard_link_in(t, &linked.join("index"));
    for (dir, found) in [(&closed, "4242:4343"), (&linked, "0:0")] {
        let e = refused(as_user(dir));
        for part in [found, "PUID to 1500", "sudo ls -lA /path/to/data"] {
            assert!(e.contains(part), "{part}: {e}");
        }
        assert!(!e.contains("chown"), "{e}");
    }
    // One above it is closed.
    let e = refused(as_user(&closed.join("below")));
    assert!(e.contains("can't be reached"), "{e}");
    assert!(
        e.contains(closed.to_str().unwrap()) && !e.contains("chown"),
        "{e}"
    );

    // Someone else's files in it: no command.
    std::fs::write(theirs.join("a"), b"").unwrap();
    std::fs::write(theirs.join("b"), b"").unwrap();
    let mut started_as_root = lodestar(&theirs);
    started_as_root.env("PUID", "1500").env("PGID", "100");
    for c in [as_user(&theirs), started_as_root] {
        let e = refused(c);
        for part in ["4242:4343", "1500:100", "entries: 2", "empty folder"] {
            assert!(e.contains(part), "{part}: {e}");
        }
        assert!(!e.contains("chown"), "{e}");
    }
    assert_eq!(owner(&theirs), (4242, 4343));
}

/// Root that may switch users but not change owners (`cap_drop: ALL` with
/// only SETUID and SETGID given back).
#[test]
fn a_hand_over_that_isnt_allowed_says_so() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    for (mode, linked) in [(0o755, false), (0o755, true), (0o700, false)] {
        let name = format!("m{mode:o}{linked}");
        let data = folder(tmp.path(), &name, (4242, 4343), mode);
        if linked {
            hard_link_in(tmp.path(), &data.join("index"));
        }
        let mut plain = lodestar(&data);
        plain.env("PUID", "1500").env("PGID", "100");
        let mut c = Command::new("setpriv");
        c.args(["--bounding-set=-all,+setuid,+setgid", "--inh-caps=-all"])
            .arg(plain.get_program());
        envs(&mut c, &plain);
        let e = refused(c);
        for part in ["(4242:4343)", "wasn't allowed to give it to 1500:100"] {
            assert!(e.contains(part), "{part}: {e}");
        }
        // Closed, it can't be looked into; a file has another name elsewhere.
        for part in ["sudo chown -R 1500:100 /path/to/data", "add CHOWN back"] {
            assert_eq!(e.contains(part), mode == 0o755 && !linked, "{part}: {e}");
        }
        assert_eq!(owner(&data), (4242, 4343));
    }
}

/// A worker takes no folder over: its own, of another user's, is refused
/// with the command for the worker's folder, never the main Lodestar's.
#[test]
fn a_workers_folder_is_named_as_the_workers() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "worker", (99, 100), 0o755);
    std::fs::create_dir(data.join("cluster")).unwrap();
    let worker = || {
        let mut c = lodestar(&data);
        c.arg("worker").env("LODESTAR_DEPLOYMENT", "docker");
        c
    };
    let mut by_puid = worker();
    by_puid.env("PUID", "1500").env("PGID", "100");
    for c in [by_puid, user(&worker())] {
        let e = refused(c);
        for part in [
            "belongs to another user (99:100), and the worker runs as 1500:100",
            "chown -R 1500:100 /mnt/cache/appdata/lodestar-worker\n",
        ] {
            assert!(e.contains(part), "{part}: {e}");
        }
        assert!(
            !e.contains("appdata/lodestar\n") && !e.contains("over itself"),
            "{e}"
        );
    }
    // A file in it with another name elsewhere: no command.
    hard_link_in(tmp.path(), &data.join("cluster"));
    let mut by_puid = worker();
    by_puid.env("PUID", "1500").env("PGID", "100");
    for c in [by_puid, user(&worker())] {
        let e = refused(c);
        assert!(e.contains("(99:100)") && !e.contains("chown"), "{e}");
    }
    assert_eq!(owner(&data), (99, 100));
}

/// Files another user owns, in a folder that's right (copied or restored
/// by root): the files are named, and stay as they are.
#[test]
fn files_of_another_users_are_named() {
    if !root() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "data", (1500, 100), 0o700);
    let db = data.join("lodestar.db");
    drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
    std::fs::set_permissions(&db, PermissionsExt::from_mode(0o600)).unwrap();
    let start = || {
        let mut c = lodestar(&data);
        c.env("PUID", "1500")
            .env("PGID", "100")
            .env("LODESTAR_DEPLOYMENT", "docker");
        refused(c)
    };
    let e = start();
    for part in [
        "lodestar.db in the data folder",
        "(0:0)",
        "runs as 1500:100",
        "sudo chown -h 1500:100 /path/to/data/lodestar.db",
        "/mnt/cache/appdata/lodestar/lodestar.db",
    ] {
        assert!(e.contains(part), "{part}: {e}");
    }
    assert!(!e.contains("chown -R"), "{e}");
    assert_eq!(owner(&db), (0, 0));

    // The key beside it, once the database is right.
    std::os::unix::fs::chown(&db, Some(1500), Some(100)).unwrap();
    let key = data.join("seal.key");
    std::os::unix::fs::chown(&key, Some(0), Some(0)).unwrap();
    std::fs::create_dir_all(data.join("bin")).unwrap();
    std::os::unix::fs::chown(data.join("bin"), Some(0), Some(0)).unwrap();
    std::fs::set_permissions(data.join("bin"), PermissionsExt::from_mode(0o700)).unwrap();
    let e = start();
    assert!(
        e.contains("sudo chown -h 1500:100 /path/to/data/seal.key\n"),
        "{e}"
    );
    assert!(e.contains("fix the whole folder"), "{e}");
}

/// A folder of 1500:100's with a database of its own, and `start`, which
/// runs the server on it with PUID and PGID until it's refused.
fn right_folder(tmp: &Path) -> (std::path::PathBuf, impl Fn() -> String + use<>) {
    let data = folder(tmp, "data", (1500, 100), 0o700);
    let db = data.join("lodestar.db");
    drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
    for f in std::fs::read_dir(&data).unwrap() {
        std::os::unix::fs::chown(f.unwrap().path(), Some(1500), Some(100)).unwrap();
    }
    let dir = data.clone();
    let start = move || {
        let mut c = lodestar(&dir);
        c.env("PUID", "1500")
            .env("PGID", "100")
            .env("LODESTAR_DEPLOYMENT", "docker");
        refused(c)
    };
    (data, start)
}

/// Each file that a restore by root can leave closed, alone: `config.toml`
/// and `auth.json` can't be read, and a database that can be read still
/// can't be written.
#[test]
fn each_closed_file_is_named_on_its_own() {
    if !root() {
        return;
    }
    for (name, mode) in [
        ("config.toml", 0o600),
        ("auth.json", 0o600),
        ("seal.key", 0o600),
        ("lodestar.db", 0o644),
    ] {
        let tmp = open_tmp();
        let (data, start) = right_folder(tmp.path());
        let file = data.join(name);
        if !file.exists() {
            std::fs::write(&file, b"").unwrap();
        }
        std::os::unix::fs::chown(&file, Some(0), Some(0)).unwrap();
        std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
        let e = start();
        for part in [
            format!("{name} in the data folder {} belongs to", data.display()),
            "another user (0:0), and Lodestar runs as 1500:100".into(),
            format!("sudo chown -h 1500:100 /path/to/data/{name}\n"),
        ] {
            assert!(e.contains(&part), "{part}: {e}");
        }
        assert_eq!(owner(&file), (0, 0));
    }
}

/// A link where a file of Lodestar's should be, of either kind, never gets
/// a command: what it leads to may be anything. Nor does a linked folder
/// count as someone else's.
#[test]
fn a_link_among_the_files_never_gets_a_command() {
    if !root() {
        return;
    }
    let tmp = open_tmp();
    let (data, start) = right_folder(tmp.path());
    let target = tmp.path().join("target");
    std::fs::write(&target, b"").unwrap();
    std::fs::set_permissions(&target, PermissionsExt::from_mode(0o600)).unwrap();
    let db = data.join("lodestar.db");
    for hard in [false, true] {
        let _ = std::fs::remove_file(&db);
        if hard {
            std::fs::hard_link(&target, &db).unwrap();
        } else {
            symlink(&target, &db).unwrap();
        }
        let e = start();
        assert!(e.contains("lodestar.db in the data folder"), "{e}");
        assert!(e.contains("can give away what it leads to"), "{e}");
        assert!(!e.contains("chown"), "{e}");
        assert_eq!(owner(&target), (0, 0));
    }

    let tmp = open_tmp();
    let (data, start) = right_folder(tmp.path());
    let config = data.join("config.toml");
    std::fs::write(&config, b"").unwrap();
    std::fs::set_permissions(&config, PermissionsExt::from_mode(0o600)).unwrap();
    let elsewhere = folder(tmp.path(), "elsewhere", (0, 0), 0o700);
    symlink(&elsewhere, data.join("bin")).unwrap();
    let e = start();
    assert!(e.contains("chown -h 1500:100"), "{e}");
    assert!(!e.contains("whole folder"), "{e}");
}

/// A pipe where `config.toml` should be stops the start, never hangs it.
#[test]
fn a_pipe_for_a_config_never_hangs_the_start() {
    if !root() {
        return;
    }
    let tmp = open_tmp();
    let (data, start) = right_folder(tmp.path());
    let pipe = data.join("config.toml");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let e = start();
    assert!(e.contains("config.toml") && !e.contains("chown"), "{e}");
}

/// The other commands say it too, a worker's own `config.toml` included.
#[test]
fn every_command_names_a_closed_config() {
    if !root() || !has_setpriv() {
        return;
    }
    for args in [&["vacuum"][..], &["stats"], &["worker"]] {
        let tmp = open_tmp();
        let (data, _) = right_folder(tmp.path());
        if args == ["worker"] {
            std::fs::remove_file(data.join("lodestar.db")).unwrap();
        }
        let config = data.join("config.toml");
        std::fs::write(&config, b"").unwrap();
        std::fs::set_permissions(&config, PermissionsExt::from_mode(0o600)).unwrap();
        let mut c = lodestar(&data);
        c.args(args);
        let e = refused(user(&c));
        let who = match args {
            ["worker"] => "the worker",
            _ => "Lodestar",
        };
        for part in [
            "config.toml in the data folder",
            &format!("and {who} runs as 1500:100"),
            "sudo chown -h 1500:100 /path/to/data/config.toml\n",
        ] {
            assert!(e.contains(part), "{args:?}, {part}: {e}");
        }
    }
}

/// `script` under `unshare` with `args`, its `$0` the data folder, then the
/// server; `None` where this machine doesn't allow it.
fn unshared(args: &[&str], script: &str, data: &Path) -> Option<Command> {
    let ok = Command::new("unshare")
        .args(args)
        .args(["sh", "-c", script])
        .arg(data)
        .arg("true")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipping: unshare {args:?} isn't allowed here");
        return None;
    }
    let plain = lodestar(data);
    let mut c = Command::new("unshare");
    c.args(args)
        .args(["sh", "-c", script])
        .arg(data)
        .arg(plain.get_program());
    envs(&mut c, &plain);
    c.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    Some(c)
}

/// On a read-only mount no owner is at fault, and none is named to change.
#[test]
fn a_read_only_mount_isnt_blamed_on_an_owner() {
    if !root() || !has_setpriv() {
        return;
    }
    let script = "mount --bind \"$0\" \"$0\" && mount -o remount,ro,bind \"$0\" && \
                  exec setpriv --reuid=1500 --regid=100 --clear-groups \"$@\"";
    let tmp = open_tmp();
    for (name, uid) in [("roots", 0), ("theirs", 4242)] {
        let data = folder(tmp.path(), name, (uid, uid), 0o755);
        let Some(c) = unshared(&["--mount"], script, &data) else {
            return;
        };
        let e = refused(c);
        assert!(!e.contains("chown"), "{e}");
        // Another user's is refused as ever, and says both.
        assert_eq!(e.contains("belongs to"), uid != 0, "{e}");
        assert_eq!(e.contains("mounted read-only"), uid != 0, "{e}");
    }
}

/// Where user numbers are mapped, the start says so and gives no command.
#[test]
fn a_start_with_mapped_users_gets_no_command() {
    if !root() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "theirs", (4242, 4343), 0o755);
    let args = ["--user", "--map-user=1500", "--map-group=100"];
    let Some(c) = unshared(&args, "exec \"$@\"", &data) else {
        return;
    };
    let e = refused(c);
    for part in ["belongs to another user", "may not be the server's own"] {
        assert!(e.contains(part), "{part}: {e}");
    }
    assert!(e.contains("PUID to 1500") && !e.contains("chown"), "{e}");
}

/// The user decides, not the group: a file of Lodestar's own user that it
/// can't write isn't called another's.
#[test]
fn a_file_of_the_right_user_is_never_anothers() {
    if !root() {
        return;
    }
    let tmp = open_tmp();
    let (data, start) = right_folder(tmp.path());
    let db = data.join("lodestar.db");
    std::os::unix::fs::chown(&db, Some(1500), Some(0)).unwrap();
    std::fs::set_permissions(&db, PermissionsExt::from_mode(0o400)).unwrap();
    let e = start();
    assert!(!e.contains("belongs to") && !e.contains("chown"), "{e}");
}

/// Root that lost its rights (`cap_drop: ALL`) isn't told to give the
/// files to root.
#[test]
fn root_without_its_rights_is_never_told_to_take_the_files() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "data", (0, 0), 0o700);
    let db = data.join("lodestar.db");
    drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
    std::os::unix::fs::chown(&db, Some(1500), Some(100)).unwrap();
    std::fs::set_permissions(&db, PermissionsExt::from_mode(0o600)).unwrap();
    let mut plain = lodestar(&data);
    plain
        .env("PUID", "0")
        .env("PGID", "0")
        .env("LODESTAR_ALLOW_ROOT", "1");
    let mut c = Command::new("setpriv");
    c.args(["--bounding-set=-all", "--inh-caps=-all"])
        .arg(plain.get_program());
    envs(&mut c, &plain);
    let e = refused(c);
    assert!(e.contains("lodestar.db") || e.contains("database"), "{e}");
    assert!(!e.contains("chown"), "{e}");
    assert_eq!(owner(&db), (1500, 100));
}

/// A worker says it too: for a folder it can't make, and for its own key.
#[test]
fn a_worker_names_its_parent_folder_and_its_key() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let worker = |data: &Path| {
        let mut c = lodestar(data);
        c.arg("worker");
        refused(user(&c))
    };
    let e = worker(&tmp.path().join("missing"));
    for part in [
        "doesn't exist, and the worker, running as 1500:100, can't make it",
        "mkdir -p /mnt/cache/appdata/lodestar-worker && chown 1500:100",
    ] {
        assert!(e.contains(part), "{part}: {e}");
    }
    let data = folder(tmp.path(), "worker", (1500, 100), 0o700);
    let key = data.join("secrets.key");
    std::fs::write(&key, [7; 32]).unwrap();
    std::fs::set_permissions(&key, PermissionsExt::from_mode(0o600)).unwrap();
    let cluster = data.join("cluster");
    std::fs::create_dir(&cluster).unwrap();
    std::fs::write(cluster.join("credentials"), b"x").unwrap();
    for p in [&cluster, &cluster.join("credentials")] {
        std::os::unix::fs::chown(p, Some(1500), Some(100)).unwrap();
    }
    let e = worker(&data);
    for part in [
        "secrets.key in the data folder",
        "and the worker runs as 1500:100",
        "/mnt/cache/appdata/lodestar-worker/secrets.key\n",
    ] {
        assert!(e.contains(part), "{part}: {e}");
    }
    assert_eq!(owner(&key), (0, 0));
}

/// Root without CAP_SETUID/CAP_SETGID (compose `cap_drop: ALL`): refused
/// before anything is changed, with what to do instead.
#[test]
fn root_without_setuid_stops_before_any_change() {
    if !root() {
        return;
    }
    if Command::new("setpriv").arg("--version").output().is_err() {
        eprintln!("skipping: needs setpriv (util-linux) to drop capabilities");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let mut c = Command::new("setpriv");
    c.args(["--bounding-set", "-setuid,-setgid", "--inh-caps", "-all"])
        .arg(env!("CARGO_BIN_EXE_lodestar"))
        .env_clear()
        .env("LODESTAR_DATA_DIR", &data)
        .env("LODESTAR_HTTP_BIND", common::ANY_PORT)
        .env("LODESTAR_DHT_PORT", "0");
    let e = refused(c);
    assert!(e.contains("without the SETUID/SETGID capabilities"), "{e}");
    assert!(e.contains("--user"), "{e}");
    assert_eq!(owner(&data), (0, 0));
}
