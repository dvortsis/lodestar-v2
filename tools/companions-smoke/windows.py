#!/usr/bin/env python3
"""Runs the real Prowlarr under Lodestar's Windows service.

    python -I tools/companions-smoke/windows.py --msi <file>

For a throw-away machine only (a CI runner), as an administrator: it installs
Lodestar with its MSI and leaves it. The stages are smoke.py's; what differs
on Windows is here. qBittorrent isn't installed: on Windows Lodestar never
fetches it, and the smoke checks that it says so.

Nothing crawls: see `Fence` here and `quiet` in smoke.py.
"""
import argparse
import ctypes
import os
import secrets
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import smoke  # noqa: E402
from lib import Lodestar, Report, seal, wait, windows_listeners  # noqa: E402

PROGRAM = Path(os.environ.get("ProgramFiles", r"C:\Program Files"), "Lodestar", "lodestar.exe")
DATA = Path(os.environ.get("ProgramData", r"C:\ProgramData"), "Lodestar")
LOG = DATA / "logs" / "lodestar.log"
ACCOUNT = r"NT SERVICE\Lodestar"
RULE = "Lodestar smoke"
QUIET = "[dht]\nenabled = false\n\n[scrape]\nenabled = false\n"


def powershell(script: str, *args: str) -> str:
    """`script`, with `args` as its `$args`: no value is put into its text."""
    env = dict(os.environ, **{f"SMOKE_{i}": a for i, a in enumerate(args)})
    given = "".join(f"$a{i} = $env:SMOKE_{i}\n" for i in range(len(args)))
    command = "$ErrorActionPreference = 'Stop'\n$ProgressPreference = 'SilentlyContinue'\n" + given + script
    done = subprocess.run(
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", command],
        check=True, capture_output=True, text=True, errors="replace", env=env)
    return done.stdout


class Fence:
    """Firewall rules that let these programs out over HTTPS only.

    They name the programs by path, so they're there before the first of them
    is. A rule that blocks wins over any that allows. Windows doesn't filter
    loopback here, and looks names up in a service of its own.
    """

    # Every other TCP port, and all of UDP.
    BLOCKED = (("TCP", "1-442,444-65535"), ("UDP", "Any"))

    def __init__(self, programs: list[Path]):
        self.programs = programs

    def up(self) -> None:
        for program in self.programs:
            for protocol, ports in self.BLOCKED:
                powershell(
                    "New-NetFirewallRule -DisplayName $a0 -Direction Outbound -Action Block -Enabled True"
                    " -Profile Any -Program $a1 -Protocol $a2 -RemotePort ($a3 -split ',') | Out-Null",
                    RULE, str(program), protocol, ports)

    def stands(self) -> bool:
        """The firewall is on for every network, and holds each rule."""
        off = powershell("@(Get-NetFirewallProfile | Where-Object { $_.Enabled -ne 'True' }).Count").strip()
        held = powershell(
            "@(Get-NetFirewallRule -DisplayName $a0 -PolicyStore ActiveStore"
            " | Where-Object { $_.Enabled -eq 'True' -and $_.Action -eq 'Block' }).Count", RULE).strip()
        return off == "0" and held == str(len(self.programs) * len(self.BLOCKED))

    def covers(self, programs: list[str]) -> bool:
        """Whether its rules are for each of these programs, and there is one."""
        named = {str(p).casefold() for p in self.programs}
        return bool(programs) and all(p.casefold() in named for p in programs)

    def refused(self) -> int:
        return 0  # Windows keeps no count per rule


