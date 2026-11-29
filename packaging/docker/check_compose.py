#!/usr/bin/env python3
"""Checks that every published web UI or cluster port names a host address.

Run from the repository root: python3 packaging/docker/check_compose.py

Docker opens a port published without an address ("8090:8090") on every
network the host has, and a host firewall such as ufw or firewalld doesn't
filter it. So each publish of 8090 (web UI) or 8091 (cluster) in the compose
files, and in the compose and `docker run` examples in the docs, must name the
address it listens on: 127.0.0.1, a home-network address, or the
`${LODESTAR_WEB_IP:-127.0.0.1}` variable. Commented-out lines are checked too,
since users uncomment them. Standard library only.
"""
import re
import sys
from pathlib import Path

# Container ports that must never be published on every interface.
GUARDED = {8090, 8091}

# Files checked in full (YAML) and files whose fenced code blocks are checked.
YAML_GLOBS = ["docker-compose.yml", "packaging/**/*.yml", "packaging/**/*.yaml"]
DOC_GLOBS = ["docs/user/*.md", "packaging/docker/README.md", "README.md"]

# A `docker run` publish flag: -p 8090:8090, -p8090:8090, --publish=8090:8090.
RUN_FLAG = re.compile(r"(?:^|\s)(?:-p|--publish)(?:[ =]|(?=\d|[\"'\[$<]))\s*([^\s\\]+)")
# A port spec: [[host:]published:]target[/proto].
SPEC = re.compile(
    r"^(?:(?P<host>\$\{[^}]+\}|\[[^\]]*\]|[0-9.]+|<[^>]+>|[A-Za-z0-9_.-]+):)??"
    r"(?:(?P<published>\d+(?:-\d+)?):)?(?P<target>\d+(?:-\d+)?)(?:/(?:tcp|udp|sctp))?$"
)
# ${VAR:-default} or ${VAR-default}; a bare ${VAR} renders empty when unset.
VAR_DEFAULT = re.compile(r"^\$\{[A-Za-z_][A-Za-z0-9_]*:?-(?P<default>[^}]*)\}$")
# An address that means every interface.
EVERY = {"", "0.0.0.0", "[::]", "::", "[]", "*"}
MENTIONS = re.compile(r"(?<![0-9])809[01](?![0-9])")
FENCE = re.compile(r"^\s*(```|~~~)")
PORTS_KEY = re.compile(r"^[\"']?ports[\"']?:\s*(?P<rest>.*?)\s*$")
KEY_VALUE = re.compile(r"^-?\s*[\"']?(?P<key>[A-Za-z_]+)[\"']?:\s*[\"']?(?P<value>[^\"'#]*?)[\"']?\s*(?:#.*)?$")


def guarded(target: str) -> int | None:
    """Returns the guarded port a target (a port or a range) covers, if any."""
    lo, _, hi = target.partition("-")
    lo_n, hi_n = int(lo), int(hi or lo)
    for port in sorted(GUARDED):
        if lo_n <= port <= hi_n:
            return port
    return None


def host_error(host: str | None) -> str | None:
    """Returns why a host address opens the port on every interface, if it does."""
    if host is None:
        return "has no address in front"
    m = VAR_DEFAULT.match(host)
    if host.startswith("${") and not m:
        return f"takes its address from {host}, which is empty when unset"
    value = m.group("default") if m else host
    if value in EVERY:
        return f"uses {host}, which means every network"
    return None


def check_spec(spec: str) -> str | None:
    """Returns an error for a guarded publish that isn't bound to one address.

    Fails closed: a spec that names 8090 or 8091 but can't be read is an error.
    """
    spec = spec.strip().strip("\"'")
    m = SPEC.match(spec)
    if not m:
        if MENTIONS.search(spec):
            return f'"{spec}" names port 8090 or 8091 in a form this check can\'t read; write it as 127.0.0.1:8090:8090'
        return None
    port = guarded(m.group("target"))
    if port is None:
        return None
    why = host_error(m.group("host"))
    if why:
        return f'"{spec}" publishes port {port} on every network: it {why}. Use an address such as 127.0.0.1:{port}:{port}'
    return None


