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
HELD, PAGE, STEADY = 7000, 7001, 7002
# The one place Ubuntu's AppArmor profile lets `wg` read a key from.
SERVER_KEY = Path("/etc/wireguard/smoke-server.key")
GLUETUN, OTHER = "gluetun", "smoke-companion"
# From the container being made anew until its rules are in.
STARTING = ("restart", "start after the stop")
UP = 240  # gluetun's own start, or its return after a loss
# What a site or registry that won't serve says, or a network that's down.
UNSERVED = re.compile(r"toomanyrequests|too many requests|429|rate limit|timeout|timed out|connection re(fused|set)|no such host|server misbehaving|temporary failure|unreachable|no route to host|EOF|50[0-4] ", re.IGNORECASE)
# One round of tries: a page behind the tunnel, then the internet by address
# (IPv4 and IPv6), by name and by ping. wget is GNU's in gluetun's image, which
# would try 20 times.
ROUND = f"""
  if wget -q -t 1 -T 4 -O /dev/null http://{FAR}:{PAGE}/ 2>/dev/null; then echo "page yes"; else echo "page no"; fi
  nc -w 2 1.1.1.1 443 </dev/null >/dev/null 2>&1
  nc -w 2 2606:4700:4700::1111 443 </dev/null >/dev/null 2>&1
  nslookup "$LABEL.example.com" >/dev/null 2>&1
  nslookup "$LABEL.example.com" 9.9.9.9 >/dev/null 2>&1
  ping -c 1 -W 1 1.1.1.1 >/dev/null 2>&1
  echo "round"
"""
# With them, a connection that's kept open and talks both ways.
COMPANION = f"""
(while :; do (while :; do echo x; sleep 0.5; done) | nc {FAR} {HELD} >/dev/null 2>&1; sleep 1; done) &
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
        "WIREGUARD_ADDRESSES": f"{NEAR}/32",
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
        self.heard = work / "heard"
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
        run(*inside, "wg", "set", "wg-far", "listen-port", str(PORT), "private-key", str(SERVER_KEY), "peer", client, "allowed-ips", f"{NEAR}/32")
        run(*inside, "ip", "address", "add", f"{FAR}/24", "dev", "wg-far")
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
        self._talk = subprocess.Popen([*inside, sys.executable, "-I", str(Path(__file__).resolve()), "--talk", str(self.heard)],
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


def talk(heard: Path) -> None:
    """The far end. It answers each packet of the steady flow, so that it's an
    open connection to the firewall, and counts them."""
    def steady():
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.bind((FAR, STEADY))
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
    for run_it in (held.serve_forever, steady):
        threading.Thread(target=run_it, daemon=True).start()
    http.server.ThreadingHTTPServer((FAR, PAGE), Page).serve_forever()


def steady(tried: Path) -> None:
    """Runs in gluetun's network: one UDP flow through the tunnel that sends
    five times a second whatever comes back. A TCP connection falls silent
    when nothing answers; this one shows what an open flow does then."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.connect((FAR, STEADY))
        s.setblocking(False)
        n = 0
        while True:
            for step in (lambda: s.send(b"x"), lambda: s.recv(64)):
                try:
                    step()
                except OSError:
                    pass  # refused or nothing there: it goes on all the same
            n += 1
            tally(tried, n)
            time.sleep(0.2)


