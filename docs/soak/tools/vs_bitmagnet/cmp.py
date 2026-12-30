#!/usr/bin/env python3
"""The client for the side-by-side comparison with bitmagnet, which compare.sh runs
(docs/operations/v1-testerbox/bitmagnet.md). Standard library only.

  unpack   a zip of a PostgreSQL 16 data folder -> a new folder, every file checked
  queries  names on stdin -> the private query file; prints counts and its SHA-256
  setup    claims a fresh Lodestar: the setup token on stdin, the password from a file
  ready    waits until the system answers searches; prints its counts
  probe    one search for a fixed word, to check the answer's shape
  measure  one turn: a cold query, the warm-up, 1 client, then 4 clients
  compare  reads the turns' files: the comparability rule and the verdict's figures
  pick     hash and name lines on stdin -> the private list of known torrents, each with its query
  known    asks for each known torrent; prints how many came first, in the first 5 and in the first 10

Run `setup`, `ready`, `probe`, `measure`, `pick` and `known` inside the system's network namespace
(nsenter -n): both servers listen only on their own loopback. Output holds
numbers and fixed labels only, never a query, a name or a hash.
"""
import argparse
import hashlib
import http.client
import json
import math
import os
import random
import re
import shutil
import stat
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path, PurePosixPath

URL = {"lodestar": "http://127.0.0.1:8090", "bitmagnet": "http://127.0.0.1:3333"}
PAGE = 50          # results per page, both systems
TIMEOUT = 60       # seconds per request
SETS = {"warm": 500, "m1": 1000, "m4": 2000}
PHASES = (("warm", 1, 1800), ("m1", 1, 3600), ("m4", 4, 3600))  # set, clients, deadline s
STOP = set("the and for with from this that are was not you all www com net org http https "
           "html part disc complete edition version".split())
GQL = ("query($q: String!) { torrentContent { search(input: {queryString: $q, limit: %d, "
       "totalCount: true, orderBy: [{field: relevance, descending: true}]}) { totalCount "
       "totalCountIsEstimate "
       "items { infoHash title seeders leechers publishedAt torrent { name size filesCount } } "
       "} } }" % PAGE)
CLASSES = ("mid", "two_words", "rare", "common_pair", "common")
COMMON = 40       # the most frequent words, each also asked alone once
PAIRS = 200       # pairs of words are drawn from this many of the most frequent
MEM = ("anon", "shmem", "file", "file_mapped", "inactive_file")
GAP = 0.10        # a class counts only if both systems' shares with hits are within 10 points
MIN_CLASSES = 3   # fewer comparable classes in a set: that set's latency row goes to the owner
MEMORY = {"pss": "all in use", "held": "own and shared only"}  # both are recorded and told, for both systems
MEMORY_GATE = "held"  # the one that gates; the other is reported. The owner's choice (owner-decisions §2.149)
REFUSED = ("http_401", "http_403")
now = time.perf_counter
# Straight to loopback, whatever proxy the shell's environment names.
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class Failed(Exception):
    """A request that didn't give a usable answer; `kind` is a fixed label."""

    def __init__(self, kind):
        super().__init__(kind)
        self.kind = kind


def fetch(req):
    """Sends a request and reads the whole body; returns (seconds, body)."""
    t = now()
    try:
        with OPENER.open(req, timeout=TIMEOUT) as r:
            body = r.read()
    except urllib.error.HTTPError as e:
        raise Failed("http_%d" % e.code) from None
    except urllib.error.URLError as e:
        raise Failed("timeout" if isinstance(e.reason, TimeoutError) else "unreachable") from None
    except TimeoutError:
        raise Failed("timeout") from None
    except OSError:
        raise Failed("connection") from None
    except http.client.HTTPException:
        raise Failed("bad_http") from None
    return now() - t, body


def parse(body):
    try:
        return json.loads(body)
    except ValueError:
        raise Failed("bad_json") from None


