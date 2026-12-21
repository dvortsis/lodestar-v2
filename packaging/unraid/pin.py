#!/usr/bin/env python3
"""Pins the Unraid templates to one release, on its release branch.

Run: python3 packaging/unraid/pin.py [X.Y.Z]
With no version it pins to the workspace version in Cargo.toml, which the release branch sets
before the tag (release.yml refuses a tag that doesn't match it). Every template then pulls
ghcr.io/dvortsis/lodestar-v2:X.Y.Z instead of :latest, and its links into this repository
(TemplateURL, ReadMe, Icon) use the git tag vX.Y.Z instead of main. An install from a released
template stays on that release until its user changes the tag
(docs/decisions/2026-12-21-X-aud-unraid-pin.md). Then it runs validate.py.
"""
import re
import sys
from pathlib import Path

import validate

REPOSITORY = re.compile(r"(<Repository>\s*" + re.escape(validate.IMAGE) + r":)[^<\s]+(\s*</Repository>)")


def pin_text(text: str, version: str) -> str:
    """The template with its image tag set to `version` and its repository links to `vversion`."""
    text, n = REPOSITORY.subn(lambda m: f"{m.group(1)}{version}{m.group(2)}", text)
    if n != 1:
        raise ValueError(f"expected one <Repository> pulling {validate.IMAGE}, found {n}")
    return validate.REPO_LINK.sub(lambda m: f"{m.group(1)}v{version}", text)


def pin(folder: Path, version: str) -> None:
    """Pins every template in TEMPLATES. Writes nothing unless every template could be pinned."""
    if version.startswith("v"):
        version = version[1:]
    if not validate.VERSION.fullmatch(version):
        raise ValueError(f"{version!r} is not MAJOR.MINOR.PATCH[-prerelease]")
    pinned = {}
    for name in validate.TEMPLATES:
        path = folder / name
        try:
            pinned[path] = pin_text(path.read_text(encoding="utf-8"), version)
        except ValueError as e:
            raise ValueError(f"{name}: {e}") from None
    for path, text in pinned.items():
        path.write_text(text, encoding="utf-8")


def main(argv: list[str], folder: Path = Path(__file__).parent, cargo: Path = validate.ROOT_CARGO) -> int:
    if len(argv) > 1 or (argv and argv[0].startswith("-")):
        print("usage: pin.py [X.Y.Z]  (default: the version in Cargo.toml)", file=sys.stderr)
        return 2
    version = argv[0] if argv else validate.workspace_version(cargo)
    if not version:
        print(f"no version given and none found in {cargo}", file=sys.stderr)
        return 2
    try:
        pin(folder, version)
    except ValueError as e:
        print(f"nothing pinned: {e}", file=sys.stderr)
        return 1
    print(f"pinned the templates to {version.removeprefix('v')}")
    return validate.main(folder, cargo=cargo)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
