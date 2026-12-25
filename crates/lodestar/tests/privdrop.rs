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

/// A temporary folder any user can enter, with only root's folders above
/// it when this is root (`/tmp` is open to all).
fn open_tmp() -> tempfile::TempDir {
    let tmp = match root() {
        true => tempfile::tempdir_in("/var/lib").unwrap(),
        false => tempfile::tempdir().unwrap(),
    };
    std::fs::set_permissions(tmp.path(), PermissionsExt::from_mode(0o755)).unwrap();
    tmp
}

/// The folder Docker made as root gets the command that gives it to
/// Lodestar, and it works. No start changes an owner by itself.
#[test]
fn an_empty_folder_of_roots_gets_the_command_that_fixes_it() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "data", (0, 0), 0o755);
    let e = refused(as_user(&data));
    for part in [
        data.to_str().unwrap(),
        "belongs to another user (0:0), and Lodestar runs as 1500:100",
        "PUID to 1500 and PGID to 100",
        "Docker: sudo chown -h 1500:100 /path/to/data\n",
        "Unraid: chown -h 1500:100 /mnt/cache/appdata/lodestar\n",
    ] {
        assert!(e.contains(part), "{part}: {e}");
    }
    assert!(!e.contains("-R"), "{e}");
    assert_eq!(owner(&data), (0, 0));
    // The folder itself with a slash at the end is the same folder.
    assert!(refused(as_user(&data.join(""))).contains("chown -h"));
}

/// Anywhere else the message says whose it is and gives no command.
#[test]
fn no_other_folder_gets_a_command() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let t = tmp.path();
    let theirs = folder(t, "theirs", (4242, 4343), 0o755);
    let closed = folder(t, "closed", (0, 0), 0o700);
    let full = folder(t, "full", (0, 0), 0o755);
    std::fs::create_dir(full.join("index")).unwrap();
    let others = folder(t, "others", (4242, 4343), 0o755);
    std::fs::write(others.join("a"), b"").unwrap();
    let open = folder(t, "open", (0, 0), 0o777);
    let below = folder(&open, "data", (0, 0), 0o755);
    let real = folder(t, "real", (0, 0), 0o755);
    let link = t.join("link");
    symlink(&real, &link).unwrap();
    // As `/data/`: the slash would follow the link.
    let slash = t.join("link/");
    let above = t.join("above");
    symlink(t, &above).unwrap();
    for (dir, said) in [
        (&theirs, "(4242:4343)"),
        (&closed, "(0:0)"),
        (&full, "(0:0)"),
        (&others, "entries: 1"),
        (&below, "(0:0)"),
        (&link, "(0:0)"),
        (&slash, "(0:0)"),
        (&above.join("real"), "(0:0)"),
        (&t.join("missing"), "doesn't exist"),
        (&closed.join("below"), "can't be reached"),
    ] {
        let e = refused(as_user(dir));
        for part in [said, "belongs to another user", "1500:100", "More: https"] {
            assert!(e.contains(part), "{part}: {e}");
        }
        assert!(!e.contains("chown"), "{e}");
    }
    let mut started_as_root = lodestar(&others);
    started_as_root.env("PUID", "1500").env("PGID", "100");
    let e = refused(started_as_root);
    assert!(e.contains("entries: 1") && !e.contains("chown"), "{e}");
    assert_eq!(owner(&others), (4242, 4343));
}

/// Root that may switch users but not change owners (`cap_drop: ALL` with
/// only SETUID and SETGID given back).
#[test]
fn a_hand_over_that_isnt_allowed_says_so() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    for (of, command) in [((0, 0), true), ((4242, 4343), false)] {
        let data = folder(tmp.path(), &format!("of{}", of.0), of, 0o755);
        let mut plain = lodestar(&data);
        plain.env("PUID", "1500").env("PGID", "100");
        let mut c = Command::new("setpriv");
        c.args(["--bounding-set=-all,+setuid,+setgid", "--inh-caps=-all"])
            .arg(plain.get_program());
        envs(&mut c, &plain);
        let e = refused(c);
        assert!(e.contains("wasn't allowed to give it to 1500:100"), "{e}");
        assert_eq!(e.contains("sudo chown -h 1500:100 /path/to/data"), command);
        assert_eq!(e.contains("chown -"), command, "{e}");
        assert_eq!(owner(&data), of);
    }
}

