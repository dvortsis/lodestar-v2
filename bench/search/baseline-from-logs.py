#!/usr/bin/env python3
"""Writes bench/search/baseline-200k.txt from CI logs of `search-bench
--torrents 200000` (X-crfix-ci-tests, TEST-06; bench/README.md says how to
fetch them).

Each log's first table (`class p50 p95 p99 ...`) gives the rows
`search.<class>.p95`, and its `/search` API table (`... deep p95 ...`) the
rows `search.api.<class>.p95`, with the class slugged as search-bench slugs
it. The baseline is each row's median p95 across the logs, so one slow or
fast runner doesn't set it. A row missing from any log is left out.

Usage: baseline-from-logs.py LOG... > bench/search/baseline-200k.txt
Stdlib only; run with `python3 -I`.
"""

import re
import statistics
import sys

ROW = re.compile(r"^\s{2}(\S.*?)\s{2,}(\d+\.\d+)\s+(\d+\.\d+)\s")
# A GitHub Actions log line starts with its timestamp.
STAMP = re.compile(r"^\d{4}-\d{2}-\d{2}T\S+Z ")


def slug(name):
    out = ""
    for c in name:
        if c.isascii() and c.isalnum():
            out += c.lower()
        elif not out.endswith("-"):
            out += "-"
    return out.strip("-")


def tables(text):
    """Row id -> p95 (ms) from one log's two tables."""
    rows = {}
    prefix = None
    for line in text.splitlines():
        line = STAMP.sub("", line)
        head = line.split()
        if head[:1] == ["class"]:
            if "p99" in head:
                prefix = "search."
            elif "deep" in head:
                prefix = "search.api."
            else:
                prefix = None
            continue
        if prefix is None:
            continue
        m = ROW.match(line)
        if not m:
            if not line.strip() or "widened by the stem tier" in line:
                continue
            prefix = None
            continue
        rows[f"{prefix}{slug(m.group(1))}.p95"] = float(m.group(3))
    return rows


def main(paths):
    if not paths:
        sys.exit(__doc__)
    runs = [tables(open(p, encoding="utf-8", errors="replace").read()) for p in paths]
    for p, r in zip(paths, runs):
        if not r:
            sys.exit(f"{p}: no search-bench tables found")
    ids = sorted(set.intersection(*(set(r) for r in runs)))
    print(f"# search-bench --torrents 200000: each row's median p95 (ms) over {len(runs)} CI runs")
    print("# on main (bench/README.md). Written by bench/search/baseline-from-logs.py.")
    for i in ids:
        print(f"{i} {statistics.median(r[i] for r in runs):.2f}")


if __name__ == "__main__":
    main(sys.argv[1:])
