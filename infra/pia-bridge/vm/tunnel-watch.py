#!/usr/bin/env python3
"""Round 1's tunnel watcher (X-cr-round1-tunnel): one per arm, run as root on the host.

PIA can stop accepting an arm's WireGuard key mid-day (round 1 day 1, 2026-12-01). gluetun
reads wg0.conf only when its container starts, and the round never restarts a stack, so a
lost peer ended the arm's day. This watcher notices the loss within seconds and restores
the peer in place, on the same PIA server, without restarting any container:

  1. Watch, read-only: every POLL_S it reads wg0's handshake time and byte counters inside
     the arm's network namespace (`nsenter --net` + the host's `wg`; kernel WireGuard
     only). It triggers when nothing comes back for RX_STALL_S while traffic goes out, or
     when the newest handshake is HANDSHAKE_BACKSTOP_S old.
  2. Re-register on the same server: PIA's addKey, sent from the host's own namespace
     (as pia-wireguard.sh did at setup), pinned to the server's address and name and to
     PIA's CA. The current key first; a fresh key only when that one is refused.
  3. Swap in place: when PIA's answer differs from what gluetun holds, a PUT to gluetun's
     control server (/v1/vpn/settings, over the namespace's loopback, with a key only
     this watcher and gluetun hold). gluetun restarts its VPN loop only. Then wg0.conf is
     rewritten to match, so the `after` leak test, which recreates gluetun, uses the live
     key.

It never changes the server, the firewall, routes or a container, and the arm's traffic
never leaves its tunnel: the only packets it sends from the arm's namespace go to
127.0.0.1. Each event, and a summary each hour, goes to the events file as one JSON line:
times, outcomes, gaps, field names. Never an address, key, token or PIA reply.

The server's certificate name comes from PIA's server list, which shows only some servers on
each fetch: a start fetches it up to CN_LOOKUP_TRIES times within CN_LOOKUP_BOUND_S, and keeps
the name in the stack's secrets/.tunnel-watch-cn, tied to wg0.conf's endpoint by an HMAC keyed
with the control-server key, for later starts (X-tunnel-watch-cn).

  tunnel-watch.py auth-file --stack DIR        writes DIR/secrets/gluetun-auth.toml
  tunnel-watch.py check --arm A --stack DIR (--login F | --token F)
  tunnel-watch.py drill --arm A --stack DIR (--login F | --token F) --events F
  tunnel-watch.py watch --arm A --stack DIR (--login F | --token F) --events F

Exit codes: 0 done (a watch ends when its gluetun goes); 2 usage or a refused file; 3 a
failed check; 4 the arm's gluetun isn't running; 5 Docker stopped answering (the restart
loop starts the watch again); 1 a drill that didn't restore the tunnel, or a crash.
"""

import argparse
import fcntl
import hashlib
import hmac
import http.client
import ipaddress
import json
import math
import os
import re
import secrets
import signal
import socket
import ssl
import stat
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent

# ------------------------------------------------------------------ thresholds
POLL_S = 2  # how often wg0 is read
RX_STALL_S = 10  # nothing received for this long while sending: the peer is gone
HANDSHAKE_BACKSTOP_S = 130  # WireGuard rekeys about every 120 s while traffic flows
RETRY_S = 10  # between restore attempts
BACKOFF_MAX_S = 60  # past class 1's 180 s the day is void anyway: retries slow to this
HANDSHAKE_WAIT_S = 12  # after an attempt, how long traffic gets (WireGuard retries every 5 s)
MAX_NEW_KEYS = 3  # fresh keys per outage; after that the last one is re-registered
GONE_AFTER_S = 15  # `docker inspect` failing this long means the container is gone
TOKEN_MAX_AGE_S = 12 * 3600  # PIA publishes no lifetime; refreshed sooner on a refusal
PREFLIGHT_BACKOFF_MAX_S = 300  # `watch` retries a passing problem at start up to this far apart
# PIA's server list returns a varying subset of its servers (round 1, 2026-12-06): the arm's
# server's name is looked up in up to this many fetches, this far apart, with no new fetch
# started past the bound (X-tunnel-watch-cn). A start-up lookup can so take about 2 min.
CN_LOOKUP_TRIES = 12
CN_LOOKUP_GAP_S = 10
CN_LOOKUP_BOUND_S = 120
PROBE_SLOT_S = 10  # the sampler's tunnel probe: one per 10 s slot (CR-SPEC-R1 §7)
CLAUSE1_S = 180  # CR-SPEC-R1 §8 class 1: "a tunnel without a handshake for more than 180 s"
# The runner's proposed reading of class 1's "handshake gaps on 2 or more tunnels" (R2, the
# owner's call): an outage the watcher restored within this many seconds, recorded here,
# with the leak tests passing, isn't a handshake gap. Recorded per event as `within_restore_s`.
RESTORED_WITHIN_S = 30

# ------------------------------------------------------------------ PIA and gluetun
TOKEN_URL = "https://www.privateinternetaccess.com/api/client/v2/token"
SERVERLIST_URL = "https://serverlist.piaservers.net/vpninfo/servers/v6"
ADDKEY_PORT = 1337
PIA_CA = HERE / "pia-ca.rsa.4096.crt"
CONTROL_PORT = 8000  # gluetun's control server, inside the arm's namespace
INTERFACE = "wg0"  # gluetun's VPN_INTERFACE in round 1's stacks
HTTP_TIMEOUT_S = 10
MAX_REPLY = 65536
CN_FILE = ".tunnel-watch-cn"  # the kept server name, in the stack's secrets folder
CN_FILE_MAX = 1024
CN_TIE_TAG = b"lodestar tunnel-watch kept-cn v1\0"

WGKEY = re.compile(r"[A-Za-z0-9+/]{43}=")
IPV4 = re.compile(r"(?:[0-9]{1,3}\.){3}[0-9]{1,3}")
APIKEY = re.compile(r"[A-Za-z0-9_-]{43}")
ARM = re.compile(r"[A-Z]")
CONTAINER = re.compile(r"gluetun(?:-[a-z])?")
LABEL = r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"
HOSTNAME = re.compile(rf"{LABEL}(?:\.{LABEL})*")
# Any text that looks like an address or a key never reaches an output (defence in depth;
# the same patterns as round1-coordinator.py's redact_log). A time of day is kept.
LEAK_KEY = re.compile(r"(?<![A-Za-z0-9+/])[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=(?![A-Za-z0-9+/=])")
LEAK_V4 = re.compile(r"(?<![0-9])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?![0-9])")
LEAK_V6 = re.compile(r"[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*(?:%[0-9A-Za-z_.-]+)?")
CLOCK = re.compile(r"[0-9]{1,2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?")

CONF = ("[Interface]\nAddress = {peer_ip}/32\nPrivateKey = {priv}\n\n[Peer]\nPublicKey = {server_key}\n"
        "AllowedIPs = 0.0.0.0/0\nEndpoint = {ip}:{port}\nPersistentKeepalive = 25\n")  # pia-wireguard.sh's


class Fail(Exception):
    """A refusal with a message that names no address, key or secret."""

    def __init__(self, msg, code=2, transient=False, local=False):
        super().__init__(msg)
        self.code, self.transient, self.local = code, transient, local


def iso(t):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t))


def valid_ipv4(s):
    if not (isinstance(s, str) and IPV4.fullmatch(s)):
        return False
    try:
        return ipaddress.IPv4Address(s).version == 4
    except ValueError:
        return False


