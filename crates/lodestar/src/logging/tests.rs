//! The runtime against its outputs: what each one shows, the start-up
//! buffer, a full disk, and deadlines that pass.

use std::io::Write;
use std::sync::{Arc, Mutex};

use lodestar_log::{Record, Sink, Value};

use super::state::Applied;
use super::*;
use crate::settings::logging::{ConsoleDetail, ConsoleFormat, DataPreset, Logging, UNTIL_OFF};

/// A console that tests read back.
#[derive(Clone, Default)]
pub struct Buf(pub Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Buf {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

const HASH: [u8; 20] = [0xc9; 20];
const NAME: &str = "Fixture.Name.2026";
const PEER: &str = "203.0.113.9:6881";

fn record_all(rt: &Runtime) {
    let peer = PEER.parse().unwrap();
    let fields = [
        ("torrent", Value::Torrent(&HASH)),
        ("name", Value::Name(NAME)),
        ("peer", Value::Peer(peer)),
        ("size", Value::Size(42)),
    ];
    rt.record(&Record {
        event: &test_events::EVERYTHING::EVENT,
        fields: &fields,
    });
    let detail = [("change", Value::Detail("add_rule query=\"secret term\""))];
    rt.record(&Record {
        event: &test_events::DETAIL::EVENT,
        fields: &detail,
    });
}

mod test_events {
    lodestar_log::catalogue! {
        "tests";
        EVERYTHING {
            id: "test.everything",
            component: Fetch,
            level: Info,
            message: "everything",
            fields: { torrent: Hash, name: Name, peer: Peer, size: Size },
        }
        DETAIL {
            id: "test.detail",
            component: Filters,
            level: Info,
            opt_in: FilterChange,
            message: "detail",
            fields: { change: FilterChange },
        }
    }
}

fn section(f: impl FnOnce(&mut Logging)) -> Logging {
    let mut l = Logging::default();
    f(&mut l);
    l
}

fn runtime(dir: &std::path::Path, l: &Logging) -> (Runtime, Buf) {
    let console = Buf::default();
    let mut l = l.clone();
    l.file_folder = dir.join("logs").display().to_string();
    let rt = Runtime::new(Box::new(console.clone()), Applied::compute(&l, unix_now()));
    // These tests count identical lines.
    rt.set_folding(false);
    rt.open_file();
    (rt, console)
}

fn file_text(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("logs").join(file::CURRENT)).unwrap_or_default()
}

#[test]
fn private_shows_no_torrent_and_no_peer_anywhere() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, console) = runtime(dir.path(), &Logging::default());
    record_all(&rt);
    let (c, f) = (console.text(), file_text(dir.path()));
    for out in [&c, &f] {
        assert!(
            !out.contains("c9c9c9") && !out.contains(NAME) && !out.contains("203.0.113.9"),
            "{out}"
        );
        assert!(out.contains("ref:"), "a reference stands in: {out}");
        assert!(!out.contains("secret term"), "the opt-in is off: {out}");
    }
    assert!(c.contains("size=42"), "{c}");
    // The file marks every field with its kind.
    let line: serde_json::Value = serde_json::from_str(f.lines().next().unwrap()).unwrap();
    assert_eq!(
        line["fields"]["name"],
        serde_json::json!({"kind": "name", "value": "[hidden]"})
    );
    assert_eq!(
        line["fields"]["size"],
        serde_json::json!({"kind": "size", "value": 42})
    );
    assert_eq!(line["event"], "test.everything");
    assert_eq!(line["component"], "fetch");
    let r = line["fields"]["torrent"]["value"].as_str().unwrap();
    // Stable within a run.
    record_all(&rt);
    assert!(file_text(dir.path()).matches(r).count() >= 2);
}

