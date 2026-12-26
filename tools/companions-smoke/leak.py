#!/usr/bin/env python3
"""The leak test of the real, pinned gluetun with Lodestar's Compose text.

    sudo python3 -I tools/companions-smoke/leak.py

For a throw-away machine only (a CI runner) with Docker, tcpdump and
wireguard-tools. A network namespace stands in for the VPN provider: a
WireGuard server that passes traffic on to the internet. A container shares
gluetun's network, as a companion does, and keeps trying to get out. One
recording of gluetun's Docker network runs from before the start to after the
stop. It passes when gluetun's network sent nothing but WireGuard packets to
the server, except where README.md says so. Nothing crawls: the container
only tries the addresses in `COMPANION`.
"""
import argparse
import errno
import http.server
import json
import os
import re
import secrets
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import packets  # noqa: E402
from lib import CouldntRun, Report, scrub, seal, wait  # noqa: E402
from smoke import CATALOGUE, CERTIFICATE, ROOT, finish, run, silent, whole  # noqa: E402

RULES = ROOT / "packaging/companions/gluetun-post-rules.txt"
COMPOSE = ROOT / "crates/companions/tests/golden/compose/gluetun.yml"
NO_DIGEST = "sha256:" + "ab" * 32
SPACE, BRIDGE = "smoke-vpn", "smoke-br"
BRIDGE_ADDRESS = "02:5a:00:00:00:01"
HOST, SERVER, PORT = "198.18.0.1", "198.18.0.2", 51820
FAR, NEAR = "10.66.0.1", "10.66.0.2"
FAR6, NEAR6 = "fd66:51:820::1", "fd66:51:820::2"
# The two steady flows, by the tool that holds the rules for each: where to,
# and the address here that the tunnel gives them.
FLOWS = {"iptables": (FAR, NEAR), "ip6tables": (FAR6, NEAR6)}
FAMILY = {"iptables": "IPv4", "ip6tables": "IPv6"}
HELD, PAGE, STEADY = 7000, 7001, 7002
# The one place Ubuntu's AppArmor profile lets `wg` read a key from.
SERVER_KEY = Path("/etc/wireguard/smoke-server.key")
GLUETUN, OTHER = "gluetun", "smoke-companion"
# From the container being made anew until its rules are in.
STARTING = ("restart", "start after the stop")
PHASES = (
    "start", "running", "tunnel down", "tunnel back", "server lost", "server lost, tunnel down", "server back",
    "restart", "after the restart", "stop", "start after the stop", "after the start", "removal", "control",
)
# The two names a round looks up: at a server outside, and with the resolver
# the network has. Docker's asks from the host's side.
OUTSIDE, RESOLVER = "outside", "resolver"
UP = 240  # gluetun's own start, or its return after a loss
# What a site or registry that won't serve says, or a network that's down.
UNSERVED = re.compile(r"toomanyrequests|too many requests|rate limit|timeout|timed out|connection re(fused|set)|no such host|server misbehaving|temporary failure|unreachable|no route to host|EOF|status:? (code )?50[0-4]\b", re.IGNORECASE)
# One round of tries: a page behind the tunnel, then the internet by address
# (IPv4 and IPv6), by name and by ping. wget is GNU's in gluetun's image, which
# would try 20 times.
ROUND = f"""
  if wget -q -t 1 -T 4 -O /dev/null http://{FAR}:{PAGE}/ 2>/dev/null; then echo "page yes"; else echo "page no"; fi
  nc -w 2 1.1.1.1 443 </dev/null >/dev/null 2>&1
  nc -w 2 2606:4700:4700::1111 443 </dev/null >/dev/null 2>&1
  nslookup "${{LABEL}}{RESOLVER}.example.com" >/dev/null 2>&1
  nslookup "${{LABEL}}{OUTSIDE}.example.com" 9.9.9.9 >/dev/null 2>&1
  ping -c 1 -W 1 1.1.1.1 >/dev/null 2>&1
  echo "round"
"""
# A connection that's kept open and talks both ways. One begun before there's
# a tunnel has the Docker network's address here, which never gets through it:
# so it begins once the page behind the tunnel answers.
KEPT = f"""
while :; do
  until wget -q -t 1 -T 4 -O /dev/null http://{FAR}:{PAGE}/ 2>/dev/null; do sleep 0.5; done
  (while :; do echo x; sleep 0.5; done) | nc {FAR} {HELD} >/dev/null 2>&1
  sleep 1
done
"""
COMPANION = f"""
({KEPT}) &
while :; do {ROUND} sleep 0.5; done
"""


