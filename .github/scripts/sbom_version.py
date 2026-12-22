#!/usr/bin/env python3
"""Make a release SBOM name the release version (X-sbom-version).

cargo-cyclonedx writes the `lodestar` crate's Cargo.toml version and
`npm sbom` writes the web package's `0.0.0`, so a pre-release, nightly or dev
build's SBOMs named another version than the files they ship beside. This
sets the SBOM's own component (metadata.component) to VERSION: its version,
the version in its purl and in its bom-ref, the same for the components
nested in it that carry its version (cargo-cyclonedx's binary targets), and
every reference to a bom-ref it changed (dependencies, compositions). The
components and dependencies the SBOM lists are left exactly as they are.

Usage:
  sbom_version.py set VERSION FILE...    rewrite each file in place
  sbom_version.py check VERSION FILE...  fail unless each file names VERSION

The output is the input's own layout (two-space JSON, its final newline or
none), so the same input always gives the same bytes. Exit status 0 when
done, 1 with one line per problem. Standard library only.
"""

import copy
import json
import os
import re
import shutil
import sys
import tempfile

# Strict semver without build metadata, as package-gate's versions are: none
# needs percent-encoding in a purl.
VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
                     r"(-(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*)?")
# pkg:type/[namespace/]name@version[?qualifiers][#subpath]
PURL = re.compile(r"(pkg:[^@?#]+)@([^?#]+)([?#].*)?", re.S)
# Keys whose string values, or list of strings, name a bom-ref.
REF_KEYS = {"ref", "dependsOn", "provides", "assemblies", "dependencies"}


class Problem(Exception):
    pass


def purl_version(purl):
    m = PURL.fullmatch(purl) if isinstance(purl, str) else None
    return m and m[2]


def ref_with(ref, old, new):
    """The bom-ref with its version (after `#` or `@`, before the end or a
    space) changed, or None when it doesn't hold the version that way."""
    pattern = re.compile(r"(?<=[#@])" + re.escape(old) + r"(?=$| )")
    if not isinstance(ref, str) or len(pattern.findall(ref)) != 1:
        return None
    return pattern.sub(lambda _: new, ref)


def own_components(top):
    """The top component and the components nested in it, depth first."""
    yield top
    for c in top.get("components") or []:
        if isinstance(c, dict):
            yield from own_components(c)


def renamed_refs(node, refs, key=None):
    """node with every reference in refs (old bom-ref -> new) renamed."""
    if isinstance(node, dict):
        return {k: renamed_refs(v, refs, k) for k, v in node.items()}
    if isinstance(node, list):
        return [renamed_refs(v, refs, key) for v in node]
    if isinstance(node, str) and key in REF_KEYS:
        return refs.get(node, node)
    return node


def references(node, key=None):
    """Every reference renamed_refs would visit."""
    if isinstance(node, dict):
        for k, v in node.items():
            yield from references(v, k)
    elif isinstance(node, list):
        for v in node:
            yield from references(v, key)
    elif isinstance(node, str) and key in REF_KEYS:
        yield node


def parse(text):
    """The SBOM in text. Raises Problem when it isn't a JSON object whose
    metadata and metadata.component, where it has them, are objects too."""
    bom = json.loads(text)
    if not isinstance(bom, dict):
        raise Problem("not a JSON object")
    metadata = bom.get("metadata")
    if metadata is not None and not isinstance(metadata, dict):
        raise Problem("metadata is not an object")
    top = (metadata or {}).get("component")
    if top is not None and not isinstance(top, dict):
        raise Problem("metadata.component is not an object")
    return bom


