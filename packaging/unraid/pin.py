#!/usr/bin/env python3
"""Pins the Unraid templates to one release, or puts them back to main's form.

Run: python3 packaging/unraid/pin.py [X.Y.Z]    pin
     python3 packaging/unraid/pin.py --unpin    back to :latest and links to main
With no version it pins to the workspace version in Cargo.toml, which a release sets before its
tag (release.yml refuses a tag that doesn't match it). Every template then pulls
ghcr.io/dvortsis/lodestar-v2:X.Y.Z instead of :latest, and its links into this repository
(TemplateURL, ReadMe, Icon) use the git tag vX.Y.Z instead of main. An install from a released
template stays on that release until its user changes the tag. --unpin undoes it, for a release
tagged on main: pin, tag, unpin (docs/decisions/2026-12-21-X-aud-unraid-pin.md). Either way it
then runs validate.py.
"""
import re
import sys
from pathlib import Path

import validate

REPOSITORY = re.compile(r"(<Repository>\s*" + re.escape(validate.IMAGE) + r":)[^<\s]+(\s*</Repository>)")
USAGE = "usage: pin.py [X.Y.Z]  (default: the version in Cargo.toml)\n       pin.py --unpin"


def pin_text(text: str, version: str) -> str:
    """The template with its image tag set to `version` and its repository links to `vversion`,
    or, with version "latest", to :latest and links to main."""
    text, n = REPOSITORY.subn(lambda m: f"{m.group(1)}{version}{m.group(2)}", text)
    if n != 1:
        raise ValueError(f"expected one <Repository> pulling {validate.IMAGE}, found {n}")
    ref = "main" if version == "latest" else f"v{version}"
    return validate.REPO_LINK.sub(lambda m: f"{m.group(1)}{ref}", text)


def unpin_text(text: str) -> str:
    """The template in main's form: :latest, with every repository link on main."""
    return pin_text(text, "latest")


def _write_all(folder: Path, change) -> None:
    """Applies `change` to every template in TEMPLATES. Writes nothing unless every one changed."""
    changed = {}
    for name in validate.TEMPLATES:
        path = folder / name
        try:
            changed[path] = change(path.read_text(encoding="utf-8"))
        except ValueError as e:
            raise ValueError(f"{name}: {e}") from None
    for path, text in changed.items():
        path.write_text(text, encoding="utf-8")


def pin(folder: Path, version: str) -> None:
    """Pins every template in TEMPLATES. Writes nothing unless every template could be pinned."""
    if version.startswith("v"):
        version = version[1:]
    if not validate.is_version(version):
        raise ValueError(f"{version!r} is not MAJOR.MINOR.PATCH[-prerelease]")
    _write_all(folder, lambda text: pin_text(text, version))


def unpin(folder: Path) -> None:
    """Puts every template in TEMPLATES back to :latest and links to main."""
    _write_all(folder, unpin_text)


def main(argv: list[str], folder: Path = Path(__file__).parent, cargo: Path = validate.ROOT_CARGO) -> int:
    if argv == ["--unpin"]:
        try:
            unpin(folder)
        except ValueError as e:
            print(f"nothing unpinned: {e}", file=sys.stderr)
            return 1
        print("put the templates back to :latest and links to main")
        return validate.main(folder, cargo=cargo)
    if len(argv) > 1 or (argv and argv[0].startswith("-")):
        print(USAGE, file=sys.stderr)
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
