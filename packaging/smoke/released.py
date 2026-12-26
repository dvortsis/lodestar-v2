#!/usr/bin/env python3
"""The released versions that an update test starts from, for the upgrade*
scripts here: one line each, oldest first, `VERSION LIBRARY IMAGE MSI TARBALL
ZIP`, from released.json.

  released.py [TAG]
  git tag --list | released.py TAG --tags

Without a tag (a pull request, the nightly) it's every row: such a build is
newer than all of them, whatever Cargo.toml says.

With a tag (vX.Y.Z or vX.Y.Z-rc.N) it's the rows older than it. Nobody
updates to an older version, so a patch for an older line leaves the newer
rows out, and names them. It fails when no row is left.

With --tags it reads the repository's tags and also fails for each older
final version that has no row: a release nobody added here would never be
updated from. TAG itself needn't exist yet. A version that was tagged but
never released gets an entry of its own: {"version": …, "never_released":
"the reason"}.
"""
import argparse
import json
import re
import sys
from pathlib import Path

ENTRIES = Path(__file__).resolve().with_name("released.json")


def number(version):
    return tuple(int(n) for n in version.split("."))


def rows_of(entries):
    return [e for e in entries if "never_released" not in e]


def target(tag):
    """The version a tag stands for. Rows and tags compared with it are final
    versions, so a pre-release is older than one of the same number."""
    m = re.fullmatch(r"v(\d+\.\d+\.\d+)(-[0-9A-Za-z.-]+)?", tag)
    if not m:
        raise ValueError(f"{tag} isn't a version tag")
    return number(m[1])


def starts(entries, tag=""):
    """The rows to update from, and the versions left out."""
    rows = rows_of(entries)
    if not tag:
        return rows, []
    older = [r for r in rows if number(r["version"]) < target(tag)]
    if not older:
        raise ValueError(f"released.json has no version older than {tag}")
    return older, [r["version"] for r in rows if r not in older]


def forgotten(entries, tag, tags):
    """The final versions among `tags` that are older than `tag` and have no entry."""
    finals = [t[1:] for t in tags if re.fullmatch(r"v\d+\.\d+\.\d+", t)]
    older = sorted((v for v in finals if number(v) < target(tag)), key=number)
    if not older:
        raise ValueError(f"no tag of a final version is older than {tag}: are the tags fetched?")
    known = {e["version"] for e in entries}
    return [v for v in older if v not in known]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("tag", nargs="?", default="")
    p.add_argument("--tags", action="store_true", help="read the repository's tags from standard input")
    args = p.parse_args()
    if args.tags and not args.tag:
        p.error("--tags needs TAG")
    entries = json.loads(ENTRIES.read_text(encoding="utf-8"))
    try:
        older, left_out = starts(entries, args.tag)
        missing = forgotten(entries, args.tag, sys.stdin.read().split()) if args.tags else []
    except ValueError as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1
    for version in missing:
        print(f"::error::v{version} has no row in packaging/smoke/released.json, so the update from it to {args.tag} "
              "isn't tested (docs/operations/release.md, After a release)", file=sys.stderr)
    if missing:
        return 1
    for version in left_out:
        print(f"not tested: v{version} isn't older than {args.tag}", file=sys.stderr)
    for r in older:
        print(r["version"], r["library"], r["image"], r["msi"], r["tarball"], r["zip"])
    return 0


if __name__ == "__main__":
    sys.exit(main())