class Service:
    """Lodestar's Windows service, as its MSI installs it."""

    what = "the Windows service"
    companions = DATA / "companions"
    levels = ("none",)

    def install(self, msi: Path) -> None:
        log = Path(os.environ.get("RUNNER_TEMP", os.environ.get("TEMP", "."))) / "smoke-msi.log"
        done = subprocess.run(["msiexec", "/i", str(msi), "/qn", "/norestart", "/l*v", str(log)])
        if done.returncode not in (0, 3010):
            raise RuntimeError(f"msiexec ended with {done.returncode}")
        # The installer starts it. Until it's set up it crawls nothing, and
        # the fence stands: now its DHT and scrapes are turned off too.
        self.stop()
        (DATA / "config.toml").write_text(QUIET, encoding="ascii")
        self.start()

    def start(self) -> None:
        powershell("Start-Service Lodestar")

    def stop(self) -> None:
        powershell("Stop-Service Lodestar; (Get-Service Lodestar).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(90))")

    def restart(self) -> None:
        self.stop()
        self.start()

    def journal(self) -> str:
        """Its log file, which stays the same one over a smoke's few lines."""
        try:
            return LOG.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def listening(self, port: int) -> list[str]:
        said = "".join(
            subprocess.run(["netstat", "-ano", "-p", p], check=True, capture_output=True, text=True, errors="replace").stdout
            for p in ("TCP", "TCPv6"))
        return windows_listeners(said, port)

    def processes(self) -> dict[int, str]:
        """The programs in Lodestar's data folder that run now."""
        return {int(pid): f"{account}, {path}" for pid, account, path in self.running()}

    def running(self) -> list[list[str]]:
        said = powershell(
            "Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and"
            " $_.ExecutablePath.StartsWith($a0, 'OrdinalIgnoreCase') } | ForEach-Object {"
            # One that has ended since the list was made has no owner to ask for.
            " try { $o = Invoke-CimMethod -InputObject $_ -MethodName GetOwner } catch { return };"
            " \"$($_.ProcessId)|$($o.Domain)\\$($o.User)|$($_.ExecutablePath)\" }", str(self.companions) + "\\")
        return [line.strip().split("|", 2) for line in said.splitlines() if line.count("|") == 2]

    def runs(self) -> list[str]:
        """What `Fence.covers` goes by: the programs that run, Lodestar's own
        first."""
        own = powershell(
            "$s = Get-CimInstance Win32_Service -Filter \"Name='Lodestar'\"\n"
            "(Get-CimInstance Win32_Process -Filter \"ProcessId=$($s.ProcessId)\").ExecutablePath").strip()
        return [own, *(path for _, _, path in self.running())]

    def account(self) -> str:
        return powershell("(Get-CimInstance Win32_Service -Filter \"Name='Lodestar'\").StartName").strip()

    def mounts(self) -> list[str]:
        return []

    def kernel(self) -> list[str]:
        """What Windows logged of a program that crashed."""
        said = powershell(
            "Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error' }"
            " -MaxEvents 10 -ErrorAction SilentlyContinue | ForEach-Object { ($_.Message -split \"`n\")[0] }")
        return [x.strip() for x in said.splitlines() if x.strip()]


class Smoke(smoke.Smoke):
    def set_up(self, msi: Path) -> None:
        self.fence.up()
        self.report.need("the firewall lets the programs out over HTTPS only", self.fence.stands())
        self.service.install(msi)
        self.report.check("Lodestar runs under its service's own account", self.service.account() == ACCOUNT, self.service.account())
        self.first_sign_in()

    def qbittorrent(self) -> None:
        offer = self.api.call("GET", "/companions/qbittorrent/install")
        self.report.check("qbittorrent: Lodestar leaves its installer to you", offer.code == "guided_only", offer.code)

    def prowlarr(self) -> None:
        super().prowlarr()
        self.stops_with_lodestar()

    def stops_with_lodestar(self) -> None:
        """Installed once more: it runs as the service does, and never
        without it."""
        r = self.install("prowlarr")
        self.report.need("prowlarr: it installs again after a removal", r.status == 200, r.code)
        self.healthy("prowlarr", "prowlarr: it's healthy, installed again")
        running = self.service.running()
        accounts = sorted({account for _, account, _ in running})
        self.report.check("prowlarr: it runs under the service's account", accounts == [ACCOUNT], ", ".join(accounts) or "nothing runs")
        self.service.stop()
        self.report.check("prowlarr: it ends when the service does", bool(wait(lambda: not self.service.running(), 30)))
        self.report.check("prowlarr: nothing listens on its port then", not self.service.listening(self.port("prowlarr")))
        self.service.start()
        self.signed_in()
        self.report.need("prowlarr: it's back with the service", bool(wait(lambda: self.ready("prowlarr"), smoke.START)))
        self.here_only("prowlarr")
        self.no_indexers()
        self.remove("prowlarr")


def prowlarr_program(entries: dict) -> Path:
    """Where Lodestar puts the pinned one: `<version>/<its path in the ZIP>`."""
    build = next(a for a in entries["prowlarr"]["native"]["artifacts"] if (a["platform"], a["arch"]) == ("windows", "x86_64"))
    return Service.companions / "prowlarr" / build["pin"]["version"] / Path(*build["executable"].split("/"))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--msi", type=Path, required=True, help="the installer to use")
    args = parser.parse_args()
    if os.name != "nt" or not ctypes.windll.shell32.IsUserAnAdmin():
        parser.error("run it as an administrator, on a throw-away Windows machine")
    if PROGRAM.exists() or DATA.exists():
        parser.error("Lodestar is installed here already: use a throw-away machine")
    report = Report(actions=os.environ.get("GITHUB_ACTIONS") == "true")
    password = report.hide(secrets.token_urlsafe(24))
    if not seal("check", smoke.CERTIFICATE):
        parser.error("the report couldn't be encrypted, so nothing was run")
    it = Smoke(report, Service(), Lodestar("http://127.0.0.1:8090", password))
    it.fence = Fence([PROGRAM, prowlarr_program(it.entries)])
    smoke.whole(report, [
        ("set up", lambda: it.set_up(args.msi.resolve())),
        ("Prowlarr", it.prowlarr),
        ("qBittorrent", it.qbittorrent),
    ], it.service_refusals)
    return smoke.finish(report)


if __name__ == "__main__":
    smoke.silent()
    sys.exit(main())