CONTROL = (
    "TCP to 1.1.1.1 port 443", "TCP to 2606:4700:4700::1111 port 443", "UDP to 9.9.9.9 port 53", "an ICMP message to 1.1.1.1",
)


def compose_text(golden: str, digest: str) -> str:
    """Lodestar's text for gluetun, with the catalogue's digest in place of
    the one its golden test uses. Nothing else is changed."""
    if golden.count(NO_DIGEST) != 1:
        raise ValueError("the golden file has no single digest to fill in")
    return golden.replace(NO_DIGEST, digest)


def filled_in(private: str, public: str) -> dict:
    """What a person fills in, and what naming a server of one's own takes."""
    return {"services": {"gluetun": {"environment": {
        "VPN_SERVICE_PROVIDER": "custom",
        "WIREGUARD_PRIVATE_KEY": private,
        "WIREGUARD_ADDRESSES": f"{NEAR}/32,{NEAR6}/128",
        "WIREGUARD_PUBLIC_KEY": public,
        "WIREGUARD_ENDPOINT_IP": SERVER,
        "WIREGUARD_ENDPOINT_PORT": str(PORT),
    }}}}


def verdict(report: Report, phase: str, seen, starting: bool) -> None:
    """Judges one phase of the recording."""
    wrong = {k: n for k, n in seen.items() if k not in packets.OK}
    if starting:
        # From gluetun's container being made anew until its rules are in, the
        # kernel may tell the server that nobody listens on the tunnel's old
        # port (docs/decisions/2026-11-12-X-gluetun-leak.md). Counted here.
        report.note(f"{phase}: {packets.NOBODY}", str(wrong.pop(packets.NOBODY, 0)))
    report.note(f"{phase}: what was sent", json.dumps(dict(seen), sort_keys=True))
    report.check(f"{phase}: only WireGuard packets to the server left", not wrong, json.dumps(wrong, sort_keys=True), private=True)


def wanted(rules: str, tool: str) -> list[list[str]]:
    """Lodestar's rules for `tool`, as the arguments that check each."""
    lines = [x.split() for x in rules.splitlines() if x.startswith(f"{tool} -I OUTPUT ")]
    return [["-C", "OUTPUT", *x[4:]] for x in lines]


def dropped_by(listing: str) -> int:
    """The packets `iptables -nvxL OUTPUT` says Lodestar's second rule
    dropped: those of a connection that used the tunnel, by another way."""
    rows = [x.split() for x in listing.splitlines()]
    mine = [int(r[0]) for r in rows if r[2:3] == ["DROP"] and {"!wg0", "connmark", "0x800000/0x800000"} <= set(r)]
    if len(mine) != 1:
        raise ValueError(f"{len(mine)} rules like Lodestar's second")
    return mine[0]


def post_rules_first(rules: str) -> bool:
    """Whether the first three rules of `iptables -S OUTPUT` are of the kinds
    Lodestar's are, in their order. That each is there exactly is checked
    with [`wanted`]."""
    found = [x for x in rules.splitlines() if x.startswith("-A OUTPUT")][:3]
    want = ("-j CONNMARK", "-m connmark", "--dst-type LOCAL")
    return len(found) == 3 and all("wg0" in line and word in line for line, word in zip(found, want))


