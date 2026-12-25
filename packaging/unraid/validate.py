#!/usr/bin/env python3
"""Checks the Unraid Community Applications templates in this directory.

Run: python3 packaging/unraid/validate.py [--release vX.Y.Z]
Each template must be well-formed XML and carry the fields CA requires.

Image tag and links (X-aud-unraid-pin, docs/decisions/2026-12-21-X-aud-unraid-pin.md): on main
every template pulls :latest and links main. A release pins them with pin.py to the
workspace version in Cargo.toml: the image's version tag, and this repository's links at that
version's tag; pin.py --unpin puts them back. --release vX.Y.Z (the tag being published) also
refuses a template that isn't pinned to that release.
"""
import argparse
import importlib.util
import re
import shlex
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

REQUIRED = ["Name", "Repository", "Network", "Support", "Project",
            "Overview", "Category", "Icon", "TemplateURL"]
CONFIG_ATTRS = ["Name", "Target", "Default", "Mode", "Description", "Type", "Display", "Required"]
TEMPLATES = {
    "lodestar.xml": {"webui": True, "ports": {"8090", "6881"}, "paths": {"/data"}},
    # LODESTAR_EXIT_ON_NETWORK_LOSS: without it, Lodestar stays in a dead network after gluetun
    # restarts (X-gluetun-restart-recover).
    "lodestar-gluetun.xml": {"webui": True, "extra": "--network=container:gluetun", "paths": {"/data"},
                             "vars": {"LODESTAR_EXIT_ON_NETWORK_LOSS"}},
    # "requires" is the oldest Lodestar the template works with, as vMAJOR.MINOR. Unraid's template
    # format has no field for it (<Requires> is free text shown on the install page), so this table
    # is the machine-readable source: check() makes the Overview and <Requires> name it, and refuses
    # a pin to an older release.
    "lodestar-worker.xml": {"webui": False, "vars": {"LODESTAR_JOIN", "LODESTAR_TOKEN"}, "requires": "v1.0"},
}
IMAGE = "ghcr.io/dvortsis/lodestar-v2"
ROOT = Path(__file__).resolve().parents[2]
ROOT_CARGO = ROOT / "Cargo.toml"