class Lodestar:
    def __init__(self):
        self.cookie = None
        # From 0.6.1, signing in also answers with a value to send in a header. An older
        # server gives none, and ignores the header.
        self.page = "none"

    def req(self, path, body=None):
        h = {"Origin": URL["lodestar"], "Accept": "application/json",
             "X-Lodestar-Page": self.page}
        data = None
        if body is not None:
            h["Content-Type"] = "application/json"
            data = json.dumps(body).encode()
        if self.cookie:
            h["Cookie"] = self.cookie
        return urllib.request.Request(URL["lodestar"] + path, data=data, headers=h)

    def get(self, path):
        return parse(fetch(self.req(path))[1])

    def post_session(self, path, body):
        try:
            with OPENER.open(self.req(path, body), timeout=TIMEOUT) as r:
                cookie = r.headers.get("Set-Cookie")
                page = parse(r.read()).get("page_value")
        except urllib.error.HTTPError as e:
            raise Failed("http_%d" % e.code) from None
        if not cookie:
            raise SystemExit("STOP: %s answered without a session" % path)
        self.cookie = cookie.split(";")[0]
        self.page = page or "none"

    def setup(self, token, password):
        end = now() + 120
        while True:
            try:
                fetch(self.req("/healthz"))
                break
            except Failed:
                if now() > end:
                    raise SystemExit("STOP: no /healthz within 120 s") from None
                time.sleep(1)  # pacing between polls
        version = self.get("/api/v1/legal/notice")["version"]
        self.post_session("/api/v1/setup", {"token": token, "password": password,
                                            "notice_version": version})
        # Newer servers crawl once they're told whether a VPN is used; the network here is the
        # sheet's. A server up to 0.6.1 doesn't ask, and has no such call.
        try:
            fetch(self.req("/api/v1/crawler/start", {"vpn": False}))
        except Failed as e:
            if str(e) != "http_404":
                raise SystemExit("STOP: the crawl wasn't started") from None

    def login(self, password):
        version = self.get("/api/v1/legal/notice")["version"]
        self.post_session("/api/v1/login", {"password": password})
        if self.get("/api/v1/auth").get("notice_required"):
            fetch(self.req("/api/v1/legal/accept", {"version": version}))

    def search(self, q):
        path = "/api/v1/search?" + urllib.parse.urlencode({"q": q, "limit": PAGE,
                                                           "sort": "relevance"})
        dt, body = fetch(self.req(path))
        d = parse(body)
        try:
            return dt, len(d["hits"]), d["total"], bool(d["total_approx"] or d.get("stopped"))
        except (KeyError, TypeError):
            raise Failed("bad_shape") from None

    def find(self, q, limit=10):
        """The info hashes of the first results, in order."""
        d = self.get("/api/v1/search?" + urllib.parse.urlencode({"q": q, "limit": limit, "sort": "relevance"}))
        try:
            return [h["hash"].lower() for h in d["hits"]]
        except (KeyError, TypeError, AttributeError):
            raise Failed("bad_shape") from None

    def ready(self, deadline, password):
        end = now() + deadline
        while True:
            try:
                fetch(self.req("/healthz"))
                if self.cookie is None:
                    self.login(password)
                s = self.get("/api/v1/stats")
                if s["stored_torrents"] == s["searchable_torrents"] and s["index_lag_s"] == 0:
                    return {"stored": s["stored_torrents"], "searchable": s["searchable_torrents"]}
            except Failed as e:
                if e.kind in REFUSED:
                    # Waiting can't fix a refused login or read: the password or the claim is wrong.
                    raise SystemExit("STOP: lodestar refused the client (%s)" % e.kind) from None
            except (OSError, KeyError):
                pass
            if now() > end:
                raise SystemExit("STOP: not ready within %d s" % deadline)
            time.sleep(1)  # pacing between polls