#[test]
fn the_console_stays_private_under_a_full_file() {
    let dir = tempfile::tempdir().unwrap();
    let l = section(|l| {
        l.data = DataPreset::Full;
        l.data_until = UNTIL_OFF;
        l.peer_activity_until = unix_now() + 600;
        l.change_details_until = unix_now() + 600;
    });
    let (rt, console) = runtime(dir.path(), &l);
    record_all(&rt);
    let (c, f) = (console.text(), file_text(dir.path()));
    assert!(
        f.contains(NAME) && f.contains(&"c9".repeat(20)) && f.contains(PEER),
        "{f}"
    );
    assert!(
        f.contains("secret term"),
        "the opt-in event is in the file: {f}"
    );
    assert!(
        !c.contains(NAME) && !c.contains("c9c9c9") && !c.contains("203.0.113.9"),
        "{c}"
    );
    assert!(
        !c.contains("secret term") && !c.contains("test.detail"),
        "opt-ins never reach the console: {c}"
    );
    // The details index knows.
    let index = std::fs::read_to_string(dir.path().join("logs").join(file::INDEX)).unwrap();
    assert!(
        index.contains("\"details\":true") && index.contains("\"opt_in\":true"),
        "{index}"
    );

    // "Same as the file": the kinds, but never the opt-ins.
    let dir = tempfile::tempdir().unwrap();
    let mut same = l.clone();
    same.console_detail = ConsoleDetail::File;
    same.console_format = ConsoleFormat::Json;
    let (rt, console) = runtime(dir.path(), &same);
    record_all(&rt);
    let c = console.text();
    assert!(c.contains(NAME), "{c}");
    assert!(!c.contains("secret term"), "{c}");
    // Peer activity is an opt-in: on the console a peer beside a torrent
    // stays hidden.
    assert!(!c.contains("203.0.113.9"), "{c}");
    assert!(c.starts_with('{'), "JSON: {c}");
}

#[test]
fn one_kind_at_a_time_shows_only_that_kind() {
    for kind in [Kind::Hash, Kind::Name, Kind::Peer] {
        let dir = tempfile::tempdir().unwrap();
        let l = section(|l| {
            l.kinds.insert(kind.name().into(), unix_now() + 600);
        });
        let (rt, _) = runtime(dir.path(), &l);
        record_all(&rt);
        let f = file_text(dir.path());
        assert_eq!(
            f.contains(&"c9".repeat(20)),
            kind == Kind::Hash,
            "{kind:?}: {f}"
        );
        assert_eq!(f.contains(NAME), kind == Kind::Name, "{kind:?}: {f}");
        // A peer next to a torrent needs peer activity, so peers alone
        // never show it here.
        assert!(!f.contains("203.0.113.9"), "{kind:?}: {f}");
    }
}

#[test]
fn start_up_lines_are_buffered_into_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let console = Buf::default();
    let l = section(|l| l.file_folder = dir.path().join("logs").display().to_string());
    let rt = Runtime::new(Box::new(console.clone()), Applied::compute(&l, unix_now()));
    rt.set_folding(false);
    record_all(&rt);
    assert!(
        !dir.path().join("logs").join(file::CURRENT).exists(),
        "not open yet"
    );
    assert!(
        console.text().contains("everything"),
        "the console has it at once"
    );
    rt.open_file();
    let f = file_text(dir.path());
    assert!(f.contains("test.everything"), "{f}");
    // Then lines go straight in.
    record_all(&rt);
    assert_eq!(file_text(dir.path()).matches("test.everything").count(), 2);
}

#[test]
fn the_buffer_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let l = section(|l| l.file_folder = dir.path().join("logs").display().to_string());
    let rt = Runtime::new(Box::new(Buf::default()), Applied::compute(&l, unix_now()));
    rt.set_folding(false);
    for _ in 0..STARTUP_LINES + 10 {
        record_all(&rt);
    }
    match &*lock(&rt.file) {
        FileState::Buffering { lines, dropped, .. } => {
            assert_eq!(lines.len(), STARTUP_LINES);
            assert!(*dropped >= 10);
        }
        _ => panic!("still buffering"),
    }
}

