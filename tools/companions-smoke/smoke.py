#!/usr/bin/env python3
"""Runs the real qBittorrent and Prowlarr under the shipped systemd unit.

    sudo python3 -I tools/companions-smoke/smoke.py --lodestar <binary>

For a throw-away machine only (a CI runner): it installs Lodestar's service,
adds an account and folders under /srv, and leaves them. It works through
Lodestar's API, as the app does, and then looks at each companion from
outside. README.md lists the stages and what the public log says.

Nothing crawls: see `Fence` and `quiet`.
"""
import argparse
import hashlib
import json
import os
import re
import secrets
import shutil
import signal
import subprocess
import sys
import threading
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from lib import (  # noqa: E402
    CouldntRun, Lodestar, Report, StageFailed, Web, connects, denied_around, denied_lines, fetch_refused, listeners,
    loopback_only, own_address, readable_by, rejected, scrub, seal, setup_token, sign_in_told, start_failed, state_mounts,
    temporary_password, told, wait,
)

ROOT = Path(__file__).resolve().parents[2]
UNIT = ROOT / "packaging/systemd/lodestar.service"
CATALOGUE = ROOT / "crates/companions/data/catalogue.json"
CERTIFICATE = ROOT / "fuzz/findings.pem"
LEGAL = ROOT / "crates/api/src/legal.rs"
INSTALLED_UNIT = Path("/etc/systemd/system/lodestar.service")
DROP_INS = Path("/etc/systemd/system/lodestar.service.d")
COMPANIONS = Path("/var/lib/lodestar/companions")
DOWNLOADS = Path("/srv/lodestar-smoke")
ACCOUNT = "smoke-qbittorrent"
ACCOUNT_HOME = Path("/srv/smoke-qbittorrent")
ACCOUNT_PROGRAM = Path("/usr/local/bin/smoke-qbittorrent-nox")
SITE = "https://site.example"
# A quiet qBittorrent's own settings, from before its first start.
QUIET_QBITTORRENT = """[BitTorrent]
Session\\DHTEnabled=false
Session\\LSDEnabled=false
Session\\PeXEnabled=false

[LegalNotice]
Accepted=true
"""
# The service's own settings only; none of its hardening. The DHT is off from
# its first start.
QUIET = """[Service]
Environment=LODESTAR_HTTP_BIND=127.0.0.1:8090
Environment=LODESTAR_DHT_ENABLED=false
Environment=LODESTAR_UPDATES=off
"""
START = 360  # an install or start: the 5-minute deadline and a last try


def run(*args: str) -> str:
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


class Fence:
    """Keeps the service and the smoke's account off every network but HTTPS.

    It's up before Lodestar's first start, so no companion reaches a DHT node,
    a tracker or a peer, not even in the seconds before its settings are made
    quiet. systemd gives a DynamicUser an id from 61184 to 65519. Names are
    looked up by systemd-resolved, on loopback, under its own account.
    """

    def __init__(self):
        self._ids: list[str] = []

    def _rule(self, tool: str, action: str, ids: str, *rest: str) -> list[str]:
        return [tool, "-w", action, "OUTPUT", "!", "-o", "lo", "-m", "owner", "--uid-owner", ids, *rest]

    def add(self, ids: str) -> None:
        for tool in ("iptables", "ip6tables"):
            # Each goes in first, so the refusal ends up behind the exception.
            run(*self._rule(tool, "-I", ids, "-j", "REJECT"))
            run(*self._rule(tool, "-I", ids, "-p", "tcp", "--dport", "443", "-j", "ACCEPT"))
        self._ids.append(ids)

    def refused(self) -> int:
        """How many packets it has refused so far."""
        return sum(rejected(run(tool, "-w", "-nvxL", "OUTPUT")) for tool in ("iptables", "ip6tables"))

    def covers(self, accounts: list[str]) -> bool:
        """Whether its rules are for each of these accounts, and there is one."""
        ranges = [[int(x) for x in ids.split("-")] for ids in self._ids]
        return bool(accounts) and all(any(r[0] <= int(a) <= r[-1] for r in ranges) for a in accounts)

    def stands(self) -> bool:
        checks = [self._rule(tool, "-C", ids, "-j", "REJECT") for tool in ("iptables", "ip6tables") for ids in self._ids]
        return bool(checks) and all(subprocess.run(c, capture_output=True).returncode == 0 for c in checks)


def members(service: str) -> list[int]:
    """The processes of `service` now, those in groups below its own too."""
    group = run("systemctl", "show", "-P", "ControlGroup", service).strip()
    out = []
    for path in Path("/sys/fs/cgroup", group.lstrip("/")).rglob("cgroup.procs") if group else ():
        try:
            out += [int(x) for x in path.read_text().split()]
        except OSError:
            continue  # the group ended meanwhile
    return out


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