def _load_update_manifest():
    """release.yml's own version check (update_manifest.py check-version), so a template can pin
    exactly the versions a release can be tagged with."""
    spec = importlib.util.spec_from_file_location(
        "update_manifest", ROOT / ".github" / "scripts" / "update_manifest.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_UPDATE_MANIFEST = _load_update_manifest()
REQUIRES = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


def is_version(v: str) -> bool:
    """Strict semantic version MAJOR.MINOR.PATCH[-prerelease], no build metadata, as release.yml's
    check-version step accepts it."""
    try:
        _UPDATE_MANIFEST.check_version(v)
    except _UPDATE_MANIFEST.Refused:
        return False
    return True


def base_version(v: str) -> tuple[int, int, int]:
    """MAJOR.MINOR.PATCH of a version that is_version accepts, its pre-release part aside."""
    major, minor, patch = v.split("-", 1)[0].split(".")
    return int(major), int(minor), int(patch)


def minimum(rules: dict) -> tuple[int, int, int] | None:
    """The oldest release a template works with, from its "requires" entry, or None."""
    if "requires" not in rules:
        return None
    m = REQUIRES.fullmatch(rules["requires"])
    if not m:
        raise ValueError(f"TEMPLATES 'requires' {rules['requires']!r} is not vMAJOR.MINOR")
    return int(m.group(1)), int(m.group(2)), 0
# A link into this repository's files at a ref (a branch or a tag); group 2 is the ref.
REPO_LINK = re.compile(r"(https://(?:github\.com/dvortsis/lodestar-v2/(?:raw|blob|tree)"
                       r"|raw\.githubusercontent\.com/dvortsis/lodestar-v2)/)([^/\s<>\"']+)(?=/)")
PIN_HOWTO = "run python3 packaging/unraid/pin.py on the release branch (it pins to Cargo.toml's version)"
NETWORK_CONTAINER = re.compile(r"--net(?:work)?[= ]container:(\S+)")
# Only `lodestar worker` reads it. The main Lodestar (serve) refuses to start while it is set,
# even empty (docs/decisions/2026-12-11-X-vpn-serve-env.md), and Unraid passes every declared
# variable to the container, blank ones included.
WORKER_INTERFACE = "LODESTAR_DHT_INTERFACE"
WORKER_INTERFACE_HOWTO = (
    "Remove it: no main template declares it, not even empty. The main Lodestar's crawl "
    "interface is its own setting, VPN interface in Settings, Crawler (crawler.interface). On a "
    "worker container a user adds it with Add another Path, Port, Variable, Label or Device: a "
    "Variable with key LODESTAR_DHT_INTERFACE and the interface's name as its value, such as wg0."
)


# lodestar's own options before its subcommand (`Cli` in crates/lodestar/src/cli/mod.rs, and
# `lodestar --help`): --config PATH, the only one that takes a value, given as `--config PATH` or
# `--config=PATH`. The others, -h, --help, -V and --version, print and exit, so no command runs.
OPTIONS_WITH_A_VALUE = {"--config"}
# Characters that make a shell do more than split words: command separators and newlines
# (`--config /x; worker` runs serve, then a command named worker), redirections, substitutions
# (`$(...)`, backticks, `$VAR`), comments, subshells and braces, and globs. shlex doesn't treat
# them as a shell does, so PostArgs holding any of them reads as a main template.
SHELL_SYNTAX = frozenset(";&|<>$`\n\r*?[#(){}")


def runs_worker(post_args: str) -> bool:
    """Whether a template's PostArgs runs `lodestar worker`: its first word that isn't an option
    or --config's value is `worker`. An empty PostArgs runs the image's default, serve.

    Fails safe: an option lodestar doesn't have, --config twice, an empty value or one that
    starts with "-", `--` (after it lodestar takes no subcommand), PostArgs that can't be split
    and PostArgs with any shell syntax (SHELL_SYNTAX) is read as the main template, so the stricter
    rule applies. A lone "-" as --config's value is refused too, though lodestar's parser takes
    it: deliberately stricter, as no template needs it.

    PostArgs goes on the docker command line Unraid runs through a shell. `shlex` splits only
    plain words with quotes and backslashes as a shell does; it doesn't know separators,
    redirections, substitutions, comments or globs, so any of those characters, even quoted,
    makes the PostArgs a main template's.
    """
    if any(ch in SHELL_SYNTAX for ch in post_args):
        return False
    try:
        words = shlex.split(post_args)
    except ValueError:
        return False
    seen = set()
    i = 0
    while i < len(words):
        word = words[i]
        if not word.startswith("-"):
            return word == "worker"
        name, eq, value = word.partition("=")
        # lodestar refuses an option it doesn't have, and --config given twice.
        if name not in OPTIONS_WITH_A_VALUE or name in seen:
            return False
        seen.add(name)
        if not eq:
            i += 1
            # lodestar reads a value that starts with "-" as an option and refuses to start. Its
            # parser takes a lone "-"; refusing that too is deliberately stricter.
            if i >= len(words) or words[i].startswith("-"):
                return False
            value = words[i]
        # It refuses an empty value too (`--config=`, `--config ""`).
        if not value:
            return False
        i += 1
    return False


def image_tag(root: ET.Element) -> str | None:
    """The tag of Lodestar's image that <Repository> pulls, or None when it pulls another image
    or names no tag."""
    repo = (root.findtext("Repository") or "").strip()
    image, sep, tag = repo.rpartition(":")
    if not sep or image != IMAGE:
        return None
    return tag


def pin_errors(path: Path, root: ET.Element, text: str) -> list[str]:
    """The image tag and the repository links agree: :latest with links to main (main), or a
    version tag X.Y.Z with links to its git tag vX.Y.Z (a release). TemplateURL is this file."""
    tag = image_tag(root)
    if tag is None or (tag != "latest" and not is_version(tag)):
        return [f"<Repository> must be {IMAGE}:latest on main or {IMAGE}:X.Y.Z on a release; {PIN_HOWTO}"]
    ref = "main" if tag == "latest" else f"v{tag}"
    errors = [f"links {m.group(2)!r}, but the image tag is {tag!r}: every link into the repository "
              f"must use {ref!r}; {PIN_HOWTO}"
              for m in REPO_LINK.finditer(text) if m.group(2) != ref]
    want = f"https://github.com/dvortsis/lodestar-v2/raw/{ref}/packaging/unraid/{path.name}"
    if (root.findtext("TemplateURL") or "").strip() != want:
        errors.append(f"<TemplateURL> must be {want}")
    return errors


def workspace_version(cargo: Path) -> str | None:
    """The first `version = "..."` line of Cargo.toml, as release.yml reads it."""
    try:
        text = cargo.read_text(encoding="utf-8")
    except OSError:
        return None
    m = re.search(r'^version\s*=\s*"([^"]*)"', text, re.MULTILINE)
    return m.group(1) if m else None


def release_errors(pins: dict[str, str | None], cargo: Path, release: str | None) -> list[str]:
    """Checks across the templates: one image tag for all; a version tag is the workspace version
    (its pre-release part aside, as release.yml compares a tag with it); and with --release, every
    template pins that release."""
    errors = []
    tags = {t for t in pins.values() if t is not None}
    if len(tags) > 1:
        errors.append("the templates pull different image tags: "
                      + ", ".join(f"{n} {t}" for n, t in pins.items()) + f"; {PIN_HOWTO}")
    pinned = sorted(t for t in tags if t != "latest")
    if pinned:
        base = workspace_version(cargo)
        for t in pinned:
            if base is None:
                errors.append(f"the templates pin {t}, but no version was found in {cargo.name}")
            elif t.split("-", 1)[0] != base:
                errors.append(f"the templates pin {t}, but {cargo.name}'s version is {base}; {PIN_HOWTO}")
    if release is not None:
        version = release[1:] if release.startswith("v") else ""
        if not is_version(version):
            return errors + [f"--release {release!r} is not vMAJOR.MINOR.PATCH[-prerelease]"]
        # A pre-release tag may ship the template pinned to its final version, so the final tag
        # can go on the same commit as the last release candidate.
        allowed = {version, version.split("-", 1)[0]}
        for name, t in pins.items():
            # None: check() has already refused that template's <Repository>.
            if t is not None and t not in allowed:
                errors.append(f"{name}: pulls {IMAGE}:{t}, but release {release} must pin "
                              + " or ".join(sorted(allowed)) + f"; {PIN_HOWTO}")
    return errors


def blank_parts(config: ET.Element) -> str:
    """Which of a Config's Default and value are blank, for a message: "" when neither is."""
    default = not (config.get("Default") or "").strip()
    value = not (config.text or "").strip()
    if default and value:
        return " with an empty Default and value"
    if default:
        return " with an empty Default"
    if value:
        return " with an empty value"
    return ""


def check(path: Path, rules: dict) -> list[str]:
    errors = []
    try:
        root = ET.parse(path).getroot()
    except ET.ParseError as e:
        return [f"not well-formed: {e}"]
    if root.tag != "Container" or root.get("version") != "2":
        errors.append('root must be <Container version="2">')
    for tag in REQUIRED:
        el = root.find(tag)
        if el is None or not (el.text or "").strip():
            errors.append(f"<{tag}> missing or empty")
    errors += pin_errors(path, root, path.read_text(encoding="utf-8"))
    icon = (root.findtext("Icon") or "")
    if not icon.endswith("packaging/icons/lodestar-256.png"):
        errors.append("Icon must point at packaging/icons/lodestar-256.png")
    webui = root.findtext("WebUI") or ""
    if rules["webui"] and "8090" not in webui:
        errors.append("WebUI must target 8090")
    if rules.get("ports") and "[PORT:8090]" not in webui:
        errors.append("WebUI must use [PORT:8090]")
    extra = root.findtext("ExtraParams") or ""
    if "extra" in rules and rules["extra"] not in extra:
        errors.append(f"ExtraParams must contain {rules['extra']}")
    # Shutdown saves the index and database and is bounded at 10 s after a stalled client;
    # Docker's default stop timeout (10 s) would kill it first.
    if "--stop-timeout=60" not in extra.split():
        errors.append("ExtraParams must contain --stop-timeout=60")
    # A pinned template pulls exactly that release; one older than the template needs can't run it
    # (a pre-release of the minimum counts as it).
    tag = image_tag(root)
    floor = minimum(rules)
    if floor is not None and tag is not None and is_version(tag) and base_version(tag) < floor:
        errors.append(f"pins {tag}, but this template needs Lodestar {rules['requires']} or newer "
                      f"(TEMPLATES 'requires'); pin a release that has it, or change the template")
    if "requires" in rules and rules["requires"] not in (root.findtext("Overview") or ""):
        errors.append(f"Overview must say it requires Lodestar {rules['requires']}+")
    # <Requires> is shown on the install page. Every template carries the element; one that
    # depends on something else must name it, or a user installs it and it can't start.
    requires_el = root.find("Requires")
    requires = (requires_el.text or "").strip() if requires_el is not None else ""
    if requires_el is None:
        errors.append("<Requires> element missing")
    if "requires" in rules and rules["requires"] not in requires:
        errors.append(f"<Requires> must name Lodestar {rules['requires']} or newer")
    # The dependency can also come from the Network type ("container:NAME").
    network = (root.findtext("Network") or "").strip()
    # The network-loss exit needs a restart policy to come back: Unraid adds none of its own.
    targets_all = {c.get("Target") for c in root.iter("Config")}
    if "LODESTAR_EXIT_ON_NETWORK_LOSS" in targets_all and "--restart=unless-stopped" not in extra.split():
        errors.append("ExtraParams must contain --restart=unless-stopped with LODESTAR_EXIT_ON_NETWORK_LOSS")
    names = NETWORK_CONTAINER.findall(extra)
    if network.startswith("container:"):
        names.append(network[len("container:"):])
    for name in names:
        if name not in requires:
            errors.append(f"<Requires> must name the running container {name!r} (it runs in that container's network)")
    # The first sentence says what the container is. A leading "Requires Lodestar v1.0+." comes first.
    overview = " ".join((root.findtext("Overview") or "").split())
    sentences = [x for x in re.split(r"(?<=[.!?])\s+", overview) if x and not x.startswith("Requires ")]
    first = sentences[0] if sentences else ""
    if overview and (len(first.split()) < 5 or not re.search(r"Lodestar|worker", first)):
        errors.append("Overview's first sentence must say what the container is (name Lodestar or the worker)")
    configs = root.findall("Config")
    for c in configs:
        for a in CONFIG_ATTRS:
            if c.get(a) is None:
                errors.append(f"Config {c.get('Name')!r} lacks {a}")
        if c.get("Type") not in {"Port", "Path", "Variable"}:
            errors.append(f"Config {c.get('Name')!r} has bad Type")
        # A field the app doesn't read yet is clutter that a user fills in for nothing. ("(planned)"
        # on the Peers (TCP) port is fine: that port is mapped for the peer listener.)
        if "not used yet" in (c.get("Description") or "").lower():
            errors.append(f"Config {c.get('Name')!r} is described as not used yet; remove the field")
    # A main template runs serve (PostArgs empty, serve, or anything but the worker command);
    # only the worker template runs `worker`.
    # With its own entrypoint, PostArgs goes to another program: read as a main template too.
    # So is ExtraParams with shell syntax: Unraid puts it unquoted on the same command line, before
    # the image and PostArgs, so a `#`, `;` or `&&` there can drop `worker` and start serve.
    if ("--entrypoint" in extra or any(ch in SHELL_SYNTAX for ch in extra)
            or not runs_worker(root.findtext("PostArgs") or "")):
        for c in configs:
            if (c.get("Target") or "").strip() != WORKER_INTERFACE:
                continue
            errors.append(
                f"Config {c.get('Name')!r} declares {WORKER_INTERFACE}"
                f"{blank_parts(c)}, but {path.name} runs the main Lodestar, "
                f"which refuses to start while it is set, even empty, and Unraid passes every declared "
                f"variable, blank ones included. {WORKER_INTERFACE_HOWTO}")
        if WORKER_INTERFACE in extra:
            errors.append(
                f"ExtraParams sets {WORKER_INTERFACE}, but {path.name} runs the main Lodestar, which "
                f"refuses to start while it is set, even empty. {WORKER_INTERFACE_HOWTO}")
    targets = {c.get("Target") for c in configs}
    for p in rules.get("ports", ()):
        if p not in targets:
            errors.append(f"port {p} not mapped")
    for p in rules.get("paths", ()):
        if p not in targets:
            errors.append(f"path {p} not mapped")
    for v in rules.get("vars", ()):
        if v not in targets:
            errors.append(f"variable {v} missing")
    data = next((c for c in configs if c.get("Target") == "/data"), None)
    if data is not None:
        default = data.get("Default") or ""
        if not default.startswith("/mnt/") or default.startswith("/mnt/user"):
            errors.append("/data must default to a pool path, not /mnt/user")
    if path.name == "lodestar.xml":
        udp = [c for c in configs if c.get("Target") == "6881" and c.get("Mode") == "udp"]
        tcp = [c for c in configs if c.get("Target") == "6881" and c.get("Mode") == "tcp"]
        if not udp or not tcp:
            errors.append("6881 needs both a udp and a tcp mapping")
    return errors


def unlisted(folder: Path) -> list[str]:
    """Templates in the folder that have no rules entry, so they would skip every check."""
    return [f"{p.name}: no rules entry in TEMPLATES; add one so this template is checked"
            for p in sorted(folder.iterdir()) if p.suffix.lower() == ".xml" and p.name not in TEMPLATES]


def main(here: Path = Path(__file__).parent, release: str | None = None,
         cargo: Path = ROOT_CARGO) -> int:
    failed = False
    for e in unlisted(here):
        print(e)
        failed = True
    pins = {}
    for name, rules in TEMPLATES.items():
        errors = check(here / name, rules)
        for e in errors:
            print(f"{name}: {e}")
        print(f"{name}: {'FAIL' if errors else 'ok'}")
        failed |= bool(errors)
        try:
            pins[name] = image_tag(ET.parse(here / name).getroot())
        except (ET.ParseError, OSError):
            pins[name] = None
    errors = release_errors(pins, cargo, release)
    for e in errors:
        print(e)
    if release is not None:
        print(f"release {release}: {'FAIL' if failed or errors else 'ok'}")
    return 1 if failed or errors else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Check the Unraid templates.")
    parser.add_argument("--release", metavar="vX.Y.Z",
                        help="the tag being published: every template must be pinned to it")
    sys.exit(main(release=parser.parse_args().release))
