//! 0.6.0 leaves out workers and companions (`src/later.rs`): every way in
//! goes through a refusal. The binary has no library target, so this reads
//! its sources. A new caller of any of these fails here until it's shown to
//! refuse too; the release smokes try the refusals on real release builds
//! (`packaging/smoke/`): the commands, a config file, the Windows service,
//! the installer and every API route.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// A source file's code up to its unit tests, with `/` in its path.
fn code() -> Vec<(String, String)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() > 20, "found the sources: {files:?}");
    files
        .into_iter()
        .map(|f| {
            let name = f.strip_prefix(&root).unwrap().to_string_lossy();
            let text = std::fs::read_to_string(&f).unwrap().replace("\r\n", "\n");
            let end = ["#[cfg(test)]\nmod ", "#[cfg(test)]\npub(crate) mod "]
                .iter()
                .filter_map(|m| text.find(m))
                .min()
                .unwrap_or(text.len());
            (name.replace('\\', "/"), text[..end].to_owned())
        })
        .collect()
}

/// The files whose code holds `what`, outside comments.
fn holding(code: &[(String, String)], what: &str) -> Vec<String> {
    let mut v: Vec<String> = code
        .iter()
        .filter(|(_, text)| {
            text.lines()
                .any(|l| l.contains(what) && !l.trim_start().starts_with("//"))
        })
        .map(|(name, _)| name.clone())
        .collect();
    v.sort();
    v
}

#[test]
fn every_way_in_goes_through_the_refusal() {
    let code = code();
    let text = |name: &str| {
        &code
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("no src/{name}"))
            .1
    };

    // A worker joins and runs only in `cli/worker.rs`, whose one body
    // refuses before anything else.
    assert_eq!(holding(&code, "worker::join("), ["cli/worker.rs"]);
    let worker = text("cli/worker.rs");
    let body = &worker[worker.find("\nfn run_with(").expect("run_with")..];
    let refuses = body.find("if !crate::later::LATER {").expect("the refusal");
    let starts = body.find("let layout = ").expect("its first statement");
    assert!(
        refuses < starts,
        "run_with does something before it refuses"
    );

    // The cluster port and the companion manager start in one place each.
    // `cluster/testing.rs` is compiled for tests only.
    assert_eq!(
        holding(&code, "Cluster::start("),
        ["cluster/testing.rs", "services.rs"]
    );
    assert_eq!(holding(&code, "companions::start("), ["services.rs"]);
    let services = text("services.rs");
    let gate = services
        .find("crate::fixture::active() || !crate::later::LATER {")
        .expect("the companions' gate");
    let start = services.find("companions::start(").unwrap();
    assert!(
        gate < start && start - gate < 400,
        "the gate isn't around the start"
    );
    // `[cluster] enabled` is refused at load, by every command that reads it.
    let config = text("config.rs");
    let check = &config[config.find("impl Cluster {").expect("impl Cluster")..];
    assert!(
        check.find("if self.enabled && !crate::later::LATER {") < check.find("let range = "),
        "Cluster::check doesn't refuse first"
    );
}