def accounts(service: str) -> list[str]:
    """The numbers of the accounts that `service`'s processes run as."""
    out = set()
    for pid in members(service):
        try:
            status = Path("/proc", str(pid), "status").read_text()
        except OSError:
            continue  # it ended meanwhile
        out.update(re.search(r"^Uid:(.*)$", status, re.MULTILINE).group(1).split())
    return sorted(out)


class Service:
    """Lodestar's systemd service."""

    what = "the shipped unit"
    companions = COMPANIONS
    # The sandbox levels an install may show here.
    levels = ("full", "partial")

    def listening(self, port: int) -> list[str]:
        return listeners(run("ss", "-Hltn"), port)

    def processes(self) -> dict[int, str]:
        return processes("lodestar.service")

    def kernel(self) -> list[str]:
        """What the kernel said of a program it stopped or refused."""
        said = run("journalctl", "-k", "-o", "cat", "--no-pager").splitlines()
        return [x for x in said if re.search(r"DENIED|SECCOMP|segfault|oom-kill", x)]

    def runs(self) -> list[str]:
        """What `Fence.covers` goes by: whom its processes run as, by number."""
        return accounts("lodestar.service")

    def loaded(self) -> dict[str, str]:
        """The files systemd has it from, and whether they changed since."""
        said = run("systemctl", "show", "-p", "FragmentPath,DropInPaths,NeedDaemonReload", "lodestar")
        return dict(line.split("=", 1) for line in said.splitlines() if "=" in line)

    def restart(self) -> None:
        run("systemctl", "daemon-reload")
        run("systemctl", "restart", "lodestar")

    def journal(self) -> str:
        return run("journalctl", "-u", "lodestar", "-o", "cat", "--no-pager")

    def mounts(self) -> list[str]:
        """How the service sees its own folders."""
        pid = run("systemctl", "show", "-p", "MainPID", "--value", "lodestar").strip()
        try:
            return state_mounts(Path(f"/proc/{int(pid)}/mountinfo").read_text())
        except (OSError, ValueError):
            return []

    def install(self, binary: Path) -> None:
        shutil.copy(binary, "/usr/local/bin/lodestar")
        os.chmod("/usr/local/bin/lodestar", 0o755)
        shutil.copy(UNIT, INSTALLED_UNIT)
        self.drop_in("smoke", QUIET)

    def drop_in(self, name: str, text: str) -> None:
        DROP_INS.mkdir(exist_ok=True)
        (DROP_INS / f"{name}.conf").write_text(text)
        self.restart()


class Watching(threading.Thread):
    """Looks on while an install runs: a failed one is undone, and its program
    is gone with it. Lodestar shows no output of one that isn't installed yet."""

    def __init__(self, service, port: int):
        super().__init__(daemon=True)
        self._service = service
        self.listened = False
        self.seen: dict[int, str] = {}
        self.fault = ""
        self._port = port
        self._over = threading.Event()

    def run(self) -> None:
        while not self._over.wait(0.2):
            try:
                self.listened = self.listened or bool(self._service.listening(self._port))
                self.seen |= self._service.processes()
            except Exception as e:  # a thread's own traceback would be public
                self.fault = self.fault or f"{type(e).__name__}: {e}"

    def end(self) -> None:
        self._over.set()
        self.join(60)


