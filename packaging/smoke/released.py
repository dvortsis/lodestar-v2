#!/usr/bin/env python3
"""The released versions that an update test starts from, for upgrade.sh and
upgrade.ps1: one line each, `VERSION LIBRARY IMAGE MSI`, from released.json.

  released.py [TAG]

Without a tag (a pull request, the nightly) it's every row: such a build is
newer than all of them, whatever Cargo.toml says.

With a tag (vX.Y.Z or vX.Y.Z-rc.N) it's the rows older than it. Nobody
updates to an older version, so a patch for an older line leaves the newer
rows out, and names them. It fails when no row is left, or when a patch
(Z above 0) has no older row of its own line X.Y.
"""
import json
import re
import sys
from pathlib import Path

ROWS = Path(__file__).resolve().with_name("released.json")


def number(version):
    return tuple(int(n) for n in version.split("."))


def starts(rows, tag=""):
    """The rows to update from, and the versions left out. Every row is a
    final version, so a pre-release is older than a row of the same number."""
    if not tag:
        return rows, []
    m = re.fullmatch(r"v(\d+\.\d+\.\d+)(-[0-9A-Za-z.-]+)?", tag)
    if not m:
        raise ValueError(f"{tag} isn't a version tag")
    new = number(m[1])
    older = [r for r in rows if number(r["version"]) < new]
    if not older:
        raise ValueError(f"released.json has no version older than {tag}")
    if new[2] and not any(number(r["version"])[:2] == new[:2] for r in older):
        raise ValueError(f"released.json has no older version of {new[0]}.{new[1]}: add the one before {tag}")
    return older, [r["version"] for r in rows if r not in older]


def main(argv):
    rows = json.loads(ROWS.read_text(encoding="utf-8"))
    try:
        older, left_out = starts(rows, argv[1] if len(argv) > 1 else "")
    except ValueError as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1
    for version in left_out:
        print(f"not tested: v{version} isn't older than {argv[1]}", file=sys.stderr)
    for r in older:
        print(r["version"], r["library"], r["image"], r["msi"])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