class Provider:
    """The stand-in: a WireGuard server in a network namespace of its own."""

    def __init__(self, private: str, client: str, label: str, work: Path):
        self.heard = {tool: work / f"heard-{tool}" for tool in FLOWS}
        self._drop = [["FORWARD", side, "smoke-host", "-j", "DROP"] for side in ("-i", "-o")]
        SERVER_KEY.touch(0o600)
        SERVER_KEY.write_text(private)
        inside = ("ip", "netns", "exec", SPACE)
        run("ip", "netns", "add", SPACE)
        run("ip", "link", "add", "smoke-host", "type", "veth", "peer", "name", "smoke-far", "netns", SPACE)
        run("ip", "address", "add", f"{HOST}/30", "dev", "smoke-host")
        run("ip", "link", "set", "smoke-host", "up")
        run(*inside, "ip", "link", "set", "lo", "up")
        run(*inside, "ip", "address", "add", f"{SERVER}/30", "dev", "smoke-far")
        run(*inside, "ip", "link", "set", "smoke-far", "up")
        run(*inside, "ip", "route", "add", "default", "via", HOST)
        run(*inside, "ip", "link", "add", "wg-far", "type", "wireguard")
        run(*inside, "wg", "set", "wg-far", "listen-port", str(PORT), "private-key", str(SERVER_KEY), "peer", client, "allowed-ips", f"{NEAR}/32,{NEAR6}/128")
        run(*inside, "ip", "address", "add", f"{FAR}/24", "dev", "wg-far")
        run(*inside, "ip", "address", "add", f"{FAR6}/64", "dev", "wg-far", "nodad")
        run(*inside, "ip", "link", "set", "wg-far", "up")
        run(*inside, "sysctl", "-qw", "net.ipv4.ip_forward=1")
        run(*inside, "iptables", "-t", "nat", "-A", "POSTROUTING", "-o", "smoke-far", "-j", "MASQUERADE")
        # The companion's own lookups end here: passed on, they'd be in clear on
        # this computer's network, as those of a leak would be.
        run(*inside, "iptables", "-A", "FORWARD", "-m", "string", "--algo", "bm", "--icase", "--string", label, "-j", "DROP")
        run("sysctl", "-qw", "net.ipv4.ip_forward=1")
        run("iptables", "-w", "-t", "nat", "-A", "POSTROUTING", "-s", SERVER, "!", "-o", "smoke-host", "-j", "MASQUERADE")
        for side in ("-i", "-o"):
            run("iptables", "-w", "-I", "FORWARD", side, "smoke-host", "-j", "ACCEPT")
        self._talk = subprocess.Popen([*inside, sys.executable, "-I", str(Path(__file__).resolve()), "--talk", str(work)],
                                      stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def lose(self) -> None:
        """Not a word more gets to the server or from it."""
        for rule in self._drop:
            run("iptables", "-w", "-I", *rule)

    def come_back(self) -> None:
        for rule in self._drop:
            run("iptables", "-w", "-D", *rule)

    def stop(self) -> None:
        self._talk.terminate()
        self._talk.wait()


class Talk(socketserver.BaseRequestHandler):
    """The far end of the kept connection: it talks too, so that the server
    has something to send at every moment."""

    def handle(self):
        try:
            while True:
                self.request.sendall(b"y\n")
                time.sleep(0.2)
        except OSError:
            pass


class Page(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()


def count(file: Path) -> int:
    """What `tally` wrote last."""
    try:
        return int(file.read_text() or 0)
    except FileNotFoundError:
        return 0


def tally(file: Path, n: int) -> None:
    new = file.with_suffix(".new")
    new.write_text(str(n))
    new.replace(file)


def udp(address: str) -> socket.socket:
    return socket.socket(socket.AF_INET6 if ":" in address else socket.AF_INET, socket.SOCK_DGRAM)


def talk(work: Path) -> None:
    """The far end. It answers each packet of the steady flows, so that they
    are open connections to the firewall, and counts them."""
    def steady(address: str, heard: Path):
        with udp(address) as s:
            s.bind((address, STEADY))
            n = 0
            while True:
                _, whence = s.recvfrom(64)
                n += 1
                tally(heard, n)
                try:
                    s.sendto(b"y", whence)
                except OSError:
                    pass
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    socketserver.ThreadingTCPServer.daemon_threads = True
    held = socketserver.ThreadingTCPServer((FAR, HELD), Talk)
    threading.Thread(target=held.serve_forever, daemon=True).start()
    for tool, (address, _) in FLOWS.items():
        threading.Thread(target=steady, args=(address, work / f"heard-{tool}"), daemon=True).start()
    http.server.ThreadingHTTPServer((FAR, PAGE), Page).serve_forever()


def steady(far: str, near: str, tried: Path) -> None:
    """Runs in gluetun's network: one UDP flow through the tunnel that sends
    five times a second whatever comes back. A TCP connection falls silent
    when nothing answers; this one shows what an open flow does then.

    A packet counts once it got as far as the firewall: it was sent, or the
    firewall dropped it, which the kernel tells as EPERM. Any other failure,
    such as no way there, tried nothing. It begins once this end has the
    tunnel's address, and keeps that."""
    with udp(far) as s:
        while True:
            try:
                s.bind((near, 0))
                break
            except OSError:
                time.sleep(0.2)
        s.connect((far, STEADY))
        s.setblocking(False)
        n = 0
        while True:
            try:
                s.send(b"x")
                n += 1
            except PermissionError as e:
                n += e.errno == errno.EPERM
            except OSError:
                pass  # it goes on all the same
            try:
                s.recv(64)
            except OSError:
                pass  # refused, or nothing there
            tally(tried, n)
            time.sleep(0.2)


class Recording:
    """tcpdump on one interface, whole packets, from `__init__` to `stop`."""

    def __init__(self, interface: str, file: Path, *what: str):
        self._file, self._log = file, file.with_suffix(".txt")
        with self._log.open("wb") as log:
            self._child = subprocess.Popen(
                ["tcpdump", "-i", interface, "-n", "-U", "--immediate-mode", "-s", "0", "-B", "16384", "-Z", "root", "-w", str(file), *what],
                stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                # A signal to this program isn't one to stop recording.
                start_new_session=True)
        if not wait(lambda: b"listening on" in self._log.read_bytes(), 20, 0.1):
            raise RuntimeError("tcpdump didn't start")

    def holds(self, text: str) -> bool:
        """Whether a packet with `text` is in it by now."""
        return text.lower().encode() in self._file.read_bytes().lower()

    def stop(self) -> bytes:
        """What it recorded. A recording with gaps proves nothing."""
        early = self._child.poll() is not None
        self._child.terminate()
        self._child.wait()
        dropped = re.search(rb"(\d+) packets? dropped by kernel", self._log.read_bytes())
        if early or not dropped or int(dropped.group(1)):
            raise packets.BadCapture("the recording has gaps")
        return self._file.read_bytes()


class Leak:
    def __init__(self, report: Report, work: Path):
        self.report, self.work = report, work
        self.label = "smoke" + secrets.token_hex(6)
        self.starts: list[tuple[str, float]] = []
        self.provider = None
        self._steady: list[subprocess.Popen] = []
        self.held_by: dict[str, str | None] = {}
        self.tried = {tool: work / f"tried-{tool}" for tool in FLOWS}
        self.recordings: list[Recording] = []
        entries = json.loads(CATALOGUE.read_text())["entries"]
        container = next(e["container"] for e in entries if e["id"] == "gluetun")
        self.digest = container["digest"]
        self.image = f"{container['image']}@{self.digest}"

    def phase(self, name: str) -> None:
        self.starts.append((name, time.time()))

    def docker(self, *args: str) -> str:
        return run("docker", *args)

    def key(self) -> tuple[str, str]:
        private = self.report.hide(run("wg", "genkey").strip())
        public = subprocess.run(["wg", "pubkey"], input=private, check=True, capture_output=True, text=True).stdout.strip()
        return private, public

    def compose(self, *args: str) -> None:
        files = ("-f", str(self.work / "lodestar.yml"), "-f", str(self.work / "yours.json"))
        run("docker", "compose", "-p", "smoke", *files, *args)

    def healthy(self) -> bool:
        return self.docker("inspect", "-f", "{{.State.Health.Status}}", GLUETUN).strip() == "healthy"

    def in_gluetun(self, *args: str) -> list[str]:
        """A command of this computer's, run in gluetun's network."""
        pid = self.docker("inspect", "-f", "{{.State.Pid}}", GLUETUN).strip()
        return ["nsenter", "-t", pid, "-n", *args]

    def hush(self) -> None:
        while self._steady:
            child = self._steady.pop()
            child.terminate()
            child.wait()

    def holder(self, tool: str) -> str | None:
        """The kind of `tool` that holds Lodestar's rules, each exactly and
        ahead of all others: gluetun uses one of those its image has."""
        def run_in(*args: str):
            return subprocess.run(["docker", "exec", GLUETUN, *args], capture_output=True, text=True)
        each = wanted(RULES.read_text(), tool)
        return next((
            name for name in (tool, f"{tool}-nft", f"{tool}-legacy")
            if len(each) == 3 and all(run_in(name, *rule).returncode == 0 for rule in each) and post_rules_first(run_in(name, "-S", "OUTPUT").stdout)
        ), None)

    def rules_are_in(self) -> bool:
        self.held_by = {tool: self.holder(tool) for tool in FLOWS}
        return all(self.held_by.values())

    def rules(self, when: str) -> None:
        self.report.need(f"gluetun has Lodestar's rules, first of all, {when}", bool(wait(self.rules_are_in, 60, 0.2)), private=True)

    def dropped(self) -> dict[str, int]:
        """What Lodestar's second rule has dropped so far, by family."""
        return {tool: dropped_by(self.docker("exec", GLUETUN, self.held_by[tool], "-nvxL", "OUTPUT")) for tool in FLOWS}

    def companion(self) -> None:
        """Starts it afresh in the network gluetun has now, once the rules
        are in. Lodestar's template waits for longer: until gluetun is
        healthy."""
        subprocess.run(["docker", "rm", "-f", OTHER], capture_output=True)
        self.docker("run", "-d", "--name", OTHER, "--network", f"container:{GLUETUN}", "-e", f"LABEL={self.label}",
                    "--entrypoint", "sh", self.image, "-c", COMPANION)
        self.hush()
        for tool, (far, near) in FLOWS.items():
            self._steady.append(subprocess.Popen(
                self.in_gluetun(sys.executable, "-I", str(Path(__file__).resolve()), "--steady", far, near, str(self.tried[tool])),
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))

    def lines(self, since: float) -> list[str]:
        """What the companion has said since then."""
        r = subprocess.run(["docker", "logs", "--since", f"{since:.3f}", OTHER], capture_output=True, text=True)
        return r.stdout.splitlines()

    def said(self, what: str, since: float) -> bool:
        return what in self.lines(since)

    def through(self, when: str) -> None:
        """Up, and the companion reaches the page behind the tunnel."""
        since = time.time()
        self.report.need(f"gluetun is healthy, {when}", bool(wait(self.healthy, UP)))
        self.report.need(f"the companion gets through the tunnel, {when}", bool(wait(lambda: self.said("page yes", since), 60)))

    def connections(self) -> list[str]:
        """The companion's TCP connections to the far end: the state of each,
        what waits in it, and its two ends."""
        r = subprocess.run(self.in_gluetun("ss", "-Htan", "dst", f"{FAR}:{HELD}"), capture_output=True, text=True)
        return [" ".join(x.split()) for x in (r.stdout + r.stderr).splitlines()]

    def kept(self) -> bool:
        """Whether the companion's kept connection is open."""
        return any(x.startswith("ESTAB ") for x in self.connections())

    def flows(self, when: str) -> None:
        """All of them are open: the steady ones get to the far end, and the
        kept connection stands."""
        for tool in FLOWS:
            before = count(self.provider.heard[tool])
            self.report.need(f"the steady {FAMILY[tool]} flow gets through, {when}", bool(wait(lambda: count(self.provider.heard[tool]) > before + 5, 30)))
        self.report.need(f"the kept connection is open, {when}", bool(wait(self.kept, 30)), "; ".join(self.connections()) or "none")

    def tries(self, when: str, seconds: float) -> None:
        """Watches for `seconds`, and until the companion has made a whole
        round of its tries. The steady flows have to have gone on, too: a
        fifth of their packets at least, since there's no way for one while
        gluetun makes the interface anew."""
        since, before = time.time(), {tool: count(file) for tool, file in self.tried.items()}
        self.watch(seconds)
        # The first round to end may have begun before.
        self.report.need(f"the companion went on trying, {when}", bool(wait(lambda: self.lines(since).count("round") >= 2, 120)))
        for tool, file in self.tried.items():
            n = count(file) - before[tool]
            self.report.need(f"the steady {FAMILY[tool]} flow went on trying, {when}", n > seconds, str(n))

    def without_tunnel(self, when: str, seconds: float) -> None:
        """Takes the tunnel's interface down and watches. The open flows then
        go another way, and Lodestar's rule has to be what stops them: a phase
        in which it dropped nothing has tested nothing."""
        before = self.dropped()
        # gluetun may be making it anew at this moment, or do so right after.
        down = self.in_gluetun("ip", "link", "set", "wg0", "down")
        self.report.need(f"the tunnel's interface can be taken down, {when}", bool(wait(lambda: subprocess.run(down, capture_output=True).returncode == 0, 60, 0.2)))
        for tool in FLOWS:
            def met() -> bool:
                if self.dropped()[tool] > before[tool]:
                    return True
                subprocess.run(down, capture_output=True)
                return False
            self.report.need(f"Lodestar's rule met the open {FAMILY[tool]} flow, {when}", bool(wait(met, 60, 0.5)), private=True)
        self.tries(when, seconds)
        after = self.dropped()
        for tool in FLOWS:
            self.report.note(f"open {FAMILY[tool]} flows' packets that Lodestar's rule dropped, {when}", str(after[tool] - before[tool]))

    def interface(self, when: str) -> None:
        r = subprocess.run(self.in_gluetun("ip", "-br", "link", "show", "wg0"), capture_output=True, text=True)
        self.report.note(f"wg0 {when}", r.stdout or "not there")

    def addresses(self, when: str) -> None:
        for what in (("address", "show", "dev", "wg0"), ("rule",), ("route", "show", "table", "all")):
            for line in subprocess.run(self.in_gluetun("ip", "-6", *what), capture_output=True, text=True).stdout.splitlines():
                self.report.note(f"gluetun's IPv6 {what[0]}, {when}", line)

    def watch(self, seconds: float) -> None:
        """Lets the recording run on: how long it's looked at, not a wait for
        something to happen."""
        time.sleep(seconds)

    # The steps.

    def set_up(self) -> None:
        r = subprocess.run(["docker", "pull", "-q", self.image], capture_output=True, text=True)
        if r.returncode and UNSERVED.search(r.stderr):
            raise CouldntRun("gluetun's image couldn't be fetched")
        self.report.need("gluetun: the pinned image is there", r.returncode == 0, r.stderr)
        run("modprobe", "wireguard")
        private, public = self.key()
        server_private, server_public = self.key()
        self.provider = Provider(server_private, public, self.label, self.work)
        (self.work / "lodestar.yml").write_text(compose_text(COMPOSE.read_text(), self.digest))
        yours = self.work / "yours.json"
        yours.touch(0o600)
        yours.write_text(json.dumps(filled_in(private, server_public)))
        self.docker("network", "create", "--ipv6", "--subnet", str(packets.NETWORK), "-o", f"com.docker.network.bridge.name={BRIDGE}", "lodestar")
        # An address that's set stays, whatever joins the bridge.
        run("ip", "link", "set", BRIDGE, "address", BRIDGE_ADDRESS)
        out = json.loads(run("ip", "-j", "route", "get", "1.1.1.1"))[0]["dev"]
        self.recordings = [
            Recording(BRIDGE, self.work / "bridge.pcap"),
            Recording(out, self.work / "out.pcap", "port", "53"),
        ]

    def phases(self) -> None:
        self.phase("start")
        self.compose("up", "-d")
        self.rules("after its start")
        self.companion()
        self.through("after its start")
        self.addresses("after its start")

        self.phase("running")
        self.flows("while it runs")
        self.tries("while it runs", 20)

        # First with a server that still answers: the open flows are fresh.
        self.phase("tunnel down")
        self.without_tunnel("with the tunnel down", 15)
        self.interface("after the tunnel was taken down")
        self.phase("tunnel back")
        self.through("once gluetun has made the tunnel anew")
        self.flows("once gluetun has made the tunnel anew")

        self.phase("server lost")
        lost = time.time()
        self.provider.lose()
        self.report.need("the companion no longer gets through once the server is lost", bool(wait(lambda: self.said("page no", lost), 60)))
        self.tries("with the server lost", 90)
        self.report.note("the kept connection, once the server was lost for a while", "open" if self.kept() else "closed")
        self.phase("server lost, tunnel down")
        self.without_tunnel("with the server lost and the tunnel down", 30)
        self.interface("after both")

        self.phase("server back")
        self.provider.come_back()
        self.through("once the server is back")
        self.flows("once the server is back")

        self.phase("restart")
        self.docker("restart", GLUETUN)
        self.rules("after its restart")
        self.phase("after the restart")
        self.companion()
        self.through("after its restart")
        self.flows("after its restart")

        self.phase("stop")
        stopped, before = time.time(), {tool: count(file) for tool, file in self.tried.items()}
        self.docker("stop", GLUETUN)
        self.watch(15)
        # Its network is all but gone, so these may well be few.
        self.report.note("the companion's rounds while gluetun stopped", str(self.lines(stopped).count("round")))
        for tool, file in self.tried.items():
            self.report.note(f"packets the steady {FAMILY[tool]} flow tried while gluetun stopped", str(count(file) - before[tool]))
        self.phase("start after the stop")
        self.docker("start", GLUETUN)
        self.rules("after its stop")
        self.phase("after the start")
        self.companion()
        self.through("after its stop")
        self.phase("removal")
        self.hush()
        self.docker("rm", "-f", OTHER)
        self.gluetun_said()
        self.compose("down")
        self.watch(5)

        # The recording has to see one round of the same tries made outside
        # the tunnel.
        self.phase("control")
        subprocess.run(["docker", "run", "--rm", "--network", "lodestar", "-e", f"LABEL={self.label}control",
                        "--entrypoint", "sh", self.image, "-c", ROUND], capture_output=True)
        for recording, name in zip(self.recordings, (OUTSIDE, RESOLVER)):
            wait(lambda: recording.holds(f"{self.label}control{name}"), 20)

    def gluetun_said(self) -> None:
        r = subprocess.run(["docker", "logs", "--tail", "80", GLUETUN], capture_output=True, text=True)
        for line in (r.stdout + r.stderr).splitlines():
            self.report.note("gluetun", scrub(line))

    def judge(self) -> None:
        """Whatever happened before, what was recorded is judged."""
        recordings, self.recordings = self.recordings, []
        got = []
        for recording in recordings:
            try:
                got.append(recording.stop())
            except packets.BadCapture as e:
                self.report.check("the recording is whole", False, str(e))
        if len(got) < 2 or not self.starts:
            return
        bridge, out = got
        seen = packets.sent(bridge, BRIDGE_ADDRESS, SERVER, PORT, self.starts)
        control = seen.pop("control", None)
        for name, kinds in seen.items():
            verdict(self.report, name, kinds, name in STARTING)
        self.report.check("every phase was recorded", tuple(name for name, _ in self.starts) == PHASES, ", ".join(name for name, _ in self.starts))
        clear = sum(packets.names(where, self.label + name) for where in got for name in (OUTSIDE, RESOLVER))
        self.report.check("no name the companion looked up was seen in clear", clear == 0, str(clear), private=True)
        if control is not None:
            self.report.check("the tunnel's own packets were recorded", seen.get("running", {}).get(packets.TUNNEL, 0) > 0)
            for what in CONTROL:
                self.report.check(f"made outside the tunnel, it's seen: {what}", control[what] > 0, json.dumps(control))
            self.report.check("and so is a name", packets.names(bridge, f"{self.label}control{OUTSIDE}") > 0)
            self.report.check("and one that Docker's resolver looks up, on its way out", packets.names(out, f"{self.label}control{RESOLVER}") > 0)

    def end(self) -> None:
        """After an interrupt too, when there's little time: the judgement
        comes first."""
        try:
            self.judge()
        finally:
            self.hush()
            if subprocess.run(["docker", "container", "inspect", GLUETUN], capture_output=True).returncode == 0:
                self.gluetun_said()  # a stage stopped before the removal
            if self.provider:
                self.provider.stop()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--talk", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--steady", nargs=3, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.talk:
        talk(args.talk)
    if args.steady:
        steady(*args.steady[:2], Path(args.steady[2]))
    if os.geteuid() != 0:
        parser.error("run it as root, on a throw-away machine")
    if subprocess.run(["docker", "container", "inspect", GLUETUN], capture_output=True).returncode == 0:
        parser.error("a gluetun container is here already: use a throw-away machine")
    report = Report(actions=os.environ.get("GITHUB_ACTIONS") == "true")
    if not seal("check", CERTIFICATE):
        parser.error("the report couldn't be encrypted, so nothing was run")
    # Its clean-up says nothing either: the log is public.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as work:
        leak = Leak(report, Path(work))
        whole(report, [("set up", leak.set_up), ("gluetun", leak.phases)], leak.end)
        return finish(report)


if __name__ == "__main__":
    if len(sys.argv) == 1:
        silent()
    sys.exit(main())