class Smoke:
    def __init__(self, report: Report, service, api: Lodestar, fence=None):
        self.report, self.service, self.api, self.fence = report, service, api, fence
        self.entries = {e["id"]: e for e in json.loads(CATALOGUE.read_text(encoding="utf-8"))["entries"]}

    # Steps the stages share.

    def port(self, companion: str) -> int:
        return next(p["port"] for p in self.entries[companion]["ports"] if p["name"] == "webui")

    def web(self, companion: str) -> Web:
        return Web(f"http://127.0.0.1:{self.port(companion)}")

    def lodestar_up(self) -> bool:
        def ready():
            r = self.api.try_send("GET", "/api/v1/companions")
            return r is not None and r.status in (200, 401)
        return bool(wait(ready, 60))

    def signed_in(self) -> None:
        self.report.need("Lodestar answers", self.lodestar_up())
        r = self.api.sign_in()
        self.report.need("Lodestar takes the admin password", r.status == 200, r.code)

    def healthy(self, companion: str, name: str) -> None:
        def look():
            row = self.api.row(companion)
            return row if row.get("health") == "healthy" or row.get("failure") or row.get("held") else None
        row = wait(look, START, 2) or self.api.row(companion)
        said = {k: row.get(k) for k in ("health", "failure", "held", "refusal")}
        ok = row.get("health") == "healthy" and not row.get("failure") and not row.get("held")
        if not ok:
            self.logs(companion)
        self.report.need(name, ok, json.dumps(said))

    def ready(self, companion: str) -> bool:
        """It answers at the catalogue's health path as one that has started."""
        path = self.entries[companion]["health"]["path"]
        r = self.web(companion).try_send("GET", path)
        # qBittorrent asks for a login there too.
        return r is not None and r.status in ((200,) if companion == "prowlarr" else (200, 401, 403))

    def restart(self, companion: str, when: str) -> None:
        """Restarts it and waits for the new one. The row may still say how
        the old one was, so its page is looked at first."""
        self.logs(companion)
        port = self.port(companion)
        r = self.api.when_free("POST", f"/companions/{companion}/restart")
        self.report.need(f"{companion}: it can be restarted, {when}", r.status == 202, r.code)
        self.report.need(f"{companion}: its old page goes away, {when}", bool(wait(lambda: not self.service.listening(port), 60, 0.05)))
        self.report.need(f"{companion}: its page is back, {when}", bool(wait(lambda: self.ready(companion), START)))
        self.healthy(companion, f"{companion}: it's healthy after its restart, {when}")

    def logs(self, companion: str, last: int = 0) -> None:
        """What the system refused it, by the companion's own words, and the
        `last` lines whatever they say. Lodestar keeps them only until the
        next start, so this comes before each."""
        said = self.api.call("GET", f"/companions/{companion}/logs").json().get("lines", [])
        lines = [x if isinstance(x, str) else json.dumps(x) for x in said]
        refused = denied_lines(lines)
        self.report.note(f"{companion}: lines that name a refusal", str(len(refused)))
        for line in denied_around(lines):
            self.report.note(companion, scrub(line))
        for line in lines[-last:] if last else []:
            self.report.note(f"{companion}, its last lines", scrub(line))

    def sign_in_failed(self, companion: str, how: str, web: Web, answer, path: str) -> None:
        """What's to be read of a sign-in that didn't work, for the report."""
        for line in sign_in_told(answer):
            self.report.note(f"{companion}: {how}, its answer", line)
        self.report.note(f"{companion}: {how}, cookies sent after it", ", ".join(web.keeps(path)) or "none")
        self.logs(companion, last=30)

    def quiet(self, when: str) -> None:
        """Lodestar's crawler is paused, its DHT is off, and the fence stands
        and is for what runs now."""
        r = self.api.call("GET", "/crawler")
        said = r.json()
        self.report.need(f"nothing crawls, {when}", said.get("paused") is True and said.get("dht", "") is None and self.fence.stands(), r.code)
        who = self.service.runs()
        self.report.need(f"the firewall rules are for all that runs, {when}", self.fence.covers(who), ", ".join(who) or "nothing runs")

    def install(self, companion: str, downloads: Path | None = None):
        offer = self.api.call("GET", f"/companions/{companion}/install")
        self.report.need(f"{companion}: Lodestar offers it", offer.status == 200, offer.code)
        offer = offer.json()
        pins = [a["pin"] for a in self.entries[companion]["native"]["artifacts"] if a["pin"]]
        self.report.need(
            f"{companion}: the offer is the catalogue's pin",
            any((p["version"], p["sha256"]) == (offer["version"], offer["sha256"]) for p in pins),
        )
        level = offer["sandbox"]["level"]
        self.report.note(f"{companion}: sandbox", f"{level} ({offer['sandbox']['reason']})")
        self.report.need(f"{companion}: its sandbox is what it should be here", level in self.service.levels, level)
        body = {"version": offer["version"], "sha256": offer["sha256"]}
        if downloads:
            body["downloads"] = str(downloads)
        if level == "none":
            r = self.api.call("POST", f"/companions/{companion}/install", body)
            self.report.need(f"{companion}: without a sandbox it installs only once that's accepted", r.code == "unsandboxed_unconfirmed", r.code)
            body["accept_unsandboxed"] = True
        before, refused = len(self.service.journal()), self.fence.refused()
        watching = Watching(self.service, self.port(companion))
        watching.start()
        try:
            r = self.api.call("POST", f"/companions/{companion}/install", body, timeout=900)
        finally:
            watching.end()
        if watching.fault:
            self.report.note(f"{companion}: looking on didn't work", scrub(watching.fault))
        if r.status != 200:
            journal = self.service.journal()[before:]
            if fetch_refused(journal):
                raise CouldntRun("a companion's download was refused or cut off")
            if start_failed(r.status, r.code):
                self.logs(companion, last=30)
                self.why(companion, journal, watching, self.fence.refused() - refused)
        return r

    def why(self, companion: str, journal: str, watching: Watching, refused: int) -> None:
        """What's to be read of an install that failed, for the report."""
        for line in told(journal)[:40]:
            self.report.note("lodestar said", scrub(line))
        for line in self.service.mounts():
            self.report.note("how its folders are mounted", line)
        for line in self.service.kernel()[-10:]:
            self.report.note("the kernel said", scrub(line))
        self.report.note(f"{companion}: something listened on its port meanwhile", str(watching.listened))
        self.report.note(f"{companion}: packets the smoke's own firewall refused meanwhile", str(refused))
        self.report.note(f"{companion}: processes of the service seen meanwhile", str(len(watching.seen)))
        for what in list(watching.seen.values())[-20:]:
            self.report.note(f"{companion}: one was seen", scrub(what))

    def here_only(self, companion: str) -> None:
        port = self.port(companion)
        found = self.service.listening(port)
        self.report.check(f"{companion}: its web page listens on this computer only", loopback_only(found), ", ".join(found) or "nothing listens")
        mine = own_address()
        self.report.need("this computer has a network address to look from", bool(mine) and not mine.startswith("127."))
        self.report.check(f"{companion}: nothing answers at this computer's network address", not connects(mine, port))

    def credential(self, companion: str, field: str) -> str:
        r = self.api.call("POST", f"/companions/{companion}/credentials/{field}/reveal", {"password": self.api.password})
        self.report.need(f"{companion}: its {field} can be shown", r.status == 200, r.code)
        return self.report.hide(r.json()["value"])

    def remove(self, companion: str) -> None:
        r = self.api.when_free("POST", f"/companions/{companion}/remove", {"confirm": companion}, timeout=120)
        self.report.need(f"{companion}: it can be removed", r.status == 200, r.code)
        self.report.check(f"{companion}: Lodestar lists it as not installed", self.api.row(companion).get("installed") is None)
        self.report.check(f"{companion}: its folder is gone", not (self.service.companions / companion).exists())
        port = self.port(companion)
        self.report.check(f"{companion}: nothing listens on its port", bool(wait(lambda: not self.service.listening(port), 20)))

    def service_refusals(self) -> None:
        """What the system refused Lodestar itself and what its own log warns
        of, however far the stages got."""
        journal = self.service.journal()
        refused = denied_lines(journal.splitlines(), 40)
        self.report.note("lodestar: lines that name a refusal", str(len(refused)))
        for line in dict.fromkeys([*refused, *told(journal)[-40:]]):
            self.report.note("lodestar", scrub(line))

    # The stages.

    def set_up(self, binary: Path) -> None:
        self.fence.add("61184-65519")
        self.service.install(binary)
        self.report.note("systemd", (run("systemctl", "--version").splitlines() or [""])[0])
        loaded, ours = self.service.loaded(), {"FragmentPath": str(INSTALLED_UNIT), "DropInPaths": str(DROP_INS / "smoke.conf"), "NeedDaemonReload": "no"}
        self.report.check("systemd runs the shipped unit, with the smoke's own settings alone", loaded == ours, json.dumps(loaded))
        self.first_sign_in()

    def first_sign_in(self) -> None:
        self.report.need("Lodestar answers", self.lodestar_up())
        token = wait(lambda: setup_token(self.service.journal()), 30)
        self.report.need("Lodestar logs its setup token", bool(token))
        self.report.hide(token)
        notice = int(re.search(r"NOTICE_VERSION: u32 = (\d+)", LEGAL.read_text(encoding="utf-8")).group(1))
        r = self.api.set_up(token, notice)
        self.report.need("Lodestar is set up", r.status == 200, r.code)
        r = self.api.call("POST", "/crawler/pause")
        self.report.need("its crawler is paused", r.status == 200, r.code)
        self.quiet("at first")

    def prowlarr(self) -> None:
        r = self.install("prowlarr")
        self.report.need(f"prowlarr: it installs under {self.service.what}", r.status == 200, r.code)
        self.healthy("prowlarr", "prowlarr: it runs and is healthy")
        self.no_indexers()
        self.here_only("prowlarr")
        self.asks_everyone("at first")
        self.prowlarr_login()

        refused = self.api.call("PUT", "/companions/prowlarr/login", {"ask": "not_local"})
        self.report.check("prowlarr: opening it needs the admin password", refused.status == 428, refused.code)
        self.choose("not_local", self.opens_here)
        self.choose("always", self.asks_everyone)
        self.no_indexers()
        self.logs("prowlarr")
        self.remove("prowlarr")

    def choose(self, whom: str, look) -> None:
        """Makes the choice, and looks right after it and after each restart."""
        self.ask(whom)
        look(f"right after {whom}")
        self.healthy("prowlarr", f"prowlarr: it's healthy on {whom}")
        look(f"settled on {whom}")
        self.restart("prowlarr", f"on {whom}")
        look(f"on {whom}, after its restart")
        self.logs("prowlarr")
        self.service.restart()
        self.signed_in()
        self.quiet(f"after Lodestar's restart on {whom}")
        self.report.need(f"prowlarr: its page is back after Lodestar's restart on {whom}", bool(wait(lambda: self.ready("prowlarr"), START)))
        self.healthy("prowlarr", f"prowlarr: it's healthy after Lodestar's restart on {whom}")
        look(f"on {whom}, after Lodestar's restart")

    def no_indexers(self) -> None:
        key = self.credential("prowlarr", "api_key")
        r = self.web("prowlarr").send("GET", "/api/v1/indexer", headers={"X-Api-Key": key})
        self.report.need("prowlarr: it has no indexer", r.status == 200 and r.json() == [], str(r.status))

    def ask(self, whom: str) -> None:
        body = {"ask": whom}
        if whom == "not_local":
            body["password"] = self.api.password
        self.logs("prowlarr")
        r = self.api.when_free("PUT", "/companions/prowlarr/login", body, timeout=2 * START)
        said = r.json()
        self.report.need(f"prowlarr: it takes the choice {whom}", r.status == 200 and said.get("applied") is True, json.dumps(said))

    def asks_everyone(self, when: str) -> None:
        web = self.web("prowlarr")
        page = web.send("GET", "/")
        self.report.check(f"prowlarr: its page asks for a login, {when}", page.status in (302, 401, 403), str(page.status))
        start = web.send("GET", "/initialize.json")
        self.report.check(
            f"prowlarr: its start-up data asks for a login, {when}",
            start.status in (302, 401, 403) and b"apiKey" not in start.body, str(start.status))
        self.asks_for_its_key(when)

    def asks_for_its_key(self, when: str) -> None:
        r = self.web("prowlarr").send("GET", "/api/v1/system/status")
        self.report.check(f"prowlarr: its API asks for a key, {when}", r.status in (401, 403), str(r.status))

    def prowlarr_login(self) -> None:
        user = (self.api.row("prowlarr").get("login") or {}).get("user")
        self.report.need("prowlarr: Lodestar names the login's user", bool(user))
        form = {"Content-Type": "application/x-www-form-urlencoded"}

        def signs_in(password: str, how: str = "", **more: str) -> bool:
            web = self.web("prowlarr")
            fields = {"username": user, "password": password, **more}
            answer = web.send("POST", "/login", urllib.parse.urlencode(fields).encode(), form)
            page = web.send("GET", "/")
            if how and page.status != 200:
                self.report.note(f"prowlarr: {how}, its page after it", str(page.status))
                self.sign_in_failed("prowlarr", how, web, answer, "/")
            return page.status == 200

        password = self.credential("prowlarr", "webui_password")
        self.report.check("prowlarr: the shown password signs in", signs_in(password, "a sign-in it's to remember", rememberMe="on"))
        self.report.check("prowlarr: the shown password signs in for one session", signs_in(password, "a sign-in for one session"))
        self.report.check("prowlarr: another password doesn't", not signs_in("not-the-password"))

    def opens_here(self, when: str) -> None:
        self.here_only("prowlarr")
        for host in ("127.0.0.1", "localhost"):
            r = self.web("prowlarr").send("GET", "/", headers={"Host": f"{host}:{self.port('prowlarr')}"})
            self.report.check(f"prowlarr: its page opens at {host} without a login, {when}", r.status == 200, str(r.status))
        self.asks_for_its_key(when)
        self.from_a_website(when)

    def from_a_website(self, when: str) -> None:
        """What a page of another site, open in a browser here, gets."""
        web, port = self.web("prowlarr"), self.port("prowlarr")
        across = {"Origin": SITE, "Referer": SITE + "/", "Sec-Fetch-Site": "cross-site", "Sec-Fetch-Mode": "cors"}
        r = web.send("GET", "/", headers={"Host": f"site.example:{port}"})
        self.report.check(f"website: a name of its own isn't answered, {when}", r.status in (400, 403, 421), str(r.status), private=True)
        for path in ("/", "/initialize.json"):
            r = web.send("GET", path, headers=across)
            # An answer of its own kind, not any failure.
            shut = r.status in (302, 400, 401, 403) or (r.status == 200 and not readable_by(r.headers, SITE))
            self.report.check(f"website: it can't read {path}, {when}", shut, str(r.status), private=True)
        for kind, refusals in (("text/plain", (400, 401, 403, 415)), ("application/json", (401, 403))):
            r = web.send("POST", "/api/v1/command", b'{"name":"LodestarSmoke"}', across | {"Content-Type": kind})
            self.report.check(f"website: it can't send a command as {kind}, {when}", r.status in refusals, str(r.status), private=True)

    def qbittorrent(self) -> None:
        DOWNLOADS.mkdir(mode=0o777, exist_ok=True)
        os.chmod(DOWNLOADS, 0o777)
        r = self.install("qbittorrent", DOWNLOADS)
        self.report.check("qbittorrent: the shipped unit leaves no downloads folder it can write to, as the guide says", r.code == "downloads_not_writable", r.code)
        if r.status == 200:
            self.remove("qbittorrent")
        # The one hardening line that's opened: this folder, nothing else.
        self.service.drop_in("downloads", f"[Service]\nReadWritePaths={DOWNLOADS}\n")
        self.signed_in()
        r = self.install("qbittorrent", DOWNLOADS)
        self.report.need("qbittorrent: it installs once the service may write there", r.status == 200, r.code)
        self.healthy("qbittorrent", "qbittorrent: it runs and is healthy")
        self.keep_program()
        self.here_only("qbittorrent")
        password = self.credential("qbittorrent", "webui_password")
        user = self.api.row("qbittorrent").get("sign_in_as")
        self.report.need("qbittorrent: Lodestar names the login's user", bool(user))
        web = self.qbittorrent_asks(password, user, "installed")
        self.quiet_qbittorrent(web, "installed", set_it=True)
        self.restart("qbittorrent", "once installed")
        self.here_only("qbittorrent")
        self.quiet_qbittorrent(self.qbittorrent_asks(password, user, "after its restart"), "after its restart")
        self.logs("qbittorrent")
        self.remove("qbittorrent")
        self.quiet("after qBittorrent")

    def keep_program(self) -> None:
        """Copies the program Lodestar fetched and checked, for the next stage.
        So the smoke downloads nothing itself."""
        pin = self.linux_pin("qbittorrent")
        for path in sorted((COMPANIONS / "qbittorrent").rglob("*")):
            if path.is_file() and not path.is_symlink() and path.stat().st_size == pin["size"]:
                body = path.read_bytes()
                if hashlib.sha256(body).hexdigest() == pin["sha256"]:
                    ACCOUNT_PROGRAM.write_bytes(body)
                    ACCOUNT_PROGRAM.chmod(0o755)
                    return
        self.report.need("qbittorrent: the installed program is the pinned one", False)

    def linux_pin(self, companion: str) -> dict:
        machine = ("linux", os.uname().machine)
        return next(a["pin"] for a in self.entries[companion]["native"]["artifacts"] if (a["platform"], a["arch"]) == machine)

    def quiet_qbittorrent(self, web: Web, how: str, set_it: bool = False) -> None:
        """No DHT, peer exchange, local discovery or torrent."""
        quiet = {"dht": False, "pex": False, "lsd": False}
        if set_it:
            body = urllib.parse.urlencode({"json": json.dumps(quiet)}).encode()
            web.send("POST", "/api/v2/app/setPreferences", body, {"Content-Type": "application/x-www-form-urlencoded"})
        has = web.send("GET", "/api/v2/app/preferences").json()
        torrents = web.send("GET", "/api/v2/torrents/info").json()
        self.report.need(f"qbittorrent ({how}): no DHT, peer exchange, local discovery or torrent",
                         all(has.get(k) is v for k, v in quiet.items()) and torrents == [])

    def qbittorrent_signs_in(self, password: str, user: str, how: str = "") -> Web | None:
        """`how` names a sign-in that has to work: the report says why not."""
        web = self.web("qbittorrent")
        body = urllib.parse.urlencode({"username": user, "password": password}).encode()
        answer = web.send("POST", "/api/v2/auth/login", body, {"Content-Type": "application/x-www-form-urlencoded"})
        page = web.send("GET", "/api/v2/app/version")
        if page.status == 200:
            return web
        if how:
            self.report.note(f"qbittorrent: {how}, its API after it", str(page.status))
            self.sign_in_failed("qbittorrent", how, web, answer, "/api/v2/app/version")
        return None

    def qbittorrent_asks(self, password: str, user: str, how: str) -> Web:
        r = self.web("qbittorrent").send("GET", "/api/v2/app/version")
        self.report.check(f"qbittorrent ({how}): it asks for a login on this computer too", r.status in (401, 403), str(r.status))
        web = self.qbittorrent_signs_in(password, user, f"the sign-in ({how})")
        self.report.need(f"qbittorrent ({how}): Lodestar's password signs in", web is not None)
        version = web.send("GET", "/api/v2/app/version").body.decode().strip()
        pin = self.linux_pin("qbittorrent")["version"]
        self.report.check(f"qbittorrent ({how}): it's the pinned version", version.lstrip("v") == pin, version)
        return web

    def guided(self) -> None:
        """A qBittorrent of your own, under another account."""
        self.report.need("guided: the program is there", ACCOUNT_PROGRAM.exists())
        mine = own_qbittorrent(self.fence)
        try:
            port, api = self.port("qbittorrent"), self.api
            temporary = wait(mine.temporary, 60)
            if not temporary:
                for line in mine.told():
                    self.report.note("qbittorrent (yours), its words", scrub(line))
            self.report.need("qbittorrent (yours): it prints a temporary password", bool(temporary))
            self.report.hide(temporary)
            self.report.need("qbittorrent (yours): it answers", bool(wait(lambda: connects("127.0.0.1", port), 30)))
            found = api.call("POST", "/companions/detect").json().get("found", [])
            self.report.check("guided: Lodestar finds it", any(f["id"] == "qbittorrent" for f in found), json.dumps(found))
            r = api.call("POST", "/companions/qbittorrent/target", {"kind": "loopback", "port": port})
            self.report.need("guided: it takes the address", r.status == 200, r.code)
            r = api.call("POST", "/companions/qbittorrent/paste", {"value": temporary})
            self.report.need("guided: it takes the temporary password", r.status == 204, r.code)
            # The port was Lodestar's own qBittorrent's until a moment ago, and
            # counts as that until Lodestar restarts, as its dialog says.
            r = api.call("POST", "/companions/qbittorrent/plan")
            self.report.check("guided: on a port Lodestar's own just had, it waits for a restart of Lodestar", r.code == "companion_not_ready", r.code)
            self.service.restart()
            self.signed_in()
            self.quiet("after the restart ahead of the guided steps")
            r = api.call("POST", "/companions/qbittorrent/plan")
            listener = r.json().get("listener") or {}
            self.report.need(
                "guided: another account's program is named before it gets a password",
                r.code == "listener_untrusted" and listener.get("id") == str(mine.uid), f"{r.code} {json.dumps(listener)}")
            # Its log is written every other second.
            self.report.check("guided: it got no password until it was approved", not wait(mine.sign_ins, 5), str(mine.sign_ins()))
            r = api.call("POST", "/companions/qbittorrent/plan", {"listener_id": listener["id"]})
            self.report.need("guided: once approved, it signs in and plans", r.status == 200, r.code)
            self.report.check("guided: its own log has that sign-in", bool(wait(mine.sign_ins, 10)))
            settings = r.json()["settings"]
            self.report.note("guided: the settings it plans", ", ".join(settings))
            self.report.check("guided: it plans a new password", "webui.password" in settings)
            r = api.call("POST", "/companions/qbittorrent/confirm", {"settings": settings}, timeout=120)
            self.report.need("guided: it applies them", r.status == 200, r.code)
            # It starts its web page again when its address was changed.
            again = wait(lambda: self.web("qbittorrent").try_send("GET", "/"), 30)
            self.report.need("guided: its web page answers after that", again is not None)
            self.report.check("guided: the temporary password no longer signs in", self.qbittorrent_signs_in(temporary, "admin") is None)
            web = self.qbittorrent_asks(self.credential("qbittorrent", "webui_password"), "admin", "guided")
            self.quiet_qbittorrent(web, "guided")
            preferences = web.send("GET", "/api/v2/app/preferences").json()
            self.report.check("guided: it asks this computer's programs for a login", preferences.get("bypass_local_auth") is False)
            r = api.call("POST", "/companions/qbittorrent/guided/forget", {"confirm": "qbittorrent"})
            self.report.check("guided: Lodestar can let go of it", r.status == 200, r.code)
            self.report.check("guided: it runs on", connects("127.0.0.1", port))
        finally:
            mine.stop()