#[test]
fn a_full_disk_stops_the_file_not_lodestar() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, console) = runtime(dir.path(), &Logging::default());
    match &mut *lock(&rt.file) {
        FileState::Open(sink) => sink.full = true,
        _ => panic!("open"),
    }
    record_all(&rt);
    assert!(matches!(*lock(&rt.file), FileState::Stopped));
    // Still logging to the console, and nothing panics.
    record_all(&rt);
    assert!(console.text().matches("everything").count() >= 2);
}

#[test]
fn turning_the_file_off_and_on() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, _) = runtime(dir.path(), &Logging::default());
    let mut l = Logging {
        file_folder: dir.path().join("logs").display().to_string(),
        file_enabled: false,
        ..Logging::default()
    };
    rt.apply(Applied::compute(&l, unix_now()));
    record_all(&rt);
    assert!(file_text(dir.path()).is_empty());
    l.file_enabled = true;
    rt.apply(Applied::compute(&l, unix_now()));
    record_all(&rt);
    assert!(file_text(dir.path()).contains("test.everything"));
}

/// The workspace's root.
fn workspace_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// Every workspace member's crate name (`package.name`, `-` as `_`):
/// `crates/*` and the bench.
fn workspace_crates(root: &std::path::Path) -> Vec<String> {
    let mut manifests: Vec<_> = std::fs::read_dir(root.join("crates"))
        .unwrap()
        .map(|e| e.unwrap().path().join("Cargo.toml"))
        .filter(|p| p.is_file())
        .collect();
    manifests.push(root.join("bench/Cargo.toml"));
    let mut names: Vec<String> = manifests
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            let package = text
                .split("\n[")
                .find(|s| s.starts_with("package]") || s.starts_with("[package]"))
                .unwrap_or_else(|| panic!("{}: no [package]", p.display()));
            let name = package
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once('=')?;
                    (k.trim() == "name").then(|| v.trim().trim_matches('"').to_string())
                })
                .unwrap_or_else(|| panic!("{}: no package name", p.display()));
            name.replace('-', "_")
        })
        .collect();
    names.sort();
    names
}

/// What `TARGETS` misses or names wrongly against the workspace's crates.
fn targets_against(crates: &[String], targets: &[(&str, Component)]) -> Vec<String> {
    let krate = |t: &str| t.split("::").next().unwrap_or(t).to_string();
    let mut problems: Vec<String> = crates
        .iter()
        .filter(|c| !targets.iter().any(|(t, _)| *t == c.as_str()))
        .map(|c| format!("{c}: no TARGETS entry"))
        .collect();
    problems.extend(
        targets
            .iter()
            .filter(|(t, _)| !crates.contains(&krate(t)))
            .map(|(t, _)| format!("{t}: in TARGETS, but no crate has that name")),
    );
    problems
}

#[test]
fn targets_cover_every_crate() {
    let root = workspace_root();
    // `workspace_crates` reads these members; a new kind of member needs
    // it taught.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(
        manifest.contains(r#"members = ["crates/*", "bench"]"#),
        "the workspace's members changed: teach workspace_crates them"
    );
    let crates = workspace_crates(&root);
    assert!(crates.iter().any(|c| c == "lodestar_update"), "{crates:?}");
    assert!(crates.iter().any(|c| c == "lodestar_bench"), "{crates:?}");
    assert_eq!(targets_against(&crates, TARGETS), Vec::<String>::new());
    // A deliberately missing entry, and one naming no crate, both fail.
    let short: Vec<_> = TARGETS
        .iter()
        .copied()
        .filter(|(t, _)| *t != "lodestar_update")
        .chain([("lodestar_gone::x", Component::System)])
        .collect();
    let got = targets_against(&crates, &short);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[0].starts_with("lodestar_update"), "{got:?}");
}

