#!/usr/bin/env python3
"""Architecture §17's smoke query against the library a 24 h run left (docs/operations/v1-testerbox/crawl.md).

  python3 -I smoke_query.py --password-file FILE [--url http://127.0.0.1:8090]

Lodestar runs on that library again, without a network. This opens the page, signs in and asks
the query, whose every hit must name the files that matched. That the dashboard shows nodes and
a growing count is what the 24 h run itself showed.

It prints `ok|fail <name>` and counts, never a name or a hash. Exit: 0 all ok, 1 something
failed, 4 nothing matched: the library is too small to show it, so nothing is proved.
"""
import argparse
import http.client
import sys
import time
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "linux"))
import collect  # noqa: E402

QUERY = "file:(ext:mkv size:>2GB) res:2160p seeders:>=1"
WAIT = 600


def ready(api, deadline, sleep=time.sleep, clock=time.monotonic):
    """The library's counts once every stored torrent is searchable, or None."""
    end = clock() + deadline
    while True:
        try:
            s = api.get("/stats")
            if s["index_lag_s"] == 0 and s["stored_torrents"] == s["searchable_torrents"] > 0:
                return s["stored_torrents"]
        except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException):
            pass
        if clock() > end:
            return None
        sleep(1)  # pacing between polls


def page_served(url):
    try:
        status, headers, _ = collect.api_request("GET", url + "/", None, None)
    except (OSError, http.client.HTTPException):
        return False
    return status == 200 and headers.get("content-type", "").startswith("text/html")


def check(api, url, deadline=WAIT, say=print):
    stored = ready(api, deadline)
    if stored is None:
        say("fail library_ready")
        return 1
    say(f"ok library_ready\ncount torrents {stored}")
    if not page_served(url):
        say("fail page_served")
        return 1
    say("ok page_served")
    try:
        answer = api.get("/search?" + urllib.parse.urlencode({"q": QUERY, "limit": 20}))
        hits, total = answer["hits"], answer["total"]
        named = sum(bool(h.get("matched_files")) for h in hits)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, http.client.HTTPException):
        say("fail query_answered")
        return 1
    say(f"ok query_answered\ncount hits {total}")
    if not hits:
        return 4
    say(("ok" if named == len(hits) else "fail") + " files_named")
    return 0 if named == len(hits) else 1


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--password-file", required=True)
    p.add_argument("--url", default="http://127.0.0.1:8090")
    a = p.parse_args(argv)
    return check(collect.LodestarAPI(a.url, a.password_file), a.url)


if __name__ == "__main__":
    sys.exit(main())