class OwnQBittorrent:
    """The program on a terminal, as somebody starts it: into a file, it keeps
    what it says to itself until there's enough of it."""

    def __init__(self, program: Path, home: Path, **account):
        self.uid, self._home, self._said = account.get("user"), home, []
        ours, its = os.openpty()
        try:
            self._child = subprocess.Popen(
                [program, f"--profile={home}", "--webui-port=8080"],
                stdin=subprocess.DEVNULL, stdout=its, stderr=its, cwd=home,
                env={"HOME": str(home), "PATH": "/usr/bin:/bin"}, **account)
        finally:
            os.close(its)
        threading.Thread(target=self._listen, args=(ours,), daemon=True).start()

    def _listen(self, terminal: int) -> None:
        with open(terminal, "rb", buffering=0) as said:
            try:
                while part := said.read(4096):
                    self._said.append(part)
            except OSError:
                pass  # it ended, and the terminal with it

    def said(self) -> str:
        return b"".join(self._said).decode(errors="replace")

    def temporary(self) -> str | None:
        return temporary_password(self.said())

    def sign_ins(self) -> int:
        """How many sign-ins its log has, taken or refused."""
        logs = [x.read_text(errors="replace") for x in self._home.rglob("qbittorrent.log")]
        return sum("webapi login" in line.lower() for log in logs for line in log.splitlines())

    def told(self) -> list[str]:
        """What it said last, without what follows the word password."""
        lines = [x.strip() for x in self.said().splitlines() if x.strip()]
        return [re.sub(r"(?i)(password.*?:).*", r"\1 [hidden]", x) for x in lines[-30:]]

    def stop(self) -> None:
        self._child.terminate()
        try:
            self._child.wait(20)
        except subprocess.TimeoutExpired:
            self._child.kill()
            self._child.wait()


