//! The Windows service's update and rollback steps for real
//! (X-win-service-smoke). The scenario runs in CI's `windows-service-smoke`
//! job only, as an administrator on a clean runner; it's `#[ignore]`d
//! everywhere else.
//!
//! The job builds three MSIs of the head, `<base>-smoke.1` to `.3`, with
//! the TEST ONLY public keys in `tests/fixtures/service-smoke/` copied over
//! `crates/update/keys/` first, so those binaries trust
//! `lodestar_update::testing::TestTrust` alone. Its seeds are public: the
//! binaries never leave the job (decisions file). Then this test:
//!
//! 1. installs `.1` by hand: the service runs it;
//! 2. stages `.2` exactly as the service's hand-over does (`msi::hand_over`:
//!    `<data>\updates\` holds the signed `manifest.json`, the update's MSI,
//!    the running version's MSI to keep, and `request.json` last), and
//!    starts the helper's scheduled task, as the service does: the real
//!    helper verifies, stops the service, runs `msiexec` through its copy,
//!    and `.2` passes probation;
//! 3. stages `.3` the same way and kills the service's process once `.3`
//!    runs in probation: the helper's 60 s hold sees it stopped, and rolls
//!    back to `.2` (the store first, then `.2`'s MSI from staging).
//!
//! After each step it checks the service's state and start type, the
//! program on disk, the store's schema, the helper's answer and journal,
//! `skipped` and the rollback marker. The service's own check and download
//! aren't driven here: the check reaches GitHub's `update-manifest` release
//! alone, so those stay with the fakes in `update::windows::check`.

use std::path::Path;

use lodestar_update::PublicKey;
use lodestar_update::testing::TestTrust;

/// The keys the smoke job builds with.
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/service-smoke");

/// A minisign `.pub` file, as `crates/update/keys/` holds them.
fn pub_file(key: &PublicKey) -> String {
    format!(
        "untrusted comment: minisign public key {}\n{}\n",
        key.id(),
        key.to_base64()
    )
}

/// The files the smoke job copies over `crates/update/keys/`: `TestTrust`'s
/// recovery, release and freshness keys, and no key statements.
fn fixture_files() -> Vec<(&'static str, String)> {
    let t = TestTrust::default();
    vec![
        ("lodestar-recovery.pub", pub_file(&t.recovery.public())),
        ("lodestar-release.pub", pub_file(&t.release.public())),
        ("lodestar-freshness.pub", pub_file(&t.freshness.public())),
        ("statements.json", "[]\n".to_string()),
    ]
}