/// A worker takes no folder over: its own, of another user's, is refused
/// as the worker's, and an empty one gets the worker's own command.
#[test]
fn a_workers_folder_is_named_as_the_workers() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "worker", (99, 100), 0o755);
    std::fs::create_dir(data.join("cluster")).unwrap();
    let mut worker = lodestar(&data);
    worker.arg("worker");
    let mut by_puid = lodestar(&data);
    by_puid
        .arg("worker")
        .env("LODESTAR_DEPLOYMENT", "docker")
        .env("PUID", "1500")
        .env("PGID", "100");
    for c in [by_puid, user(&worker)] {
        let e = refused(c);
        let said = "belongs to another user (99:100), and the worker runs as 1500:100";
        assert!(e.contains(said) && !e.contains("chown"), "{e}");
    }
    assert_eq!(owner(&data), (99, 100));

    let empty = folder(tmp.path(), "empty", (0, 0), 0o755);
    let mut worker = lodestar(&empty);
    worker.arg("worker");
    let e = refused(user(&worker));
    let command = "chown -h 1500:100 /mnt/cache/appdata/lodestar-worker\n";
    assert!(e.contains(command) && !e.contains("PUID"), "{e}");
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
        ] {
            assert!(e.contains(&part), "{part}: {e}");
        }
        assert!(!e.contains("chown"), "{e}");
        assert_eq!(owner(&file), (0, 0));
    }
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
        ] {
            assert!(e.contains(part), "{args:?}, {part}: {e}");
        }
        assert!(!e.contains("chown"), "{e}");
    }
}

/// The server on `data` through the shell's `script`, whose `$0` is the
/// folder and `$@` the server; `None` where this machine doesn't allow it.
fn through(script: &str, data: &Path) -> Option<Command> {
    let ok = Command::new("sh")
        .args(["-c", script])
        .arg(data)
        .arg("true")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("skipping: namespaces aren't allowed here");
        return None;
    }
    let plain = lodestar(data);
    let mut c = Command::new("sh");
    c.args(["-c", script]).arg(data).arg(plain.get_program());
    envs(&mut c, &plain);
    c.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    Some(c)
}

/// A folder that would get the command gets none on a read-only mount.
#[test]
fn a_read_only_mount_gets_no_command() {
    if !root() || !has_setpriv() {
        return;
    }
    let script = r#"exec unshare --mount sh -c '
        mount --bind "$0" "$0" && mount -o remount,ro,bind "$0" &&
        exec setpriv --reuid=1500 --regid=100 --clear-groups "$@"' "$0" "$@""#;
    let tmp = open_tmp();
    let data = folder(tmp.path(), "data", (0, 0), 0o755);
    assert!(refused(as_user(&data)).contains("chown"));
    let Some(c) = through(script, &data) else {
        return;
    };
    let e = refused(c);
    assert!(!e.contains("chown"), "{e}");
}

/// Nor does it where user numbers are mapped: they aren't the server's.
#[test]
fn a_start_with_mapped_users_gets_no_command() {
    if !root() || !has_setpriv() {
        return;
    }
    let tmp = open_tmp();
    let data = folder(tmp.path(), "data", (0, 0), 0o755);
    // The same numbers in there, but not all of them: only the map tells.
    let script = r#"unshare --user sh -c '
            while ! grep -q . /proc/self/uid_map; do :; done
            exec setpriv --reuid=1500 --regid=100 --clear-groups "$@"' "$0" "$@" &
        p=$!
        while [ "$(readlink /proc/$p/ns/user)" = "$(readlink /proc/self/ns/user)" ]; do :; done
        echo "0 0 65536" > /proc/$p/uid_map
        echo "0 0 65536" > /proc/$p/gid_map
        wait $p"#;
    assert!(refused(as_user(&data)).contains("chown"));
    let Some(c) = through(script, &data) else {
        return;
    };
    let e = refused(c);
    assert!(e.contains("belongs to another user (0:0)"), "{e}");
    assert!(!e.contains("chown"), "{e}");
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
    let said = "doesn't exist, and the worker, running as 1500:100, can't make it";
    assert!(e.contains(said) && !e.contains("chown"), "{e}");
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
