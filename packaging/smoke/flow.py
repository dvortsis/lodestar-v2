#!/usr/bin/env python3
"""Shared steps of the packaged-artifact smoke: setup -> crawling -> import -> search.

Standard library only, so the same file runs on Linux and Windows runners. Every
subcommand talks to a Lodestar on `--url` (default http://127.0.0.1:8090).

  flow.py fixture  OUT.sqlite3               a tiny Magnetico database (3 torrents)
  flow.py setup    --log FILE --state DIR    complete first-run setup with the logged token
  flow.py crawler  --state DIR [--dht]       wait until the crawler has left the setup hold
  flow.py search   --state DIR               wait until the fixture is searchable
  flow.py library  --library NAME            sign in to a released version's library and find it all
  flow.py zone     --state DIR --expect ZONE wait until the update window's zone reads ZONE

Nothing here fetches anything outside the Lodestar under test (the Lodestar itself may reach the public DHT when DHT is on). The setup token is
read from the server's own log and is only ever printed redacted. The password is random,
never printed and never kept; only the session (its cookie and the page value setup answers
with) is kept, in `--state` (a temp folder the caller deletes). Requests never follow HTTP_PROXY: they only go to the Lodestar under test.
Every wait is a loop on a condition with a deadline of at least 10 s: no fixed sleeps.
"""
import argparse
import json
import os
import re
import secrets
import sqlite3
import sys
import time
import urllib.error
import urllib.request

API = "/api/v1"
# The fixture's names, and the word the search looks for. One word the three share.
WORD = "smokefixture"
NAMES = [
    "Lodestar smokefixture Alpha 1080p",
    "Lodestar smokefixture Beta 2160p",
    "Lodestar smokefixture Gamma 720p",
]
# Waits (seconds). Generous on purpose: the slowest runner is a Windows one.
SETUP_WAIT = 60
CRAWLER_WAIT = 60
SEARCH_WAIT = 90
ZONE_WAIT = 30
TOKEN = re.compile(r"setup token\s+([0-9A-Fa-f]{4}(?:-[0-9A-Fa-f]{4}){3})")


def fail(msg):
    print(f"::error::{msg}", file=sys.stderr)
    sys.exit(1)


def wait_for(what, deadline_s, probe):
    """Calls `probe` until it returns something truthy; fails at the deadline."""
    end = time.monotonic() + max(deadline_s, 10)
    last = None
    while True:
        try:
            got = probe()
            if got:
                return got
            last = None
        except (urllib.error.URLError, OSError, ValueError) as e:
            last = e
        if time.monotonic() >= end:
            fail(f"timed out waiting for {what}" + (f" ({last})" if last else ""))
        time.sleep(0.5)


def request(url, path, *, body=None, session=None, timeout=15, method=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url.rstrip("/") + path, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    cookie, page = session or (None, None)
    if cookie:
        req.add_header("Cookie", cookie)
    if page:
        req.add_header("X-Lodestar-Page", page)
    # An empty ProxyHandler: the smoke talks to localhost only, whatever HTTP_PROXY says.
    return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=timeout)


def get_json(url, path, session=None):
    with request(url, path, session=session) as r:
        return json.load(r)


def session_file(state):
    return os.path.join(state, "session")


def read_session(state):
    """The cookie and the page value `setup` kept (no value from a version without one)."""
    try:
        with open(session_file(state), encoding="utf-8") as f:
            cookie, _, page = f.read().strip().partition("\n")
            return cookie, page
    except OSError:
        fail("no session: run `setup` first")


def cmd_fixture(args):
    out = args.out
    if os.path.exists(out):
        os.remove(out)
    db = sqlite3.connect(out)
    db.executescript(
        """
        CREATE TABLE torrents (
            id INTEGER PRIMARY KEY,
            info_hash BLOB NOT NULL UNIQUE,
            name TEXT NOT NULL,
            total_size INTEGER NOT NULL CHECK(total_size > 0),
            discovered_on INTEGER NOT NULL CHECK(discovered_on > 0)
        );
        CREATE TABLE files (
            id INTEGER PRIMARY KEY,
            torrent_id INTEGER REFERENCES torrents ON DELETE CASCADE ON UPDATE RESTRICT,
            size INTEGER NOT NULL,
            path TEXT NOT NULL
        );
        CREATE UNIQUE INDEX info_hash_index ON torrents (info_hash);
        CREATE INDEX files_torrent_id_index ON files (torrent_id);
        PRAGMA user_version = 1;
        """
    )
    for i, name in enumerate(NAMES, 1):
        h = bytes([0xA0 + i]) * 20
        db.execute(
            "INSERT INTO torrents (id, info_hash, name, total_size, discovered_on) VALUES (?,?,?,?,?)",
            (i, h, name, 1_000_000_000 * i, 1_700_000_000 + i),
        )
        db.execute(
            "INSERT INTO files (torrent_id, size, path) VALUES (?,?,?)",
            (i, 1_000_000_000 * i, f"{name}/{name}.mkv"),
        )
    db.commit()
    # No -wal sidecar: the importer wants a database it can open on its own.
    db.execute("PRAGMA journal_mode = DELETE")
    db.close()
    print(f"fixture: {len(NAMES)} torrents in {os.path.basename(out)}")