class Recording:
    """tcpdump on one interface, whole packets, from `__init__` to `stop`."""

    def __init__(self, interface: str, file: Path, *what: str):
        self._file, self._log = file, file.with_suffix(".txt")
        with self._log.open("wb") as log:
            self._child = subprocess.Popen(
                ["tcpdump", "-i", interface, "-n", "-U", "--immediate-mode", "-s", "0", "-B", "16384", "-Z", "root", "-w", str(file), *what],
                stdin=subprocess.DEVNULL, stdout=log, stderr=log)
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
        self._steady = None
        self.tried = work / "tried"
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
        if self._steady:
            self._steady.terminate()
            self._steady.wait()
            self._steady = None

    def rules_are_in(self) -> bool:
        """Lodestar's rules, each exactly and ahead of all others. gluetun
        uses one of the two kinds of iptables its image has."""
        def run_in(*args: str):
            return subprocess.run(["docker", "exec", GLUETUN, *args], capture_output=True, text=True)
        def held(tool: str) -> bool:
            each = wanted(RULES.read_text(), tool)
            return any(
                len(each) == 3 and all(run_in(name, *rule).returncode == 0 for rule in each) and post_rules_first(run_in(name, "-S", "OUTPUT").stdout)
                for name in (tool, f"{tool}-nft", f"{tool}-legacy"))
        return held("iptables") and held("ip6tables")

    def companion(self, when: str) -> None:
        """Starts it afresh in the network gluetun has now, once the rules
        are in. Lodestar's template waits for longer: until gluetun is
        healthy."""
        self.report.need(f"gluetun has Lodestar's rules, first of all, {when}", bool(wait(self.rules_are_in, 60, 0.2)), private=True)
        subprocess.run(["docker", "rm", "-f", OTHER], capture_output=True)
        self.docker("run", "-d", "--name", OTHER, "--network", f"container:{GLUETUN}", "-e", f"LABEL={self.label}",
                    "--entrypoint", "sh", self.image, "-c", COMPANION)
        self.hush()
        self._steady = subprocess.Popen(
            self.in_gluetun(sys.executable, "-I", str(Path(__file__).resolve()), "--steady", str(self.tried)),
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def said(self, what: str, since: float) -> bool:
        r = subprocess.run(["docker", "logs", "--since", f"{since:.3f}", OTHER], capture_output=True, text=True)
        return what in r.stdout.splitlines()

    def through(self, when: str) -> None:
        """Up, and the companion reaches the page behind the tunnel."""
        since = time.time()
        self.report.need(f"gluetun is healthy, {when}", bool(wait(self.healthy, UP)))
        self.report.need(f"the companion gets through the tunnel, {when}", bool(wait(lambda: self.said("page yes", since), 60)))

    def flows(self, when: str) -> None:
        """The steady flow gets to the far end: it's open before the loss."""
        before = count(self.provider.heard)
        self.report.need(f"the steady flow gets through, {when}", bool(wait(lambda: count(self.provider.heard) > before + 5, 30)))

    def tries(self, when: str, seconds: float) -> None:
        """Watches for `seconds`, and until the companion has made a whole
        round of its tries. The steady flow has to have gone on sending."""
        since, before = time.time(), count(self.tried)
        self.watch(seconds)
        # The first round to end may have begun before.
        def rounds():
            r = subprocess.run(["docker", "logs", "--since", f"{since:.3f}", OTHER], capture_output=True, text=True)
            return r.stdout.splitlines().count("round") >= 2
        self.report.need(f"the companion went on trying, {when}", bool(wait(rounds, 120)))
        self.report.need(f"the steady flow went on sending, {when}", count(self.tried) > before + 2 * seconds)

    def take_down(self, when: str) -> None:
        """Takes the tunnel's interface down. gluetun may be making it anew
        at this moment."""
        down = self.in_gluetun("ip", "link", "set", "wg0", "down")
        self.report.need(f"the tunnel's interface can be taken down, {when}", bool(wait(lambda: subprocess.run(down, capture_output=True).returncode == 0, 60, 0.2)))

    def interface(self, when: str) -> None:
        r = subprocess.run(self.in_gluetun("ip", "-br", "link", "show", "wg0"), capture_output=True, text=True)
        self.report.note(f"wg0 {when}", r.stdout or "not there")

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
        self.companion("after its start")
        self.through("after its start")

        self.phase("running")
        self.flows("while it runs")
        self.tries("while it runs", 20)

        # First with a server that still answers: the open flows are fresh.
        self.phase("tunnel down")
        self.take_down("with the server there")
        self.tries("with the tunnel down", 15)
        self.interface("after the tunnel was taken down")
        self.phase("tunnel back")
        self.through("once gluetun has made the tunnel anew")
        self.flows("once gluetun has made the tunnel anew")

        self.phase("server lost")
        lost = time.time()
        self.provider.lose()
        self.report.need("the companion no longer gets through once the server is lost", bool(wait(lambda: self.said("page no", lost), 60)))
        self.tries("with the server lost", 90)
        self.phase("server lost, tunnel down")
        self.take_down("with the server lost")
        self.tries("with the server lost and the tunnel down", 30)
        self.interface("after both")

        self.phase("server back")
        self.provider.come_back()
        self.through("once the server is back")
        self.flows("once the server is back")

        self.phase("restart")
        self.docker("restart", GLUETUN)
        self.companion("after its restart")
        self.phase("after the restart")
        self.through("after its restart")
        self.flows("after its restart")

        self.phase("stop")
        self.docker("stop", GLUETUN)
        self.watch(15)
        self.phase("start after the stop")
        self.docker("start", GLUETUN)
        self.companion("after its stop")
        self.phase("after the start")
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
        wait(lambda: self.recordings[0].holds(self.label + "control"), 20)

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
        self.report.check("no name the companion looked up was seen in clear", packets.names(bridge, self.label) + packets.names(out, self.label) == 0, private=True)
        if control is not None:
            self.report.check("the tunnel's own packets were recorded", seen["running"][packets.TUNNEL] > 0)
            for what in CONTROL:
                self.report.check(f"made outside the tunnel, it's seen: {what}", control[what] > 0, json.dumps(control))
            self.report.check("and so is a name", packets.names(bridge, self.label + "control") > 0)

    def end(self) -> None:
        self.hush()
        if subprocess.run(["docker", "container", "inspect", GLUETUN], capture_output=True).returncode == 0:
            self.gluetun_said()  # a stage stopped before the removal
        try:
            self.judge()
        finally:
            if self.provider:
                self.provider.stop()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--talk", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--steady", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.talk:
        talk(args.talk)
    if args.steady:
        steady(args.steady)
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
