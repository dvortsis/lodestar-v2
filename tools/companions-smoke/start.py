"""Starts a companion as Lodestar does, and then with one thing changed.

For the report of an install that failed: a program that never answers says
why only in its own output, or not at all. It's run through Lodestar's own
launcher with the plan Lodestar would give it, on a copy of its folder, under
an account of the smoke's. Standard library only.
"""
import os
import re
import shutil
import signal
import subprocess
import time
from pathlib import Path

PLAN = "LODESTAR_COMPANION_PLAN"
MARK = "__lodestar-companion-launcher"
LONGEST = 45  # seconds a start may take to open its port
FAILED = re.compile(r"^\d+ +(?:<\.\.\. )?(\w+)(.*) = -1 (E(?:ACCES|PERM|ROFS|NOSYS|NXIO)\b.*)$")


def listed(source: str, name: str) -> list[str]:
    """A list of paths in the launcher's source, so this can't drift from it."""
    body = re.search(rf"const {name}: &\[&str\] = &\[(.*?)\];", source, re.DOTALL)
    return re.findall(r'"([^"]+)"', body.group(1)) if body else []


def plan(data: Path, own: Path, program: Path, args: list[str], level: str, source: str, extra=()) -> str:
    """The launcher's plan, as crates/companions/src/supervise/limits_linux.rs
    encodes it. `extra`: folders it may write to besides its home."""
    def field(tag: str, value: str) -> str:
        return f"{tag}{len(value.encode())}:{value}"
    def real(paths: list[str]) -> list[str]:
        return sorted({os.path.realpath(p) for p in paths if os.path.exists(p)})
    out = ["1", field("n", "4096"), field("l", level)]
    out += [field("w", str(p)) for p in (own / "home", *extra)]
    out += [field("x", p) for p in (str(program.parent), *real(listed(source, "SYSTEM_EXEC")))]
    out += [field("r", p) for p in real(listed(source, "SYSTEM_READ"))]
    out += [field("d", str(data)), field("e", str(program)), *(field("a", a) for a in args)]
    return "".join(out)


def refused_calls(trace: str, limit: int = 25) -> list[str]:
    """The last system calls the system refused, each once, with strace's
    process ids left out."""
    seen = {}
    for line in trace.splitlines():
        found = FAILED.match(line)
        if found:
            seen.pop(key := f"{found[1]}{found[2]} {found[3]}"[:300], None)
            seen[key] = True
    return list(seen)[-limit:]


def ending(code: int | None) -> str:
    if code is None:
        return "still running"
    return f"ended by signal {signal.Signals(-code).name}" if code < 0 else f"ended with code {code}"


class Start:
    """One program's folder, copied, and the ways to start it."""

    def __init__(self, copy: Path, companion: str, program: Path, args: list[str], port: int, level: str, uid: int, gid: int, source: str):
        self.data, self.own = copy, copy / "companions" / companion
        self.program, self.args, self.port, self.level = program, args, port, level
        self.uid, self.gid, self.source = uid, gid, source

    def ways(self) -> list[tuple[str, dict, list[str], tuple, bool]]:
        """Each: its name, environment, more arguments, more folders it may
        write to, and whether the sandbox holds."""
        temp = self.own / "home/tmp"
        homely = {"HOME": str(self.own / "home"), "TMPDIR": str(temp)}
        ways = [
            ("as Lodestar starts it", {}, [], (), True),
            ("with HOME", {"HOME": homely["HOME"]}, [], (), True),
            ("with TMPDIR in its home", {"TMPDIR": homely["TMPDIR"]}, [], (), True),
            ("with HOME and TMPDIR", homely, [], (), True),
            ("with /tmp open to it", {}, [], (Path("/tmp"),), True),
            ("without the sandbox", {}, [], (), False),
            ("without the sandbox, with HOME and TMPDIR", homely, [], (), False),
        ]
        if self.own.name == "qbittorrent":
            ways.insert(4, ("with its legal notice confirmed", {}, ["--confirm-legal-notice"], (), True))
            ways.insert(5, ("with HOME, TMPDIR and its legal notice confirmed", homely, ["--confirm-legal-notice"], (), True))
        if self.own.name == "prowlarr":
            ways.insert(4, ("with .NET's diagnostics off", {"DOTNET_EnableDiagnostics": "0"}, [], (), True))
        return ways

    def run(self, lodestar: Path, way, listening, work: Path, trace: bool = False) -> tuple[bool, str, list[str], list[str]]:
        """Whether it opened its port, how it stood then, its last lines and,
        with `trace`, the calls the system refused."""
        _, env, more, extra, sandboxed = way
        shutil.rmtree(self.own / "home/tmp", ignore_errors=True)
        (self.own / "home/tmp").mkdir(mode=0o700)
        os.chown(self.own / "home/tmp", self.uid, self.gid)
        args = [*self.args, *more]
        if sandboxed:
            env = env | {PLAN: plan(self.data, self.own, self.program, args, self.level, self.source, extra)}
            command = [str(lodestar), MARK]
        else:
            command = [str(self.program), *args]
        calls = work / "calls.txt"
        if trace:
            # strace gets its program's environment by `-E`, so that it finds
            # nothing else there either.
            given = [x for k, v in env.items() for x in ("-E", f"{k}={v}")]
            command = ["strace", "-f", "-qq", "-e", "trace=%file,%network,%process,mmap,prctl", "-o", str(calls), "-u", "smoke-lodestar", *given, *command]
        said = work / "said.txt"
        with said.open("wb") as out:
            who = {} if trace else {"user": self.uid, "group": self.gid, "extra_groups": []}
            child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=out, stderr=out, cwd=self.own / "home",
                                     env={} if trace else env, start_new_session=True, **who)
        try:
            end = time.monotonic() + LONGEST
            opened = False
            while not opened and child.poll() is None and time.monotonic() < end:
                time.sleep(0.5)
                opened = bool(listening(self.port))
            state = ending(child.poll())
        finally:
            for sig in (signal.SIGTERM, signal.SIGKILL):
                try:
                    os.killpg(child.pid, sig)
                    child.wait(10)
                except (ProcessLookupError, subprocess.TimeoutExpired):
                    pass
            child.wait()
        lines = said.read_text(errors="replace").splitlines()
        return opened, state, lines[-20:], refused_calls(calls.read_text(errors="replace")) if trace and calls.exists() else []
