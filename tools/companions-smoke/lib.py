"""What the smoke's stages share: the API client, the report and the parsers.

Standard library only.
"""
import http.client
import http.cookiejar
import json
import re
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

SEALED = 40000  # bytes
LOOPBACK = ("127.0.0.1", "::1")
TOKEN = re.compile(r"setup token ([0-9A-F]{4}(?:-[0-9A-F]{4}){3})\b")
TEMPORARY = re.compile(r"temporary password is provided for this session: (\S+)")
DENIED = re.compile(
    r"permission denied|not permitted|read-only file system|access to the path|EACCES|EPERM|EROFS|bad system call",
    re.IGNORECASE,
)


class StageFailed(Exception):
    """A step the rest of its stage needs didn't work."""


class CouldntRun(Exception):
    """Something outside the programs, such as a refused download."""


def setup_token(journal: str) -> str | None:
    """The newest setup token Lodestar logged."""
    found = TOKEN.findall(journal)
    return found[-1] if found else None


def fetch_refused(journal: str) -> bool:
    """Whether the newest install that failed did so because the site of its
    download refused it, was too slow or couldn't be reached. A wrong
    SHA-256 or a folder that can't be written to is a finding, not this."""
    failed = [x for x in journal.splitlines() if "companions.install_failed" in x]
    if not failed or "step=fetch" not in failed[-1].split():
        return False
    return any(f"reason={why}" in failed[-1].split() for why in ("http_status", "timeout", "network"))


def temporary_password(output: str) -> str | None:
    """The password qBittorrent prints when it has none set."""
    found = TEMPORARY.findall(output)
    return found[-1] if found else None


def listeners(ss: str, port: int) -> list[str]:
    """The addresses `ss -Hltn` lists for `port`, without brackets or scope."""
    out = []
    for line in ss.splitlines():
        fields = line.split()
        if len(fields) < 4:
            continue
        address, _, p = fields[3].rpartition(":")
        if p == str(port):
            out.append(address.strip("[]").split("%")[0])
    return sorted(set(out))


def windows_listeners(netstat: str, port: int) -> list[str]:
    """The same from `netstat -ano`. A listener is known by its far end, port
    0: the word for its state is in the language of the computer."""
    out = []
    for line in netstat.splitlines():
        fields = line.split()
        if len(fields) < 4 or fields[0] != "TCP" or not fields[2].endswith(":0"):
            continue
        address, _, p = fields[1].rpartition(":")
        if p == str(port):
            out.append(address.strip("[]").split("%")[0])
    return sorted(set(out))


def loopback_only(addresses: list[str]) -> bool:
    """Whether something listens, and on this computer's own addresses only."""
    return bool(addresses) and all(a in LOOPBACK for a in addresses)


def denied_lines(lines: list[str], limit: int = 20) -> list[str]:
    """The lines that say the system refused something, each once."""
    out = []
    for line in lines:
        if DENIED.search(line) and line not in out:
            out.append(line)
    return out[:limit]


def denied_around(lines: list[str], near: int = 3, limit: int = 40) -> list[str]:
    """The same, each with the `near` lines before and after it: a program
    often names the file on the line above."""
    out, seen, end = [], set(), 0
    for i, line in enumerate(lines):
        if DENIED.search(line) and line not in seen:
            seen.add(line)
            out += lines[max(i - near, end) : i + near + 1]
            end = max(end, i + near + 1)
    return out[:limit]


def start_failed(status: int, code: str) -> bool:
    """Whether an install failed at the companion's start, and not by a
    refusal that a stage may be looking for."""
    return status >= 500 or code.startswith("start_")


def state_mounts(mountinfo: str, under: str = "/var/lib/") -> list[str]:
    """Each mount below `under`, with its options: `noexec` is one."""
    out = []
    for line in mountinfo.splitlines():
        f = line.split(" ")
        if len(f) > 5 and (f[4] + "/").startswith(under):
            out.append(f"{f[4]}: {f[5]}")
    return out


def scrub(line: str) -> str:
    """A line of a program's own output without network addresses, keys and
    setup tokens. Paths and the program's words stay."""
    line = re.sub(r"\x1b\[[0-9;]*m", "", line)
    line = re.sub(r"\b[0-9A-F]{4}(?:-[0-9A-F]{4}){3}\b", "[token]", line)
    line = re.sub(r"\b[0-9A-Za-z+/_-]{32,}={0,2}(?![0-9A-Za-z])", lambda m: m[0] if "/" in m[0] else "[key]", line)
    line = re.sub(r"\b(?!127\.|0\.0\.0\.0\b)\d{1,3}(?:\.\d{1,3}){3}\b(?!\.\d)", "[address]", line)
    return re.sub(r"(?<![\w:.])(?=[0-9A-Fa-f]*[A-Fa-f0-9]:)(?:[0-9A-Fa-f]{0,4}:){3,7}[0-9A-Fa-f]{0,4}(?![\w:])", "[address]", line)