def own_qbittorrent(fence: Fence) -> OwnQBittorrent:
    """The program under an account of its own, quiet from its first start."""
    home = ACCOUNT_HOME
    run("useradd", "--system", "--user-group", "--no-create-home", "--home-dir", str(home), "--shell", "/usr/sbin/nologin", ACCOUNT)
    import pwd  # not on Windows, whose smoke uses this file's stages (windows.py)
    account = pwd.getpwnam(ACCOUNT)
    fence.add(str(account.pw_uid))
    settings = home / "qBittorrent/config"
    settings.mkdir(parents=True)
    (settings / "qBittorrent.conf").write_text(QUIET_QBITTORRENT)
    for path in (home, *home.rglob("*")):
        os.chown(path, account.pw_uid, account.pw_gid)
    home.chmod(0o700)
    return OwnQBittorrent(ACCOUNT_PROGRAM, home, user=account.pw_uid, group=account.pw_gid, extra_groups=[])


def stages(report: Report, steps) -> None:
    """Each stage in turn: one that fails doesn't stop the next."""
    for name, step in steps:
        report.note("stage", name)
        try:
            step()
        except StageFailed as e:
            report.note(name, f"stopped at: {e}")
            if name == "set up":
                return
        except CouldntRun as e:
            report.couldnt_run = str(e)
            return
        except Exception as e:  # a fault here is a failed check
            report.check(f"{name}: the stage ran to its end", False, f"{type(e).__name__}: {e}")
            if name == "set up":
                return