class Bitmagnet:
    def gql(self, query, variables):
        data = json.dumps({"query": query, "variables": variables}).encode()
        req = urllib.request.Request(URL["bitmagnet"] + "/graphql", data=data,
                                     headers={"Content-Type": "application/json",
                                              "Accept": "application/json"})
        dt, body = fetch(req)
        d = parse(body)
        if not isinstance(d, dict) or d.get("errors") or not isinstance(d.get("data"), dict):
            raise Failed("graphql_error")
        return dt, d["data"]

    def search(self, q):
        dt, d = self.gql(GQL, {"q": q})
        try:
            s = d["torrentContent"]["search"]
            return dt, len(s["items"]), s["totalCount"], bool(s["totalCountIsEstimate"])
        except (KeyError, TypeError):
            raise Failed("bad_shape") from None

    def find(self, q, limit=10):
        d = self.gql(GQL, {"q": q})[1]
        try:
            return [i["infoHash"].lower() for i in d["torrentContent"]["search"]["items"]][:limit]
        except (KeyError, TypeError, AttributeError):
            raise Failed("bad_shape") from None

    def ready(self, deadline, _password=None):
        end = now() + deadline
        while True:
            try:
                return {"version": self.gql("{ version }", {})[1]["version"]}
            except (Failed, KeyError, TypeError):
                pass
            if now() > end:
                raise SystemExit("STOP: not ready within %d s" % deadline)
            time.sleep(1)  # pacing between polls


SYSTEMS = {"lodestar": Lodestar, "bitmagnet": Bitmagnet}


def tokens(name):
    out = set()
    for t in re.findall(r"[a-z0-9]+", name.lower()):
        if len(t) < 3 or t in STOP or t.isdigit() or not re.search(r"[a-z]", t):
            continue
        if len(t) >= 16 and re.fullmatch(r"[0-9a-f]+", t):
            continue  # hash-like
        out.add(t)
    return out


def make_queries(lines, seed):
    df = {}
    names = 0
    for raw in lines:
        names += 1
        for t in tokens(raw.decode("utf-8", "replace")):
            df[t] = df.get(t, 0) + 1
    by = sorted(df.items(), key=lambda kv: (-kv[1], kv[0]))
    common = [t for t, _ in by[:COMMON]]
    frequent = [t for t, _ in by[:PAIRS]]
    mid = sorted(t for t, c in by if 4 <= c <= 100)
    rare = sorted(t for t, c in by if c <= 3)
    if len(frequent) < PAIRS or len(mid) < 1000 or len(rare) < 1000:
        raise SystemExit("STOP: too few distinct words (%d frequent, %d mid, %d rare)"
                         % (len(frequent), len(mid), len(rare)))
    rng = random.Random(seed)
    make = (("mid", lambda: rng.choice(mid)),
            ("two_words", lambda: "%s %s" % (rng.choice(common), rng.choice(mid))),
            ("rare", lambda: rng.choice(rare)),
            ("common_pair", lambda: " ".join(sorted(rng.sample(frequent, 2)))))
    singles = common[:]
    rng.shuffle(singles)
    total = sum(SETS.values())
    seen, sets = set(common), {}  # each is asked alone, in one set
    for name, n in SETS.items():
        # Each common word alone goes into one set only, so no turn repeats a query.
        share = round(COMMON * n / total)
        out = [["common", singles.pop()] for _ in range(min(share, len(singles)))]
        tries = 0
        while len(out) < n:
            tries += 1
            if tries > 100 * n:
                raise SystemExit("STOP: couldn't draw %d distinct queries for %s" % (n, name))
            cls, draw = make[len(out) % len(make)]
            q = draw()
            if q not in seen:
                seen.add(q)
                out.append([cls, q])
        rng.shuffle(out)
        sets[name] = out
    return names, sets


def cmd_queries(a):
    names, sets = make_queries(sys.stdin.buffer.read().splitlines(), a.seed)
    blob = json.dumps({"schema": 1, "seed": a.seed, "sets": sets}, sort_keys=True).encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    counts = {k: {c: sum(1 for x in v if x[0] == c) for c in CLASSES}
              for k, v in sets.items()}
    print(json.dumps({"names_read": names, "sets": counts,
                      "sha256": hashlib.sha256(blob).hexdigest()}, sort_keys=True))


def read_secret(path):
    with open(path) as f:
        s = f.read().strip()
    if not s:
        raise SystemExit("STOP: %s is empty" % path)
    return s