def told(journal: str) -> list[str]:
    """What Lodestar's own log says went wrong, or of a companion."""
    return [x for x in journal.splitlines() if re.search(r" (?:WARN|ERROR) | companions\.\w+:|panicked", x) and "setup_token" not in x]


def rejected(rules: str) -> int:
    """The packets `iptables -nvxL OUTPUT` says its REJECT rules met."""
    return sum(int(x.split()[0]) for x in rules.splitlines() if len(x.split()) > 3 and x.split()[2] == "REJECT")


def readable_by(headers: dict[str, str], origin: str) -> bool:
    """Whether a browser would let a page of `origin` read this answer."""
    return headers.get("access-control-allow-origin", "").strip() in ("*", origin)


def say(line: str) -> None:
    """Prints at once: a value has to be masked before anything else runs."""
    print(line, flush=True)


class Report:
    """The checks, in order. Nothing is printed as they run: `finish` says it.

    A job's log is public, and a check that fails may be a fault nobody has
    fixed yet. So the log names the checks only when all of them held. When
    one didn't, it says that and no more: not which, nor at what stage. The
    whole report is encrypted to the certificate the fuzz jobs use, whose key
    isn't in CI (fuzz/README.md). A `private` check is only counted.
    """

    def __init__(self, out=say, actions: bool = False):
        self.rows: list[tuple[str, str, str]] = []
        self.couldnt_run = ""
        self._private: set[str] = set()
        self._out, self._actions, self._hidden = out, actions, []

    def hide(self, value: str) -> str:
        """Keeps `value` out of the report, and masks it in the job's log."""
        if value and value not in self._hidden:
            self._hidden.append(value)
            if self._actions:
                self._out(f"::add-mask::{value}")
        return value

    def _row(self, kind: str, name: str, detail: str) -> None:
        for value in sorted(self._hidden, key=len, reverse=True):
            name, detail = name.replace(value, "[hidden]"), detail.replace(value, "[hidden]")
        self.rows.append((kind, " ".join(name.split()), " ".join(detail.split())))

    def check(self, name: str, ok: bool, detail: str = "", private: bool = False) -> bool:
        if private:
            self._private.add(" ".join(name.split()))
        self._row("ok" if ok else "FAIL", name, detail)
        return ok

    def need(self, name: str, ok: bool, detail: str = "", private: bool = False) -> None:
        if not self.check(name, ok, detail, private):
            raise StageFailed(name)

    def note(self, name: str, detail: str) -> None:
        """Something to read, neither right nor wrong."""
        self._row("note", name, detail)

    def failed(self) -> int:
        return sum(kind == "FAIL" for kind, _, _ in self.rows)

    def text(self) -> str:
        """Every row in order, after a list of what failed: `seal` keeps the
        start of a long one."""
        def line(row):
            kind, name, detail = row
            return f"[{kind}] {name}" + (f": {detail}\n" if detail else "\n")
        failed = [r for r in self.rows if r[0] == "FAIL"]
        head = ["Failed:\n", *map(line, failed), "\nAll rows:\n"] if failed else []
        return "".join([*head, *map(line, self.rows)])

    def public(self) -> list[str]:
        """What anyone may read."""
        if self.failed():
            return ["The smoke didn't pass. What didn't hold is in the encrypted report only."]
        if self.couldnt_run:
            return [f"The smoke couldn't run to its end: {self.couldnt_run}."]
        held = [n for k, n, _ in self.rows if k == "ok"]
        named = [n for n in held if n not in self._private]
        more = [f"- and {len(held) - len(named)} more, in the encrypted report"] if len(named) < len(held) else []
        return [f"All {len(held)} checks held:", *(f"- {n}" for n in named), *more]

    def finish(self, cert: Path, summary: Path | None = None) -> int:
        """Prints the encrypted report and the public part. The exit code."""
        lines = self.public()
        sealed = seal(self.text(), cert)
        # The report goes first, in case the job is stopped here.
        if sealed:
            self._out("=== companions smoke report: begin ===")
            self._out(sealed)
            self._out("=== companions smoke report: end ===")
        else:
            self._out("::error::The report couldn't be encrypted, so it isn't printed.")
        for line in lines:
            self._out(line)
        if summary:
            try:
                with summary.open("a", encoding="utf-8") as f:
                    f.write("\n".join(["### Companions, for real", "", *lines, ""]))
            except OSError:
                pass  # the log has the same lines
        return 0 if sealed and not self.failed() and not self.couldnt_run else 1


