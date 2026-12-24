//! `ingest-bench` (M8-PERF-2), run as a program: two processes, real mutual
//! TLS on loopback. The bench itself fails on a wrong answer or a torrent
//! that didn't land. What's checked here is its report: the record size
//! against its budget, which is the same on any machine, that a smoke judges
//! no time, and that a stall can't pass the gate.

use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Runs the bench with `args`, its temporary folders and report in `dir`.
/// Returns how it ended, what it said and its report's rows.
fn bench(dir: &Path, args: &[&str]) -> (ExitStatus, String, Vec<Value>) {
    let said = dir.join("said");
    let out = std::fs::File::create(&said).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ingest-bench"))
        .args(args)
        .arg("--json")
        .arg(dir.join("report.json"))
        // Its own temporary folders go here, so any left behind show.
        .envs(["TMPDIR", "TMP", "TEMP"].map(|v| (v, dir)))
        .stderr(out.try_clone().unwrap())
        .stdout(out)
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(300) {
            child.kill().unwrap();
            panic!("didn't end: {}", std::fs::read_to_string(&said).unwrap());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let said = std::fs::read_to_string(&said).unwrap();
    let report = std::fs::read(dir.join("report.json"));
    let report = report.unwrap_or_else(|e| panic!("no report ({e}): {said}"));
    let report: Value = serde_json::from_slice(&report).unwrap();
    let rows = report["rows"].as_array().unwrap().clone();
    (status, said, rows)
}

#[test]
fn the_smoke_lands_everything_and_judges_no_time() {
    let dir = tempfile::tempdir().unwrap();
    let (ended, said, rows) = bench(dir.path(), &["--smoke"]);
    assert!(ended.success(), "{said}");
    let status = |s: &str| -> Vec<&str> {
        let with = rows.iter().filter(|r| r["status"] == s);
        with.map(|r| r["id"].as_str().unwrap()).collect()
    };
    assert_eq!(status("pass"), ["wire.record.median"], "{said}");
    assert_eq!(status("unmeasured"), [""; 0], "{said}");
    assert!(status("off").contains(&"worker.rss"), "{said}");
    assert_eq!(status("fail"), [""; 0], "{said}");
    let shares = rows.iter().filter(|r| {
        let id = r["id"].as_str().unwrap();
        id.ends_with("claims.stored_share")
    });
    assert!(shares.map(|r| r["value"].as_f64()).eq([Some(0.5); 2]));
    // Windows can't delete a folder while any of its files is still open.
    if cfg!(unix) {
        let left = std::fs::read_dir(dir.path()).unwrap();
        let mut left: Vec<_> = left.map(|f| f.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["report.json", "said"]);
    }
}

/// The store check answers nothing for 1.5 s of the 6 s. Timed from when
/// each was due, about a quarter of the claims took long. A bench that
/// waited for each answer before the next claim would see one slow claim a
/// worker, under 5%, and pass.
#[test]
fn a_stall_cant_pass_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let (ended, said, rows) = bench(dir.path(), &["--gate", "--plant-stall"]);
    assert_eq!(ended.code(), Some(1), "{said}");
    let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap();
    // The value, or where the ingest fell behind too, the reason that has it
    // ("p95 1250.1 ms, but at ...").
    let p95 = row("paced.grant.p95");
    let why = p95["reason"].as_str().unwrap_or_default();
    let ms = p95["value"].as_f64().or_else(|| {
        let ms = why.strip_prefix("p95 ")?.split(' ').next()?;
        ms.parse().ok()
    });
    assert!(ms.is_some_and(|ms| ms > 500.0), "p95 {ms:?}: {said}");
    let claims = row("paced.grant.claims")["value"].as_f64().unwrap();
    assert!(claims >= 90.0, "too few claims for the check: {said}");
    let report = std::fs::read_to_string(dir.path().join("report.json")).unwrap();
    assert!(
        report.contains("plant-stall"),
        "it says what it was: {report}"
    );
}

/// A gate that judged no time would pass on nothing.
#[test]
fn a_smoke_cant_pass_the_gate() {
    let out = Command::new(env!("CARGO_BIN_EXE_ingest-bench"))
        .args(["--gate", "--smoke"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}