def cmd_setup(args):
    def token():
        for log in args.log:
            try:
                with open(log, encoding="utf-8", errors="replace") as f:
                    m = TOKEN.search(f.read())
            except OSError:
                continue
            if m:
                return m.group(1)
        return None

    tok = wait_for("the setup token in the log", SETUP_WAIT, token)
    print("setup token found: XXXX-XXXX-XXXX-XXXX (redacted)")
    notice = get_json(args.url, API + "/legal/notice")["version"]
    password = secrets.token_urlsafe(18)
    try:
        with request(
            args.url,
            API + "/setup",
            body={"token": tok, "password": password, "notice_version": notice},
        ) as r:
            raw = r.headers.get("Set-Cookie", "")
            page = json.load(r).get("page_value", "")
    except urllib.error.HTTPError as e:
        try:
            code = json.load(e).get("error", {}).get("code", "")
        except (ValueError, OSError):
            code = ""
        fail(f"POST /setup answered {e.code} {code}".rstrip())
    m = re.match(r"([^=;\s]+=[^;\s]+)", raw)
    if not m:
        fail("setup answered without a session cookie")
    os.makedirs(args.state, exist_ok=True)
    path = session_file(args.state)
    with open(path, "w", encoding="utf-8") as f:
        f.write(f"{m.group(1)}\n{page}")
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass
    # The password is not needed again by the smoke; keep nothing to leak.
    del password
    print(f"setup done: accepted Legal Notice version {notice}, signed in")
    start_crawling(args.url, read_session(args.state))


def start_crawling(url, session):
    """Answers "Do you use a VPN?", which the first crawl waits for. Nothing has crawled before:
    `/crawler/start` still says so. Versions up to 0.6.1 don't ask, and answer 404."""
    try:
        asked = get_json(url, API + "/crawler/start", session)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            print("crawler: this version doesn't ask about a VPN")
            return
        raise
    if asked["waiting"] is not True:
        fail(f"a new instance doesn't wait for its answer: {asked}")
    if get_json(url, API + "/stats", session).get("paused") is not True:
        fail("the crawler runs before the answer")
    with request(url, API + "/crawler/start", body={"vpn": False}, session=session) as r:
        after = json.load(r)
    if after["waiting"] or after["restart_required"]:
        fail(f"the answer wasn't taken: {after}")
    print("crawler: held until the answer about a VPN, then started")


def cmd_crawler(args):
    session = read_session(args.state)

    def running():
        return get_json(args.url, API + "/stats", session).get("paused") is False

    wait_for("the crawler to leave the setup hold (stats.paused false)", CRAWLER_WAIT, running)
    print("crawler: out of the setup hold (stats.paused = false)")
    if args.dht:

        def bound():
            with request(args.url, "/metrics") as r:
                text = r.read().decode("utf-8", "replace")
            return 'lodestar_source_up{source="dht"} 1' in text

        wait_for("the DHT source to be up (socket bound)", CRAWLER_WAIT, bound)
        print('crawler: lodestar_source_up{source="dht"} = 1')
        # Warn-only (plan Q1): whether the public DHT routing table grew above 0 nodes. A runner
        # may have no route to the DHT, so this never fails the smoke.
        nodes = 0
        end = time.monotonic() + 20
        while time.monotonic() < end:
            try:
                with request(args.url, "/metrics") as r:
                    m = re.search(r"^lodestar_dht_routing_nodes\s+(\d+)", r.read().decode("utf-8", "replace"), re.M)
                nodes = int(m.group(1)) if m else 0
            except (urllib.error.URLError, OSError, ValueError):
                nodes = 0
            if nodes > 0:
                break
            time.sleep(1)
        if nodes > 0:
            print(f"crawler: the DHT routing table has {nodes} nodes")
        else:
            print("::warning::the DHT routing table is still empty (no route to the public DHT from here?)")


def cmd_search(args):
    session = read_session(args.state)

    def found():
        r = get_json(args.url, API + f"/search?q={WORD}&limit=20", session)
        names = {h.get("name") for h in r["hits"]}
        return r["hits"] if all(n in names for n in NAMES) else None

    hits = wait_for(f"a search for {WORD!r} to find all {len(NAMES)} fixture torrents", SEARCH_WAIT, found)
    print(f"search: {len(hits)} hits for {WORD!r}")