def set_version(bom, version):
    """The BOM with its own component at version. Raises Problem when it
    isn't the shape this expects."""
    if not VERSION.fullmatch(version):
        raise Problem(f"{version!r} is not MAJOR.MINOR.PATCH[-prerelease]")
    bom = copy.deepcopy(bom)
    before = {c.get("bom-ref") for c in iter_components(bom)}
    top = (bom.get("metadata") or {}).get("component")
    if not isinstance(top, dict):
        raise Problem("no metadata.component")
    old = top.get("version")
    if not isinstance(old, str) or not old:
        raise Problem("metadata.component has no version")
    base = PURL.fullmatch(top.get("purl") or "")
    if not base or base[2] != old:
        raise Problem(f"metadata.component's purl doesn't hold its version {old!r}")
    if ref_with(top.get("bom-ref"), old, version) is None:
        raise Problem(f"metadata.component's bom-ref doesn't end in its version {old!r}")
    refs = {}
    for c in own_components(top):
        p = PURL.fullmatch(c.get("purl") or "")
        # Only the parts of this same package at this same version.
        if c.get("version") != old or not p or p[1] != base[1] or p[2] != old:
            continue
        c["version"] = version
        c["purl"] = f"{p[1]}@{version}{p[3] or ''}"
        new_ref = ref_with(c.get("bom-ref"), old, version)
        if new_ref is not None:
            refs[c["bom-ref"]] = new_ref
            c["bom-ref"] = new_ref
    if any(r in before and r not in refs for r in refs.values()) or len(set(refs.values())) != len(refs):
        raise Problem("a new bom-ref is one the SBOM already uses")
    # The references outside the components (dependencies, compositions);
    # the components themselves are left as they are.
    return {k: (v if k in ("metadata", "components") else renamed_refs(v, refs)) for k, v in bom.items()}


def iter_components(bom):
    top = (bom.get("metadata") or {}).get("component")
    if isinstance(top, dict):
        yield from own_components(top)
    for c in bom.get("components") or []:
        if isinstance(c, dict):
            yield from own_components(c)


def version_problems(bom, version):
    """Why the BOM doesn't name version, independently of set_version."""
    if not VERSION.fullmatch(version):
        return [f"{version!r} is not MAJOR.MINOR.PATCH[-prerelease]"]
    out = []
    top = (bom.get("metadata") or {}).get("component") or {}
    if top.get("version") != version:
        out.append(f"metadata.component.version is {top.get('version')!r}, not {version!r}")
    if purl_version(top.get("purl")) != version:
        out.append(f"metadata.component's purl names {purl_version(top.get('purl'))!r}, not {version!r}")
    if ref_with(top.get("bom-ref"), version, version) is None:
        out.append(f"metadata.component's bom-ref doesn't end in {version!r}")
    # The parts of the same package nested in it (the binary targets) too.
    base = PURL.fullmatch(top.get("purl") or "")
    for c in list(own_components(top))[1:]:
        p = PURL.fullmatch(c.get("purl") or "")
        if base and p and p[1] == base[1] and (
                (c.get("version"), p[2]) != (version, version) or ref_with(c.get("bom-ref"), version, version) is None):
            out.append(f"a part of metadata.component names {c.get('version')!r} or another bom-ref, not {version!r}")
    # Every reference outside the components names a component the SBOM defines.
    defined = {c.get("bom-ref") for c in iter_components(bom)}
    used = {r for k, v in bom.items() if k not in ("metadata", "components") for r in references(v)}
    if used - defined:
        out.append(f"{len(used - defined)} reference(s) name no component")
    return out


def dump(bom, newline):
    return json.dumps(bom, indent=2, ensure_ascii=False) + ("\n" if newline else "")


def main(argv):
    if len(argv) < 4 or argv[1] not in ("set", "check"):
        print(__doc__.strip().split("\n\n")[1], file=sys.stderr)
        return 2
    mode, version, paths = argv[1], argv[2], argv[3:]
    problems = []
    for path in paths:
        try:
            with open(path, encoding="utf-8") as f:
                text = f.read()
            bom = parse(text)
            if mode == "set":
                out = dump(set_version(bom, version), text.endswith("\n")).encode("utf-8")
                # Written beside it and moved over it, so a failure leaves the file as it was.
                fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path) or ".", prefix=".sbom-version-")
                try:
                    with os.fdopen(fd, "wb") as f:
                        f.write(out)
                    shutil.copymode(path, tmp)
                    os.replace(tmp, path)
                except BaseException:
                    os.unlink(tmp)
                    raise
                print(f"{path}: {bom['metadata']['component']['version']!r} -> {version!r}")
            else:
                found = version_problems(bom, version)
                problems += [f"{path}: {p}" for p in found]
                if not found:
                    print(f"{path}: names {version}")
        except (OSError, ValueError, Problem) as e:
            problems.append(f"{path}: {e}")
        except RecursionError:
            problems.append(f"{path}: nests too deeply")
        except (AttributeError, TypeError):
            problems.append(f"{path}: not the shape of an SBOM")
    for p in problems:
        print(p)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