def cmd_setup(a):
    token = sys.stdin.read().strip()
    if not re.fullmatch(r"[0-9A-F-]{19}", token):
        raise SystemExit("STOP: no setup token on stdin")
    try:
        Lodestar().setup(token, read_secret(a.password_file))
    except Failed as e:
        raise SystemExit("STOP: the claim failed: %s" % e.kind) from None
    print("claimed")


def cmd_ready(a):
    t = now()
    pw = read_secret(a.password_file) if a.password_file else None
    if a.system == "lodestar" and pw is None:
        raise SystemExit("STOP: lodestar needs --password-file")
    out = SYSTEMS[a.system]().ready(a.deadline, pw)
    out.update(system=a.system, ready_s=round(now() - t, 1))
    print(json.dumps(out, sort_keys=True))


PROBE = "linux"  # a fixed word, not from the data


def cmd_probe(a):
    pw = read_secret(a.password_file) if a.password_file else None
    if a.system == "lodestar" and pw is None:
        raise SystemExit("STOP: lodestar needs --password-file")
    system = SYSTEMS[a.system]()
    system.ready(600, pw)
    try:
        dt, n, total, _ = system.search(PROBE)
    except Failed as e:
        raise SystemExit("STOP: the probe failed: %s" % e.kind)
    print("%s answers: %d hits on the page, total %s, %.0f ms" % (a.system, n, total, dt * 1000))


class Sampler(threading.Thread):
    """Sums memory.stat, memory.current and cpu.stat over the system's cgroups, every second."""

    def __init__(self, paths):
        super().__init__(daemon=True)
        self.paths, self.halt = paths, threading.Event()
        self.peak, self.total, self.n = {}, {}, 0
        self.error = None  # set when a cgroup can't be read: the system stopped mid-turn

    def read(self):
        m = dict.fromkeys(MEM + ("current", "pss"), 0)
        cpu = 0
        for p in self.paths:
            with open(os.path.join(p, "cgroup.procs")) as f:
                pids = f.read().split()
            for pid in pids:
                try:
                    with open("/proc/%s/smaps_rollup" % pid) as f:
                        for line in f:
                            if line.startswith("Pss:"):
                                m["pss"] += int(line.split()[1]) * 1024
                                break
                except (FileNotFoundError, ProcessLookupError):
                    pass  # the process ended between the two reads
            with open(os.path.join(p, "memory.stat")) as f:
                for line in f:
                    k, v = line.split()
                    if k in m:
                        m[k] += int(v)
            with open(os.path.join(p, "memory.current")) as f:
                m["current"] += int(f.read())
            with open(os.path.join(p, "cpu.stat")) as f:
                for line in f:
                    if line.startswith("usage_usec "):
                        cpu += int(line.split()[1])
        m["held"] = m["anon"] + m["shmem"]
        m["working_set"] = m["current"] - m["inactive_file"]
        return m, cpu / 1e6

    def cpu(self):
        try:
            return self.read()[1]
        except OSError:
            self.error = "cgroup_gone"
            return None

    def run(self):
        while not self.halt.is_set():
            try:
                m, _ = self.read()
            except OSError:
                self.error = "cgroup_gone"
                return
            self.n += 1
            for k, v in m.items():
                self.peak[k] = max(self.peak.get(k, 0), v)
                self.total[k] = self.total.get(k, 0) + v
            self.halt.wait(1.0)  # the sampling interval

    def result(self):
        keys = sorted(self.peak)
        out = {"samples": self.n, "peak": {k: self.peak[k] for k in keys},
               "mean": {k: round(self.total[k] / self.n) for k in keys} if self.n else {}}
        since = 0
        for p in self.paths:
            try:
                with open(os.path.join(p, "memory.peak")) as f:
                    since += int(f.read())
            except OSError:
                since = None
                break
        out["sum_of_cgroup_peaks_since_start"] = since
        return out


def pct(sorted_lat, p):
    v = sorted_lat[max(0, math.ceil(p / 100 * len(sorted_lat)) - 1)]
    return "error" if v == math.inf else round(v * 1000, 1)