def cmd_zone(args):
    """The update window's zone: what jiff read from the system (`TZ` and the image's
    zoneinfo), so it proves the image honours `TZ`. The engine must be there: one that
    couldn't be built reads "UTC" whatever the zone."""
    session = read_session(args.state)

    def zone():
        u = get_json(args.url, API + "/updates", session)
        try:
            unavailable = u.get("unavailable")
            got = u["policy"]["window_zone"]
        except (KeyError, TypeError, AttributeError) as e:
            # Kept as the last reading: a body of another shape fails at the deadline.
            raise ValueError(f"/updates has no policy.window_zone ({e!r})") from e
        if unavailable is not None:
            fail(f"/updates is unavailable ({unavailable}): window_zone proves nothing")
        if got not in args.expect:
            # Kept as the last reading, so a timeout says what it read.
            raise ValueError(f"policy.window_zone = {got!r}")
        return got

    got = wait_for(f"policy.window_zone to read one of {args.expect!r}", ZONE_WAIT, zone)
    # Shown only: it echoes TZ, so it proves nothing about the image.
    try:
        host = repr(get_json(args.url, API + "/system", session)["host"]["time_zone"])
    except (urllib.error.URLError, OSError, ValueError, KeyError, TypeError) as e:
        host = f"(unreadable: {e})"
    print(f"zone: policy.window_zone = {got!r}, host.time_zone = {host}")


# What make-library.sh puts into every library: the hash's one repeated byte, and the name.
LIBRARY = {
    "a1": "Fixture Quokka Documentary 1080p",
    "a2": "Fixture Quokka Documentary 720p",
    "a3": "Fixture Pangolin Soundtrack FLAC",
    "a4": "Fixture Pangolin Soundtrack MP3",
    "a5": "Fixture Axolotl Handbook.pdf",
    "a6": "Fixture Narwhal Linux Image.iso",
}


def cmd_library(args):
    """A released version's library (crates/lodestar/tests/fixtures/v…, `upgrade.sh`), served by
    that version or by this one: its password signs in, the notice is accepted if it's asked
    for, a search finds exactly its six torrents, and one setting (how many log files are kept)
    reads `--expect` and is then changed to `--set`."""

    def signed_in():
        # The server may still be starting: a refused connection is tried again.
        with request(args.url, API + "/login", body={"password": f"{args.library} fixture password"}) as r:
            m = re.match(r"([^=;\s]+=[^;\s]+)", r.headers.get("Set-Cookie", ""))
            # The page value is absent from a version without one.
            text = r.read()
            return m and (m.group(1), json.loads(text).get("page_value", "") if text else "")

    session = wait_for("the fixture's password to sign in", SEARCH_WAIT, signed_in)

    def notice_done():
        if get_json(args.url, API + "/auth", session).get("notice_required"):
            notice = get_json(args.url, API + "/legal/notice")["version"]
            request(args.url, API + "/legal/accept", body={"version": notice}, session=session).close()
            print(f"accepted Legal Notice version {notice}")
            return False  # and ask again
        return True

    wait_for("the Legal Notice to be accepted", SEARCH_WAIT, notice_done)
    want = {byte * 20: name for byte, name in LIBRARY.items()}
    seen = {}

    def found():
        hits = get_json(args.url, API + "/search?q=fixture&limit=20", session)["hits"]
        seen.clear()
        seen.update((h["hash"], h["name"]) for h in hits)
        return len(hits) == len(want) and seen == want

    try:
        wait_for("a search to find the fixture's six torrents", SEARCH_WAIT, found)
    except SystemExit:
        print(f"the last search found: {sorted(seen.items())}")
        raise

    def kept():
        return get_json(args.url, API + "/settings/logging", session)["fields"]["file_count"]["value"]

    if args.expect is not None:
        got = wait_for("the logging settings", SEARCH_WAIT, kept)
        if got != args.expect:
            fail(f"logging.file_count is {got}, not {args.expect}")
    if args.set is not None:
        request(args.url, API + "/settings/logging", body={"file_count": args.set}, session=session,
                method="PATCH").close()
        if kept() != args.set:
            fail(f"logging.file_count didn't change to {args.set}")
    print(f"library: signed in, found its 6 torrents by hash and name, logging.file_count = {kept()}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)

    def common(s):
        s.add_argument("--url", default="http://127.0.0.1:8090")
        s.add_argument("--state", required=True, help="a temp folder for the session (deleted by the caller)")

    s = sub.add_parser("fixture")
    s.add_argument("out")
    s.set_defaults(fn=cmd_fixture)
    s = sub.add_parser("setup")
    common(s)
    s.add_argument(
        "--log", required=True, action="append", help="the server's log (repeat for stdout and stderr files)"
    )
    s.set_defaults(fn=cmd_setup)
    s = sub.add_parser("crawler")
    common(s)
    s.add_argument("--dht", action="store_true", help="also require the DHT source to be up")
    s.set_defaults(fn=cmd_crawler)
    s = sub.add_parser("search")
    common(s)
    s.set_defaults(fn=cmd_search)
    s = sub.add_parser("library")
    s.add_argument("--url", default="http://127.0.0.1:8090")
    s.add_argument("--library", required=True, help="the fixture's folder, v051 for instance")
    s.add_argument("--expect", type=int, help="what logging.file_count must read")
    s.add_argument("--set", type=int, help="what to change logging.file_count to afterwards")
    s.set_defaults(fn=cmd_library)
    s = sub.add_parser("zone")
    common(s)
    s.add_argument(
        "--expect",
        required=True,
        action="append",
        help="an IANA zone window_zone may read (repeat for its aliases, e.g. UTC and Etc/UTC)",
    )
    s.set_defaults(fn=cmd_zone)
    args = p.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
