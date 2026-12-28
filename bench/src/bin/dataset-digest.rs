//! `dataset-digest --dataset DIR --torrents N [--seed S] [--expect FILE]`:
//! the digest line of a finished bench dataset, or a check of it against a
//! committed one (X-sec-S5-08-09; dev tooling, nothing here ships).
//!
//! Without `--expect` it prints the line (`dataset::digest_line`) for
//! `bench/datasets/10m.digest`. With it, it compares the dataset's line to
//! the file's first line. It opens the store read-only and changes nothing
//! but this: a title list that a killed run left in the index's folder is
//! removed, since it's no part of the dataset.
//!
//! Exit status: 0 printed, or the lines match; 1 they differ, or there's no
//! finished dataset for this key and store schema to compare (safe to
//! rebuild); 2 a folder this tool must never delete (not a dataset, the
//! data directory, an unreadable manifest), a usage error or an unreadable
//! `--expect` file.

use std::path::PathBuf;
use std::process::ExitCode;

use lodestar_bench::dataset::{self, Key, NoDigest};

const USAGE: &str = "usage: dataset-digest --dataset DIR --torrents N [--seed S] [--expect FILE]

  --dataset DIR   a finished bench dataset
  --torrents N    its torrent count
  --seed S        its generator seed (default 1, as size-report's)
  --expect FILE   compare with FILE's first line instead of printing";

struct Args {
    dataset: PathBuf,
    torrents: u64,
    seed: u64,
    expect: Option<PathBuf>,
}

fn parse(argv: Vec<String>) -> Result<Args, String> {
    let (mut dataset, mut torrents, mut seed, mut expect) = (None, None, 1, None);
    let mut it = argv.into_iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--dataset" => dataset = Some(PathBuf::from(value()?)),
            "--torrents" => torrents = Some(value()?.parse().map_err(|_| "--torrents: a number")?),
            "--seed" => seed = value()?.parse().map_err(|_| "--seed: a number")?,
            "--expect" => expect = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args {
        dataset: dataset.ok_or("--dataset is required")?,
        torrents: torrents.ok_or("--torrents is required")?,
        seed,
        expect,
    })
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1).collect()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("dataset-digest: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let line = dataset::digest_line(&args.dataset, Key::new(args.seed, args.torrents));
    let Some(path) = args.expect else {
        return match line {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        };
    };
    let want = match std::fs::read_to_string(&path) {
        Ok(text) => text.lines().next().unwrap_or("").trim().to_owned(),
        Err(e) => {
            eprintln!("dataset-digest: {}: {e}", path.display());
            return ExitCode::from(2);
        }
    };
    match line {
        Ok(line) if line == want => {
            println!("dataset-digest: matches {}", path.display());
            ExitCode::SUCCESS
        }
        Ok(line) => {
            println!(
                "dataset-digest: differs from {}\n  found: {line}\n  wanted: {want}",
                path.display()
            );
            ExitCode::from(1)
        }
        Err(e) => fail(&e),
    }
}

fn fail(e: &NoDigest) -> ExitCode {
    eprintln!("dataset-digest: {e}");
    match e {
        NoDigest::Foreign(_) => ExitCode::from(2),
        NoDigest::Unusable(_) => ExitCode::from(1),
    }
}