/// Every catalogue name declared in `src`, however it's indented or
/// nested (`catalogue! {` followed by its name).
fn declared_catalogues(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut lines = src.lines();
    while let Some(line) = lines.next() {
        let code = line.split("//").next().unwrap_or("");
        // An invocation: `catalogue!` then its brace.
        let Some(after_brace) = code
            .split("catalogue!")
            .nth(1)
            .and_then(|r| r.trim_start().strip_prefix('{'))
            .map(str::trim)
        else {
            continue;
        };
        // The name on the same line, or the next one with anything.
        let name = match after_brace.is_empty() {
            false => Some(after_brace.to_string()),
            true => lines
                .by_ref()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(String::from),
        };
        if let Some(name) = name {
            let name = name
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"');
            out.push(name.to_string());
        }
    }
    out
}

/// Catalogues tests declare for themselves in a test module, never
/// registered. (Test-only files, `tests.rs` and `*_tests.rs`, aren't read.)
const TEST_CATALOGUES: &[&str] = &["entry-tests", "bench"];

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Catalogues declared in `declared` that `registered` doesn't list.
fn unregistered(declared: &[(String, String)], registered: &[&Catalogue]) -> Vec<String> {
    declared
        .iter()
        .filter(|(name, _)| !registered.iter().any(|c| c.name == name))
        .map(|(name, file)| format!("{file}: catalogue {name:?} isn't in logging::CATALOGUES"))
        .collect()
}

#[test]
fn every_declared_catalogue_is_registered() {
    let root = workspace_root();
    let mut files = Vec::new();
    for e in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        rust_files(&e.path().join("src"), &mut files);
    }
    rust_files(&root.join("bench/src"), &mut files);
    let mut declared = Vec::new();
    for f in files {
        // `/`-separated on every OS.
        let rel = f
            .strip_prefix(&root)
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        // `lodestar-log`'s own docs and tests declare examples, and
        // test-only files their own.
        let name = f.file_name().unwrap().to_string_lossy();
        if rel.starts_with("crates/log/") || name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        for name in declared_catalogues(&std::fs::read_to_string(&f).unwrap()) {
            if !TEST_CATALOGUES.contains(&name.as_str()) {
                declared.push((name, rel.clone()));
            }
        }
    }
    assert!(
        declared.iter().any(|(n, _)| n == "lodestar-pipeline"),
        "{declared:?}"
    );
    // Nested or indented declarations are found too.
    assert_eq!(
        declared_catalogues(
            "pub mod log_events {\n    lodestar_log::catalogue! {\n        \"nested\";\n    }\n}\nlodestar_log::catalogue! { \"inline\"; }\n"
        ),
        ["nested", "inline"]
    );
    assert_eq!(unregistered(&declared, CATALOGUES), Vec::<String>::new());
    // A catalogue left out of the list fails.
    let short: Vec<&Catalogue> = CATALOGUES
        .iter()
        .copied()
        .filter(|c| c.name != "lodestar-search")
        .collect();
    let got = unregistered(&declared, &short);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("lodestar-search"), "{got:?}");
}

/// `fetch.failed` puts a peer beside a torrent: peer activity, in the
/// file only with that opt-in, never on the console. `dht.key_harvested`
/// carries no peer at all.
#[test]
fn a_failed_fetch_shows_its_peer_only_with_peer_activity() {
    use crate::settings::logging::Verbosity;
    let peer: std::net::SocketAddr = PEER.parse().unwrap();
    let record = |rt: &Runtime| {
        let failed = [
            ("torrent", Value::Torrent(&HASH)),
            ("peer", Value::Peer(peer)),
            (
                "error",
                Value::Error(lodestar_log::Error::kind("timed_out")),
            ),
            ("attempt", Value::Label("tcp")),
        ];
        rt.record(&Record {
            event: &lodestar_peer_wire::log_events::FETCH_FAILED::EVENT,
            fields: &failed,
        });
        let harvested = [
            ("torrent", Value::Torrent(&HASH)),
            ("source", Value::Label("sample")),
            ("peers", Value::Size(3)),
        ];
        rt.record(&Record {
            event: &lodestar_dht::log_events::KEY_HARVESTED::EVENT,
            fields: &harvested,
        });
    };
    for activity in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let l = section(|l| {
            l.verbosity = Verbosity::Everything;
            l.data = DataPreset::Full;
            l.data_until = UNTIL_OFF;
            l.console_detail = ConsoleDetail::File;
            l.change_details_until = unix_now() + 600;
            if activity {
                l.peer_activity_until = unix_now() + 600;
            }
        });
        let (rt, console) = runtime(dir.path(), &l);
        record(&rt);
        let (c, f) = (console.text(), file_text(dir.path()));
        assert!(f.contains("\"event\":\"fetch.failed\""), "{f}");
        assert!(f.contains("\"event\":\"dht.key_harvested\""), "{f}");
        assert!(f.contains(&"c9".repeat(20)), "Full shows the hash: {f}");
        assert_eq!(f.contains("203.0.113.9"), activity, "{activity}: {f}");
        // On the console (it's the file's detail), but without the peer.
        assert!(c.contains(" fetch.failed: "), "{c}");
        assert!(!c.contains("203.0.113.9"), "never on the console: {c}");
    }
}