# ------------------------------------------------------------------ files
def read_private(path, what, limit=4096):
    """A regular file, not a link, owned by root (when we run as root), with no access for
    group or others: checked on the open descriptor itself, then read. Refused with a
    message naming `what`, never the contents."""
    try:
        fd = os.open(Path(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError:
        raise Fail(f"{what}: not found, or a link") from None
    with os.fdopen(fd, "rb") as f:
        st = os.fstat(f.fileno())
        if not stat.S_ISREG(st.st_mode):
            raise Fail(f"{what}: must be a regular file")
        if st.st_mode & 0o077:
            raise Fail(f"{what}: must be readable by its owner only (mode 0600)")
        if os.geteuid() == 0 and st.st_uid != 0:
            raise Fail(f"{what}: must be owned by root")
        data = f.read(limit + 1)
    if len(data) > limit:
        raise Fail(f"{what}: too large")
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        raise Fail(f"{what}: not UTF-8") from None


def parse_conf(text):
    """The fields of a wg0.conf in pia-wireguard.sh's form, checked; never printed."""
    got = {}
    for line in text.splitlines():
        m = re.fullmatch(r"\s*(Address|PrivateKey|PublicKey|Endpoint)\s*=\s*(\S+)\s*", line)
        if m:
            if m[1] in got:
                raise Fail(f"wg0.conf: {m[1]} appears twice")
            got[m[1]] = m[2]
    if set(got) != {"Address", "PrivateKey", "PublicKey", "Endpoint"}:
        raise Fail("wg0.conf: needs Address, PrivateKey, PublicKey and Endpoint")
    addr, _, plen = got["Address"].partition("/")
    ip, _, port = got["Endpoint"].rpartition(":")
    if not (valid_ipv4(addr) and plen in ("", "32") and WGKEY.fullmatch(got["PrivateKey"])
            and WGKEY.fullmatch(got["PublicKey"]) and valid_ipv4(ip) and port.isdigit()
            and 1 <= int(port) <= 65535):
        raise Fail("wg0.conf: a field isn't in pia-wireguard.sh's form")
    return {"peer_ip": addr, "priv": got["PrivateKey"], "server_key": got["PublicKey"], "ip": ip,
            "port": int(port)}


def write_conf(path, conf):
    """wg0.conf replaced atomically, root-only. The running gluetun keeps the file it was
    started with (a bind mount holds the old inode); a recreated one reads this."""
    write_private(path, CONF.format(**conf))


def write_private(path, text):
    """`text` written to a new root-only file, synced, then renamed over `path` (a link at
    `path` is replaced, never followed)."""
    p = Path(path)
    tmp = p.with_name(f".{p.name}.{secrets.token_hex(6)}")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        if os.geteuid() == 0:
            os.chown(tmp, 0, 0, follow_symlinks=False)
        os.replace(tmp, p)
        dfd = os.open(p.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(dfd)  # the rename itself survives a power cut
        finally:
            os.close(dfd)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def read_apikey(path):
    text = read_private(path, "gluetun-auth.toml")
    m = re.search(r'^apikey = "([A-Za-z0-9_-]+)"$', text, re.M)
    if not (m and APIKEY.fullmatch(m[1])):
        raise Fail("gluetun-auth.toml: no apikey line in auth-file's form")
    return m[1]


# ------------------------------------------------------------------ the kept server name
def valid_cn(cn):
    return isinstance(cn, str) and len(cn) <= 253 and HOSTNAME.fullmatch(cn) is not None


def cn_tie(apikey, ip, cn):
    """What ties a kept name to its server: an HMAC of the endpoint address and the name,
    keyed with the stack's control-server key. No address is kept in clear, and without the
    key the file can't be matched against PIA's public list of addresses."""
    return hmac.new(apikey.encode(), CN_TIE_TAG + ip.encode() + b"\0" + cn.encode(), hashlib.sha256).hexdigest()


def read_kept_cn(path, apikey, ip):
    """(name, None) when the kept file holds a name for the server at `ip`; (None, reason)
    otherwise, the reason a word (None when there's no file). Never raises on its contents."""
    if not os.path.lexists(path):
        return None, None
    try:
        text = read_private(path, "kept server name", limit=CN_FILE_MAX)
    except Fail as e:
        msg = str(e)
        return None, "mode" if "0600" in msg else "size" if "too large" in msg else "file"
    except OSError:  # a read error (EIO): looked up again, never a crash
        return None, "file"
    data = loads(text)
    if not (isinstance(data, dict) and set(data) == {"v", "cn", "tie"} and type(data["v"]) is int
            and data["v"] == 1 and valid_cn(data["cn"]) and isinstance(data["tie"], str)
            and re.fullmatch(r"[0-9a-f]{64}", data["tie"])):
        return None, "form"
    if not hmac.compare_digest(data["tie"], cn_tie(apikey, ip, data["cn"])):
        return None, "tie"  # another server's name (a new wg0.conf), or an edited file
    return data["cn"], None


def write_kept_cn(path, apikey, ip, cn):
    write_private(path, json.dumps({"v": 1, "cn": cn, "tie": cn_tie(apikey, ip, cn)}, sort_keys=True) + "\n")


def auth_toml(key):
    """gluetun's control-server auth file (v3.41.3, internal/server/middlewares/auth): one
    role, allowed to PUT the VPN settings and nothing else. With it present, gluetun drops
    its unauthenticated default role, and GET /v1/vpn/settings (which shows the private key)
    is open to nobody."""
    return ("# gluetun's control-server roles, written by tunnel-watch.py auth-file (X-cr-round1-tunnel).\n"
            "# Root-only: the key lets its holder change this arm's WireGuard peer.\n"
            "[[roles]]\n"
            'name = "lodestar-tunnel-watch"\n'
            'auth = "apikey"\n'
            f'apikey = "{key}"\n'
            'routes = ["PUT /v1/vpn/settings"]\n')


# ------------------------------------------------------------------ the events file
class Events:
    """One JSON line per record, appended and synced. Every value is checked: anything that
    looks like an address or a key is replaced and the record marked."""

    def __init__(self, path, arm, out=None):
        self.path, self.arm, self.out = (Path(path) if path else None), arm, out
        if self.path:
            if self.path.is_symlink():
                raise Fail("events file: must not be a link")
            if not self.path.parent.is_dir():
                raise Fail("events file: its folder doesn't exist")

    def check(self):
        """The events file can be opened for appending: checked before anything else, so a bad
        path fails at launch and costs no token."""
        if not self.path:
            return
        try:
            fd = os.open(self.path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
            try:
                st = os.fstat(fd)
                if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                    raise OSError("not a regular file with one link")
            finally:
                os.close(fd)
        except OSError as e:
            raise Fail(f"events file: can't be written ({type(e).__name__})") from None

    @staticmethod
    def scrub(v):
        if isinstance(v, str):
            v = LEAK_KEY.sub("[redacted]", v)
            v = LEAK_V6.sub(lambda m: m[0] if CLOCK.fullmatch(m[0]) else "[redacted]", v)
            return LEAK_V4.sub("[redacted]", v)
        if isinstance(v, list):
            return [Events.scrub(x) for x in v]
        if isinstance(v, dict):
            return {k: Events.scrub(x) for k, x in v.items()}
        return v

    def write(self, now, kind, strict=False, **fields):
        rec = {"utc": iso(now), "arm": self.arm, "kind": kind, **fields}
        clean = self.scrub(rec)
        if clean != rec:
            clean["redacted"] = True
        line = json.dumps(clean, sort_keys=True, separators=(",", ":")) + "\n"
        if self.path:
            try:  # a record that can't be written never stops a restore: say so on stderr
                fd = os.open(self.path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
                try:
                    st = os.fstat(fd)
                    if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1:
                        raise OSError("events file: not a regular file with one link")
                    os.write(fd, line.encode("utf-8"))
                    os.fsync(fd)
                finally:
                    os.close(fd)
            except OSError as e:
                if strict:  # the first record: a bad path fails at launch, not silently all day
                    raise Fail(f"events file: can't be written ({type(e).__name__})") from None
                print(f"tunnel-watch: events file not written ({type(e).__name__}): {kind}", file=sys.stderr)
        if self.out:
            try:  # best effort: a closed terminal never stops the record
                self.out.write(line)
                self.out.flush()
            except (OSError, ValueError):
                self.out = None
        return clean


# ------------------------------------------------------------------ the host
def base_env():
    return {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}


class Host:
    """Everything that touches the system, so the tests can stand in for it."""

    def run(self, argv, data=None, timeout=10):
        r = self.run_full(argv, data, timeout)
        return r[1] if r is not None and r[0] == 0 else None

    def run_full(self, argv, data=None, timeout=10, keep_stderr=False):
        """(exit code, stdout, stderr) or None if it couldn't run or timed out. stderr is
        kept only when asked (docker's "No such object"), never printed."""
        try:
            done = subprocess.run(argv, input=data, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE if keep_stderr else subprocess.DEVNULL,
                                  timeout=timeout, check=False, env={**base_env(), **self.env_extra()})
        except (OSError, subprocess.SubprocessError):
            return None
        return (done.returncode, done.stdout.decode("utf-8", "replace"),
                (done.stderr or b"").decode("utf-8", "replace"))

    def env_extra(self):
        return {}

    def has(self, tool):
        return any(os.access(Path(d) / tool, os.X_OK) for d in base_env()["PATH"].split(":"))

    def container(self, name):
        """(pid, paused) of a running container; None when Docker says it isn't running or
        doesn't exist; "error" when Docker didn't answer (a daemon hiccup or a timeout)."""
        r = self.run_full(["docker", "inspect", "--format", "{{.State.Running}} {{.State.Paused}} {{.State.Pid}}",
                           name], keep_stderr=True)
        if r is None:
            return "error"
        rc, out, err = r
        if rc != 0:
            return None if re.search(r"No such (object|container)", err) else "error"
        m = re.fullmatch(r"(true|false) (true|false) ([0-9]+)\s*", out)
        if not m:
            return "error"
        if m[1] != "true" or int(m[3]) <= 0:
            return None
        return int(m[3]), m[2] == "true"

    def ns(self, pid, argv, data=None, timeout=10):
        return self.run(["nsenter", f"--net=/proc/{int(pid)}/ns/net", *argv], data=data, timeout=timeout)

    def link(self, pid):
        """(ifindex, kind) of wg0 in the namespace, or None while it doesn't exist."""
        out = self.ns(pid, ["ip", "-d", "-o", "link", "show", "dev", INTERFACE])
        m = re.match(rf"([0-9]+): {INTERFACE}[:@]", out or "")
        if not m:
            return None
        return int(m[1]), ("wireguard" if re.search(r"\bwireguard\b", out) else "other")

    def wg_show(self, pid, what):
        """`wg show wg0 latest-handshakes` or `transfer`: neither prints a private key."""
        return self.ns(pid, ["wg", "show", INTERFACE, what])

    def genkey(self):
        return (self.run(["wg", "genkey"]) or "").strip()

    def pubkey(self, priv):
        return (self.run(["wg", "pubkey"], data=(priv + "\n").encode()) or "").strip()

    def control_put(self, pid, apikey, body):
        """PUT /v1/vpn/settings on gluetun's control server, over the arm namespace's
        loopback: this file again, as a child inside the namespace. The key and body go on
        stdin, never argv. Returns (status, outcome) or None."""
        payload = json.dumps({"key": apikey, "body": body, "port": CONTROL_PORT}).encode()
        out = self.ns(pid, [sys.executable, "-I", str(Path(__file__).resolve()), "_control-put"], data=payload,
                      timeout=HTTP_TIMEOUT_S + 15)
        try:
            r = json.loads(out or "")
            return int(r["status"]), str(r["outcome"])
        except (ValueError, KeyError, TypeError):
            return None

    def now(self):
        return time.time()

    def mono(self):
        return time.monotonic()

    def sleep(self, s):
        time.sleep(max(0.0, s))


def control_put_child():
    """The child side of Host.control_put, run inside the arm's namespace. Prints only the
    status and, for a 200, gluetun's short outcome ("settings left unchanged", "running"),
    kept to lowercase words. An error body can echo the settings, so it's never read out."""
    req = json.loads(sys.stdin.read(65536))
    conn = http.client.HTTPConnection("127.0.0.1", int(req["port"]), timeout=HTTP_TIMEOUT_S)
    try:
        conn.request("PUT", "/v1/vpn/settings", body=json.dumps(req["body"]).encode(),
                     headers={"X-API-Key": req["key"], "Content-Type": "application/json"})
        r = conn.getresponse()
        body = r.read(4096).decode("utf-8", "replace")
        status = r.status
    except (OSError, http.client.HTTPException):
        status, body = 0, ""
    finally:
        conn.close()
    outcome = re.sub(r"[^a-z ]", "", body.strip().lower())[:40] if status == 200 else ""
    sys.stdout.write(json.dumps({"status": status, "outcome": outcome}))
    return 0


# ------------------------------------------------------------------ PIA
class Reply:
    """PIA's addKey answer, reduced to what the watcher may keep."""

    def __init__(self, ok, http=0, pia_status="", auth_refused=False, fields=None, code=""):
        self.ok, self.http, self.pia_status, self.auth_refused = ok, http, pia_status, auth_refused
        self.fields, self.code = fields or {}, code


class PIA:
    """PIA's manual-connections API (github.com/pia-foss/manual-connections), as
    pia-wireguard.sh calls it. Errors become fixed codes: no exception text, URL or reply
    reaches a caller's output."""

    def __init__(self, ca=PIA_CA, token_url=TOKEN_URL, serverlist_url=SERVERLIST_URL, addkey_port=ADDKEY_PORT,
                 web_cafile=None):
        self.ca, self.token_url, self.serverlist_url = str(ca), token_url, serverlist_url
        self.addkey_port, self.web_cafile = addkey_port, web_cafile

    def _web(self, url, data=None, headers=None):
        ctx = ssl.create_default_context(cafile=self.web_cafile)
        u = urllib.parse.urlsplit(url)
        conn = http.client.HTTPSConnection(u.hostname, u.port or 443, context=ctx, timeout=HTTP_TIMEOUT_S)
        try:
            conn.request("POST" if data is not None else "GET", u.path + (f"?{u.query}" if u.query else ""),
                         body=data, headers=headers or {})
            r = conn.getresponse()
            return r.status, r.read(4 * 1024 * 1024)
        finally:
            conn.close()

    def token(self, username, password):
        """A token for the login (multipart form, as curl --form sends it), or None."""
        b = "----tunnelwatch" + secrets.token_hex(12)
        parts = b"".join(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n'.encode() + v.encode() + b"\r\n"
                         for k, v in (("username", username), ("password", password)))
        try:
            status, body = self._web(self.token_url, parts + f"--{b}--\r\n".encode(),
                                     {"Content-Type": f"multipart/form-data; boundary={b}"})
        except (OSError, http.client.HTTPException):
            return None
        data = loads(body) if status == 200 else None
        tok = data.get("token") if isinstance(data, dict) else None
        return tok if valid_token(tok) else None

    def server_name(self, ip):
        """The certificate name of the WireGuard server listed at `ip`, or None."""
        try:
            status, body = self._web(self.serverlist_url)
        except (OSError, http.client.HTTPException):
            return None
        return parse_server_list(body, ip) if status == 200 else None

    def addkey(self, ip, cn, token, pubkey):
        """GET https://<cn>:1337/addKey at `ip`, the certificate checked against PIA's CA
        and `cn` (a subjectAltName DNS entry, or the subject's CN when there's none, as curl
        checks it)."""
        ctx = pinned_context(self.ca)
        query = urllib.parse.urlencode({"pt": token, "pubkey": pubkey})
        sock = None
        try:
            raw = socket.create_connection((ip, self.addkey_port), timeout=HTTP_TIMEOUT_S)
            sock = ctx.wrap_socket(raw, server_hostname=cn)
            if not cert_names_match(sock.getpeercert(), cn):
                return Reply(False, code="certificate_name")
            conn = http.client.HTTPConnection(cn, self.addkey_port, timeout=HTTP_TIMEOUT_S)
            conn.sock = sock
            conn.request("GET", f"/addKey?{query}")
            r = conn.getresponse()
            status, body = r.status, r.read(MAX_REPLY + 1)
        except ssl.SSLCertVerificationError:
            return Reply(False, code="certificate")
        except (OSError, http.client.HTTPException):
            return Reply(False, code="no_reply")
        finally:
            if sock is not None:
                sock.close()
        return parse_addkey(status, body)


def loads(body):
    """JSON from an untrusted reply, or None: never an exception (deep nesting included)."""
    try:
        return json.loads(body)
    except (ValueError, RecursionError, TypeError):
        return None


def valid_token(tok):
    return isinstance(tok, str) and re.fullmatch(r"[A-Za-z0-9._~+/=-]{8,1024}", tok) is not None


def parse_server_list(body, ip):
    """The one certificate name PIA's server list (its first line) gives the WireGuard
    server at `ip`, lowercased and a valid hostname, or None."""
    data = loads(body.split(b"\n", 1)[0])
    regions = data.get("regions") if isinstance(data, dict) else None
    names = set()
    for region in regions if isinstance(regions, list) else []:
        servers = region.get("servers") if isinstance(region, dict) else None
        wg = servers.get("wg") if isinstance(servers, dict) else None
        for s in wg if isinstance(wg, list) else []:
            if isinstance(s, dict) and s.get("ip") == ip and isinstance(s.get("cn"), str):
                names.add(s["cn"].lower())
    names = {n for n in names if len(n) <= 253 and HOSTNAME.fullmatch(n)}
    return names.pop() if len(names) == 1 else None


def parse_addkey(status, body):
    """addKey's answer, reduced to a Reply: success needs a 2xx status, "status": "OK" and
    every field in form. Nothing from the reply is kept but those fields and PIA's one-word
    status."""
    if len(body) > MAX_REPLY:
        return Reply(False, http=status, code="reply_too_large")
    data = loads(body)
    if not isinstance(data, dict):
        return Reply(False, http=status, code="reply_not_json")
    word = re.sub(r"[^A-Za-z_]", "", str(data.get("status", "")))[:16]
    msg = str(data.get("message", "")).lower()
    if not (200 <= status < 300 and data.get("status") == "OK"):
        return Reply(False, http=status, pia_status=word, auth_refused="login" in msg or status in (401, 403),
                     code="refused")
    peer_ip = str(data.get("peer_ip", "")).removesuffix("/32")
    port = data.get("server_port")
    vip = data.get("server_vip")
    fields = {"server_key": data.get("server_key"), "port": port, "peer_ip": peer_ip,
              "server_ip": data.get("server_ip"), "gateway": vip if valid_ipv4(vip) else None}
    if not (isinstance(fields["server_key"], str) and WGKEY.fullmatch(fields["server_key"])
            and isinstance(port, int) and not isinstance(port, bool) and 1 <= port <= 65535
            and valid_ipv4(peer_ip)):
        return Reply(False, http=status, pia_status=word, code="reply_fields")
    return Reply(True, http=status, pia_status=word, fields=fields)


def pinned_context(cafile):
    """TLS for addKey: PIA's CA only, the chain verified, the name checked by
    cert_names_match. Two differences from Python's default, both what curl (and so
    pia-wireguard.sh) does: the name check falls back to the subject's CN, and
    VERIFY_X509_STRICT (on by default from Python 3.13) is off, because PIA's own CA
    has no keyUsage extension and strict mode refuses every chain it signs."""
    ctx = ssl.create_default_context(cafile=cafile)
    ctx.check_hostname = False
    ctx.verify_flags &= ~getattr(ssl, "VERIFY_X509_STRICT", 0)
    ctx.verify_mode = ssl.CERT_REQUIRED
    return ctx


def cert_names_match(cert, cn):
    if not cert:
        return False
    sans = [v.lower() for k, v in cert.get("subjectAltName", ()) if k == "DNS"]
    if sans:
        return cn in sans
    cns = [v.lower() for rdn in cert.get("subject", ()) for k, v in rdn if k == "commonName"]
    return cn in cns


# ------------------------------------------------------------------ the watcher
class Watcher:
    def __init__(self, arm, container, stack, host, pia, events, login=None, token_file=None):
        self.arm, self.container, self.host, self.pia, self.events = arm, container, host, pia, events
        self.conf_path = Path(stack) / "secrets" / "wg0.conf"
        self.auth_path = Path(stack) / "secrets" / "gluetun-auth.toml"
        self.kept_path = Path(stack) / "secrets" / CN_FILE
        self.login, self.token_file = login, token_file
        self.token, self.token_at = None, None
        self.cn = None
        self.cn_source = None  # "kept" or "list"; "dropped" once a kept name failed addKey's name check
        self.cn_info = {}  # the start record's fields: where the name came from, fetches, seconds
        self.pid = None
        self.stop = False
        # what wg0 last showed
        self.cur_if, self.cur_rx, self.cur_tx = None, 0, 0
        self.last_hs = None  # newest handshake seen, unix time
        self.last_rx = None  # last read at which something was received (monotonic)
        self.read_ok = False  # whether the latest read of wg0 succeeded
        self.last_read = None  # monotonic time of the latest successful read
        self.unreadable_noted = False
        self.unread_from = None  # monotonic time of the last good read before an unreadable span
        self.unread_hs = None  # the newest handshake known when the span began
        self.back_m = None  # monotonic time wait_back saw traffic come back
        self.tx_since_rx = False
        self.started = None
        self.live = None  # the peer gluetun holds, as far as the watcher knows (a conf dict)
        self.live_unsure = False  # a PUT whose outcome is unknown: the next attempt sends it again
        self.sent = []  # peers sent by PUTs that got no answer, oldest first
        self.gateway = None  # PIA's server_vip in the last answer this run
        self.missing_since = None
        self.ended = False
        self.exit_code = 0
        self.blind = False  # wg0 went unseen (unreadable or paused) since the newest handshake
        self.gap_bound = False  # the current restore's gap is only a bound (wg0 went unseen first)
        self.hour = None
        self.reset_hour()

    # -- preflight
    def preflight(self):
        h = self.host
        for tool in ("wg", "nsenter", "docker", "ip"):
            if not h.has(tool):
                hint = " (install wireguard-tools)" if tool == "wg" else ""
                raise Fail(f"`{tool}` isn't installed on this host{hint}", 3)
        c = h.container(self.container)
        if c == "error":
            raise Fail("Docker didn't answer", 3, transient=True, local=True)
        if c is None:
            raise Fail(f"{self.container} isn't running", 4)
        self.pid = c[0]
        link = h.link(self.pid)
        if link is None:
            raise Fail(f"{self.container} has no {INTERFACE} right now: start the watcher once its tunnel is up", 3,
                       transient=True, local=True)
        if link[1] != "wireguard":
            raise Fail(f"{self.container}'s {INTERFACE} isn't kernel WireGuard: the watcher reads it through the "
                       "kernel and can't watch a userspace tunnel (load the wireguard module on the host)", 3)
        if self.read_wg(self.pid) is None:
            raise Fail(f"{INTERFACE}'s handshakes can't be read inside {self.container}'s namespace", 3, transient=True,
                       local=True)
        conf = parse_conf(read_private(self.conf_path, "wg0.conf"))
        self.cn = self.find_cn(conf["ip"], read_apikey(self.auth_path))
        r = self.put({})  # an empty change: proves the key works, changes nothing
        if r is None or r[0] == 0:
            raise Fail("gluetun's control server didn't answer", 3, transient=True, local=True)
        if r[0] != 200:
            raise Fail("gluetun's control server refused the watcher's key: was this gluetun created with "
                       "LODESTAR_GLUETUN_AUTH set to the stack's secrets/gluetun-auth.toml?", 3)
        if self.get_token(refresh=True) is None:
            raise Fail("no PIA token from the login source", 3, transient=True)
        self.live = conf
        return conf

    def find_cn(self, ip, apikey):
        """The server's certificate name: the kept one when it's tied to this endpoint,
        otherwise PIA's list (several fetches), kept for next time. A kept name gets no
        more trust than a listed one: addKey still pins PIA's CA and the name, so a wrong
        name can only make a registration fail."""
        kept, ignored = read_kept_cn(self.kept_path, apikey, ip)
        if kept is not None:
            self.cn_source = "kept"
            if self.cn_info.get("cn_source") != "list":  # a lookup earlier in this start stays recorded
                self.cn_info = {"cn_source": "kept", "cn_fetches": 0, "cn_lookup_s": 0.0, "cn_kept_ignored": None}
            return kept
        cn, fetches, took = self.lookup_cn(ip)
        if cn is None:
            raise Fail("this arm's server isn't in PIA's server list (or the list couldn't be read): "
                       "its key can't be re-registered", 3, transient=True)
        try:
            write_kept_cn(self.kept_path, apikey, ip, cn)
        except OSError as e:  # next start looks it up again: no reason to stop
            print(f"tunnel-watch: the server name couldn't be kept ({type(e).__name__})", file=sys.stderr)
        self.cn_source = "list"
        self.cn_info = {"cn_source": "list", "cn_fetches": fetches, "cn_lookup_s": round(took, 1),
                        "cn_kept_ignored": ignored}
        return cn

    def lookup_cn(self, ip):
        """(name, fetches, seconds): PIA's list fetched until one lists `ip`, at most
        CN_LOOKUP_TRIES times, CN_LOOKUP_GAP_S apart, none started past CN_LOOKUP_BOUND_S.
        The name is None when none did, or on a stop."""
        h = self.host
        start, n = h.mono(), 0
        while not self.stop:
            n += 1
            cn = self.pia.server_name(ip)
            if cn is not None:
                return cn, n, h.mono() - start
            if n >= CN_LOOKUP_TRIES or h.mono() + CN_LOOKUP_GAP_S > start + CN_LOOKUP_BOUND_S:
                break
            end = h.mono() + CN_LOOKUP_GAP_S
            while not self.stop and h.mono() < end:
                h.sleep(min(POLL_S, end - h.mono()))
        return None, n, h.mono() - start

    def drop_kept_cn(self):
        """A name (kept or just listed and kept) that failed addKey's certificate check: the
        file is removed, so the next start looks the name up again. This run keeps failing
        closed on it. A file that holds another name by now (a later `check` wrote it) stays."""
        if self.cn_source == "dropped":
            return
        self.cn_source = "dropped"
        try:
            data = loads(read_private(self.kept_path, "kept server name", limit=CN_FILE_MAX))
            if isinstance(data, dict) and data.get("cn") == self.cn:
                os.unlink(self.kept_path)
        except (Fail, OSError):
            pass  # unreadable: the next start ignores it and looks the name up anyway

    def presence(self, now):
        """"ok", "paused", "replaced", "gone", "unknown" or "lost". Docker saying the container
        isn't running is "gone". Docker not answering is "unknown": wg0 is still read, but
        nothing is restored on what can't be confirmed. After GONE_AFTER_S of that it's
        "lost", and the watch ends with exit 5 so its restart loop starts it again."""
        c = self.host.container(self.container)
        if c == "error":
            m = self.host.mono()
            if self.missing_since is None:
                self.missing_since = m
            return "lost" if m - self.missing_since >= GONE_AFTER_S else "unknown"
        self.missing_since = None
        if c is None:
            return "gone"
        if c[0] != self.pid:
            return "replaced"
        return "paused" if c[1] else "ok"

    # -- reading wg0
    def read_wg(self, pid):
        """(ifindex, newest handshake, rx, tx) or None while wg0 is being rebuilt."""
        h = self.host
        a = h.link(pid)
        hs = h.wg_show(pid, "latest-handshakes")
        tr = h.wg_show(pid, "transfer")
        b = h.link(pid)
        if a is None or b is None or a != b or a[1] != "wireguard" or hs is None or tr is None:
            return None
        try:
            hts = max((int(line.split("\t")[1]) for line in hs.splitlines() if line.strip()), default=0)
            rows = [line.split("\t") for line in tr.splitlines() if line.strip()]
            rx, tx = sum(int(r[1]) for r in rows), sum(int(r[2]) for r in rows)
        except (IndexError, ValueError):
            return None
        return a[0], hts, rx, tx

    def observe(self, now, pid):
        """Update what's known from one read. Returns True if this read showed traffic
        coming back."""
        r = self.read_wg(pid)
        m = self.host.mono()
        self.hour["reads"] += 1
        self.read_ok = r is not None
        if r is None:
            self.hour["unread"] += 1
            self.blind = True
            return False
        self.last_read = m
        ifindex, hts, rx, tx = r
        if hts > 0 and (self.last_hs is None or hts > self.last_hs):
            if self.last_hs is not None:
                # `latest-handshakes` shows only the newest handshake. Watched without a break,
                # the step from the last is a gap observed; across a span wg0 went unseen, rekeys
                # may hide inside it, so it's only an upper bound, kept apart.
                field = "max_unseen_gap_s" if self.blind else "max_handshake_age_s"
                self.hour[field] = max(self.hour[field], round(hts - self.last_hs))
            self.last_hs, self.blind = hts, False
        if ifindex != self.cur_if:  # gluetun rebuilt wg0: its counters start again
            got_rx, got_tx = rx > 0, tx > 0
        else:
            got_rx, got_tx = rx > self.cur_rx, tx > self.cur_tx
        self.cur_if, self.cur_rx, self.cur_tx = ifindex, rx, tx
        if got_rx:
            self.last_rx, self.tx_since_rx = m, False
        elif got_tx:
            self.tx_since_rx = True
        age = now - (self.last_hs if self.last_hs is not None else self.started)
        self.hour["max_handshake_age_s"] = max(self.hour["max_handshake_age_s"], round(age))
        self.hour["max_rx_stall_s"] = max(self.hour["max_rx_stall_s"], round(m - self.last_rx))
        return got_rx

    def trigger(self, now):
        """Traffic received proves the peer still holds the key, so neither trigger fires
        while it arrives: a late rekey alone is no loss."""
        stalled = self.host.mono() - self.last_rx
        if stalled < RX_STALL_S:
            return None
        if self.tx_since_rx:
            return "rx_stall"
        if now - (self.last_hs if self.last_hs is not None else self.started) >= HANDSHAKE_BACKSTOP_S:
            return "handshake_age"  # nothing sent either: the backstop
        return None

    # -- the hourly summary
    def reset_hour(self, start=None):
        self.hour = {"from": start, "reads": 0, "unread": 0, "paused": 0, "events": 0, "max_handshake_age_s": 0,
                     "max_unseen_gap_s": 0, "max_rx_stall_s": 0}

    def roll_hour(self, now, final=False):
        start = math.floor(now / 3600) * 3600
        if self.hour["from"] is None:
            self.hour["from"] = start
        if final or start != self.hour["from"]:
            h = self.hour
            self.events.write(now, "hour", hour_utc=iso(h["from"]), partial=final, reads=h["reads"],
                              unread=h["unread"], paused=h["paused"], events=h["events"],
                              max_handshake_age_s=h["max_handshake_age_s"], max_unseen_gap_s=h["max_unseen_gap_s"],
                              max_rx_stall_s=h["max_rx_stall_s"])
            self.reset_hour(start)

    # -- PIA and gluetun
    def get_token(self, refresh=False):
        now = self.host.now()
        if not refresh and self.token and now - self.token_at < TOKEN_MAX_AGE_S:
            return self.token
        tok = None
        if self.login:
            tok = self.login_token()
        elif self.token_file:
            try:
                tok = read_private(self.token_file, "token file").strip()
            except Fail:
                tok = None
            tok = tok if valid_token(tok) else None
        if tok:
            self.token, self.token_at = tok, now
        return tok

    def login_token(self):
        """A token from the login file, read now and dropped after the call."""
        try:
            login = json.loads(read_private(self.login, "login file"))
        except (Fail, ValueError):
            return None
        if not isinstance(login, dict):
            return None
        user, pw = login.get("username"), login.get("password")
        if isinstance(user, str) and user and isinstance(pw, str) and pw:
            return self.pia.token(user, pw)
        return None

    def put(self, body):
        return self.host.control_put(self.pid, read_apikey(self.auth_path), body)

    def register(self, conf, priv, pub):
        """addKey for `pub`, refreshing the token once on an auth refusal."""
        tok = self.get_token()
        if tok is None:
            return Reply(False, code="token_failed")
        r = self.pia.addkey(conf["ip"], self.cn, tok, pub)
        if not r.ok and r.auth_refused:
            tok = self.get_token(refresh=True)
            if tok is None:
                return Reply(False, code="token_failed")
            r = self.pia.addkey(conf["ip"], self.cn, tok, pub)
        if not r.ok and r.code == "certificate_name":
            self.drop_kept_cn()
        return r

    @staticmethod
    def settings_body(peer):
        """gluetun's PUT /v1/vpn/settings body (v3.41.3 settings.VPN): only the fields that
        change. The endpoint address is always the arm's own."""
        return {"wireguard": {"private_key": peer["priv"], "addresses": [f"{peer['peer_ip']}/32"]},
                "provider": {"server_selection": {"wireguard": {
                    "endpoint_ip": peer["ip"], "endpoint_port": peer["port"], "public_key": peer["server_key"]}}}}

    def sync_conf(self):
        """wg0.conf made to match the live peer (the `after` leak test recreates gluetun from
        it). Returns whether it matches now."""
        try:
            if parse_conf(read_private(self.conf_path, "wg0.conf")) == self.live:
                return True
        except Fail:
            pass
        try:
            write_conf(self.conf_path, self.live)
            return True
        except OSError:
            return False

    def apply(self, new, details):
        """PUT `new` to gluetun. A refusal leaves the live peer as it was; no answer (a
        timeout) may have applied it, so the next attempt sends again."""
        res = self.put(self.settings_body(new))
        details["put_http"] = res[0] if res else 0
        if res is None or res[0] != 200:
            if res is None or res[0] == 0:  # no answer: gluetun may hold `new` now
                self.live_unsure = True
                self.sent.append(new)
            return False  # a refusal changes nothing; an earlier unanswered PUT stays possible
        self.live, self.live_unsure, self.sent = new, False, []
        details["conf_written"] = self.sync_conf()
        return True

    def settle_live(self):
        """After traffic came back with a PUT's outcome unknown: which peer gluetun holds,
        by the interface's public key (`wg show wg0 public-key` prints no private key)."""
        if not self.live_unsure:
            return
        shown = (self.host.wg_show(self.pid, "public-key") or "").strip()
        for cand in [*reversed(self.sent), self.live]:
            if WGKEY.fullmatch(shown) and self.host.pubkey(cand["priv"]) == shown:
                self.live, self.live_unsure, self.sent = cand, False, []
                return
        if self.sent and not WGKEY.fullmatch(shown):
            # Unreadable: the old peer was dead and traffic is back, so gluetun took the last one
            # sent (it applies, then answers).
            self.live, self.live_unsure, self.sent = self.sent[-1], False, []

    def attempt(self, new_key):
        """One restore attempt. Returns (outcome, details, action time)."""
        base = dict(self.live)
        priv = self.host.genkey() if new_key else base["priv"]
        pub = self.host.pubkey(priv) if WGKEY.fullmatch(priv or "") else ""
        if not WGKEY.fullmatch(pub):
            return "key_failed", {"key": "new" if new_key else "current"}, self.host.now()
        r = self.register(base, priv, pub)
        details = {"key": "new" if new_key else "current", "http": r.http, "pia_status": r.pia_status}
        if not r.ok:
            return ("token_failed" if r.code == "token_failed" else "addkey_" + r.code), details, self.host.now()
        f = r.fields
        if f["server_ip"] is not None and f["server_ip"] != base["ip"]:
            return "server_moved", details, self.host.now()  # never applied: the exit must stay
        if f.get("gateway") is not None:
            details["gateway_changed"] = self.gateway is not None and f["gateway"] != self.gateway
            self.gateway = f["gateway"]
        new = {"peer_ip": f["peer_ip"], "priv": priv, "server_key": f["server_key"], "ip": base["ip"],
               "port": f["port"]}
        changed = [k for k in ("priv", "peer_ip", "server_key", "port") if new[k] != base[k]]
        details["changed"] = ["key" if k == "priv" else k for k in changed]
        details["applied"] = bool(changed) or self.live_unsure
        if details["applied"] and not self.apply(new, details):
            return "put_failed", details, self.host.now()
        return "registered", details, self.host.now()

    def wait_back(self, since, until, need_handshake):
        """Read wg0 every POLL_S until traffic comes back after `since` (wall time, to compare
        with the kernel's handshake times; with a handshake made at or after it, when
        `need_handshake`), or the monotonic `until` passes, or the container isn't plainly
        running, or a stop. Returns the wall time it came back, or None."""
        h = self.host
        while not self.stop:
            now = h.now()
            self.roll_hour(now)
            if self.presence(now) in ("gone", "replaced", "paused", "lost"):
                return None
            if (self.observe(now, self.pid) and now >= since
                    and (not need_handshake or (self.last_hs or 0) >= math.floor(since))):
                self.back_m = self.host.mono()
                return now
            left = until - h.mono()
            if left <= 0:
                return None
            h.sleep(min(POLL_S, left))
        return None

    def so_far(self, rx_before, at=None):
        """The outage so far (monotonic): from the last read that saw traffic come back."""
        outage = (self.host.mono() if at is None else at) - rx_before
        return {"outage_s": round(outage, 1), "probes_at_risk": math.ceil(outage / PROBE_SLOT_S)}

    def restore(self, trigger, force_new_key=False):
        """Restore the peer: attempts until traffic is back, the container goes or is paused,
        wg0 can't be read, or a stop. One event per attempt and one for the outcome. Returns
        True if restored."""
        h = self.host
        t0, t0_m = h.now(), h.mono()
        hs_before, rx_before = self.last_hs, self.last_rx
        self.gap_bound = self.blind  # wg0 went unseen since hs_before: the gap will be only a bound
        self.hour["events"] += 1
        self.events.write(t0, "drill" if trigger == "drill" else "lost", trigger=trigger,
                          last_handshake_age_s=None if hs_before is None else round(t0 - hs_before),
                          rx_stall_s=round(t0_m - rx_before))
        new_key, n, new_keys, slow = force_new_key, 0, 0, 0
        failed_noted = cap_noted = skipped_wait = False
        while not self.stop:
            where = self.presence(h.now())
            if where == "unknown":  # `docker inspect` failing: nothing is sent on an unconfirmed PID
                h.sleep(POLL_S)
                continue
            if where != "ok":
                self.events.write(h.now(), "gave_up", reason=f"container_{where}", attempts=n,
                                  **self.so_far(rx_before))
                return False
            n += 1
            if new_key and new_keys >= MAX_NEW_KEYS:
                new_key = False  # PIA takes keys but traffic doesn't return: stop making new ones
                if not cap_noted:
                    cap_noted = True
                    self.events.write(h.now(), "new_key_cap", new_keys=new_keys)
            try:
                outcome, details, acted = self.attempt(new_key)
            except (Fail, OSError) as e:
                outcome, details, acted = "error", {"error": type(e).__name__}, h.now()
            acted_m = h.mono()
            if new_key and outcome in ("registered", "put_failed"):
                new_keys += 1
            self.events.write(acted, "attempt", n=n, outcome=outcome, **details)
            delay = RETRY_S if not failed_noted else min(BACKOFF_MAX_S, RETRY_S * 2 ** slow)
            slow += failed_noted
            back = None
            if outcome == "registered":
                # A changed peer must show a new handshake; an unchanged one may simply resume.
                back = self.wait_back(acted, acted_m + HANDSHAKE_WAIT_S, need_handshake=details["applied"])
                if back is None and not self.stop:
                    self.events.write(h.now(), "attempt", n=n, outcome="not_back_after_register")
            # PIA refusing the current key goes straight to a fresh one, once per outage. Every
            # other way, the next attempt waits `delay`, reading wg0 meanwhile: a lost peer may
            # come back by itself (with a new handshake). A drill starts on a working tunnel, so
            # only its own attempt counts there.
            skip = outcome == "addkey_refused" and not new_key and not skipped_wait
            skipped_wait = skipped_wait or skip
            if back is None and not skip:
                back = self.wait_back(math.inf if trigger == "drill" else t0, acted_m + delay, need_handshake=True)
            if back is not None:
                self.settle_live()
                self.restored(back, t0, t0_m, trigger, n, hs_before, rx_before)
                if not self.sync_conf():
                    self.events.write(back, "conf_not_written")
                return True
            now = h.now()
            where = self.presence(now)
            if where in ("gone", "replaced", "paused", "lost"):
                self.events.write(now, "gave_up", reason=f"container_{where}", attempts=n, **self.so_far(rx_before))
                return False
            if not skip and (self.last_read is None or self.last_read < acted_m):
                # No read of wg0 since the attempt: whether traffic came back is unknown. No new
                # keys and no class-1 record on no data; the loop reports it as `unreadable`.
                self.events.write(now, "gave_up", reason="unreadable", attempts=n, **self.so_far(rx_before))
                return False
            new_key = True  # the current key was refused, or didn't bring traffic back
            down = (now - hs_before) if hs_before is not None else (h.mono() - rx_before)
            if not failed_noted and down > CLAUSE1_S:
                failed_noted = True
                self.events.write(now, "restore_failed", attempts=n,
                                  handshake_age_s=None if hs_before is None else round(now - hs_before),
                                  **self.so_far(rx_before))
            if trigger == "drill" and n >= 3:
                self.events.write(now, "gave_up", reason="drill_attempts", attempts=n, **self.so_far(rx_before))
                return False
        if self.stop:
            self.events.write(h.now(), "gave_up", reason="stopped", attempts=n, **self.so_far(rx_before))
        return False

    def restored(self, back, t0, t0_m, trigger, n, hs_before, rx_before):
        """The outcome line. `outage_s` runs from the last read that saw traffic come back to
        the first that saw it again (monotonic): the probe rule's measure (CR-SPEC-R1 §7), and
        R2's (runner). The handshake gap is class 1's measure (R1: last good handshake to the
        next), and is null when the peer resumed without a new one (it was never lost)."""
        hs_after = self.last_hs
        gap = hs_after - hs_before if hs_before is not None and hs_after is not None and hs_after > hs_before else None
        back_m = self.back_m if self.back_m is not None else self.host.mono()
        far = self.so_far(rx_before, at=back_m)
        bound = self.gap_bound
        over = gap is not None and gap > CLAUSE1_S
        self.events.write(back, "restored", trigger=trigger, attempts=n, restore_s=round(back_m - t0_m, 1), **far,
                          within_restore_s=back_m - rx_before <= RESTORED_WITHIN_S, handshake_gap_s=gap,
                          gap_is_bound=bound, over_clause1=None if bound and over else over,
                          new_handshake=gap is not None)

    def rollback(self, original):
        """After a failed drill: the arm's original key registered again and put back, so the
        day doesn't start on a key that never worked. Returns whether traffic came back."""
        try:
            pub = self.host.pubkey(original["priv"])
            r = self.register(original, original["priv"], pub) if WGKEY.fullmatch(pub or "") else Reply(False)
            ok = False
            if r.ok and r.fields["server_ip"] in (None, original["ip"]):
                f = r.fields
                peer = {**original, "peer_ip": f["peer_ip"], "server_key": f["server_key"], "port": f["port"]}
                details = {}
                if self.apply(peer, details):
                    acted = self.host.now()
                    ok = self.wait_back(acted, self.host.mono() + HANDSHAKE_WAIT_S, need_handshake=True) is not None
        except (Fail, OSError):
            ok = False
        self.events.write(self.host.now(), "rolled_back", ok=ok)
        return ok

    # -- the loop
    def start_state(self, now):
        self.started = now
        self.last_rx = self.last_read = self.host.mono()
        self.missing_since = None
        self.ended = False
        self.roll_hour(now)

    def tick(self, now):
        self.roll_hour(now)
        where = self.presence(now)
        if where in ("gone", "replaced"):
            self.events.write(now, "stop", reason=f"container_{where}")
            self.ended = True
            return
        if where == "lost":  # Docker hasn't answered for GONE_AFTER_S: not a stopped gluetun
            self.events.write(now, "stop", reason="docker_not_answering")
            self.ended, self.exit_code = True, 5
            return
        if where == "paused":  # a leak test holds it: no reading, no restoring
            self.hour["paused"] += 1
            self.last_rx, self.tx_since_rx, self.blind = self.host.mono(), False, True
            return
        self.observe(now, self.pid)
        if not self.read_ok:
            # Triggers run only on a successful read: an unreadable wg0 is no evidence of a loss,
            # nor of its absence. The span's handshake gap is recorded when reads come back.
            if not self.unreadable_noted and self.host.mono() - self.last_read >= RX_STALL_S:
                self.unreadable_noted = True
                self.unread_from, self.unread_hs = self.last_read, self.last_hs
                self.events.write(now, "unreadable", unread_s=round(self.host.mono() - self.last_read))
            return
        if self.unreadable_noted:
            self.unreadable_noted = False
            # Only an upper bound: rekeys inside the span are invisible. Under 180 s it rules a
            # class-1 gap out; over it, it can't rule one in or out (`over_clause1` null). With no
            # new handshake yet, the current handshake age bounds the span the same way (and a
            # gap still open is the triggers' to judge from here).
            bound = (self.last_hs - self.unread_hs if self.unread_hs is not None and self.last_hs is not None
                     and self.last_hs > self.unread_hs else None)
            age = None if self.last_hs is None else now - self.last_hs
            limit = bound if bound is not None else age
            self.events.write(now, "readable", unread_s=round(self.host.mono() - self.unread_from),
                              handshake_gap_max_s=bound,
                              over_clause1=False if limit is not None and limit <= CLAUSE1_S else None,
                              handshake_age_s=None if age is None else round(age))
        why = self.trigger(now)
        if why and where == "ok":
            self.restore(why)

    def note_error(self, now, e):
        """A failure inside one read or restore never ends the watch: its class is recorded
        (never its message, which could carry a path or a value) and the next read goes on."""
        try:
            self.events.write(now, "error", error=type(e).__name__)
        except Exception:  # noqa: BLE001 (the events file itself failing: say so on stderr)
            print(f"tunnel-watch: {type(e).__name__}", file=sys.stderr)

    def run(self):
        h = self.host
        self.start_state(h.now())
        while not self.stop and not self.ended:
            now, pause = h.now(), POLL_S
            try:
                self.tick(now)
            except Exception as e:  # noqa: BLE001 (the watch outlives any one failure)
                self.note_error(now, e)
                pause = RETRY_S  # a failure that repeats doesn't repeat every read
            if not self.ended:
                h.sleep(min(pause, max(0.0, now + pause - h.now())))  # a clock step never stretches it
        try:
            self.roll_hour(h.now(), final=True)
        except Exception as e:  # noqa: BLE001
            self.note_error(h.now(), e)


# ------------------------------------------------------------------ commands
def own_sha256():
    return hashlib.sha256(Path(__file__).read_bytes()).hexdigest()


def make_watcher(args, host=None, pia=None, out=None):
    if not ARM.fullmatch(args.arm):
        raise Fail("--arm is one capital letter")
    container = args.container or f"gluetun-{args.arm.lower()}"
    if not CONTAINER.fullmatch(container):
        raise Fail("--container is gluetun or gluetun-<letter>")
    if bool(args.login) == bool(args.token):
        raise Fail("give exactly one of --login (the kept login file) or --token (a token file)")
    stack = Path(args.stack)
    if not (stack / "secrets").is_dir():
        raise Fail("--stack: no secrets folder there")
    events = Events(getattr(args, "events", None), args.arm, out)
    return Watcher(args.arm, container, stack, host or Host(), pia or PIA(), events, login=args.login,
                   token_file=args.token)


def cmd_auth_file(args):
    secrets_dir = Path(args.stack) / "secrets"
    if not secrets_dir.is_dir():
        raise Fail("--stack: no secrets folder there")
    path = secrets_dir / "gluetun-auth.toml"
    if path.exists() or path.is_symlink():
        raise Fail("gluetun-auth.toml exists already: a running gluetun holds its key, so it's never replaced "
                   "(remove it only with the arm's stack down)")
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(auth_toml(secrets.token_urlsafe(32)))
    if os.geteuid() == 0:
        os.chown(path, 0, 0, follow_symlinks=False)
    print("OK: secrets/gluetun-auth.toml written (root only). Bring the arm's stack up with "
          "LODESTAR_GLUETUN_AUTH set to its full path.")
    return 0


def cmd_check(args, host=None, pia=None):
    w = make_watcher(args, host, pia)
    w.preflight()
    print(f"OK: arm {w.arm}: kernel WireGuard readable, server listed, gluetun's control key accepted, "
          "PIA token obtained")
    return 0


def take_lock(stack):
    """One drill or watch per arm at a time: two would register keys and swap the peer
    against each other. Held until the process ends."""
    path = Path(stack) / "secrets" / ".tunnel-watch.lock"
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        raise Fail("another drill or watch is running for this arm") from None
    return fd


def cmd_drill(args, host=None, pia=None, out=sys.stdout):
    w = make_watcher(args, host, pia, out)
    lock = take_lock(args.stack)
    try:
        w.events.check()
        original = w.preflight()
        now = w.host.now()
        w.events.write(now, "start", strict=True, mode="drill", watcher_sha256=own_sha256(), **w.cn_info)
        w.start_state(now)
        w.observe(now, w.pid)
        ok = w.restore("drill", force_new_key=True)
        back = None if ok or w.live == original else w.rollback(original)
        w.roll_hour(w.host.now(), final=True)
        if ok:
            print(f"OK: arm {w.arm}: drill registered a fresh key and the tunnel is back")
        else:
            print(f"FAIL: arm {w.arm}: drill didn't bring the tunnel back; "
                  + ("the original key is back" if back else "the original key is NOT back" if back is False
                     else "nothing was changed"), file=sys.stderr)
        return 0 if ok else 1
    finally:
        os.close(lock)


def cmd_watch(args, host=None, pia=None, out=sys.stdout):
    w = make_watcher(args, host, pia, out)
    take_lock(args.stack)  # held for the process's life

    def stop(_sig, _frame):
        w.stop = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)  # a dropped SSH session doesn't end the day's watch
    w.events.check()
    pause = RETRY_S
    while True:
        try:
            w.preflight()
            break
        except Fail as e:
            if not e.transient:
                raise
            # A passing problem at start. A local one (Docker, no wg0 yet mid-outage, gluetun's
            # control server) is tried again every RETRY_S; a remote one (PIA's server list or a
            # token) waits twice as long each time, up to PREFLIGHT_BACKOFF_MAX_S, so a restart
            # never posts the shared login every few seconds.
            wait = RETRY_S if e.local else pause
            if not e.local:
                pause = min(PREFLIGHT_BACKOFF_MAX_S, pause * 2)
            print(f"tunnel-watch: {e}; trying again in {wait} s", file=sys.stderr)
            end = w.host.mono() + wait
            while not w.stop and w.host.mono() < end:
                w.host.sleep(min(POLL_S, end - w.host.mono()))
            if w.stop:
                return 0
    w.events.write(w.host.now(), "start", strict=True, mode="watch", watcher_sha256=own_sha256(), poll_s=POLL_S,
                   rx_stall_s=RX_STALL_S, handshake_backstop_s=HANDSHAKE_BACKSTOP_S,
                   restored_within_s=RESTORED_WITHIN_S, **w.cn_info)
    w.run()
    if w.stop:
        w.events.write(w.host.now(), "stop", reason="signal")
    return w.exit_code


def parser():
    p = argparse.ArgumentParser(prog="tunnel-watch.py", description=__doc__.split("\n\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("auth-file")
    a.add_argument("--stack", required=True)
    for name in ("check", "drill", "watch"):
        s = sub.add_parser(name)
        s.add_argument("--arm", required=True)
        s.add_argument("--stack", required=True)
        s.add_argument("--container")
        s.add_argument("--login", help="the kept login file ({username, password}, root-only)")
        s.add_argument("--token", help="a file holding a PIA token, written at day start (root-only)")
        if name != "check":
            s.add_argument("--events", required=True, help="the arm's record: <day dir>/tunnel-events-<arm>.jsonl")
    return p


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv == ["_control-put"]:
        return control_put_child()
    args = parser().parse_args(argv)
    try:
        return {"auth-file": cmd_auth_file, "check": cmd_check, "drill": cmd_drill, "watch": cmd_watch}[args.cmd](args)
    except Fail as e:
        print(f"tunnel-watch: {e}", file=sys.stderr)
        return e.code


if __name__ == "__main__":
    os.umask(0o077)
    sys.exit(main())