def summary(lat):
    s = sorted(lat)
    ok = [x for x in s if x != math.inf]
    if not s:
        return {"n": 0}
    return {"n": len(s), "p50_ms": pct(s, 50), "p95_ms": pct(s, 95), "p99_ms": pct(s, 99),
            "max_ms": pct(s, 100),
            "mean_ok_ms": round(sum(ok) / len(ok) * 1000, 1) if ok else None}


def class_stats(c):
    out = summary(c["lat"])
    t = sorted(c["totals"])
    out.update(answered=c["answered"], with_hits=c["with_hits"],
               share_with_hits=round(c["with_hits"] / c["answered"], 4) if c["answered"] else None,
               median_total=t[len(t) // 2] if t else None,
               # Each query's time, sorted, for `compare`: numbers only, null for an error.
               lat_ms=[None if x == math.inf else round(x * 1000, 2) for x in sorted(c["lat"])])
    return out


def run_phase(system, qs, clients, deadline, sampler):
    lock = threading.Lock()
    it = iter(qs)
    end = now() + deadline
    lat, errors, partial = [], {}, [0]
    by_cls = {c: {"lat": [], "answered": 0, "with_hits": 0, "totals": []} for c in CLASSES}

    def worker():
        while True:
            with lock:
                if now() > end:
                    return
                item = next(it, None)
            if item is None:
                return
            cls, q = item
            try:
                dt, n, total, part = system.search(q)
            except Failed as e:
                with lock:
                    errors[e.kind] = errors.get(e.kind, 0) + 1
                    lat.append(math.inf)
                    by_cls[cls]["lat"].append(math.inf)
                continue
            with lock:
                c = by_cls[cls]
                lat.append(dt)
                c["lat"].append(dt)
                c["answered"] += 1
                c["with_hits"] += n > 0
                c["totals"].append(total)
                partial[0] += part

    cpu0 = sampler.cpu()
    t0 = now()
    with ThreadPoolExecutor(clients) as ex:
        for f in [ex.submit(worker) for _ in range(clients)]:
            f.result()
    wall = now() - t0
    cpu1 = sampler.cpu()
    sent = len(lat)
    for cls, _ in it:
        # Out of time: what wasn't sent counts as errors, so a slow system
        # loses the comparison instead of voiding the day.
        lat.append(math.inf)
        by_cls[cls]["lat"].append(math.inf)
    if len(lat) > sent:
        errors["not_sent"] = len(lat) - sent
    answered = sum(c["answered"] for c in by_cls.values())
    with_hits = sum(c["with_hits"] for c in by_cls.values())
    totals = sorted(t for c in by_cls.values() for t in c["totals"])
    cpu = cpu1 - cpu0 if cpu0 is not None and cpu1 is not None else None
    out = summary(lat)
    out.update(planned=len(qs), sent=sent, clients=clients, complete=sent == len(qs),
               errors=errors, wall_s=round(wall, 1),
               per_s=round(sent / wall, 1) if wall else None,
               cpu_s=round(cpu, 1) if cpu is not None else None,
               cpu_ms_per_query=round(cpu / sent * 1000, 2) if sent and cpu is not None else None,
               answers_partial=partial[0], answered=answered,
               share_with_hits=round(with_hits / answered, 4) if answered else None,
               median_total=totals[len(totals) // 2] if totals else None,
               by_class={c: class_stats(v) for c, v in by_cls.items() if v["lat"]})
    return out


def cmd_measure(a):
    with open(a.queries, "rb") as f:
        blob = f.read()
    sets = json.loads(blob)["sets"]
    pw = read_secret(a.password_file) if a.password_file else None
    if os.path.lexists(a.out):
        raise SystemExit("STOP: %s exists; a turn's file is never overwritten" % a.out)
    system = SYSTEMS[a.system]()
    ready = system.ready(1800, pw)  # logs Lodestar in
    sampler = Sampler(a.cgroup)
    sampler.read()  # fails here, before any query, if a path is wrong
    sampler.start()
    out = {"schema": 1, "system": a.system, "turn": a.turn, "page": PAGE,
           "queries_sha256": hashlib.sha256(blob).hexdigest(), "ready": ready, "phases": {}}
    _, q = sets["warm"][0]
    try:
        dt, _, _, _ = system.search(q)
        out["cold_first_ms"] = round(dt * 1000, 1)
    except Failed as e:
        out["cold_first_ms"] = e.kind
    for name, clients, deadline in PHASES:
        qs = sets[name][1:] if name == "warm" else sets[name]
        out["phases"][name] = run_phase(system, qs, clients, deadline, sampler)
        if sampler.error:
            out["stopped"] = "%s in %s" % (sampler.error, name)
            break
    sampler.halt.set()
    sampler.join()
    if sampler.error and "stopped" not in out:
        out["stopped"] = "%s at the end" % sampler.error
    out["memory"] = sampler.result()
    blob = (json.dumps(out, indent=1, sort_keys=True) + "\n").encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    if "stopped" in out:
        raise SystemExit("STOP: a cgroup could no longer be read (%s); the turn is void"
                         % out["stopped"])
    m1, m4 = out["phases"]["m1"], out["phases"]["m4"]
    print("%s turn %s: 1 client p95 %s ms, 4 clients p95 %s ms, errors %d, memory peak %s"
          % (a.system, a.turn, m1.get("p95_ms"), m4.get("p95_ms"),
             sum(m1["errors"].values()) + sum(m4["errors"].values()),
             ", ".join("%s %d MiB" % (k, out["memory"]["peak"][k] // 2**20) for k in MEMORY)))


KNOWN = 200       # torrents asked for by name
WORDS = 4         # words of a name in its query


def query_of(name):
    """The rule, fixed before any run: the name's first four words of `tokens`, in the name's
    own order, then its first year, if it has one. Only whole words of ASCII letters and digits:
    the rest of an accented word would match nothing. None for a name with fewer than two words."""
    out = []
    for t in re.findall(r"[^\W_]+", name.lower()):
        if t in tokens(t) and t not in out:
            out.append(t)
    year = re.search(r"(?<![0-9])(?:19|20)[0-9]{2}(?![0-9])", name)
    return " ".join(out[:WORDS] + ([year[0]] if year else [])) if len(out) >= 2 else None


def cmd_pick(a):
    """The first KNOWN lines whose torrent Lodestar shows by default and whose name gives a
    query. The lines come in a fixed random order (compare.sh)."""
    system = Lodestar()
    system.ready(600, read_secret(a.password_file))
    out, read, hidden, wordless = [], 0, 0, 0
    for raw in sys.stdin.buffer.read().splitlines():
        if len(out) == KNOWN:
            break
        h, _, name = raw.decode("utf-8", "replace").partition("\t")
        if not re.fullmatch(r"[0-9a-f]{40}", h):
            raise SystemExit("STOP: a line without an info hash")
        read += 1
        q = query_of(name)
        if q is None:
            wordless += 1
            continue
        try:
            if h not in system.find(h):
                hidden += 1
                continue
        except Failed as e:
            raise SystemExit("STOP: asking for a hash failed: %s" % e.kind) from None
        out.append([h, q])
    if len(out) < KNOWN:
        raise SystemExit("STOP: only %d of %d torrents to ask for" % (len(out), KNOWN))
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(out, f)
    print(json.dumps({"picked": len(out), "read": read, "not_shown_by_lodestar": hidden, "too_few_words": wordless}, sort_keys=True))


def cmd_known(a):
    with open(a.known) as f:
        known = json.load(f)
    system = SYSTEMS[a.system]()
    system.ready(600, read_secret(a.password_file) if a.password_file else None)
    ranks, errors = [], 0
    for h, q in known:
        try:
            found = system.find(q)
            ranks.append(found.index(h) + 1 if h in found else None)
        except Failed:
            errors += 1
    out = {"system": a.system, "asked": len(known), "errors": errors,
           **{"in_first_%d" % n: sum(r is not None and r <= n for r in ranks) for n in (1, 5, 10)}}
    print(json.dumps(out, sort_keys=True))


def worst(values):
    return max(values, key=lambda v: math.inf if v in (None, "error") else v)


def best(values):
    return min(values, key=lambda v: math.inf if v in (None, "error") else v)


def cmd_compare(a):
    turns = []
    for path in a.turns:
        with open(path) as f:
            turns.append(json.load(f))
    if len({t["queries_sha256"] for t in turns}) != 1:
        raise SystemExit("STOP: the turns used different query files")
    if any("stopped" in t for t in turns):
        raise SystemExit("STOP: a turn stopped; the day is void")
    by_sys = {s: [t for t in turns if t["system"] == s] for s in SYSTEMS}
    if not all(by_sys.values()):
        raise SystemExit("STOP: compare needs at least one turn of each system")
    label = {id(t): "turn%s-%s" % (t["turn"], t["system"]) for t in turns}
    out = {"schema": 1, "max_share_gap": GAP, "min_classes": MIN_CLASSES, "memory_gate": MEMORY_GATE,
           "turns": sorted(label.values()), "sets": {}}
    for name in ("m1", "m4"):
        classes, keep = {}, []
        for c in CLASSES:
            row = {}
            for s, ts in by_sys.items():
                bc = [t["phases"][name]["by_class"].get(c, {}) for t in ts]
                ans = sum(x.get("answered", 0) for x in bc)
                hit = sum(x.get("with_hits", 0) for x in bc)
                row[s] = {"share_with_hits": round(hit / ans, 4) if ans else None,
                          "median_total": [x.get("median_total") for x in bc]}
            sh = [row[s]["share_with_hits"] for s in SYSTEMS]
            row["gap"] = round(abs(sh[0] - sh[1]), 4) if None not in sh else None
            # A class leaves the latency row only when both systems answered it and
            # their shares with hits differ by more than GAP. Errors never remove one.
            row["comparable"] = row["gap"] is None or row["gap"] <= GAP
            classes[c] = row
            if row["comparable"]:
                keep.append(c)
        per_turn = {}
        for t in turns:
            lat = [math.inf if v is None else v / 1000
                   for c in keep for v in t["phases"][name]["by_class"].get(c, {}).get("lat_ms", [])]
            per_turn[label[id(t)]] = summary(lat)
        row = {"classes": classes, "comparable_classes": keep,
               "enough_classes": len(keep) >= MIN_CLASSES, "per_turn": per_turn}
        for p in ("p50_ms", "p95_ms", "p99_ms"):
            row[p] = {"lodestar_worse": worst([per_turn[label[id(t)]].get(p) for t in by_sys["lodestar"]]),
                      "bitmagnet_better": best([per_turn[label[id(t)]].get(p) for t in by_sys["bitmagnet"]])}
        out["sets"][name] = row
    for k in MEMORY:
        out["memory_peak_" + k] = {
            "lodestar_higher": max(t["memory"]["peak"][k] for t in by_sys["lodestar"]),
            "bitmagnet_lower": min(t["memory"]["peak"][k] for t in by_sys["bitmagnet"])}
    blob = (json.dumps(out, indent=1, sort_keys=True) + "\n").encode()
    fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    with os.fdopen(fd, "wb") as f:
        f.write(blob)
    for name, row in out["sets"].items():
        print("%s: %d of %d classes comparable%s; p95 lodestar worse %s ms, bitmagnet better %s ms"
              % (name, len(row["comparable_classes"]), len(CLASSES),
                 "" if row["enough_classes"] else " (too few: the owner decides)",
                 row["p95_ms"]["lodestar_worse"], row["p95_ms"]["bitmagnet_better"]))
    for k, what in MEMORY.items():
        peak = out["memory_peak_" + k]
        print("memory %s (%s), %s: lodestar higher %.1f MiB, bitmagnet lower %.1f MiB"
              % (k, what, "gates" if k == MEMORY_GATE else "reported only",
                 peak["lodestar_higher"] / 2**20, peak["bitmagnet_lower"] / 2**20))


# PostgreSQL needs these, and they're often empty: a zip can lack them.
PG_FOLDERS = ("pg_commit_ts", "pg_dynshmem", "pg_logical/mappings", "pg_logical/snapshots", "pg_notify", "pg_replslot", "pg_serial",
              "pg_snapshots", "pg_stat", "pg_stat_tmp", "pg_tblspc", "pg_twophase", "pg_wal/archive_status")


def cluster_in(z):
    """The files of the one PostgreSQL data folder in a zip, by their path in it. Raises SystemExit on anything
    that wouldn't unpack to exactly that folder."""
    files, seen = {}, set()
    for i in z.infolist():
        path = PurePosixPath(i.filename)
        if path.is_absolute() or ".." in path.parts or "\\" in i.filename or path in seen:
            raise SystemExit("STOP: the zip has a name that isn't a plain path, or the same one twice")
        seen.add(path)
        kind = stat.S_IFMT(i.external_attr >> 16)
        if kind not in (0, stat.S_IFREG, stat.S_IFDIR):
            raise SystemExit("STOP: the zip holds a link or a special file")
        if i.flag_bits & 1:
            raise SystemExit("STOP: the zip is encrypted")
        if not i.is_dir():
            files[path] = i
    tops = [p.parent for p in files if p.name == "PG_VERSION" and p.parent / "global/pg_control" in files]
    if len(tops) != 1:
        raise SystemExit(f"STOP: the zip holds {len(tops)} PostgreSQL data folders, not 1")
    top = tops[0]
    return {str(p.relative_to(top)): i for p, i in files.items() if p.is_relative_to(top)}


def cmd_unpack(a):
    with zipfile.ZipFile(a.zip) as z:
        files = cluster_in(z)
        if z.read(files["PG_VERSION"]).strip() != b"16":
            raise SystemExit("STOP: not PostgreSQL 16")
        if not a.out:
            print(sum(i.file_size for i in files.values()) // 1024 + 1)
            return
        out = Path(a.out)
        if any(out.iterdir()):
            raise SystemExit("STOP: the folder isn't empty")
        # A lock file that a server left. The copy has no server, and PostgreSQL then replays its log.
        lock = files.pop("postmaster.pid", None)
        for name, i in files.items():
            to = out / name
            to.parent.mkdir(parents=True, exist_ok=True)
            with z.open(i) as src, open(to, "xb") as dst:  # reading to the end checks the length and the CRC
                shutil.copyfileobj(src, dst, 1 << 20)
        for name in PG_FOLDERS:
            (out / name).mkdir(parents=True, exist_ok=True)
    print(f"count unpacked_files {len(files)}")
    print(f"count left_a_lock {int(lock is not None)}")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("unpack")
    p.add_argument("--zip", required=True)
    p.add_argument("--out", help="an empty folder; without it, prints the size in KiB")
    p = sub.add_parser("queries")
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("setup")
    p.add_argument("--password-file", required=True)
    p = sub.add_parser("ready")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--password-file")
    p.add_argument("--deadline", type=int, default=600)
    p = sub.add_parser("probe")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--password-file")
    p = sub.add_parser("measure")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--turn", required=True, choices=["1", "2", "3", "4"])
    p.add_argument("--queries", required=True)
    p.add_argument("--cgroup", action="append", required=True)
    p.add_argument("--password-file")
    p.add_argument("--out", required=True)
    p = sub.add_parser("compare")
    p.add_argument("turns", nargs="+")
    p.add_argument("--out", required=True)
    p = sub.add_parser("pick")
    p.add_argument("--password-file", required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("known")
    p.add_argument("--system", choices=SYSTEMS, required=True)
    p.add_argument("--known", required=True)
    p.add_argument("--password-file")
    a = ap.parse_args(argv)
    if a.cmd in ("measure", "known") and a.system == "lodestar" and not a.password_file:
        ap.error("lodestar needs --password-file")
    {"unpack": cmd_unpack, "queries": cmd_queries, "setup": cmd_setup, "ready": cmd_ready, "probe": cmd_probe,
     "measure": cmd_measure, "compare": cmd_compare, "pick": cmd_pick, "known": cmd_known}[a.cmd](a)


if __name__ == "__main__":
    main()
