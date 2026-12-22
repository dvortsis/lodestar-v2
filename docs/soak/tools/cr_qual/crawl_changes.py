#!/usr/bin/env python3
"""What changed on the crawl path between the qualified commit and the release cut.

  python3 crawl_changes.py QUALIFIED CUT [--repo DIR]

A tripwire, not a verdict (runner, 2026-12-22). For each commit it lists, the runner writes down
why it can't move the rate, the latency or the memory, or orders a fresh run. Changes to the
defaults, scheduling, admission, the peer protocols, and index or store writes on the crawl path
always mean a fresh run.

Exit: 0 nothing changed there, 3 something did, 1 the commits can't be compared.
"""

import argparse
import re
import subprocess
import sys

# The crates a new torrent passes through, the binary that sets them up, and what they're built
# from. Too wide is safe here: a line too many costs a sentence, a missing one a wrong release.
PATHS = ("crates/dht", "crates/peer-wire", "crates/utp", "crates/pipeline", "crates/store", "crates/search",
         "crates/bencode", "crates/metainfo", "crates/network-policy", "crates/filter", "crates/classify",
         "crates/release-parser", "crates/sources", "crates/sources-plugins", "crates/sources-feeds", "crates/update",
         "crates/tracker-scrape", "crates/log", "crates/cluster", "crates/companions", "crates/integrations", "crates/lodestar", "Cargo.toml", "Cargo.lock", "packaging/docker")
# Tests and benches run in no release.
EXCLUDE = (":(exclude)crates/*/tests/**", ":(exclude)crates/*/benches/**")


def git(repo, *argv):
    return subprocess.run(["git", "-C", repo, *argv], capture_output=True, text=True, check=False)


def commit(repo, name):
    if name.startswith("-"):
        return None
    done = git(repo, "rev-parse", "--verify", "--quiet", name + "^{commit}")
    sha = done.stdout.strip()
    return sha if done.returncode == 0 and re.fullmatch(r"[0-9a-f]{40}", sha) else None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("qualified")
    parser.add_argument("cut")
    parser.add_argument("--repo", default=".")
    args = parser.parse_args(argv)
    old, new = commit(args.repo, args.qualified), commit(args.repo, args.cut)
    if old is None or new is None:
        print("one of the commits isn't in this clone: fetch it first", file=sys.stderr)
        return 1
    if git(args.repo, "merge-base", "--is-ancestor", old, new).returncode != 0:
        print("the cut doesn't contain the qualified commit, or this clone is too shallow to tell", file=sys.stderr)
        return 1
    spec = ["--", *(f":(top){p}" for p in PATHS), *(e.replace(":(exclude)", ":(top,exclude,glob)") for e in EXCLUDE)]
    files = git(args.repo, "diff", "--name-status", "--no-renames", old, new, *spec)
    log = git(args.repo, "log", "--first-parent", "-m", "--format=%h %s", f"{old}..{new}", *spec)
    if files.returncode != 0 or log.returncode != 0:
        print("git couldn't compare the commits", file=sys.stderr)
        return 1
    if not files.stdout.strip():
        print("nothing changed on the crawl path")
        return 0
    print("Merges and commits that touch the crawl path:\n" + log.stdout + "\nFiles:\n" + files.stdout, end="")
    return 3


if __name__ == "__main__":
    sys.exit(main())
