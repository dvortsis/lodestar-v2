#!/usr/bin/env python3
"""Whether a release's metadata says what its update does (upgrade.sh, upgrade.ps1).

  claims.py TAG FILE

FILE has a line for each version the test updated from:
`VERSION MIGRATED REINDEXED`, the last two yes or no: the update changed the
library's format (it kept a copy of the old one), and it rebuilt the search
index (in a folder of a new name). `migrates` and `reindex` in
docs/releases/vX.Y.Z.update.json, which people read before they update, must be
true exactly when that happened from a version that may update directly
(`min_from` or newer).
"""
import json
import sys
from pathlib import Path

RELEASES = Path(__file__).resolve().parents[2] / "docs/releases"


def number(version):
    return tuple(int(n) for n in version.split("."))


def wrong(meta, seen):
    """What the metadata gets wrong. `seen`: (version, migrated, reindexed)."""
    direct = [s for s in seen if meta["min_from"] is None or number(s[0]) >= number(meta["min_from"].split("-")[0])]
    if not direct:
        return [f"no tested version may update directly (min_from {meta['min_from']}), so nothing shows whether it's right"]
    out = []
    for key, what, i in (("migrates", "changed the library's format", 1), ("reindex", "rebuilt the search index", 2)):
        did = [s[0] for s in direct if s[i]]
        if did and not meta[key]:
            out.append(f'"{key}" is false, but the update from {", ".join(did)} {what}')
        elif meta[key] and not did:
            out.append(f'"{key}" is true, but no update from {", ".join(s[0] for s in direct)} {what}')
    return out


def main(argv):
    tag, seen = argv[1], []
    for line in Path(argv[2]).read_text(encoding="utf-8-sig").splitlines():
        version, *did = line.split()
        if len(did) != 2 or not set(did) <= {"yes", "no"}:
            raise SystemExit(f"::error::{argv[2]}: {line!r}")
        seen.append((version, did[0] == "yes", did[1] == "yes"))
    path = RELEASES / f"{tag.split('-')[0]}.update.json"
    problems = wrong(json.loads(path.read_text(encoding="utf-8")), seen)
    for problem in problems:
        print(f"::error::{path.name}: {problem}", file=sys.stderr)
    if not problems:
        print(f"{path.name}: migrates and reindex are what the update did")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
