#!/usr/bin/env python3
"""Sets the version Lodestar builds as, everywhere a build or a check reads it.

  python3 .github/scripts/set_version.py X.Y.Z            on main
  python3 .github/scripts/set_version.py X.Y.Z --release  on a release line

It changes the workspace version in Cargo.toml, our own crates in Cargo.lock
and fuzz/Cargo.lock, and web/src/lib/api/openapi.json. With --release it also
pins the Unraid templates to it (packaging/unraid/pin.py).

What people read isn't changed: a sentence that names a version may be about
the release before. With --release it lists each place in those pages that names
the newest version in packaging/smoke/released.json, to go through by hand.
It changes files only: no commit, no tag, no push.
"""
import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LOCKS = ("Cargo.lock", "fuzz/Cargo.lock")
OPENAPI = "web/src/lib/api/openapi.json"
READ = ("README.md", "docs/README.md", "docs/operations.md", "docs/user", "docs/legal", "crates/api/src/legal/notice.md")
WORKSPACE = re.compile(r'^(version\s*=\s*")([^"]*)(")', re.M)


class Refused(Exception):
    pass


def workspace(text, new):
    """Cargo.toml with `new` as the workspace's version (its first `version`,
    the one release.yml reads), and the old one."""
    m = WORKSPACE.search(text)
    if not m or "[workspace.package]" not in text[:m.start()]:
        raise Refused("Cargo.toml has no version in [workspace.package]")
    return text[:m.start(2)] + new + text[m.end(2):], m[2]


def lock(text, old, new):
    """A lock file with our crates at `new`: the packages at `old` whose name
    is ours and that come from no registry. Returns it and how many."""
    count = 0

    def change(m):
        nonlocal count
        block = m[0]
        if "\nsource = " in block or not re.search(r'^name = "lodestar[a-z0-9-]*"$', block, re.M):
            return block
        block, n = re.subn(rf'^version = "{re.escape(old)}"$', f'version = "{new}"', block, flags=re.M)
        count += n
        return block
    return re.sub(r"^\[\[package\]\]\n(?:.+\n?)+", change, text, flags=re.M), count


def openapi(text, old, new):
    was = f'"version": "{old}"'
    head, sep, rest = text.partition('"paths"')
    if head.count(was) != 1:
        raise Refused(f"{OPENAPI} doesn't have {was} once in its info")
    return head.replace(was, f'"version": "{new}"') + sep + rest


def changes(root, new):
    """Every file with its new text; nothing is written until all are made."""
    out = {}
    out["Cargo.toml"], old = workspace((root / "Cargo.toml").read_text(encoding="utf-8"), new)
    if old == new:
        return {}, old
    for name in LOCKS:
        out[name], count = lock((root / name).read_text(encoding="utf-8"), old, new)
        if not count:
            raise Refused(f"{name} has none of our crates at {old}")
    out[OPENAPI] = openapi((root / OPENAPI).read_text(encoding="utf-8"), old, new)
    return out, old


def mentions(root, version):
    """Each place in the pages people read that names `version`, with the words around it."""
    word = re.compile(rf"(?<![\d.]){re.escape(version)}(?!\.?\d)")
    for top in READ:
        path = root / top
        for page in sorted(path.rglob("*.md")) if path.is_dir() else [path]:
            if page.name == "revisions.md":
                continue  # history
            for n, line in enumerate(page.read_text(encoding="utf-8").splitlines(), 1):
                for m in word.finditer(line):
                    start = max(0, m.start() - 60)
                    yield f"{page.relative_to(root)}:{n}: {'…' * (start > 0)}{line[start:m.end() + 40].strip()}"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("version")
    p.add_argument("--release", action="store_true")
    args = p.parse_args()
    if not re.fullmatch(r"(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}", args.version):
        p.error(f"{args.version} isn't X.Y.Z (a candidate is tagged on its release's version)")
    try:
        new, old = changes(ROOT, args.version)
    except Refused as e:
        print(e, file=sys.stderr)
        return 1
    for name, text in new.items():
        (ROOT / name).write_text(text, encoding="utf-8", newline="\n")
        print(f"{name}: {old} -> {args.version}")
    if not new:
        print(f"the version is {old} already")
    if not args.release:
        return 0
    done = subprocess.run([sys.executable, str(ROOT / "packaging/unraid/pin.py"), args.version], cwd=ROOT)
    rows = json.loads((ROOT / "packaging/smoke/released.json").read_text(encoding="utf-8"))
    last = rows[-1]["version"]
    if last != args.version:
        print(f"\nThese places name {last}. Which of them should name {args.version}?")
        for line in mentions(ROOT, last):
            print(f"  {line}")
    return done.returncode


if __name__ == "__main__":
    sys.exit(main())