/// The fixtures are `TestTrust`'s public keys (what the smoke signs with),
/// they parse as the embedded keys do, and none is a real key: the real
/// ones in `packaging/keys/` are never swapped, even in the smoke job.
#[test]
fn the_fixture_keys_are_test_trusts_and_never_the_real_ones() {
    let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/keys");
    for (name, want) in fixture_files() {
        let got = std::fs::read_to_string(Path::new(FIXTURES).join(name))
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(got, want, "{name}");
        if name.ends_with(".pub") {
            let key = PublicKey::from_file(&got).unwrap();
            let real = std::fs::read_to_string(real.join(name)).unwrap();
            let real = PublicKey::from_file(&real).unwrap();
            assert_ne!(key.id(), real.id(), "{name} is a real key");
            assert_ne!(key.to_base64(), real.to_base64(), "{name} is a real key");
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
mod smoke {
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use lodestar_update::testing::{TestTrust, bytes, envelope, manifest, release};
    use lodestar_update::{Channel, Sha256};
    use serde_json::{Value, json};

    const SERVICE: &str = "Lodestar";
    const TASK: &str = "Lodestar update helper";
    /// How long a helper run may take: two `msiexec` runs (the install
    /// and, after a failed probation, the reinstall), the 60 s hold, and
    /// up to 5 min for the service to reach Running.
    const HELPER_RUN: Duration = Duration::from_secs(20 * 60);
    /// How long the service may take to come up after an install.
    const SERVICE_UP: Duration = Duration::from_secs(5 * 60);
    /// How long the install by hand may take.
    const MSIEXEC: Duration = Duration::from_secs(10 * 60);
    /// Where the service answers (its default bind, `0.0.0.0:8090`).
    const HEALTHZ: (&str, u16) = ("127.0.0.1", 8090);

    /// Polls `check` every 500 ms until it returns `Some`, failing with the
    /// machine's state after `limit` (never under 10 s).
    pub fn wait_for<T>(
        p: &Paths,
        what: &str,
        limit: Duration,
        mut check: impl FnMut() -> Option<T>,
    ) -> T {
        assert!(limit >= Duration::from_secs(10));
        let start = Instant::now();
        loop {
            if let Some(v) = check() {
                return v;
            }
            assert!(
                start.elapsed() < limit,
                "SMOKE FAILED: no {what} after {limit:?}\n{}",
                p.state()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// A program's exit code and its output.
    pub fn run(program: &str, args: &[&str]) -> (i32, String) {
        let out = Command::new(program)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    /// Runs `program` to its end, killing it (and failing) after `limit`.
    pub fn run_within(program: &str, args: &[&str], limit: Duration) -> i32 {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("{program}: {e}"));
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status.code().unwrap_or(-1);
            }
            if start.elapsed() > limit {
                let _ = child.kill();
                panic!("SMOKE FAILED: {program} didn't finish in {limit:?}");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Whether the service answers `GET /healthz` with `ok`.
    pub fn healthz() -> bool {
        let get = || -> std::io::Result<String> {
            let addr = (HEALTHZ.0, HEALTHZ.1);
            let mut s = std::net::TcpStream::connect(addr)?;
            s.set_read_timeout(Some(Duration::from_secs(5)))?;
            s.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
            let mut out = String::new();
            s.read_to_string(&mut out)?;
            Ok(out)
        };
        get().is_ok_and(|r| r.starts_with("HTTP/1.1 200") && r.trim_end().ends_with("ok"))
    }

    /// `NAME : value` in `sc.exe`'s output.
    pub fn field(text: &str, name: &str) -> Option<String> {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == name).then(|| v.trim().to_string())
        })
    }

    /// The service's state (`RUNNING`, `STOPPED`, ...).
    pub fn service_state() -> Option<String> {
        let (_, out) = run("sc.exe", &["queryex", SERVICE]);
        field(&out, "STATE")?
            .split_whitespace()
            .nth(1)
            .map(str::to_string)
    }

    /// The service's process, while it has one.
    pub fn service_pid() -> Option<u32> {
        let (_, out) = run("sc.exe", &["queryex", SERVICE]);
        field(&out, "PID")?.parse().ok().filter(|p| *p != 0)
    }

    /// The service's start type, as `sc qc` shows it.
    pub fn start_type() -> Option<String> {
        let (_, out) = run("sc.exe", &["qc", SERVICE]);
        field(&out, "START_TYPE")
    }

    /// The helper task's status (`Ready`, `Running`, ...).
    pub fn task_status() -> Option<String> {
        let (code, out) = run(
            "schtasks.exe",
            &["/query", "/tn", TASK, "/fo", "csv", "/nh"],
        );
        if code != 0 {
            return None;
        }
        task_status_of(&out)
    }

    /// The status in `schtasks /query /fo csv /nh`'s line.
    pub fn task_status_of(out: &str) -> Option<String> {
        let line = out.lines().find(|l| !l.trim().is_empty())?;
        Some(
            line.rsplit(',')
                .next()?
                .trim()
                .trim_matches('"')
                .to_string(),
        )
    }

    pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
    }

    pub fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// The three MSIs the job built, `lodestar-<version>.msi` in
    /// `LODESTAR_SMOKE_DIR`, and their versions in order
    /// (`LODESTAR_SMOKE_VERSIONS`, comma-separated).
    pub struct Msis {
        pub dir: PathBuf,
        pub versions: Vec<String>,
        pub trust: TestTrust,
    }

    impl Msis {
        pub fn from_env() -> Msis {
            let dir = std::env::var_os("LODESTAR_SMOKE_DIR").expect("LODESTAR_SMOKE_DIR");
            let versions: Vec<String> = std::env::var("LODESTAR_SMOKE_VERSIONS")
                .expect("LODESTAR_SMOKE_VERSIONS")
                .split(',')
                .map(|v| v.trim().to_string())
                .collect();
            assert_eq!(versions.len(), 3, "{versions:?}");
            Msis {
                dir: dir.into(),
                versions,
                trust: TestTrust::default(),
            }
        }

        pub fn path(&self, version: &str) -> PathBuf {
            self.dir.join(format!("lodestar-{version}.msi"))
        }

        /// The signed `<channel>.json` envelope listing all three MSIs,
        /// dated `timestamp`, as `update-manifest`'s would be.
        pub fn envelope(&self, timestamp: u64) -> Vec<u8> {
            let mut m = manifest(Channel::Stable, timestamp, &self.versions[0], b"");
            m["releases"] = Value::Array(
                self.versions
                    .iter()
                    .map(|v| {
                        let msi = std::fs::read(self.path(v)).unwrap();
                        let mut r = release(v, timestamp - 3600, b"");
                        r["artifacts"] = json!([{
                            "target": "x86_64-pc-windows-msvc",
                            "kind": "msi",
                            "url": format!(
                                "https://github.com/dvortsis/lodestar-v2/releases/download/v{v}/lodestar-{v}.msi"
                            ),
                            "sha256": Sha256::of(&msi).to_hex(),
                            "size": msi.len(),
                        }]);
                        r
                    })
                    .collect(),
            );
            envelope(&self.trust.release.signed(&bytes(&m)), None)
        }
    }

    /// Where the MSI puts things.
    pub struct Paths {
        pub install: PathBuf,
        pub data: PathBuf,
        pub versions: Vec<String>,
    }

    impl Paths {
        pub fn new(versions: &[String]) -> Paths {
            let dir = |var: &str, default: &str| {
                PathBuf::from(std::env::var_os(var).unwrap_or_else(|| default.into()))
            };
            Paths {
                install: dir("ProgramFiles", r"C:\Program Files").join("Lodestar"),
                data: dir("ProgramData", r"C:\ProgramData").join("Lodestar"),
                versions: versions.to_vec(),
            }
        }

        pub fn exe(&self) -> PathBuf {
            self.install.join("lodestar.exe")
        }

        /// The helper's SYSTEM-only staging folder.
        pub fn staging(&self) -> PathBuf {
            self.install.join("updates")
        }

        /// The service's hand-over folder.
        pub fn updates(&self) -> PathBuf {
            self.data.join("updates")
        }

        pub fn bin(&self) -> PathBuf {
            self.data.join("bin")
        }

        /// Which smoke version the program on disk is: the one whose
        /// version string it carries (build.rs embeds `LODESTAR_VERSION`).
        pub fn on_disk(&self) -> Option<String> {
            let exe = std::fs::read(self.exe()).ok()?;
            let found: Vec<&String> = self
                .versions
                .iter()
                .filter(|v| contains(&exe, v.as_bytes()))
                .collect();
            (found.len() == 1).then(|| found[0].clone())
        }

        /// When the store file was created: the same store across a
        /// rollback that restores no snapshot.
        pub fn store_created(&self) -> Option<SystemTime> {
            std::fs::metadata(self.data.join("lodestar.db"))
                .ok()?
                .created()
                .ok()
        }

        /// The store's schema version, read-only, beside the running
        /// service.
        pub fn schema(&self) -> Option<i64> {
            use lodestar_store::rusqlite::{Connection, OpenFlags};
            let conn = Connection::open_with_flags(
                self.data.join("lodestar.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()?;
            conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .ok()
            .flatten()
        }

        fn json(path: &Path) -> Option<Value> {
            serde_json::from_slice(&std::fs::read(path).ok()?).ok()
        }

        /// The helper's journal in staging, while an install or rollback
        /// is under way.
        pub fn journal(&self) -> Option<Value> {
            Self::json(&self.staging().join("journal.json"))
        }

        /// The helper's answer to request `id`.
        pub fn answer(&self, id: &str) -> Option<Value> {
            Self::json(&self.updates().join("result.json")).filter(|a| a["id"] == id)
        }

        /// The pins of the MSI staging keeps in `current\` or `previous\`.
        pub fn kept(&self, which: &str) -> Option<String> {
            Self::json(&self.staging().join(which).join("pins.json"))?["version"]
                .as_str()
                .map(str::to_string)
        }

        pub fn skipped(&self) -> Value {
            Self::json(&self.bin().join("skipped")).unwrap_or(Value::Null)
        }

        /// What a red smoke prints: the service, the task, the helper's
        /// files and the program on disk.
        pub fn state(&self) -> String {
            let read = |p: PathBuf| {
                std::fs::read_to_string(&p).unwrap_or_else(|e| format!("({}: {e})", p.display()))
            };
            let list = |p: PathBuf| {
                std::fs::read_dir(&p).map_or_else(
                    |e| format!("({}: {e})", p.display()),
                    |d| {
                        d.flatten()
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                )
            };
            format!(
                "--- sc queryex\n{}\n--- sc qc\n{}\n--- task: {:?}\n--- on disk: {:?}\n\
                 --- schema: {:?} (this build's latest {})\n--- result.json\n{}\n--- journal.json\n{}\n\
                 --- skipped\n{}\n--- rollback.json exists: {}\n--- staging: {}\n--- updates: {}",
                run("sc.exe", &["queryex", SERVICE]).1,
                run("sc.exe", &["qc", SERVICE]).1,
                task_status(),
                self.on_disk(),
                self.schema(),
                lodestar_store::latest_schema_version(),
                read(self.updates().join("result.json")),
                read(self.staging().join("journal.json")),
                read(self.bin().join("skipped")),
                self.bin().join("rollback.json").exists(),
                list(self.staging()),
                list(self.updates()),
            )
        }

        /// `version` running and answering `/healthz`, at the store's
        /// schema, with the MSI's start type, no journal and no rollback
        /// marker.
        pub fn settled(&self, version: &str) {
            wait_for(self, &format!("{version} running"), SERVICE_UP, || {
                (service_state()? == "RUNNING" && self.on_disk()? == version).then_some(())
            });
            wait_for(
                self,
                &format!("{version} answering /healthz"),
                SERVICE_UP,
                || healthz().then_some(()),
            );
            let latest = lodestar_store::latest_schema_version();
            wait_for(self, "the store at this build's schema", SERVICE_UP, || {
                (self.schema()? == latest).then_some(())
            });
            let start = start_type().unwrap_or_default();
            assert!(
                start.contains("AUTO_START") && start.contains("DELAYED"),
                "SMOKE FAILED: start type {start:?}\n{}",
                self.state()
            );
            assert!(
                self.journal().is_none(),
                "SMOKE FAILED: a journal is left\n{}",
                self.state()
            );
            assert!(
                !self.bin().join("rollback.json").exists(),
                "SMOKE FAILED: the rollback marker is left\n{}",
                self.state()
            );
            println!("ok: {version} running and healthy, start type {start}, schema {latest}");
        }

        /// Lays out `<data>\updates\` as `msi::hand_over` does: what an
        /// earlier install left removed, the envelope, the running
        /// version's MSI to keep, the update's MSI, then `request.json`
        /// (through a rename, as `layout::write_atomic` writes it). The
        /// request's id.
        pub fn stage(&self, msis: &Msis, to: &str, keep: Option<&str>) -> String {
            let updates = self.updates();
            std::fs::create_dir_all(&updates).unwrap();
            for name in ["request.json", "result.json", "manifest.json"] {
                let _ = std::fs::remove_file(updates.join(name));
            }
            for e in std::fs::read_dir(&updates).unwrap().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("lodestar-") && name.ends_with(".msi") {
                    std::fs::remove_file(e.path()).unwrap();
                }
            }
            std::fs::write(updates.join("manifest.json"), msis.envelope(now())).unwrap();
            for v in keep.into_iter().chain([to]) {
                std::fs::copy(msis.path(v), updates.join(format!("lodestar-{v}.msi"))).unwrap();
            }
            let id = format!(
                "{:032x}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            // An automatic install's request: the helper refuses it unless
            // a failed install could be rolled back.
            let request = json!({
                "format": 1,
                "id": id,
                "version": to,
                "channel": Channel::Stable,
                "unattended": true,
            });
            let tmp = updates.join("request.json.tmp");
            std::fs::write(&tmp, serde_json::to_vec(&request).unwrap()).unwrap();
            std::fs::rename(&tmp, updates.join("request.json")).unwrap();
            println!("staged {to} (keep {keep:?}), request {id}");
            id
        }

        /// Starts the helper's task, as the service does, once no run of
        /// it is under way (a start while one runs is ignored).
        pub fn start_task(&self) {
            wait_for(
                self,
                "the helper's task idle",
                Duration::from_secs(120),
                || task_status().filter(|s| s != "Running"),
            );
            let (code, out) = run("schtasks.exe", &["/run", "/tn", TASK]);
            assert_eq!(code, 0, "SMOKE FAILED: schtasks /run: {out}");
        }

        /// The helper's last answer to `id` (not the hand-over to its copy).
        pub fn final_answer(&self, id: &str) -> Value {
            let a = wait_for(self, &format!("final answer to {id}"), HELPER_RUN, || {
                self.answer(id).filter(|a| a["outcome"] != "handed_off")
            });
            println!("answer: {a}");
            a
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "installs the real Lodestar service: CI's windows-service-smoke job only"]
    fn the_service_updates_and_rolls_back_for_real() {
        let msis = Msis::from_env();
        let p = Paths::new(&msis.versions);
        let (v1, v2, v3) = (
            msis.versions[0].as_str(),
            msis.versions[1].as_str(),
            msis.versions[2].as_str(),
        );

        println!("== 1. {v1} installed by hand");
        let log = msis.dir.join("msi-install.log");
        let code = run_within(
            "msiexec.exe",
            &[
                "/i",
                msis.path(v1).to_str().unwrap(),
                "/qn",
                "/norestart",
                "/l*v",
                log.to_str().unwrap(),
            ],
            MSIEXEC,
        );
        assert_eq!(
            code,
            0,
            "SMOKE FAILED: msiexec {v1} (log: {})",
            log.display()
        );
        p.settled(v1);

        println!("== 2. {v2} through the helper: installed, passes probation");
        let id = p.stage(&msis, v2, Some(v1));
        p.start_task();
        let a = p.final_answer(&id);
        assert_eq!(
            a["outcome"],
            "installed",
            "SMOKE FAILED: {a}\n{}",
            p.state()
        );
        p.settled(v2);
        assert_eq!(p.kept("current").as_deref(), Some(v2), "{}", p.state());
        assert_eq!(p.kept("previous").as_deref(), Some(v1), "{}", p.state());
        let none = p.skipped().as_array().is_none_or(Vec::is_empty);
        assert!(none, "SMOKE FAILED: something is skipped\n{}", p.state());
        // The store `.2` opened, to tell after the rollback that it's the same.
        let store = p.store_created().expect("the store's creation time");

        println!("== 3. {v3} through the helper: killed in probation, rolled back to {v2}");
        // With `.2`'s MSI beside it, as the service hands over (staging keeps
        // it as `current` already, so the helper doesn't need it).
        let id = p.stage(&msis, v3, Some(v2));
        p.start_task();
        // Installed and judged: the journal has no pending msiexec and the
        // rollback hasn't begun, the service runs, and it's `.3` on disk.
        // Only then is the process killed, so the kill lands in the hold;
        // a kill before it would let the SCM's restart pass probation,
        // which the `rolled_back` assertion below catches.
        let pid = wait_for(
            &p,
            &format!("{v3} running in probation"),
            HELPER_RUN,
            || {
                let j = p.journal()?;
                let judging = j["to"] == v3
                    && j["state"]["step"] == "installing"
                    && j["msi"].is_null()
                    && j["touched"] != true;
                (judging && service_state()? == "RUNNING" && p.on_disk()? == v3).then_some(())?;
                service_pid()
            },
        );
        println!("killing the service's process {pid} ({v3}) in its probation");
        let (code, out) = run("taskkill.exe", &["/F", "/PID", &pid.to_string()]);
        assert_eq!(code, 0, "SMOKE FAILED: taskkill: {out}\n{}", p.state());
        let a = p.final_answer(&id);
        assert_eq!(
            a["outcome"],
            "rolled_back",
            "SMOKE FAILED: {a}\n{}",
            p.state()
        );
        p.settled(v2);
        let skipped = p.skipped();
        let failed = skipped.as_array().is_some_and(|s| {
            s.iter()
                .any(|e| e["version"] == v3 && e["reason"] == "failed")
        });
        assert!(
            failed,
            "SMOKE FAILED: {v3} isn't skipped as failed\n{}",
            p.state()
        );
        // `.2`'s MSI is staging's `current` again, and `.2` runs on the store
        // it opened before (no snapshot to restore: nothing migrated).
        assert_eq!(p.kept("current").as_deref(), Some(v2), "{}", p.state());
        assert_eq!(
            p.store_created(),
            Some(store),
            "SMOKE FAILED: not the same store\n{}",
            p.state()
        );
        println!("ok: {v3} rolled back to {v2} on the same store, and skipped");
    }

    /// What the smoke reads from `sc.exe` and `schtasks.exe`, on every
    /// platform (the commands themselves run on Windows only).
    #[test]
    fn it_reads_sc_and_schtasks_output() {
        let queryex = "SERVICE_NAME: Lodestar\r\n        TYPE               : 10  WIN32_OWN_PROCESS\r\n        \
                       STATE              : 4  RUNNING\r\n        PID                : 4892\r\n";
        let state = field(queryex, "STATE").unwrap();
        assert_eq!(state.split_whitespace().nth(1), Some("RUNNING"));
        assert_eq!(field(queryex, "PID").as_deref(), Some("4892"));
        assert_eq!(field(queryex, "START_TYPE"), None);
        let qc = "        START_TYPE         : 2   AUTO_START  (DELAYED)\r\n";
        assert_eq!(
            field(qc, "START_TYPE").as_deref(),
            Some("2   AUTO_START  (DELAYED)")
        );
        let csv = "\r\n\"\\Lodestar update helper\",\"N/A\",\"Ready\"\r\n";
        assert_eq!(task_status_of(csv).as_deref(), Some("Ready"));
        assert_eq!(task_status_of(""), None);
    }
}
