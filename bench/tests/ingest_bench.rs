//! `ingest-bench --smoke` (M8-PERF-2), run as a program: two processes,
//! real mutual TLS on loopback. The bench itself fails on a wrong answer
//! or a torrent that didn't land. What's checked here is its report: the
//! record size against its budget, which is the same on any machine, and
//! that no time was judged.

use std::process::Command;

use serde_json::Value;

#[test]
fn the_smoke_lands_everything_and_judges_no_time() {
    let dir = tempfile::tempdir().unwrap();
    let json = dir.path().join("report.json");
    let out = Command::new(env!("CARGO_BIN_EXE_ingest-bench"))
        .arg("--smoke")
        .arg("--json")
        .arg(&json)
        // Its own temporary folders go here, so any left behind show.
        .envs(["TMPDIR", "TMP", "TEMP"].map(|v| (v, dir.path())))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    let report: Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    let rows = report["rows"].as_array().unwrap();
    let status = |s: &str| -> Vec<&str> {
        let with = rows.iter().filter(|r| r["status"] == s);
        with.map(|r| r["id"].as_str().unwrap()).collect()
    };
    assert_eq!(status("pass"), ["wire.record.median"], "{said}");
    assert_eq!(status("unmeasured"), [""; 0], "{said}");
    assert!(status("off").contains(&"worker.rss"), "{said}");
    assert_eq!(report["verdict"], "pass", "{said}");
    assert_eq!(status("fail"), [""; 0], "{said}");
    let shares = rows.iter().filter(|r| {
        let id = r["id"].as_str().unwrap();
        id.ends_with("claims.stored_share")
    });
    assert!(shares.map(|r| r["value"].as_f64()).eq([Some(0.5); 2]));
    // Windows can't delete a folder while any of its files is still open.
    if cfg!(unix) {
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "only the report: {left:?}");
    }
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