def whole(report: Report, steps, last) -> None:
    """The stages, then `last`, however far they got. Nothing gets out as a
    traceback, not even of an interrupt: it would name a check in the public
    log."""
    for name, step in (("the smoke", lambda: stages(report, steps)), ("its last step", last)):
        try:
            step()
        except BaseException as e:
            report.check(f"{name} ran to its end", False, f"{type(e).__name__}: {e}")
        # A cancelled job sends a second signal soon after the first.
        deaf()


def deaf() -> None:
    """From here on no signal stops it."""
    for s in (signal.SIGINT, signal.SIGTERM):
        signal.signal(s, signal.SIG_IGN)


def silent() -> None:
    """A cancelled job ends its programs with a signal: the report still
    comes out. What goes wrong in a thread isn't printed: it could name a
    check, and the log is public."""
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    threading.excepthook = lambda _: None


def finish(report: Report) -> int:
    """The end, which a second signal doesn't stop."""
    deaf()
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    return report.finish(CERTIFICATE, Path(summary) if summary else None)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--lodestar", type=Path, required=True, help="the binary to install")
    args = parser.parse_args()
    if os.geteuid() != 0 or not Path("/run/systemd/system").is_dir():
        parser.error("run it as root, on a throw-away machine that systemd runs")
    if INSTALLED_UNIT.exists():
        parser.error("Lodestar's service is installed here already: use a throw-away machine")
    report = Report(actions=os.environ.get("GITHUB_ACTIONS") == "true")
    # Made and masked before anything runs. The ones the programs make are
    # masked as soon as they're read.
    password = report.hide(secrets.token_urlsafe(24))
    if not seal("check", CERTIFICATE):
        parser.error("the report couldn't be encrypted, so nothing was run")
    smoke = Smoke(report, Service(), Lodestar("http://127.0.0.1:8090", password), Fence())
    whole(report, [
        ("set up", lambda: smoke.set_up(args.lodestar)),
        ("Prowlarr", smoke.prowlarr),
        ("qBittorrent", smoke.qbittorrent),
        ("a qBittorrent of your own", smoke.guided),
    ], smoke.service_refusals)
    return finish(report)


if __name__ == "__main__":
    silent()
    sys.exit(main())
