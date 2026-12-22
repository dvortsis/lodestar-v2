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

/// The text up to its inline test module. A declaration of a test-only file
/// (`#[cfg(test)]\nmod test_log;`) doesn't end it.
fn before_tests(text: &str) -> &str {
    let mark = "\n#[cfg(test)]\n";
    let end = text.match_indices(mark).find(|(at, _)| {
        let line = text[at + mark.len()..].lines().next().unwrap_or("");
        line.contains("mod ") && line.ends_with('{')
    });
    end.map_or(text, |(at, _)| &text[..at])
}

/// Every source file's code up to its unit tests, with `/` in its path.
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
            (name.replace('\\', "/"), before_tests(&text).to_owned())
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

    assert!(
        text("main.rs").contains("\nfn main()"),
        "main.rs is read whole"
    );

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
    let refuses = check
        .find("if self.enabled && !crate::later::LATER {")
        .expect("the config's refusal");
    let checks = check.find("let range = ").expect("its first other check");
    assert!(refuses < checks, "Cluster::check doesn't refuse first");

    // The commands: `cli::run` refuses both before it runs either.
    assert_eq!(holding(&code, "companion::run("), ["cli/mod.rs"]);
    let cli = text("cli/mod.rs");
    let run = &cli[cli.find("\npub fn run(").expect("cli::run")..];
    let refuses = run
        .find("if !crate::later::LATER {")
        .expect("the commands' refusal");
    let gate = &run[refuses..run.find("let install = ").expect("what follows it")];
    for (command, why) in [("Worker", "WORKERS"), ("Companion", "COMPANIONS")] {
        let arm = format!("Command::{command}(_) => Some(crate::later::{why}),");
        assert!(gate.contains(&arm), "`{arm}` isn't in the refusal");
    }
    assert!(gate.contains("return report("), "the refusal doesn't stop");
    assert_eq!(cli.matches("companion::run(").count(), 1);
}