def check_long(entry: dict[str, str], spec_text: str) -> str | None:
    """Checks a long-syntax entry (target:, published:, host_ip:)."""
    target = entry.get("target", "")
    if not re.fullmatch(r"\d+(?:-\d+)?", target):
        return f'"{spec_text}" names port 8090 or 8091 in a form this check can\'t read' if MENTIONS.search(spec_text) else None
    port = guarded(target)
    if port is None:
        return None
    why = host_error(entry.get("host_ip"))
    if why:
        return f"the long-form entry for target {port} publishes it on every network: it {why}. Add host_ip: 127.0.0.1"
    return None


def check_lines(lines: list[str]) -> list[tuple[int, str]]:
    """Checks compose `ports:` entries and `docker run -p` flags.

    Entries count only inside a `ports:` block, so a `volumes:` entry such as
    "./data:/data" is never read as a port. Commented lines are read as if
    uncommented, since users uncomment them.
    """
    errors = []
    in_ports, ports_indent = False, -1
    entry, entry_line, entry_text = None, 0, ""

    def close_entry():
        nonlocal entry
        if entry is not None:
            err = check_long(entry, entry_text)
            if err:
                errors.append((entry_line, err))
        entry = None

    for n, line in enumerate(lines, 1):
        bare = re.sub(r"^(\s*)#\s?", r"\1", line)
        stripped = bare.strip()
        indent = len(bare) - len(bare.lstrip())
        key = PORTS_KEY.match(stripped)
        if key:
            close_entry()
            rest = key.group("rest")
            if rest.startswith("["):
                # Flow list: ports: ["8090:8090", "6881:6881/udp"].
                for item in rest.strip("[]").split(","):
                    if item.strip():
                        err = check_spec(item)
                        if err:
                            errors.append((n, err))
            else:
                in_ports, ports_indent = True, indent
        elif in_ports and stripped and indent <= ports_indent and not stripped.startswith("-"):
            close_entry()
            in_ports = False
        elif in_ports and stripped.startswith("-"):
            close_entry()
            item = stripped[1:].strip()
            kv = KEY_VALUE.match(stripped)
            if kv and not re.match(r"^[\"']?[\d$\[<]", item):
                # The first line of a long-syntax entry.
                entry, entry_line, entry_text = {kv.group("key"): kv.group("value")}, n, item
            else:
                err = check_spec(re.sub(r"\s+#.*$", "", item))
                if err:
                    errors.append((n, err))
        elif in_ports and entry is not None and stripped:
            kv = KEY_VALUE.match(stripped)
            if kv:
                entry[kv.group("key")] = kv.group("value")
                entry_text += " " + stripped
        for flag in RUN_FLAG.finditer(line):
            err = check_spec(flag.group(1))
            if err:
                errors.append((n, err))
    close_entry()
    return errors


def code_blocks(text: str) -> list[tuple[int, list[str]]]:
    """Returns (first line number, lines) for each fenced code block."""
    blocks, current, start, fence = [], None, 0, None
    for n, line in enumerate(text.splitlines(), 1):
        m = FENCE.match(line)
        if m and current is None:
            current, start, fence = [], n + 1, m.group(1)
        elif m and current is not None and m.group(1) == fence:
            blocks.append((start, current))
            current = None
        elif current is not None:
            current.append(line)
    return blocks


def check_file(path: Path, root: Path) -> list[str]:
    rel = path.relative_to(root)
    text = path.read_text(encoding="utf-8")
    if path.suffix in {".yml", ".yaml"}:
        return [f"{rel}:{n}: {e}" for n, e in check_lines(text.splitlines())]
    out = []
    for start, lines in code_blocks(text):
        for n, e in check_lines(lines):
            out.append(f"{rel}:{start + n - 1}: {e}")
    return out


def main(root: Path) -> int:
    files = []
    for g in YAML_GLOBS:
        files.extend(sorted(root.glob(g)))
    for g in DOC_GLOBS:
        files.extend(sorted(root.glob(g)))
    errors = [e for f in files for e in check_file(f, root)]
    for e in errors:
        print(e)
    print(f"check_compose: {len(files)} files, {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(Path(__file__).resolve().parents[2]))