def seal(text: str, cert: Path) -> str | None:
    """`text`'s first 40 KB encrypted to `cert`, as fuzz/run-shard.sh does.

    A shorter one is filled up with spaces: the length of what's printed
    would say how far a run got. None when that fails. What openssl says goes nowhere.
    """
    args = ["openssl", "cms", "-encrypt", "-binary", "-aes-256-gcm", "-recip", str(cert),
            "-keyopt", "rsa_padding_mode:oaep", "-keyopt", "rsa_oaep_md:sha256", "-outform", "PEM"]
    try:
        r = subprocess.run(args, input=text.encode()[:SEALED].ljust(SEALED), capture_output=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return None
    out = r.stdout.decode("ascii", "replace").strip()
    whole = out.startswith("-----BEGIN CMS-----") and out.endswith("-----END CMS-----")
    return out if r.returncode == 0 and whole else None


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Answer:
    def __init__(self, status: int, headers, body: bytes):
        self.status, self.body = status, body
        self.headers = {k.lower(): v for k, v in headers.items()}
        self.cookies = headers.get_all("Set-Cookie", []) if hasattr(headers, "get_all") else []

    def json(self):
        try:
            return json.loads(self.body)
        except ValueError:
            return {}

    @property
    def code(self) -> str:
        """Lodestar's refusal code, or the status."""
        body = self.json()
        error = body.get("error") if isinstance(body, dict) else None
        return str((error or {}).get("code") or self.status)


def sign_in_told(r: Answer) -> list[str]:
    """How a sign-in was answered, with no value of a cookie or a query."""
    out = [f"status {r.status}"]
    where = urllib.parse.urlsplit(r.headers.get("location", ""))
    if any(where):
        names = [k for k, _ in urllib.parse.parse_qsl(where.query, keep_blank_values=True)]
        out.append(f"on to {where.path}" + (f" with {', '.join(names)}" if names else ""))
    for cookie in r.cookies:
        pair, *rest = cookie.split(";")
        out.append(f"cookie {pair.split('=')[0].strip()}: " + (", ".join(x.strip() for x in rest) or "no attributes"))
    return out if r.cookies else [*out, "no cookie"]


class Web:
    """One browser-like client: its own cookies, no proxy, no redirects.

    It talks to this computer only, so it sends a `Secure` cookie back over
    plain HTTP, as browsers do to loopback.
    """

    def __init__(self, base: str):
        self.base = base
        self._cookies = http.cookiejar.CookieJar(
            http.cookiejar.DefaultCookiePolicy(secure_protocols=("http", "https")))
        self._opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            urllib.request.HTTPCookieProcessor(self._cookies),
            NoRedirect,
        )

    def send(self, method: str, path: str, body: bytes | None = None, headers=None, timeout: float = 30) -> Answer:
        req = urllib.request.Request(self.base + path, data=body, method=method, headers=headers or {})
        try:
            with self._opener.open(req, timeout=timeout) as r:
                return Answer(r.status, r.headers, r.read())
        except urllib.error.HTTPError as e:
            with e:
                return Answer(e.code, e.headers, e.read())

    def keeps(self, path: str) -> list[str]:
        """The names of the cookies it sends to `path`."""
        req = urllib.request.Request(self.base + path)
        self._cookies.add_cookie_header(req)
        sent = req.get_header("Cookie") or ""
        return [c.split("=")[0].strip() for c in sent.split(";") if c.strip()]

    def try_send(self, *args, **kwargs) -> Answer | None:
        """`send`, or None when nothing answered."""
        try:
            return self.send(*args, **kwargs)
        except (OSError, http.client.HTTPException):
            return None


class Lodestar(Web):
    """Lodestar's own API, signed in as its admin."""

    def __init__(self, base: str, password: str):
        super().__init__(base)
        self.password, self._page = password, None

    def call(self, method: str, path: str, body=None, timeout: float = 60) -> Answer:
        # As the app's page does: `none` while it has no value of its own.
        headers = {"Origin": self.base, "X-Lodestar-Page": self._page or "none"}
        if method != "GET":
            # Lodestar wants it on every write, one without a body too.
            headers["Content-Type"] = "application/json"
        data = None if body is None else json.dumps(body).encode()
        return self.send(method, "/api/v1" + path, data, headers, timeout)

    def when_free(self, method: str, path: str, body=None, timeout: float = 60, seconds: float = 120) -> Answer:
        """`call`, again while another operation holds the companion."""
        end = time.monotonic() + seconds
        while True:
            r = self.call(method, path, body, timeout)
            if r.code != "busy" or time.monotonic() >= end:
                return r
            time.sleep(1)

    def _enter(self, path: str, body: dict) -> Answer:
        self._page = None
        r = self.call("POST", path, body)
        if r.status == 200:
            self._page = r.json()["page_value"]
        return r

    def set_up(self, token: str, notice: int) -> Answer:
        return self._enter("/setup", {"token": token, "password": self.password, "notice_version": notice})

    def sign_in(self) -> Answer:
        return self._enter("/login", {"password": self.password})

    def row(self, companion: str) -> dict:
        return self.call("GET", f"/companions/{companion}").json()


def wait(what, seconds: float, every: float = 1.0):
    """`what()`'s first true answer within `seconds`, else its last one."""
    end = time.monotonic() + seconds
    while True:
        got = what()
        if got or time.monotonic() >= end:
            return got
        time.sleep(every)


def connects(address: str, port: int) -> bool:
    """Whether anything takes a connection there."""
    try:
        with socket.create_connection((address, port), timeout=3):
            return True
    except OSError:
        return False


def own_address() -> str | None:
    """This computer's address on its network. Sends nothing."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        try:
            s.connect(("192.0.2.1", 9))
            return s.getsockname()[0]
        except OSError:
            return None