#[test]
fn dropped_lines_are_noted_once_when_the_file_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, _console) = runtime(dir.path(), &Logging::default());
    let small = |sink: &mut file::FileSink| {
        sink.set_limits(&state::FileConfig {
            dir: dir.path().join("logs"),
            size: 300,
            count: 7,
            max_age_secs: 86_400,
            total: 1 << 20,
        });
        sink.settle();
        sink.fail_rotation = true;
    };
    match &mut *lock(&rt.file) {
        FileState::Open(sink) => small(sink),
        _ => panic!("open"),
    }
    let line = "l".repeat(99);
    let before = file_text(dir.path()).len();
    let mut notes = Vec::new();
    for _ in 0..6 {
        notes.extend(rt.write_file(line.clone(), Flags::default()));
    }
    // The rotation that failed and the pause, each said once.
    let failed = notes
        .iter()
        .filter(|n| matches!(n, Note::RotationFailed(_)))
        .count();
    let paused = notes.iter().filter(|n| matches!(n, Note::OverCap)).count();
    assert_eq!((failed, paused), (1, 1), "{notes:?}");
    // The lines that went in before the file reached its size.
    let written = ((file_text(dir.path()).len() - before) / 100) as u64;
    assert!(!notes.iter().any(|n| matches!(n, Note::LinesDropped(..))));
    match &mut *lock(&rt.file) {
        FileState::Open(sink) => {
            sink.fail_rotation = false;
            sink.retry_now();
        }
        _ => panic!("open"),
    }
    let resumed = rt.write_file(line.clone(), Flags::default());
    let dropped: Vec<_> = resumed
        .iter()
        .filter_map(|n| match n {
            Note::LinesDropped(count, why) => Some((*count, *why)),
            _ => None,
        })
        .collect();
    assert_eq!(
        dropped,
        [(6 - written, file::Dropped::RotationFailed)],
        "{resumed:?}"
    );
    // Once only.
    let next = rt.write_file(line, Flags::default());
    assert!(!next.iter().any(|n| matches!(n, Note::LinesDropped(..))));
}

/// An opt-in's lines stop at its deadline, read when each line is
/// written, whatever the applied state says.
#[test]
fn opt_in_lines_stop_at_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    // Applied an hour ago, with a deadline that passed a minute later.
    let then = unix_now() - 3600;
    let mut l = section(|l| l.change_details_until = then + 60);
    l.file_folder = dir.path().join("logs").display().to_string();
    let applied = Applied::compute(&l, then);
    assert!(applied.file_mask.has(Kind::FilterChange), "on when applied");
    let rt = Runtime::new(Box::new(Buf::default()), applied);
    rt.set_folding(false);
    rt.open_file();
    record_all(&rt);
    let f = file_text(dir.path());
    assert!(!f.contains("secret term"), "{f}");
    assert!(!f.contains("\"event\":\"test.detail\""), "{f}");
    // Other lines go on.
    assert_eq!(f.matches("\"event\":\"test.everything\"").count(), 1, "{f}");
}
