"""What a systemd service starts, and what becomes of it: for the report of
an install that failed. Root, strace and standard library only.
"""
import re
import subprocess
from pathlib import Path

# Of the calls strace is asked for, those that say how a start went.
STARTS = re.compile(r"execve\(|\+\+\+ |--- SIG|kill|pidfd_send_signal|landlock_|setrlimit|prlimit64\(0, RLIMIT_\w+, \{")
FAILED = re.compile(r" = -1 E(?!NOENT|AGAIN|INTR|CHILD|INPROGRESS|SRCH)")
CALLS = "trace=execve,exit_group,kill,tgkill,pidfd_send_signal,landlock_create_ruleset,landlock_add_rule," \
        "landlock_restrict_self,prlimit64,openat,openat2,readlink,readlinkat,bind,mkdir,mkdirat,prctl,setpgid"


def members(service: str) -> list[int]:
    """The processes of `service` now."""
    group = subprocess.run(["systemctl", "show", "-P", "ControlGroup", service], capture_output=True, text=True).stdout.strip()
    try:
        return [int(x) for x in Path("/sys/fs/cgroup", group.lstrip("/"), "cgroup.procs").read_text().split()]
    except OSError:
        return []


def processes(service: str) -> dict[int, str]:
    """Each process of `service`: its state, its name, its program and the
    first word of its arguments and of what follows it."""
    out = {}
    for pid in members(service):
        proc = Path("/proc", str(pid))
        try:
            stat = (proc / "stat").read_text()
            words = (proc / "cmdline").read_bytes().split(b"\0")[:3]
            program = (proc / "exe").readlink()
        except OSError:
            continue  # it ended meanwhile
        name, rest = stat[stat.index("(") + 1 : stat.rindex(")")], stat[stat.rindex(")") + 2 :].split()
        out[pid] = f"{name}, state {rest[0]}, parent {rest[1]}, {program}: {' '.join(w.decode(errors='replace') for w in words)}"
    return out


def told(calls: str, first: int = 60, last: int = 60) -> list[str]:
    """The lines that say how a start went: programs run, ends, signals, and
    each kind of call that failed, once."""
    out, failed = [], set()
    for line in calls.splitlines():
        if STARTS.search(line):
            out.append(line[:300])
        elif FAILED.search(line):
            kind = re.sub(r"^\d+ +[\d:.]* *|0x[0-9a-f]+|\d+", "", line)
            if kind not in failed:
                failed.add(kind)
                out.append(line[:300])
    return out if len(out) <= first + last else [*out[:first], f"({len(out) - first - last} more)", *out[-last:]]


class Trace:
    """Records a service's calls from entry to exit."""

    def __init__(self, service: str, work: Path):
        self._service, self._file, self._calls = service, work / "calls.txt", ""

    def __enter__(self) -> "Trace":
        pids = [x for p in members(self._service) for x in ("-p", str(p))]
        self._strace = subprocess.Popen(["strace", "-f", "-tt", "-s", "120", "-e", CALLS, "-o", str(self._file), *pids],
                                        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return self

    def __exit__(self, *_) -> None:
        self._strace.terminate()
        self._strace.wait()
        self._calls = self._file.read_text(errors="replace") if self._file.exists() else ""

    def told(self) -> list[str]:
        return told(self._calls)
